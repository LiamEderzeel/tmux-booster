mod config;
mod picker;
mod projects;
mod select;
mod tmux;

use clap::{Parser, Subcommand};
use config::load_config;
use projects::{
    collect_projects, count_suffix, into_entries, latest_session, list_worktrees, session_state,
    sessions_in, Entry, SessionState,
};
use select::{colorize, pick};
use std::env;
use std::error::Error;
use std::path::PathBuf;
use tmux::{
    run_tmux, tmux_attach_session, tmux_attached_session_name, tmux_create_session,
    tmux_is_attached, tmux_list_sessions, tmux_list_windows, tmux_switch_session, tmux_target_name,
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

fn select_window(use_tv: bool) -> Result<(), Box<dyn Error>> {
    let windows = tmux_list_windows()?;
    let options: Vec<String> = windows
        .iter()
        .map(|w| {
            let state = match w.active {
                true => SessionState::Attached,
                false => SessionState::Idle,
            };
            colorize(format!("{}: {}", w.index, w.name), state)
        })
        .collect();
    let index = pick(&options, "Windows", use_tv)?;
    run_tmux(["select-window", "-t", &format!(":{}", windows[index].index)])?;
    Ok(())
}

// With `with_worktrees`, an entry owns the sessions of all its worktrees and
// selecting it resumes the most recently viewed one.
fn open_entry(
    pairs: Vec<(String, PathBuf)>,
    use_tv: bool,
    header: &str,
    with_worktrees: bool,
) -> Result<(), Box<dyn Error>> {
    let sessions = tmux_list_sessions()?;
    let attached = tmux_attached_session_name()?;
    let entries = into_entries(pairs, with_worktrees);
    let options: Vec<String> = entries
        .iter()
        .map(|entry| {
            let state = session_state(&entry.directories, &sessions, &attached);
            let suffix = match with_worktrees {
                true => count_suffix(sessions_in(&entry.directories, &sessions).len()),
                false => String::new(),
            };
            // The count stays uncolored; only the name carries the session state color.
            format!("{}{suffix}", colorize(entry.name.clone(), state))
        })
        .collect();
    let Entry {
        name,
        path,
        directories,
    } = &entries[pick(&options, header, use_tv)?];

    let target = match latest_session(directories, &sessions) {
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

    match cli.command {
        Some(Commands::Windows) => return select_window(use_tv),
        Some(Commands::Worktrees) => {
            let entries = list_worktrees(&env::current_dir()?)?;
            return open_entry(entries, use_tv, "Worktrees", false);
        }
        None => {}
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
    open_entry(entries, use_tv, "Projects", true)
}
