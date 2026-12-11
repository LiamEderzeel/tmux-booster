# Tmux Booster

# Configuration

tmux-booster can be configured via a TOML file located at:

```
~/.config/tmux-booster/config.toml
```

If the file does not exist, tmux-booster will run with defaults and rely solely on command-line arguments.

---

## Options

### `directory_paths`

A list of directories that contain project directories. tmux-booster will scan each entry and treat its subdirectories as projects.

```toml
directory_paths = [
    "~/projects",
    "~/work",
]
```

### `project_paths`

A list of direct paths to individual project directories.

```toml
project_paths = [
    "~/projects/my-app",
    "~/dotfiles",
]
```

### `tv`

tmux-booster picks projects using a built-in fuzzy finder (ratatui, with the title in the border) by default. Set this to use the external [`tv`](https://github.com/alexpasmantier/television) binary instead (must be installed separately and available on `PATH`).

```toml
tv = true
```

---

## Full example

```toml
directory_paths = [
    "~/projects",
    "~/work",
    "~/clients",
]

project_paths = [
    "~/dotfiles",
    "~/projects/special-repo",
]

tv = true
```

---

## Command-line arguments

Both lists can also be provided or extended via CLI flags:

| Flag   | Description                                                 |
| ------ | ------------------------------------------------------------ |
| `-d`   | Path to a directory containing project directories          |
| `-p`   | Path to a direct project directory                          |
| `--tv` | Use the external `tv` binary instead of the embedded picker |

Flags can be repeated to pass multiple values:

```bash
tmux-booster -d ~/projects -d ~/work -p ~/dotfiles
```

### Merging config and CLI

If both a config file and CLI arguments are provided, they are merged. The config file acts as a persistent baseline and CLI arguments are appended on top. Duplicates are automatically removed. For the `tv` flag, either source setting it to `true` enables it.

---

## Projects and worktrees

Selecting a project in the main picker is worktree-aware. If the project or any of its git worktrees already has a tmux session, you are switched to the one you viewed most recently. Otherwise a new session is created at the project root. A project is shown as live (green) or attached (yellow) if any of its worktrees has a session, followed by the number of open sessions when there is more than one, e.g. `projects/app (2)`. Sessions are matched to a project by the directory they were started in, not by name.

## Switching worktrees

Inside a git repository (the main checkout or any of its worktrees), run:

```bash
tmux-booster worktrees
```

This lists every worktree of the current repository in the picker. Selecting one opens (or creates) a tmux session in that worktree. Linked worktrees are named `<repo>/<branch>`. The main checkout is named like in the project picker (`<parent>/<dir>`), so both share the same session. Detached worktrees use the short commit hash, and bare or prunable entries are skipped.

To open it as a floating pane from tmux (tmux 3.8+), add this to `tmux.conf`:

```
bind P new-pane -O -B none -c "#{pane_current_path}" -x 80% -y 80% -X 10% -Y 10% "tmux-booster worktrees"
```

On older versions, use `display-popup -E -d "#{pane_current_path}" "tmux-booster worktrees"` instead.

## Switching windows

Inside tmux, run:

```
tmux-booster windows
```

This lists the windows of the current session in the picker, with the active window in yellow. Selecting one switches to it. To bind it, use `bind w display-popup -E "tmux-booster windows"` (or the `new-pane` form above).

---

## Notes

- Paths support `~` as a shorthand for your home directory.
- Non-existent paths will produce an error at runtime.
- The config file is optional, tmux-booster works without it.
