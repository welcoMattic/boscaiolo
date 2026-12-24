#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! End-to-end tests of the `boscaiolo` binary.

mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::{GIT_ENV, fixture};

struct Run {
    ok: bool,
    stdout: String,
    stderr: String,
}

fn boscaiolo(config: &Path, args: &[&str], stdin: &str) -> Run {
    let mut child = Command::new(env!("CARGO_BIN_EXE_boscaiolo"))
        .arg("--config")
        .arg(config)
        .args(args)
        .envs(GIT_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let Output {
        status,
        stdout,
        stderr,
    } = child.wait_with_output().unwrap();
    Run {
        ok: status.success(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    }
}

/// A config file listing `roots`, written next to the fixture.
fn config(dir: &Path, roots: &[&Path]) -> PathBuf {
    let path = dir.join("config.toml");
    let roots: Vec<String> = roots
        .iter()
        .map(|r| format!("{:?}", r.display().to_string()))
        .collect();
    fs::write(&path, format!("roots = [{}]\n", roots.join(", "))).unwrap();
    path
}

#[test]
fn init_writes_once() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("nested/config.toml");
    let r = boscaiolo(&path, &["init"], "");
    assert!(r.ok, "{}", r.stderr);
    assert!(r.stdout.contains("config created"));
    let written = fs::read_to_string(&path).unwrap();
    assert!(written.contains("roots"));
    let r = boscaiolo(&path, &["init"], "");
    assert!(r.stdout.contains("already exists"));
    assert_eq!(fs::read_to_string(&path).unwrap(), written);
}

#[test]
fn reports_config_problems() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("none.toml");
    let r = boscaiolo(&missing, &["list"], "");
    assert!(!r.ok);
    assert!(r.stderr.contains("boscaiolo init"), "{}", r.stderr);

    let bad = tmp.path().join("bad.toml");
    fs::write(&bad, "rots = [\"/x\"]\n").unwrap();
    let r = boscaiolo(&bad, &["list"], "");
    assert!(!r.ok);
    assert!(r.stderr.contains("invalid config"), "{}", r.stderr);

    let empty = tmp.path().join("empty.toml");
    fs::write(&empty, "roots = []\n").unwrap();
    assert!(!boscaiolo(&empty, &["list"], "").ok);
}

#[test]
fn warns_about_missing_roots() {
    let f = fixture();
    let gone = f.root.join("nope");
    let cfg = config(&f.root, &[&f.root, &gone]);
    let r = boscaiolo(&cfg, &["list"], "");
    assert!(r.ok, "{}", r.stderr);
    assert!(r.stderr.contains("root not found"), "{}", r.stderr);
}

#[test]
fn list_as_text_json_and_dirty_only() {
    let f = fixture();
    let cfg = config(&f.root, &[&f.root]);
    let r = boscaiolo(&cfg, &["list"], "");
    assert!(r.ok, "{}", r.stderr);
    assert!(r.stdout.contains("feat"));
    assert!(r.stdout.contains("1 modified, 1 untracked"), "{}", r.stdout);

    let r = boscaiolo(&cfg, &["list", "--json"], "");
    let json: serde_json::Value = serde_json::from_str(&r.stdout).unwrap();
    let wts = json[0]["worktrees"].as_array().unwrap();
    assert_eq!(wts.len(), 3);
    assert_eq!(wts[0]["is_main"], true);

    let r = boscaiolo(&cfg, &["list", "--dirty", "--json"], "");
    let json: serde_json::Value = serde_json::from_str(&r.stdout).unwrap();
    let wts = json[0]["worktrees"].as_array().unwrap();
    assert_eq!(wts.len(), 1);
    assert_eq!(wts[0]["branch"], "wip");
}

#[test]
fn rm_confirms_and_refuses_what_it_should() {
    let f = fixture();
    let cfg = config(&f.root, &[&f.root]);
    let rm = |path: &Path, extra: &[&str], answer: &str| {
        let mut args = vec!["rm", path.to_str().unwrap()];
        args.extend(extra);
        boscaiolo(&cfg, &args, answer)
    };

    let r = rm(&f.repo, &[], "y\n");
    assert!(!r.ok);
    assert!(r.stderr.contains("main worktree"), "{}", r.stderr);
    assert!(f.repo.exists());

    let r = rm(&f.repo.join("README"), &[], "y\n");
    assert!(!r.ok, "a file inside a worktree is not a worktree");

    let r = rm(&f.clean, &[], "n\n");
    assert!(r.ok);
    assert!(r.stdout.contains("aborted"));
    assert!(f.clean.exists());

    let r = rm(&f.clean, &[], "");
    assert!(r.ok, "EOF means no");
    assert!(f.clean.exists());

    let r = rm(&f.clean, &[], "yes\n");
    assert!(r.ok, "{}", r.stderr);
    assert!(!f.clean.exists());

    let r = rm(&f.dirty, &[], "y\n");
    assert!(!r.ok);
    assert!(r.stderr.contains("--force"), "{}", r.stderr);
    assert!(f.dirty.exists());

    let r = rm(&f.dirty, &["--force"], "y\n");
    assert!(r.ok, "{}", r.stderr);
    assert!(!f.dirty.exists());

    let r = rm(&f.dirty, &[], "y\n");
    assert!(!r.ok);
    assert!(r.stderr.contains("not found"), "{}", r.stderr);
}

#[test]
fn prune_cleans_vanished_worktrees() {
    let f = fixture();
    let cfg = config(&f.root, &[&f.root]);
    let r = boscaiolo(&cfg, &["prune"], "");
    assert!(r.stdout.contains("nothing to prune"));

    let moved = f.root.join("moved-away");
    fs::rename(&f.clean, &moved).unwrap();
    let r = boscaiolo(&cfg, &["prune"], "n\n");
    assert!(r.stdout.contains("aborted"));
    let r = boscaiolo(&cfg, &["prune"], "y\n");
    assert!(r.ok, "{}", r.stderr);
    let r = boscaiolo(&cfg, &["list", "--json"], "");
    let json: serde_json::Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(json[0]["worktrees"].as_array().unwrap().len(), 2);
}

#[test]
fn survives_a_closed_stdout() {
    let f = fixture();
    let cfg = config(&f.root, &[&f.root]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_boscaiolo"))
        .arg("--config")
        .arg(&cfg)
        .args(["list", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
