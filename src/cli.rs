//! Non-interactive commands: list, rm, prune.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::{Config, display_path};

/// `println!` that returns the write error instead of panicking on a closed stdout.
macro_rules! out {
    ($($arg:tt)*) => {
        writeln!(io::stdout(), $($arg)*)?
    };
}
use crate::git::{self, RemoveError};
use crate::scan::{self, Repo, Worktree};

/// Short description of a worktree's state, shared with the TUI.
pub fn state_summary(wt: &Worktree) -> String {
    if wt.bare {
        return "bare".into();
    }
    if wt.missing || wt.prunable.is_some() {
        return "missing".into();
    }
    if let Some(e) = &wt.error {
        return format!("error: {e}");
    }
    let Some(st) = &wt.status else {
        return "…".into();
    };
    let mut parts = Vec::new();
    for (n, label) in [
        (st.conflicts, "conflicted"),
        (st.staged, "staged"),
        (st.modified, "modified"),
        (st.untracked, "untracked"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {label}"));
        }
    }
    if parts.is_empty() {
        parts.push("clean".into());
    }
    match &st.upstream {
        None if wt.detached => {}
        None => parts.push("no upstream".into()),
        Some(_) => {
            if st.ahead > 0 {
                parts.push(format!("↑{}", st.ahead));
            }
            if st.behind > 0 {
                parts.push(format!("↓{}", st.behind));
            }
        }
    }
    if wt.locked.is_some() {
        parts.push("locked".into());
    }
    parts.join(", ")
}

pub fn list(cfg: &Config, json: bool, dirty_only: bool) -> Result<()> {
    let mut repos = scan::scan(cfg);
    if dirty_only {
        for r in &mut repos {
            r.worktrees.retain(Worktree::is_dirty);
        }
        repos.retain(|r| !r.worktrees.is_empty());
    }
    let mut out = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut out, &repos).map_err(io::Error::from)?;
        writeln!(out)?;
        return Ok(());
    }
    for repo in &repos {
        writeln!(out, "{}", display_path(&repo.path))?;
        let width = repo
            .worktrees
            .iter()
            .map(|w| w.branch_label().chars().count())
            .max()
            .unwrap_or(0);
        for wt in &repo.worktrees {
            let mark = if wt.is_main { '*' } else { ' ' };
            writeln!(
                out,
                "  {mark} {:<width$}  {}  [{}]",
                wt.branch_label(),
                display_path(&wt.path),
                state_summary(wt),
            )?;
        }
    }
    if repos.is_empty() {
        writeln!(out, "no worktree found")?;
    }
    Ok(())
}

fn confirm(question: &str) -> Result<bool> {
    let mut stdout = io::stdout().lock();
    write!(stdout, "{question} [y/N] ")?;
    stdout.flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

/// Finds the repository and worktree matching `path`.
fn locate(path: &Path) -> Result<(Repo, Worktree)> {
    let path = dunce::canonicalize(path)
        .with_context(|| format!("{} not found (see `boscaiolo prune`)", path.display()))?;
    let repo = scan::load_repo(&path)?;
    let wt = repo
        .worktrees
        .iter()
        .find(|w| w.path == path)
        .cloned()
        .with_context(|| format!("{} is not the root of a worktree", path.display()))?;
    Ok((repo, wt))
}

pub fn rm(path: &Path, force: bool) -> Result<()> {
    let (repo, mut wt) = locate(path)?;
    if wt.is_main || wt.bare {
        bail!(
            "{} is the main worktree: refusing to remove it",
            display_path(&wt.path)
        );
    }
    wt.load_status();
    out!("Repository : {}", display_path(&repo.path));
    out!("Worktree   : {}", display_path(&wt.path));
    out!("Branch     : {}", wt.branch_label());
    out!("State      : {}", state_summary(&wt));
    let question = if force {
        "Remove with --force (local changes will be lost)?"
    } else {
        "Remove this worktree?"
    };
    if !confirm(question)? {
        out!("aborted");
        return Ok(());
    }
    match git::worktree_remove(&repo.path, &wt.path, force) {
        Ok(()) => {
            out!("removed (the branch is kept)");
            Ok(())
        }
        Err(RemoveError::Dirty(msg)) => bail!("{msg}\nrun again with --force to override"),
        Err(e) => Err(e.into()),
    }
}

pub fn prune(cfg: &Config) -> Result<()> {
    let repos = scan::discover(cfg);
    let targets: Vec<(&Repo, Vec<PathBuf>)> = repos
        .iter()
        .map(|r| {
            let stale = r
                .worktrees
                .iter()
                .filter(|w| w.prunable.is_some())
                .map(|w| w.path.clone())
                .collect::<Vec<_>>();
            (r, stale)
        })
        .filter(|(_, stale)| !stale.is_empty())
        .collect();
    if targets.is_empty() {
        out!("nothing to prune");
        return Ok(());
    }
    for (repo, stale) in &targets {
        out!("{}", display_path(&repo.path));
        for p in stale {
            out!("  - {}", display_path(p));
        }
    }
    if !confirm("Prune these entries of vanished worktrees?")? {
        out!("aborted");
        return Ok(());
    }
    for (repo, _) in &targets {
        git::worktree_prune(&repo.path)
            .with_context(|| format!("pruning {}", display_path(&repo.path)))?;
    }
    out!("done");
    Ok(())
}
