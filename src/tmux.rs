use crate::config::canonical;
use std::env;
use std::error::Error;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn tmux_attached_session_name() -> Result<String, Box<dyn Error>> {
    // tmux display-message -p '#S'
    let output = Command::new("tmux")
        .args(["display-message", "-p", "#S"])
        .output()?;

    let raw_output = String::from_utf8_lossy(&output.stdout);
    Ok(raw_output.trim_end_matches(['\r', '\n']).to_string())
}

pub fn tmux_is_attached() -> bool {
    env::var_os("TMUX").is_some()
}

pub struct Session {
    pub name: String,
    pub path: PathBuf,
    pub last_attached: u64,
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

pub fn tmux_list_sessions() -> Result<Vec<Session>, Box<dyn Error>> {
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

pub fn tmux_target_name(name: &str) -> String {
    // tmux uses '.' as the session:window.pane separator, so a literal dot in
    // a session name breaks target lookups (e.g. switch/attach) even though
    // session creation accepts it. Sanitize consistently everywhere a tmux
    // session name is created or targeted.
    name.replace('.', "_")
}

pub fn run_tmux<I, S>(args: I) -> io::Result<()>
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

pub fn tmux_create_session(name: &str, path: &Path) -> io::Result<()> {
    let tmux_name = tmux_target_name(name);
    run_tmux([
        OsStr::new("new-session"),
        OsStr::new("-ds"),
        OsStr::new(&tmux_name),
        OsStr::new("-c"),
        path.as_os_str(),
    ])
}

pub fn tmux_switch_session(name: &str) -> io::Result<()> {
    run_tmux(["switch-client", "-t", &tmux_target_name(name)])
}

pub fn tmux_attach_session(name: &str) -> io::Result<()> {
    run_tmux(["attach", "-t", &tmux_target_name(name)])
}

pub struct Window {
    pub index: String,
    pub name: String,
    pub active: bool,
}

pub fn tmux_list_windows() -> Result<Vec<Window>, Box<dyn Error>> {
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
    Ok(parse_windows(&String::from_utf8_lossy(&output.stdout)))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmux_target_name_replaces_dots() {
        assert_eq!(tmux_target_name("work/my.app"), "work/my_app");
        assert_eq!(tmux_target_name("work/app"), "work/app");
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

    #[test]
    fn parse_windows_reads_fields_and_keeps_tabs_in_names() {
        let windows = parse_windows("0\t0\tzsh\n1\t1\tvim\tx\nbad\n");
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].index, "0");
        assert!(!windows[0].active);
        assert_eq!(windows[1].name, "vim\tx");
        assert!(windows[1].active);
    }
}
