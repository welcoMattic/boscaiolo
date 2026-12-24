#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, dead_code)]
//! Fixtures shared by the integration tests: real repositories in a temp dir.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use boscaiolo::config::Config;

/// Environment that isolates git from the user's config (signing, hooks, etc.).
pub const GIT_ENV: [(&str, &str); 6] = [
    (
        "GIT_CONFIG_GLOBAL",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
    ),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
];

pub fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .envs(GIT_ENV)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

pub fn make_repo(path: &Path) {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q", "-b", "main"]);
    fs::write(path.join("README"), "hello\n").unwrap();
    git(path, &["add", "README"]);
    git(path, &["commit", "-q", "-m", "init"]);
}

pub fn cfg(root: &Path, max_depth: usize) -> Config {
    Config {
        roots: vec![root.display().to_string()],
        max_depth,
        ..Config::default()
    }
}

pub struct Fixture {
    pub _tmp: tempfile::TempDir,
    pub root: PathBuf,
    pub repo: PathBuf,
    pub clean: PathBuf,
    pub dirty: PathBuf,
}

pub fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let repo = root.join("projects/app");
    make_repo(&repo);
    let clean = root.join("projects/app-feat");
    let dirty = root.join("wt/app-dirty");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat",
            clean.to_str().unwrap(),
        ],
    );
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wip",
            dirty.to_str().unwrap(),
        ],
    );
    fs::write(dirty.join("README"), "changed\n").unwrap();
    fs::write(dirty.join("new.txt"), "x\n").unwrap();
    Fixture {
        _tmp: tmp,
        root,
        repo,
        clean,
        dirty,
    }
}
