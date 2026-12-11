mod picker;

use clap::{Parser, Subcommand};
use console::{strip_ansi_codes, style};
use serde::Deserialize;
use std::collections::HashSet;
use std::error::Error;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::{env, fs};

#[derive(Deserialize, Debug, Default)]
struct Config {
    #[serde(default)]
    directory_paths: Vec<String>,
    #[serde(default)]
    project_paths: Vec<String>,
    #[serde(default)]
    tv: bool,
}

fn home_dir() -> PathBuf {
    PathBuf::from(env::var_os("HOME").expect("HOME not set"))
}

fn load_config() -> Config {
    let config_path = home_dir().join(".config/tmux-booster/config.toml");

    let Ok(contents) = fs::read_to_string(&config_path) else {
        return Config::default();
    };

    toml::from_str(&contents).unwrap_or_else(|e| {
        eprintln!("Warning: failed to parse config file: {}", e);
        Config::default()
    })
}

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

fn expand_tilde(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(stripped) => home_dir().join(stripped),
        None => PathBuf::from(path),
    }
}

fn expand_paths(paths: &[String]) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    paths
        .iter()
        .map(|path| {
            let expanded = expand_tilde(path);
            let metadata =
                fs::metadata(&expanded).map_err(|e| format!("{} {}", e, expanded.display()))?;
            if !metadata.is_dir() {
                return Err(format!("Not a directory {}", expanded.display()).into());
            }
            Ok(expanded)
        })
        .collect()
}

fn list_subdirectories(directories: &[String]) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut paths = vec![];
    for directory in directories {
        let expanded = expand_tilde(directory);
        let entries =
            fs::read_dir(&expanded).map_err(|e| format!("{} {}", e, expanded.display()))?; // better error message
        paths.extend(
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir()),
        );
    }
    Ok(paths)
}

fn tmux_attached_session_name() -> Result<String, Box<dyn Error>> {
    // tmux display-message -p '#S'
    let output = Command::new("tmux")
        .args(["display-message", "-p", "#S"])
        .output()?;

    let raw_output = String::from_utf8_lossy(&output.stdout);
    Ok(raw_output.trim_end_matches(['\r', '\n']).to_string())
}

fn tmux_is_attached() -> bool {
    env::var_os("TMUX").is_some()
}

struct Session {
    name: String,
    path: PathBuf,
    last_attached: u64,
}

fn parse_sessions(raw: &str) -> Vec<Session> {
    raw.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            // Empty for sessions that were never attached.
            let last_attached = parts.next()?.parse().unwrap_or(0);
            let path = PathBuf::from(parts.next()?);
            let name = parts.next()?.to_string();
            Some(Session {
                name,
                path,
                last_attached,
            })
        })
        .collect()
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn tmux_list_sessions() -> Result<Vec<Session>, Box<dyn Error>> {
    let output = Command::new("tmux")
        .args([
            "list-sessions",
            "-F",
            "#{session_last_attached}\t#{session_path}\t#S",
        ])
        .output()?;

    let mut sessions = parse_sessions(&String::from_utf8_lossy(&output.stdout));
    for session in &mut sessions {
        session.path = canonical(&session.path);
    }
    Ok(sessions)
}

fn tmux_target_name(name: &str) -> String {
    // tmux uses '.' as the session:window.pane separator, so a literal dot in
    // a session name breaks target lookups (e.g. switch/attach) even though
    // session creation accepts it. Sanitize consistently everywhere a tmux
    // session name is created or targeted.
    name.replace('.', "_")
}

fn run_tmux<I, S>(args: I) -> io::Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new("tmux");
    command.args(args);
    let status = command.status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "{:?} failed: {}",
            command, status
        )));
    }
    Ok(())
}

fn tmux_create_session(name: &str, path: &Path) -> io::Result<()> {
    let tmux_name = tmux_target_name(name);
    run_tmux([
        OsStr::new("new-session"),
        OsStr::new("-ds"),
        OsStr::new(&tmux_name),
        OsStr::new("-c"),
        path.as_os_str(),
    ])
}

fn tmux_switch_session(name: &str) -> io::Result<()> {
    run_tmux(["switch-client", "-t", &tmux_target_name(name)])
}

fn tmux_attach_session(name: &str) -> io::Result<()> {
    run_tmux(["attach", "-t", &tmux_target_name(name)])
}

struct Window {
    index: String,
    name: String,
    active: bool,
}

fn parse_windows(raw: &str) -> Vec<Window> {
    raw.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            Some(Window {
                index: parts.next()?.to_string(),
                active: parts.next()? == "1",
                name: parts.next()?.to_string(),
            })
        })
        .collect()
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
    let states: Vec<SessionState> = windows
        .iter()
        .map(|w| match w.active {
            true => SessionState::Attached,
            false => SessionState::Idle,
        })
        .collect();
    let options = colorize_names(labels.clone(), &states);
    let selection = if use_tv {
        select_with_tv(&options, "Windows")?
    } else {
        picker::select(&options, "Windows")?
    };
    let Some(selection) = selection else {
        eprintln!("no selection made");
        std::process::exit(1);
    };
    let clean_selection = strip_ansi_codes(&selection);
    let Some(index) = labels.iter().position(|label| *label == clean_selection) else {
        eprintln!("no index found for selected option");
        std::process::exit(1)
    };
    run_tmux(["select-window", "-t", &format!(":{}", windows[index].index)])?;
    Ok(())
}

fn project_name(path: &Path) -> String {
    let file_name = |p: &Path| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    let parent = path.parent().map(file_name).unwrap_or_default();
    format!("{}/{}", parent, file_name(path))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SessionState {
    Attached,
    Live,
    Idle,
}

fn colorize_names(names: Vec<String>, states: &[SessionState]) -> Vec<String> {
    names
        .into_iter()
        .zip(states)
        .map(|(name, state)| match state {
            // Force styling: console disables colors when stdout isn't a tty,
            // but these strings are fed to the picker, not printed directly.
            SessionState::Attached => style(name).yellow().force_styling(true).to_string(),
            SessionState::Live => style(name).green().force_styling(true).to_string(),
            SessionState::Idle => name,
        })
        .collect()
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

// Returns (name, path) pairs for every project, deduplicated by path and
// sorted case-insensitively by name.
fn collect_projects(
    directories: &[String],
    projects: &[String],
) -> Result<Vec<(String, PathBuf)>, Box<dyn Error>> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut entries: Vec<(String, PathBuf)> = expand_paths(projects)?
        .into_iter()
        .chain(list_subdirectories(directories)?)
        .filter(|p| seen.insert(p.clone()))
        .map(|p| (project_name(&p), p))
        .collect();
    entries.sort_by_key(|(name, _)| name.to_lowercase());
    Ok(entries)
}

// Parses `git worktree list --porcelain` into (session name, path) pairs. The
// main checkout is named like in the project picker so both share one session;
// linked worktrees are named `<repo>/<branch>`.
fn parse_worktrees(porcelain: &str) -> Vec<(String, PathBuf)> {
    let mut repo = String::new();
    let mut entries = vec![];

    for (index, block) in porcelain.split("\n\n").enumerate() {
        let mut path = None;
        let mut label = None;
        let mut skip = false;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(p));
            } else if let Some(branch) = line.strip_prefix("branch ") {
                label = Some(
                    branch
                        .strip_prefix("refs/heads/")
                        .unwrap_or(branch)
                        .to_string(),
                );
            } else if let Some(head) = line.strip_prefix("HEAD ") {
                label.get_or_insert_with(|| head.chars().take(7).collect());
            } else if line == "bare" || line.starts_with("prunable") {
                skip = true;
            }
        }
        let Some(path) = path else { continue };
        if repo.is_empty() {
            repo = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
        }
        if let (false, Some(label)) = (skip, label) {
            let name = if index == 0 {
                project_name(&path)
            } else {
                format!("{}/{}", repo, label)
            };
            entries.push((name, path));
        }
    }
    entries
}

fn list_worktrees(cwd: &Path) -> Result<Vec<(String, PathBuf)>, Box<dyn Error>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .map_err(|e| format!("failed to run git: {}", e))?;
    if !output.status.success() {
        return Err("not inside a git repository".into());
    }
    Ok(parse_worktrees(&String::from_utf8_lossy(&output.stdout)))
}

// Directories whose sessions belong to a project: its root and all its git worktrees.
fn project_directories(path: &Path) -> Vec<PathBuf> {
    let worktrees = list_worktrees(path).unwrap_or_default();
    std::iter::once(canonical(path))
        .chain(worktrees.iter().map(|(_, worktree)| canonical(worktree)))
        .collect()
}

fn sessions_in<'a>(directories: &[PathBuf], sessions: &'a [Session]) -> Vec<&'a Session> {
    sessions
        .iter()
        .filter(|session| directories.contains(&session.path))
        .collect()
}

fn latest_session<'a>(directories: &[PathBuf], sessions: &'a [Session]) -> Option<&'a Session> {
    sessions_in(directories, sessions)
        .into_iter()
        .max_by_key(|session| session.last_attached)
}

fn session_state(directories: &[PathBuf], sessions: &[Session], attached: &str) -> SessionState {
    let found = sessions_in(directories, sessions);
    if found.iter().any(|session| session.name == attached) {
        return SessionState::Attached;
    }
    if found.is_empty() {
        return SessionState::Idle;
    }
    SessionState::Live
}

fn count_suffix(open_sessions: usize) -> String {
    match open_sessions {
        0 | 1 => String::new(),
        n => format!(" ({})", n),
    }
}

fn entry_directories(entries: &[(String, PathBuf)], with_worktrees: bool) -> Vec<Vec<PathBuf>> {
    if !with_worktrees {
        return entries
            .iter()
            .map(|(_, path)| vec![canonical(path)])
            .collect();
    }
    // One git call per project; run them in parallel to keep the picker snappy.
    thread::scope(|scope| {
        let handles: Vec<_> = entries
            .iter()
            .map(|(_, path)| scope.spawn(|| project_directories(path)))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("worktree lookup panicked"))
            .collect()
    })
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
    let states: Vec<SessionState> = directories
        .iter()
        .map(|dirs| session_state(dirs, &sessions, &attached))
        .collect();
    let names: Vec<String> = entries.iter().map(|(name, _)| name.clone()).collect();
    let suffixes: Vec<String> = directories
        .iter()
        .map(|dirs| match with_worktrees {
            true => count_suffix(sessions_in(dirs, &sessions).len()),
            false => String::new(),
        })
        .collect();
    // The count stays uncolored; only the name carries the session state color.
    let display_options: Vec<String> = colorize_names(names.clone(), &states)
        .into_iter()
        .zip(&suffixes)
        .map(|(colored, suffix)| format!("{}{}", colored, suffix))
        .collect();
    let labels: Vec<String> = names
        .iter()
        .zip(&suffixes)
        .map(|(name, suffix)| format!("{}{}", name, suffix))
        .collect();
    let selection = if use_tv {
        select_with_tv(&display_options, header)?
    } else {
        picker::select(&display_options, header)?
    };
    let Some(selection) = selection else {
        eprintln!("no selection made");
        std::process::exit(1);
    };

    let clean_selection = strip_ansi_codes(&selection);

    let Some(index) = labels.iter().position(|label| *label == clean_selection) else {
        eprintln!("no index found for selected option");
        std::process::exit(1)
    };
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
    fn project_name_uses_parent_and_file_name() {
        assert_eq!(
            project_name(Path::new("/home/me/projects/app")),
            "projects/app"
        );
        assert_eq!(project_name(Path::new("/home/me/dotfiles/")), "me/dotfiles");
    }

    #[test]
    fn project_name_does_not_panic_near_root() {
        assert_eq!(project_name(Path::new("/foo")), "/foo");
        assert_eq!(project_name(Path::new("/")), "/");
    }

    #[test]
    fn expand_tilde_replaces_home_prefix() {
        assert_eq!(expand_tilde("~/projects"), home_dir().join("projects"));
    }

    #[test]
    fn expand_tilde_leaves_other_paths_alone() {
        assert_eq!(expand_tilde("/abs/path"), PathBuf::from("/abs/path"));
        assert_eq!(expand_tilde("relative"), PathBuf::from("relative"));
        assert_eq!(expand_tilde("~"), PathBuf::from("~"));
    }

    #[test]
    fn tmux_target_name_replaces_dots() {
        assert_eq!(tmux_target_name("work/my.app"), "work/my_app");
        assert_eq!(tmux_target_name("work/app"), "work/app");
    }

    #[test]
    fn colorize_names_marks_attached_and_live_sessions() {
        let names = vec![
            "a/attached".to_string(),
            "a/live".to_string(),
            "a/idle".to_string(),
        ];
        let states = [
            SessionState::Attached,
            SessionState::Live,
            SessionState::Idle,
        ];

        let colored = colorize_names(names.clone(), &states);

        assert_eq!(
            colored[0],
            style("a/attached").yellow().force_styling(true).to_string()
        );
        assert_eq!(
            colored[1],
            style("a/live").green().force_styling(true).to_string()
        );
        assert_eq!(colored[2], "a/idle");
        // The selection is matched back to a project after stripping colors.
        for (colored, name) in colored.iter().zip(&names) {
            assert_eq!(strip_ansi_codes(colored), name.as_str());
        }
    }

    #[test]
    fn parse_sessions_reads_fields_and_defaults_never_attached() {
        let sessions = parse_sessions("1700\t/r/app\tr/app\n\t/r/other\tr/other\n");

        assert_eq!(sessions.len(), 2);
        assert_eq!(
            (sessions[0].last_attached, sessions[0].name.as_str()),
            (1700, "r/app")
        );
        assert_eq!(sessions[1].last_attached, 0);
        assert_eq!(sessions[1].path, PathBuf::from("/r/other"));
    }

    fn session(name: &str, path: &str, last_attached: u64) -> Session {
        Session {
            name: name.into(),
            path: PathBuf::from(path),
            last_attached,
        }
    }

    #[test]
    fn latest_session_picks_most_recently_viewed_worktree() {
        let dirs = vec![
            PathBuf::from("/r/app"),
            PathBuf::from("/r/app/.worktrees/x"),
        ];
        let sessions = vec![
            session("r/app", "/r/app", 10),
            session("app/x", "/r/app/.worktrees/x", 20),
            session("r/other", "/r/other", 99),
        ];

        assert_eq!(latest_session(&dirs, &sessions).unwrap().name, "app/x");
        assert!(latest_session(&[PathBuf::from("/r/none")], &sessions).is_none());
    }

    #[test]
    fn parse_windows_reads_fields_and_keeps_tabs_in_names() {
        let windows = parse_windows("0\t0\tzsh\n1\t1\tvim\tx\nbad\n");
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].index, "0");
        assert!(!windows[0].active);
        assert_eq!(windows[1].name, "vim\tx");
        assert!(windows[1].active);
    }

    #[test]
    fn count_suffix_only_shows_multiple_open_sessions() {
        assert_eq!(count_suffix(0), "");
        assert_eq!(count_suffix(1), "");
        assert_eq!(count_suffix(3), " (3)");
    }

    #[test]
    fn session_state_distinguishes_attached_live_and_idle() {
        let dirs = vec![PathBuf::from("/r/app"), PathBuf::from("/r/app-x")];
        let sessions = vec![session("app/x", "/r/app-x", 1)];

        assert_eq!(
            session_state(&dirs, &sessions, "app/x"),
            SessionState::Attached
        );
        assert_eq!(
            session_state(&dirs, &sessions, "elsewhere"),
            SessionState::Live
        );
        assert_eq!(
            session_state(&[PathBuf::from("/r/none")], &sessions, "x"),
            SessionState::Idle
        );
    }

    // Creates an empty, unique scratch directory under the system temp dir.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("tmux-booster-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn collect_projects_merges_dedupes_and_sorts() {
        let root = scratch_dir("collect");
        fs::create_dir_all(root.join("dirs/Beta")).unwrap();
        fs::create_dir_all(root.join("dirs/alpha")).unwrap();
        fs::write(root.join("dirs/not-a-dir.txt"), "").unwrap();
        fs::create_dir_all(root.join("other/proj")).unwrap();

        let directories = vec![root.join("dirs").to_string_lossy().into_owned()];
        let projects = vec![
            root.join("other/proj").to_string_lossy().into_owned(),
            // Also found via `directories`; should only appear once.
            root.join("dirs/alpha").to_string_lossy().into_owned(),
        ];

        let entries = collect_projects(&directories, &projects).unwrap();
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(
            entries,
            vec![
                ("dirs/alpha".to_string(), root.join("dirs/alpha")),
                ("dirs/Beta".to_string(), root.join("dirs/Beta")),
                ("other/proj".to_string(), root.join("other/proj")),
            ]
        );
    }

    #[test]
    fn collect_projects_errors_on_missing_directory() {
        let root = scratch_dir("missing");
        let missing = root.join("does-not-exist").to_string_lossy().into_owned();
        fs::remove_dir_all(&root).unwrap();

        assert!(collect_projects(&[missing], &[]).is_err());
    }

    #[test]
    fn collect_projects_errors_on_missing_project() {
        let root = scratch_dir("missing-project");
        let missing = root.join("does-not-exist").to_string_lossy().into_owned();
        fs::remove_dir_all(&root).unwrap();

        assert!(collect_projects(&[], &[missing]).is_err());
    }

    #[test]
    fn collect_projects_errors_on_project_that_is_a_file() {
        let root = scratch_dir("file-project");
        let file = root.join("file.txt");
        fs::write(&file, "").unwrap();

        let result = collect_projects(&[], &[file.to_string_lossy().into_owned()]);
        fs::remove_dir_all(&root).unwrap();

        assert!(result.is_err());
    }

    #[test]
    fn parse_worktrees_names_main_linked_and_detached() {
        let porcelain = "worktree /r/app\nHEAD aaaaaaaaaaaa\nbranch refs/heads/main\n\n\
worktree /r/app-x\nHEAD bbbbbbbbbbbb\nbranch refs/heads/feat/x\n\n\
worktree /r/app-d\nHEAD cccccccccccc\ndetached\n";

        assert_eq!(
            parse_worktrees(porcelain),
            vec![
                ("r/app".to_string(), PathBuf::from("/r/app")),
                ("app/feat/x".to_string(), PathBuf::from("/r/app-x")),
                ("app/ccccccc".to_string(), PathBuf::from("/r/app-d")),
            ]
        );
    }

    #[test]
    fn parse_worktrees_skips_bare_and_prunable() {
        let porcelain = "worktree /r/app.git\nbare\n\n\
worktree /r/gone\nHEAD aaaaaaaaaaaa\nbranch refs/heads/gone\nprunable gitdir file points to non-existent location\n\n\
worktree /r/ok\nHEAD bbbbbbbbbbbb\nbranch refs/heads/ok\n";

        assert_eq!(
            parse_worktrees(porcelain),
            vec![("app.git/ok".to_string(), PathBuf::from("/r/ok"))]
        );
    }

    #[test]
    fn list_worktrees_reads_a_real_repository() {
        let root = scratch_dir("worktrees");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["commit", "--allow-empty", "-m", "init"]);
        let linked = root.join("linked");
        git(
            &repo,
            &["worktree", "add", "-b", "feat/x", linked.to_str().unwrap()],
        );

        let from_linked = list_worktrees(&linked).unwrap();
        let outside = list_worktrees(&root);
        let names: Vec<_> = from_linked.iter().map(|(n, _)| n.as_str()).collect();
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(names, [project_name(&repo).as_str(), "repo/feat/x"]);
        assert!(outside.is_err());
    }
}
