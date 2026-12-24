//! Calls to the `git` command and parsing of its porcelain output.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};
use serde::Serialize;

fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn run(mut cmd: Command) -> Result<Output> {
    let out = cmd.output().context("failed to run git")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub head: Option<String>,
    /// Short branch name (`refs/heads/` stripped).
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
}

/// Turns raw bytes from git into a path without mangling non-UTF-8 names.
fn bytes_to_path(b: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(b))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(b).into_owned())
    }
}

/// Parses `git worktree list --porcelain -z`: NUL-terminated fields, and an
/// empty field between entries. Paths are taken verbatim, newlines included.
pub fn parse_worktree_list(out: &[u8]) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut cur: Option<WorktreeEntry> = None;
    for field in out.split(|b| *b == 0) {
        if field.is_empty() {
            entries.extend(cur.take());
            continue;
        }
        if let Some(path) = field.strip_prefix(b"worktree ") {
            entries.extend(cur.take());
            cur = Some(WorktreeEntry {
                path: bytes_to_path(path),
                ..Default::default()
            });
            continue;
        }
        let Some(e) = cur.as_mut() else { continue };
        let text = String::from_utf8_lossy(field);
        let (key, value) = text.split_once(' ').unwrap_or((&text, ""));
        match key {
            "HEAD" => e.head = Some(value.to_string()),
            "branch" => {
                e.branch = Some(
                    value
                        .strip_prefix("refs/heads/")
                        .unwrap_or(value)
                        .to_string(),
                );
            }
            "bare" => e.bare = true,
            "detached" => e.detached = true,
            "locked" => e.locked = Some(value.to_string()),
            "prunable" => e.prunable = Some(value.to_string()),
            _ => {}
        }
    }
    entries.extend(cur);
    entries
}

pub fn worktree_list(dir: &Path) -> Result<Vec<WorktreeEntry>> {
    let mut cmd = git(dir);
    cmd.args(["worktree", "list", "--porcelain", "-z"]);
    let out = run(cmd)?;
    Ok(parse_worktree_list(&out.stdout))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Status {
    pub staged: usize,
    pub modified: usize,
    pub untracked: usize,
    pub conflicts: usize,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

impl Status {
    pub fn is_dirty(&self) -> bool {
        self.staged + self.modified + self.untracked + self.conflicts > 0
    }
}

/// Parses `git status --porcelain=v2 --branch -z`. Records are NUL-terminated,
/// and a rename record (`2`) is followed by one extra field: the original path.
pub fn parse_status(out: &[u8]) -> Status {
    let mut st = Status::default();
    let mut skip_next = false;
    for field in out.split(|b| *b == 0) {
        if std::mem::take(&mut skip_next) || field.is_empty() {
            continue;
        }
        let record = String::from_utf8_lossy(field);
        if let Some(up) = record.strip_prefix("# branch.upstream ") {
            st.upstream = Some(up.to_string());
        } else if let Some(ab) = record.strip_prefix("# branch.ab ") {
            for part in ab.split_whitespace() {
                if let Some(n) = part.strip_prefix('+') {
                    st.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    st.behind = n.parse().unwrap_or(0);
                }
            }
        } else if let Some(rest) = record
            .strip_prefix("1 ")
            .or_else(|| record.strip_prefix("2 "))
        {
            skip_next = record.starts_with("2 ");
            let mut xy = rest.chars();
            if xy.next().is_some_and(|c| c != '.') {
                st.staged += 1;
            }
            if xy.next().is_some_and(|c| c != '.') {
                st.modified += 1;
            }
        } else if record.starts_with("u ") {
            st.conflicts += 1;
        } else if record.starts_with("? ") {
            st.untracked += 1;
        }
    }
    st
}

pub fn status(dir: &Path) -> Result<Status> {
    let mut cmd = git(dir);
    // Rename detection is costly and the counts do not need it.
    cmd.args([
        "status",
        "--porcelain=v2",
        "--branch",
        "-z",
        "--untracked-files=normal",
        "--no-renames",
    ]);
    let out = run(cmd)?;
    Ok(parse_status(&out.stdout))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Commit {
    pub hash: String,
    pub subject: String,
    pub when: String,
}

/// Last commit of HEAD, `None` in a repository without commits.
pub fn last_commit(dir: &Path) -> Result<Option<Commit>> {
    let mut cmd = git(dir);
    cmd.args(["log", "-1", "--format=%h%x00%s%x00%cr"]);
    let out = cmd.output().context("failed to run git")?;
    if !out.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim_end_matches('\n').splitn(3, '\0');
    Ok(match (parts.next(), parts.next(), parts.next()) {
        (Some(hash), Some(subject), Some(when)) if !hash.is_empty() => Some(Commit {
            hash: hash.to_string(),
            subject: subject.to_string(),
            when: when.to_string(),
        }),
        _ => None,
    })
}

#[derive(Debug)]
pub enum RemoveError {
    /// git refused: the worktree has local changes.
    Dirty(String),
    Other(String),
}

impl std::fmt::Display for RemoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoveError::Dirty(m) | RemoveError::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for RemoveError {}

pub fn worktree_remove(repo: &Path, worktree: &Path, force: bool) -> Result<(), RemoveError> {
    let mut cmd = git(repo);
    cmd.args(["worktree", "remove"]);
    if force {
        cmd.arg("--force");
    }
    cmd.arg("--").arg(worktree);
    let out = cmd
        .output()
        .map_err(|e| RemoveError::Other(format!("failed to run git: {e}")))?;
    if out.status.success() {
        return Ok(());
    }
    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if msg.contains("modified or untracked files") {
        Err(RemoveError::Dirty(msg))
    } else {
        Err(RemoveError::Other(msg))
    }
}

pub fn worktree_prune(repo: &Path) -> Result<()> {
    let mut cmd = git(repo);
    cmd.args(["worktree", "prune"]);
    run(cmd).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_worktree_list() {
        let s = b"worktree /r\0HEAD abc\0branch refs/heads/main\0\0\
                  worktree /w1\0HEAD def\0detached\0locked because\0\0\
                  worktree /w2\0HEAD 123\0branch refs/heads/feat/x\0prunable gitdir file points to non-existent location\0\0";
        let e = parse_worktree_list(s);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].branch.as_deref(), Some("main"));
        assert!(e[1].detached);
        assert_eq!(e[1].locked.as_deref(), Some("because"));
        assert_eq!(e[2].branch.as_deref(), Some("feat/x"));
        assert!(e[2].prunable.is_some());
    }

    #[test]
    fn keeps_odd_paths_verbatim() {
        let e = parse_worktree_list(b"worktree /a b\nc\0HEAD x\0detached\0\0");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].path, PathBuf::from("/a b\nc"));
    }

    #[cfg(unix)]
    #[test]
    fn keeps_non_utf8_paths() {
        use std::os::unix::ffi::OsStrExt;
        let e = parse_worktree_list(b"worktree /caf\xe9\0bare\0\0");
        assert_eq!(e[0].path.as_os_str().as_bytes(), b"/caf\xe9");
    }

    #[test]
    fn parses_bare_entry_without_trailing_separator() {
        let e = parse_worktree_list(b"worktree /r.git\0bare");
        assert_eq!(e.len(), 1);
        assert!(e[0].bare);
    }

    #[test]
    fn ignores_garbage() {
        assert!(parse_worktree_list(b"").is_empty());
        assert!(parse_worktree_list(b"HEAD abc\0branch x\0\0").is_empty());
        assert_eq!(parse_status(b"\0\0nonsense\0"), Status::default());
        let st = parse_status(b"# branch.ab +x -y\0");
        assert_eq!((st.ahead, st.behind), (0, 0));
    }

    #[test]
    fn parses_status() {
        let s = b"# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -3\0\
                  1 M. N... 100644 100644 100644 a b f1\0\
                  1 .M N... 100644 100644 100644 a b f2\0\
                  1 MM N... 100644 100644 100644 a b f3\0\
                  2 R. N... 100644 100644 100644 a b R100 new\0? looks untracked but is the old path\0\
                  u UU N... 1 2 3 4 a b c f4\0? new\0! ignored\0";
        let st = parse_status(s);
        assert_eq!(st.staged, 3);
        assert_eq!(st.modified, 2);
        assert_eq!(st.conflicts, 1);
        assert_eq!(st.untracked, 1);
        assert_eq!(st.upstream.as_deref(), Some("origin/main"));
        assert_eq!((st.ahead, st.behind), (2, 3));
        assert!(st.is_dirty());
    }

    #[test]
    fn file_names_with_newlines_count_once() {
        let st = parse_status(b"? a\nb\0? c\0");
        assert_eq!(st.untracked, 2);
    }
}
