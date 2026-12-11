use crate::picker;
use crate::projects::SessionState;
use console::{strip_ansi_codes, style};
use std::error::Error;
use std::io::Write;
use std::process::{Command, Stdio};

pub fn colorize(name: String, state: SessionState) -> String {
    match state {
        // Force styling: console disables colors when stdout isn't a tty,
        // but these strings are fed to the picker, not printed directly.
        SessionState::Attached => style(name).yellow().force_styling(true).to_string(),
        SessionState::Live => style(name).green().force_styling(true).to_string(),
        SessionState::Idle => name,
    }
}

// Returns the index of the chosen option. Options may carry ANSI styling.
pub fn pick(options: &[String], header: &str, use_tv: bool) -> Result<usize, Box<dyn Error>> {
    if !use_tv {
        return picker::select(options, header)?.ok_or_else(|| "no selection made".into());
    }
    let selection = select_with_tv(options, header)?.ok_or("no selection made")?;
    let selection = strip_ansi_codes(&selection);
    options
        .iter()
        .position(|option| strip_ansi_codes(option) == selection)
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

    if let Some(mut stdin) = child.stdin.take() {
        for item in items {
            writeln!(stdin, "{}", item).ok();
        }
    }

    let output = child.wait_with_output()?;
    let result = String::from_utf8_lossy(&output.stdout).trim().to_string();

    Ok((!result.is_empty()).then_some(result))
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
        // The selection is matched back to an option after stripping colors.
        assert_eq!(strip_ansi_codes(&attached), "a/attached");
    }
}
