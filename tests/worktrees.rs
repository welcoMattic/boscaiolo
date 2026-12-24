#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs;

use boscaiolo::git::{self, RemoveError};
use boscaiolo::scan;
use common::{cfg, fixture, git, make_repo};

#[test]
fn discovers_repo_and_worktrees_once() {
    let f = fixture();
    let repos = scan::scan(&cfg(&f.root, 4));
    assert_eq!(repos.len(), 1, "{repos:#?}");
    let r = &repos[0];
    assert_eq!(r.path, f.repo);
    let paths: Vec<_> = r.worktrees.iter().map(|w| w.path.clone()).collect();
    assert_eq!(
        paths,
        vec![f.repo.clone(), f.clean.clone(), f.dirty.clone()]
    );
    assert!(r.worktrees[0].is_main);

    let dirty = &r.worktrees[2];
    assert_eq!(dirty.branch.as_deref(), Some("wip"));
    let st = dirty.status.as_ref().unwrap();
    assert_eq!((st.modified, st.untracked, st.staged), (1, 1, 0));
    assert!(st.upstream.is_none());
    assert_eq!(dirty.last_commit.as_ref().unwrap().subject, "init");
    assert!(!r.worktrees[1].is_dirty());
}

#[test]
fn finds_repo_through_linked_worktree_outside_roots() {
    let f = fixture();
    let repos = scan::discover(&cfg(&f.root.join("wt"), 2));
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0].path, f.repo);
}

#[test]
fn respects_max_depth_and_exclude() {
    let f = fixture();
    assert!(scan::discover(&cfg(&f.root, 0)).is_empty());
    let mut c = cfg(&f.root, 4);
    c.exclude = vec!["projects".into(), "wt".into()];
    assert!(scan::discover(&c).is_empty());
}

#[test]
fn detects_bare_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    git(&root, &["init", "-q", "--bare", "srv.git"]);
    let repos = scan::discover(&cfg(&root, 2));
    assert_eq!(repos.len(), 1);
    assert!(repos[0].bare);
    assert_eq!(repos[0].path, root.join("srv.git"));
}

#[test]
fn removes_clean_and_refuses_dirty_without_force() {
    let f = fixture();
    git::worktree_remove(&f.repo, &f.clean, false).unwrap();
    assert!(!f.clean.exists());

    match git::worktree_remove(&f.repo, &f.dirty, false) {
        Err(RemoveError::Dirty(_)) => {}
        other => panic!("expected Dirty, got {other:?}"),
    }
    assert!(f.dirty.exists());
    git::worktree_remove(&f.repo, &f.dirty, true).unwrap();
    assert!(!f.dirty.exists());

    let repos = scan::discover(&cfg(&f.root, 4));
    assert_eq!(repos[0].worktrees.len(), 1);
}

#[test]
fn reports_missing_worktree_as_prunable() {
    let f = fixture();
    fs::remove_dir_all(&f.clean).unwrap();
    let repos = scan::scan(&cfg(&f.root, 4));
    let wt = repos[0]
        .worktrees
        .iter()
        .find(|w| w.path == f.clean)
        .unwrap();
    assert!(wt.missing);
    assert!(wt.prunable.is_some());
    assert!(wt.status.is_none());
    git::worktree_prune(&f.repo).unwrap();
    assert_eq!(scan::discover(&cfg(&f.root, 4))[0].worktrees.len(), 2);
}

#[test]
fn groups_all_worktrees_of_a_repo_with_the_primary_first() {
    let f = fixture();
    let groups = scan::find_candidates(&cfg(&f.root, 4), &scan::Progress::default());
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(
        groups[0],
        [f.repo.clone(), f.clean.clone(), f.dirty.clone()]
    );
}

// Windows forbids newlines in file names.
#[cfg(unix)]
#[test]
fn handles_paths_with_spaces_and_newlines() {
    let f = fixture();
    let odd = f.root.join("odd dir\nwith newline");
    git(
        &f.repo,
        &["worktree", "add", "-q", "-b", "odd", odd.to_str().unwrap()],
    );
    fs::write(odd.join("new\nfile"), "x").unwrap();
    let repos = scan::scan(&cfg(&f.root, 4));
    let wt = repos[0].worktrees.iter().find(|w| w.path == odd).unwrap();
    assert!(!wt.missing);
    assert_eq!(wt.status.as_ref().unwrap().untracked, 1);
    git::worktree_remove(&f.repo, &odd, true).unwrap();
    assert!(!odd.exists());
}

#[test]
fn does_not_enter_submodules_or_nested_repos() {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    // A `.git` file without `commondir` (a submodule): skipped, not descended.
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join(".git"), "gitdir: ../elsewhere/modules/sub\n").unwrap();
    make_repo(&sub.join("inner"));
    // A repository inside a repository's working tree is not listed separately.
    make_repo(&root.join("outer"));
    make_repo(&root.join("outer/vendored"));
    let repos = scan::discover(&cfg(&root, 5));
    let paths: Vec<_> = repos.iter().map(|r| r.path.clone()).collect();
    assert_eq!(paths, [root.join("outer")]);
}

#[cfg(unix)]
#[test]
fn survives_symlink_loops_and_missing_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir_all(root.join("a/b")).unwrap();
    std::os::unix::fs::symlink(root.join("a"), root.join("a/b/loop")).unwrap();
    make_repo(&root.join("a/repo"));
    let mut c = cfg(&root, 50);
    c.roots
        .push(root.join("does-not-exist").display().to_string());
    let repos = scan::discover(&c);
    assert_eq!(repos.len(), 1);
}

#[test]
fn counts_progress() {
    let f = fixture();
    let progress = scan::Progress::default();
    let repos = scan::discover_with(&cfg(&f.root, 4), &progress);
    assert_eq!(repos.len(), 1);
    assert_eq!(progress.repos.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(progress.dirs.load(std::sync::atomic::Ordering::Relaxed) >= 4);
}
