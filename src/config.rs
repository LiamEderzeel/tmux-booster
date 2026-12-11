use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::{env, fs};

#[derive(Deserialize, Debug, Default)]
pub struct Config {
    #[serde(default)]
    pub directory_paths: Vec<String>,
    #[serde(default)]
    pub project_paths: Vec<String>,
    #[serde(default)]
    pub tv: bool,
}

pub fn home_dir() -> PathBuf {
    PathBuf::from(env::var_os("HOME").expect("HOME not set"))
}

pub fn load_config() -> Config {
    let config_path = home_dir().join(".config/tmux-booster/config.toml");

    let Ok(contents) = fs::read_to_string(&config_path) else {
        return Config::default();
    };

    toml::from_str(&contents).unwrap_or_else(|e| {
        eprintln!("Warning: failed to parse config file: {}", e);
        Config::default()
    })
}

pub fn expand_tilde(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(stripped) => home_dir().join(stripped),
        None => PathBuf::from(path),
    }
}

pub fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
