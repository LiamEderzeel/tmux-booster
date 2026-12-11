use crate::config::{canonical, expand_tilde};
use crate::tmux::Session;
use std::collections::HashSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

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

// Returns (name, path) pairs for every project, deduplicated by path and
// sorted case-insensitively by name.
pub fn collect_projects(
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

// Parses one porcelain block into (path, branch or short HEAD). Bare and
// prunable worktrees yield no label.
fn parse_worktree_block(block: &str) -> Option<(PathBuf, Option<String>)> {
    let mut path = None;
    let mut label = None;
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
            return path.map(|path| (path, None));
        }
    }
    path.map(|path| (path, label))
}

// Parses `git worktree list --porcelain` into (session name, path) pairs. The
// main checkout is named like in the project picker so both share one session;
// linked worktrees are named `<repo>/<branch>`.
fn parse_worktrees(porcelain: &str) -> Vec<(String, PathBuf)> {
    let mut repo = String::new();
    let mut entries = vec![];

    for (index, block) in porcelain.split("\n\n").enumerate() {
        let Some((path, label)) = parse_worktree_block(block) else {
            continue;
        };
        if repo.is_empty() {
            repo = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
        }
        let Some(label) = label else { continue };
        let name = match index {
            0 => project_name(&path),
            _ => format!("{repo}/{label}"),
        };
        entries.push((name, path));
    }
    entries
}

pub fn list_worktrees(cwd: &Path) -> Result<Vec<(String, PathBuf)>, Box<dyn Error>> {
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

pub fn sessions_in<'a>(directories: &[PathBuf], sessions: &'a [Session]) -> Vec<&'a Session> {
    sessions
        .iter()
        .filter(|session| directories.contains(&session.path))
        .collect()
}

pub fn latest_session<'a>(directories: &[PathBuf], sessions: &'a [Session]) -> Option<&'a Session> {
    sessions_in(directories, sessions)
        .into_iter()
        .max_by_key(|session| session.last_attached)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SessionState {
    Attached,
    Live,
    Idle,
}

pub fn session_state(
    directories: &[PathBuf],
    sessions: &[Session],
    attached: &str,
) -> SessionState {
    let found = sessions_in(directories, sessions);
    if found.iter().any(|session| session.name == attached) {
        return SessionState::Attached;
    }
    if found.is_empty() {
        return SessionState::Idle;
    }
    SessionState::Live
}

pub fn count_suffix(open_sessions: usize) -> String {
    match open_sessions {
        0 | 1 => String::new(),
        n => format!(" ({})", n),
    }
}

pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    // Directories whose sessions belong to this entry.
    pub directories: Vec<PathBuf>,
}

pub fn into_entries(pairs: Vec<(String, PathBuf)>, with_worktrees: bool) -> Vec<Entry> {
    let directories: Vec<Vec<PathBuf>> = match with_worktrees {
        false => pairs
            .iter()
            .map(|(_, path)| vec![canonical(path)])
            .collect(),
        // One git call per project; run them in parallel to keep the picker snappy.
        true => thread::scope(|scope| {
            let handles: Vec<_> = pairs
                .iter()
                .map(|(_, path)| scope.spawn(|| project_directories(path)))
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("worktree lookup panicked"))
                .collect()
        }),
    };
    pairs
        .into_iter()
        .zip(directories)
        .map(|((name, path), directories)| Entry {
            name,
            path,
            directories,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::process::Stdio;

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

    #[test]
    fn count_suffix_only_shows_multiple_open_sessions() {
        assert_eq!(count_suffix(0), "");
        assert_eq!(count_suffix(1), "");
        assert_eq!(count_suffix(3), " (3)");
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

    fn session(name: &str, path: &str, last_attached: u64) -> Session {
        Session {
            name: name.into(),
            path: PathBuf::from(path),
            last_attached,
        }
    }
}
