//! Discovers repositories under the roots and loads their worktrees.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use rayon::prelude::*;
use serde::Serialize;

use crate::config::Config;
use crate::git::{self, Commit, Status};

#[derive(Debug, Clone, Serialize)]
pub struct Repo {
    /// Main worktree, or the bare repository directory.
    pub path: PathBuf,
    pub bare: bool,
    pub worktrees: Vec<Worktree>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub detached: bool,
    pub bare: bool,
    pub is_main: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
    pub missing: bool,
    pub status: Option<Status>,
    pub last_commit: Option<Commit>,
    pub error: Option<String>,
}

impl Worktree {
    /// Whether `git status` can run in it.
    pub fn is_checkout(&self) -> bool {
        !self.bare && !self.missing && self.prunable.is_none()
    }

    pub fn is_dirty(&self) -> bool {
        self.status.as_ref().is_some_and(Status::is_dirty)
    }

    pub fn branch_label(&self) -> String {
        match (&self.branch, &self.head) {
            _ if self.bare => "(bare)".into(),
            (Some(b), _) => b.clone(),
            (None, Some(h)) => format!("({})", short_hash(h, 8)),
            (None, None) => "(?)".into(),
        }
    }

    pub fn load_status(&mut self) {
        if !self.is_checkout() {
            return;
        }
        match git::status(&self.path) {
            Ok(st) => self.status = Some(st),
            Err(e) => self.error = Some(e.to_string()),
        }
        self.last_commit = git::last_commit(&self.path).ok().flatten();
    }
}

/// The first `n` characters of a hash (or the whole of it when shorter).
pub fn short_hash(h: &str, n: usize) -> &str {
    h.char_indices().nth(n).map_or(h, |(i, _)| &h[..i])
}

/// Live counters of a running discovery, readable from another thread.
#[derive(Debug, Default)]
pub struct Progress {
    pub dirs: AtomicUsize,
    pub repos: AtomicUsize,
}

/// A directory to ask git about, with the git directory it shares with its siblings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Candidate {
    /// Canonical common git directory: one per repository, whatever the worktree.
    pub common: PathBuf,
    /// `false` for the primary worktree or bare repository, so that it sorts first.
    pub linked: bool,
    pub dir: PathBuf,
}

/// Lists the directories found under the roots, grouped by repository, the
/// primary worktree first. Git then runs once per repository rather than once
/// per worktree, and falls back to another directory only if the first fails.
pub fn find_candidates(cfg: &Config, progress: &Progress) -> Vec<Vec<PathBuf>> {
    let walker = Walker {
        max_depth: cfg.max_depth,
        exclude: cfg.exclude.iter().map(String::as_str).collect(),
        progress,
    };
    let mut found: Vec<Candidate> = cfg
        .root_paths()
        .into_par_iter()
        .filter(|r| r.is_dir())
        .flat_map(|r| walker.walk(&r, 0))
        .collect();
    found.sort();
    found.dedup();
    found
        .chunk_by(|a, b| a.common == b.common)
        .map(|group| group.iter().map(|c| c.dir.clone()).collect())
        .collect()
}

enum Kind {
    /// A repository (or bare repository), with its git directory.
    Repo(PathBuf),
    /// A linked worktree, with the git directory of its repository.
    Linked(PathBuf),
    /// Has a `.git` entry git cannot use here (a submodule, a broken link): do not descend.
    Opaque,
    Plain,
}

fn classify(dir: &Path) -> Kind {
    let dotgit = dir.join(".git");
    match fs::symlink_metadata(&dotgit) {
        Ok(m) if m.is_dir() => return Kind::Repo(canonical(&dotgit)),
        Ok(_) => return linked_common_dir(dir, &dotgit).map_or(Kind::Opaque, Kind::Linked),
        Err(_) => {}
    }
    let is_bare =
        dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir();
    if is_bare {
        Kind::Repo(canonical(dir))
    } else {
        Kind::Plain
    }
}

/// For a `.git` file `gitdir: …/.git/worktrees/<name>`, the repository's git
/// directory, read from `<gitdir>/commondir`. A submodule has no `commondir`.
fn linked_common_dir(dir: &Path, dotgit: &Path) -> Option<PathBuf> {
    let content = fs::read_to_string(dotgit).ok()?;
    let gitdir = dir.join(content.trim().strip_prefix("gitdir:")?.trim());
    let common = fs::read_to_string(gitdir.join("commondir")).ok()?;
    Some(canonical(&gitdir.join(common.trim())))
}

struct Walker<'a> {
    max_depth: usize,
    exclude: HashSet<&'a str>,
    progress: &'a Progress,
}

impl Walker<'_> {
    fn walk(&self, dir: &Path, depth: usize) -> Vec<Candidate> {
        self.progress.dirs.fetch_add(1, Ordering::Relaxed);
        let found = |common, linked| {
            vec![Candidate {
                common,
                linked,
                dir: dir.to_path_buf(),
            }]
        };
        match classify(dir) {
            Kind::Repo(common) => return found(common, false),
            Kind::Linked(common) => return found(common, true),
            Kind::Opaque => return Vec::new(),
            Kind::Plain => {}
        }
        if depth >= self.max_depth {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        // `file_type` does not follow symlinks, which keeps the walk out of loops.
        let subdirs: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                name != ".git" && !self.exclude.contains(name.as_ref())
            })
            .map(|e| e.path())
            .collect();
        subdirs
            .into_par_iter()
            .flat_map(|d| self.walk(&d, depth + 1))
            .collect()
    }
}

fn canonical(p: &Path) -> PathBuf {
    // `dunce` avoids Windows verbatim paths (`\\?\C:\…`), which git never prints.
    dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

pub fn load_repo(dir: &Path) -> anyhow::Result<Repo> {
    let entries = git::worktree_list(dir)?;
    let mut worktrees: Vec<Worktree> = entries
        .into_iter()
        .enumerate()
        .map(|(i, e)| Worktree {
            missing: !e.bare && !e.path.exists(),
            path: canonical(&e.path),
            branch: e.branch,
            head: e.head,
            detached: e.detached,
            bare: e.bare,
            is_main: i == 0,
            locked: e.locked,
            prunable: e.prunable,
            status: None,
            last_commit: None,
            error: None,
        })
        .collect();
    let Some(main) = worktrees.first() else {
        anyhow::bail!("no worktree listed for {}", dir.display());
    };
    let (path, bare) = (main.path.clone(), main.bare);
    if let Some(linked) = worktrees.get_mut(1..) {
        linked.sort_by(|a, b| a.path.cmp(&b.path));
    }
    Ok(Repo {
        path,
        bare,
        worktrees,
    })
}

/// Discovers repositories without loading worktree status.
pub fn discover(cfg: &Config) -> Vec<Repo> {
    discover_with(cfg, &Progress::default())
}

/// Same as [`discover`], reporting progress as it goes.
pub fn discover_with(cfg: &Config, progress: &Progress) -> Vec<Repo> {
    let mut repos: Vec<Repo> = find_candidates(cfg, progress)
        .par_iter()
        .filter_map(|dirs| {
            let repo = dirs.iter().find_map(|d| load_repo(d).ok());
            progress.repos.fetch_add(1, Ordering::Relaxed);
            repo
        })
        .collect();
    repos.sort_by(|a, b| a.path.cmp(&b.path));
    repos.dedup_by(|a, b| a.path == b.path);
    repos
}

/// Discovers repositories and loads the status of every worktree.
pub fn scan(cfg: &Config) -> Vec<Repo> {
    let mut repos = discover(cfg);
    repos
        .par_iter_mut()
        .flat_map(|r| r.worktrees.par_iter_mut())
        .for_each(Worktree::load_status);
    repos
}
