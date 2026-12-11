mod config;
mod picker;
mod projects;
mod tmux;

use clap::{Parser, Subcommand};
use config::load_config;
use console::{strip_ansi_codes, style};
use projects::{
    collect_projects, count_suffix, entry_directories, latest_session, list_worktrees,
    session_state, sessions_in, SessionState,
};
use std::env;
use std::error::Error;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tmux::{
    parse_windows, run_tmux, tmux_attach_session, tmux_attached_session_name, tmux_create_session,
    tmux_is_attached, tmux_list_sessions, tmux_switch_session, tmux_target_name, Window,
};

#[derive(Parser)]
#[command(
    author,
    about = "A tmux session manager",
    long_about = "A tmux session manager.

Configuration file:
  tmux-booster can be configured via ~/.config/tmux-booster/config.toml

  Example config:

    directory_paths = [
        \"~/projects\",
        \"~/work\",
    ]

    project_paths = [
        \"~/dotfiles\",
        \"~/projects/my-app\",
    ]

    # use the external tv binary instead of the embedded picker
    tv = true

  CLI args are merged with the config file. Duplicates are removed.
  tv is enabled if either the config or --tv sets it.
  See README.md for full documentation."
)]
struct Cli {
    #[arg(
        short = 'd',
        help = "path or paths to directory containing project directories."
    )]
    project_directories: Vec<String>,

    #[arg(short = 'p', help = "path or paths to project directory.")]
    projects: Vec<String>,

    #[arg(
        long,
        global = true,
        help = "use the external tv binary instead of the built-in picker"
    )]
    tv: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// switch between the git worktrees of the repository in the current directory
    Worktrees,
    /// switch between the windows of the current tmux session
    Windows,
}

impl Window {
    fn state(&self) -> SessionState {
        match self.active {
            true => SessionState::Attached,
            false => SessionState::Idle,
        }
    }
}

fn select_window(use_tv: bool) -> Result<(), Box<dyn Error>> {
    let output = Command::new("tmux")
        .args([
            "list-windows",
            "-F",
            "#{window_index}\t#{window_active}\t#{window_name}",
        ])
        .output()?;
    if !output.status.success() {
        return Err("tmux list-windows failed (are you inside tmux?)".into());
    }
    let windows = parse_windows(&String::from_utf8_lossy(&output.stdout));
    let labels: Vec<String> = windows
        .iter()
        .map(|w| format!("{}: {}", w.index, w.name))
        .collect();
    let options: Vec<String> = windows
        .iter()
        .zip(&labels)
        .map(|(w, label)| colorize(label.clone(), w.state()))
        .collect();
    let index = pick(&options, &labels, "Windows", use_tv)?;
    run_tmux(["select-window", "-t", &format!(":{}", windows[index].index)])?;
    Ok(())
}

fn colorize(name: String, state: SessionState) -> String {
    match state {
        // Force styling: console disables colors when stdout isn't a tty,
        // but these strings are fed to the picker, not printed directly.
        SessionState::Attached => style(name).yellow().force_styling(true).to_string(),
        SessionState::Live => style(name).green().force_styling(true).to_string(),
        SessionState::Idle => name,
    }
}

// Returns the index of the chosen label. `options` are the styled strings shown
// to the user; `labels` are their plain counterparts.
fn pick(
    options: &[String],
    labels: &[String],
    header: &str,
    use_tv: bool,
) -> Result<usize, Box<dyn Error>> {
    if !use_tv {
        return picker::select(options, header)?.ok_or_else(|| "no selection made".into());
    }
    let selection = select_with_tv(options, header)?.ok_or("no selection made")?;
    let clean_selection = strip_ansi_codes(&selection);
    labels
        .iter()
        .position(|label| *label == clean_selection)
        .ok_or_else(|| "no index found for selected option".into())
}

fn select_with_tv(items: &[String], header: &str) -> Result<Option<String>, Box<dyn Error>> {
    // tv needs a --source-command for --ansi and friends to be accepted in
    // ad-hoc mode, but piped stdin takes precedence, so the command never runs.
    let mut child = Command::new("tv")
        .arg("--ansi")
        .arg("--source-command")
        .arg("echo placeholder")
        .arg("--input-header")
        .arg(header)
        .arg("--no-status-bar")
        .arg("--no-remote")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to start tv (is it installed and on PATH?): {}", e))?;

    // write items to stdin
    if let Some(mut stdin) = child.stdin.take() {
        for item in items {
            writeln!(stdin, "{}", item).ok();
        }
    }

    let output = child.wait_with_output()?;
    let result = String::from_utf8_lossy(&output.stdout).trim().to_string();

    Ok((!result.is_empty()).then_some(result))
}

// With `with_worktrees`, an entry owns the sessions of all its worktrees and
// selecting it resumes the most recently viewed one.
fn open_entry(
    entries: &[(String, PathBuf)],
    use_tv: bool,
    header: &str,
    with_worktrees: bool,
) -> Result<(), Box<dyn Error>> {
    let sessions = tmux_list_sessions()?;
    let attached = tmux_attached_session_name()?;
    let directories = entry_directories(entries, with_worktrees);
    let (labels, options): (Vec<String>, Vec<String>) = entries
        .iter()
        .zip(&directories)
        .map(|((name, _), dirs)| {
            let state = session_state(dirs, &sessions, &attached);
            let suffix = match with_worktrees {
                true => count_suffix(sessions_in(dirs, &sessions).len()),
                false => String::new(),
            };
            // The count stays uncolored; only the name carries the session state color.
            (
                format!("{name}{suffix}"),
                format!("{}{suffix}", colorize(name.clone(), state)),
            )
        })
        .unzip();
    let index = pick(&options, &labels, header, use_tv)?;
    let (name, path) = &entries[index];

    let target = match latest_session(&directories[index], &sessions) {
        Some(session) => session.name.clone(),
        None => {
            tmux_create_session(name, path)?;
            tmux_target_name(name)
        }
    };

    if tmux_is_attached() {
        tmux_switch_session(&target)?;
    } else {
        tmux_attach_session(&target)?;
    }

    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();
    let config = load_config();

    // Bool flags: true in either config or CLI wins
    let use_tv = config.tv || cli.tv;

    if let Some(Commands::Windows) = cli.command {
        return select_window(use_tv);
    }

    if let Some(Commands::Worktrees) = cli.command {
        let entries = list_worktrees(&env::current_dir()?)?;
        return open_entry(&entries, use_tv, "Worktrees", false);
    }

    // Merge: config provides the base, CLI args are appended
    let directories: Vec<String> = config
        .directory_paths
        .into_iter()
        .chain(cli.project_directories)
        .collect();

    let projects: Vec<String> = config
        .project_paths
        .into_iter()
        .chain(cli.projects)
        .collect();

    let entries = collect_projects(&directories, &projects)?;
    open_entry(&entries, use_tv, "Projects", true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorize_marks_attached_and_live_sessions() {
        let attached = colorize("a/attached".into(), SessionState::Attached);
        let live = colorize("a/live".into(), SessionState::Live);

        assert_eq!(
            attached,
            style("a/attached").yellow().force_styling(true).to_string()
        );
        assert_eq!(
            live,
            style("a/live").green().force_styling(true).to_string()
        );
        assert_eq!(colorize("a/idle".into(), SessionState::Idle), "a/idle");
        // The selection is matched back to a project after stripping colors.
        assert_eq!(strip_ansi_codes(&attached), "a/attached");
    }
}
