use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub roots: Vec<String>,
    pub max_depth: usize,
    pub exclude: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            max_depth: 4,
            exclude: ["node_modules", "vendor", "target"]
                .map(String::from)
                .to_vec(),
        }
    }
}

pub const EXAMPLE: &str = r#"# Directories searched for git repositories.
roots = ["~/workspace"]

# Maximum search depth below each root.
max_depth = 4

# Directory names never descended into.
exclude = ["node_modules", "vendor", "target"]
"#;

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
                "config file not found: {} (run `boscaiolo init`)",
                path.display()
            ),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let cfg: Self =
            toml::from_str(&raw).with_context(|| format!("invalid config: {}", path.display()))?;
        if cfg.roots.is_empty() {
            bail!("no roots defined in {}", path.display());
        }
        Ok(cfg)
    }

    pub fn root_paths(&self) -> Vec<PathBuf> {
        self.roots.iter().map(|r| expand_tilde(r)).collect()
    }

    /// Roots that are not existing directories: probably a typo in the config.
    pub fn missing_roots(&self) -> Vec<PathBuf> {
        self.root_paths()
            .into_iter()
            .filter(|r| !r.is_dir())
            .collect()
    }
}

pub fn default_path() -> Result<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("boscaiolo/config.toml"));
    }
    let home = home_dir().context("HOME is not set")?;
    Ok(home.join(".config/boscaiolo/config.toml"))
}

pub fn init(path: &Path) -> Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(path, EXAMPLE).with_context(|| format!("writing {}", path.display()))?;
    Ok(true)
}

/// `HOME`, or `USERPROFILE` on Windows where `HOME` is usually unset.
fn home_dir() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .find_map(|var| std::env::var_os(var).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

pub fn expand_tilde(s: &str) -> PathBuf {
    expand_tilde_in(s, home_dir().as_deref())
}

fn expand_tilde_in(s: &str, home: Option<&Path>) -> PathBuf {
    let (Some(rest), Some(home)) = (s.strip_prefix('~'), home) else {
        return PathBuf::from(s);
    };
    if rest.is_empty() {
        return home.to_path_buf();
    }
    match rest.strip_prefix('/').or_else(|| rest.strip_prefix('\\')) {
        Some(rest) => home.join(rest),
        // `~user` is not supported: keep it as written.
        None => PathBuf::from(s),
    }
}

/// Displays a path with `~` in place of HOME.
pub fn display_path(p: &Path) -> String {
    if let Some(home) = home_dir()
        && let Ok(rest) = p.strip_prefix(&home)
    {
        return if rest.as_os_str().is_empty() {
            "~".into()
        } else {
            format!("~/{}", rest.display())
        };
    }
    p.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_and_defaults() {
        let cfg: Config = toml::from_str(EXAMPLE).unwrap();
        assert_eq!(cfg.roots, vec!["~/workspace"]);
        assert_eq!(cfg.max_depth, 4);
        let cfg: Config = toml::from_str("roots = [\"/a\"]").unwrap();
        assert_eq!(cfg.max_depth, 4);
        assert!(cfg.exclude.contains(&"node_modules".to_string()));
    }

    #[test]
    fn expands_tilde() {
        let home = Path::new("/home/me");
        assert_eq!(expand_tilde_in("~", Some(home)), home);
        assert_eq!(expand_tilde_in("~/w", Some(home)), home.join("w"));
        assert_eq!(expand_tilde_in("~\\w", Some(home)), home.join("w"));
        assert_eq!(expand_tilde_in("~bob/w", Some(home)), Path::new("~bob/w"));
        assert_eq!(expand_tilde_in("/abs", Some(home)), Path::new("/abs"));
        assert_eq!(expand_tilde_in("~/w", None), Path::new("~/w"));
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(toml::from_str::<Config>("rots = [\"/a\"]").is_err());
    }
}
