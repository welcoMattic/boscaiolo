//! Interactive interface.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap,
};
use ratatui::{DefaultTerminal, Frame};
use rayon::prelude::*;

use crate::cli::state_summary;
use crate::config::{Config, display_path};
use crate::git::{self, RemoveError, Status};
use crate::scan::{self, Progress, Repo, Worktree};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const ACCENT: Color = Color::Cyan;
const SELECTED_BG: Color = Color::Indexed(237);
const NOTICE_TTL: Duration = Duration::from_secs(6);
const LABEL_WIDTH: usize = 11;

enum Msg {
    Repos(u64, Vec<Repo>),
    Status(u64, Box<Worktree>),
    StatusDone(u64),
    Removed {
        batch: u64,
        target: Target,
        force: bool,
        result: Result<(), RemoveError>,
    },
}

#[derive(Clone, Copy)]
enum Row {
    Repo(usize),
    Wt { repo: usize, wt: usize, last: bool },
}

/// Identifies a row across rebuilds, since indices shift.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowKey {
    Repo(PathBuf),
    Wt(PathBuf),
}

/// A worktree queued for removal, with what the confirmation shows about it.
#[derive(Clone)]
struct Target {
    repo: PathBuf,
    path: PathBuf,
    branch: String,
    state: String,
}

impl Target {
    fn new(repo: &Repo, w: &Worktree) -> Self {
        Self {
            repo: repo.path.clone(),
            path: w.path.clone(),
            branch: w.branch_label(),
            state: state_summary(w),
        }
    }
}

struct Confirm {
    targets: Vec<Target>,
    force: bool,
}

/// Outcome of one confirmed removal request, which may cover several worktrees.
#[derive(Default)]
struct Batch {
    total: usize,
    pending: usize,
    removed: Vec<Target>,
    dirty: Vec<Target>,
    errors: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StateFilter {
    All,
    Changes,
    Missing,
    Clean,
}

impl StateFilter {
    const ALL: [Self; 4] = [Self::All, Self::Changes, Self::Missing, Self::Clean];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Changes => "Changes",
            Self::Missing => "Missing",
            Self::Clean => "Clean",
        }
    }

    fn color(self) -> Color {
        match self {
            Self::All => ACCENT,
            Self::Changes => Color::Yellow,
            Self::Missing => Color::Red,
            Self::Clean => Color::Green,
        }
    }

    fn matches(self, w: &Worktree) -> bool {
        let missing = w.missing || w.prunable.is_some();
        match self {
            Self::All => true,
            Self::Changes => w.is_dirty(),
            Self::Missing => missing,
            Self::Clean => {
                !missing && w.error.is_none() && w.status.as_ref().is_some_and(|s| !s.is_dirty())
            }
        }
    }

    fn from_key(c: char) -> Option<Self> {
        let i = c.to_digit(10)?.checked_sub(1)?;
        Self::ALL.get(usize::try_from(i).ok()?).copied()
    }

    fn cycle(self, forward: bool) -> Self {
        let i = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        let n = Self::ALL.len();
        let next = if forward { i + 1 } else { i + n - 1 };
        Self::ALL.get(next % n).copied().unwrap_or(Self::All)
    }
}

enum Phase {
    Discovering(Arc<Progress>),
    LoadingStatus { done: usize, total: usize },
    Idle,
}

struct Notice {
    text: String,
    error: bool,
    at: Instant,
}

struct App {
    cfg: Config,
    repos: Vec<Repo>,
    /// Position of every worktree in `repos`, by path. Rebuilt whenever `repos` changes.
    index: HashMap<PathBuf, (usize, usize)>,
    rows: Vec<Row>,
    list: ListState,
    list_height: usize,
    filter: String,
    editing_filter: bool,
    state_filter: StateFilter,
    collapsed: HashSet<PathBuf>,
    /// Worktrees selected for a batch removal.
    marked: HashSet<PathBuf>,
    confirms: VecDeque<Confirm>,
    batches: HashMap<u64, Batch>,
    next_batch: u64,
    /// Worktrees whose removal is running in the background.
    removing: HashSet<PathBuf>,
    /// Worktrees removed since the last rescan started, hidden from stale scan results.
    removed: HashSet<PathBuf>,
    notice: Option<Notice>,
    phase: Phase,
    generation: u64,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    started: Instant,
    show_help: bool,
    quitting: bool,
    exit: bool,
}

pub fn run(cfg: Config) -> Result<()> {
    let mut terminal = ratatui::init();
    let result = App::new(cfg).run(&mut terminal);
    ratatui::restore();
    result
}

fn spawn_scan(cfg: Config, tx: Sender<Msg>, generation: u64, progress: Arc<Progress>) {
    thread::spawn(move || {
        let repos = scan::discover_with(&cfg, &progress);
        let mut pending: Vec<Worktree> = repos
            .iter()
            .flat_map(|r| r.worktrees.iter().filter(|w| w.is_checkout()).cloned())
            .collect();
        if tx.send(Msg::Repos(generation, repos)).is_err() {
            return;
        }
        pending.par_iter_mut().for_each(|wt| {
            wt.load_status();
            let _ = tx.send(Msg::Status(generation, Box::new(wt.clone())));
        });
        let _ = tx.send(Msg::StatusDone(generation));
    });
}

/// A row resolved against the current repositories.
enum Item<'a> {
    Repo(&'a Repo),
    Wt {
        repo: &'a Repo,
        wt: &'a Worktree,
        last: bool,
    },
}

impl App {
    fn new(cfg: Config) -> Self {
        let mut app = Self::with_repos(cfg, Vec::new());
        app.rescan();
        app
    }

    /// An app showing `repos`, with no scan running.
    fn with_repos(cfg: Config, repos: Vec<Repo>) -> Self {
        let (tx, rx) = channel();
        let mut app = Self {
            cfg,
            repos,
            index: HashMap::new(),
            rows: Vec::new(),
            list: ListState::default(),
            list_height: 10,
            filter: String::new(),
            editing_filter: false,
            state_filter: StateFilter::All,
            collapsed: HashSet::new(),
            marked: HashSet::new(),
            confirms: VecDeque::new(),
            batches: HashMap::new(),
            next_batch: 0,
            removing: HashSet::new(),
            removed: HashSet::new(),
            notice: None,
            phase: Phase::Idle,
            generation: 0,
            tx,
            rx,
            started: Instant::now(),
            show_help: false,
            quitting: false,
            exit: false,
        };
        app.reindex();
        app.rebuild_rows(None);
        app
    }

    fn reindex(&mut self) {
        self.index = self
            .repos
            .iter()
            .enumerate()
            .flat_map(|(r, repo)| {
                repo.worktrees
                    .iter()
                    .enumerate()
                    .map(move |(w, wt)| (wt.path.clone(), (r, w)))
            })
            .collect();
    }

    /// Whether something on screen moves on its own.
    fn animating(&self) -> bool {
        !matches!(self.phase, Phase::Idle) || !self.removing.is_empty()
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        // Draw only when something changed, or while a spinner turns: an idle
        // TUI then costs nothing.
        let mut stale = true;
        while !self.exit {
            if stale || self.animating() {
                terminal.draw(|f| self.draw(f))?;
                stale = false;
            }
            let tick = if self.animating() { 80 } else { 250 };
            if event::poll(Duration::from_millis(tick))? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => self.on_key(key),
                    Event::Resize(..) => {}
                    _ => continue,
                }
                stale = true;
            }
            while let Ok(msg) = self.rx.try_recv() {
                self.on_msg(msg);
                stale = true;
            }
            if self.quitting && self.removing.is_empty() {
                self.exit = true;
            }
            if self
                .notice
                .as_ref()
                .is_some_and(|n| n.at.elapsed() > NOTICE_TTL)
            {
                self.notice = None;
                stale = true;
            }
        }
        Ok(())
    }

    // ----- state -----------------------------------------------------------

    fn rescan(&mut self) {
        self.generation += 1;
        self.removed.clear();
        let progress = Arc::new(Progress::default());
        self.phase = Phase::Discovering(progress.clone());
        spawn_scan(self.cfg.clone(), self.tx.clone(), self.generation, progress);
    }

    fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.notice = Some(Notice {
            text: text.into(),
            error,
            at: Instant::now(),
        });
    }

    fn on_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Repos(g, mut repos) if g == self.generation => {
                // Keep the previous statuses on screen until fresh ones arrive.
                for r in &mut repos {
                    r.worktrees.retain(|w| !self.removed.contains(&w.path));
                    for w in &mut r.worktrees {
                        if let Some(prev) = self.find_wt(&w.path) {
                            w.status.clone_from(&prev.status);
                            w.last_commit.clone_from(&prev.last_commit);
                        }
                    }
                }
                let total = repos
                    .iter()
                    .flat_map(|r| &r.worktrees)
                    .filter(|w| w.is_checkout())
                    .count();
                let keep = self.selected_key();
                self.repos = repos;
                self.reindex();
                self.phase = Phase::LoadingStatus { done: 0, total };
                self.rebuild_rows(keep);
            }
            Msg::Status(g, loaded) if g == self.generation => {
                if let Some(wt) = self.find_wt_mut(&loaded.path) {
                    wt.status = loaded.status;
                    wt.last_commit = loaded.last_commit;
                    wt.error = loaded.error;
                }
                if let Phase::LoadingStatus { done, .. } = &mut self.phase {
                    *done += 1;
                }
                if self.state_filter != StateFilter::All {
                    let keep = self.selected_key();
                    self.rebuild_rows(keep);
                }
            }
            Msg::StatusDone(g) if g == self.generation => self.phase = Phase::Idle,
            Msg::Removed {
                batch,
                target,
                force,
                result,
            } => self.on_removed(batch, target, force, result),
            _ => {}
        }
    }

    fn on_removed(
        &mut self,
        batch_id: u64,
        target: Target,
        force: bool,
        result: Result<(), RemoveError>,
    ) {
        let path = target.path.clone();
        self.removing.remove(&path);
        let ok = result.is_ok();
        let quitting = self.quitting;
        let Some(batch) = self.batches.get_mut(&batch_id) else {
            return;
        };
        batch.pending = batch.pending.saturating_sub(1);
        match result {
            Ok(()) => batch.removed.push(target),
            Err(RemoveError::Dirty(_)) if !force && !quitting => batch.dirty.push(target),
            Err(e) => batch.errors.push(e.to_string()),
        }
        let done = batch.pending == 0;
        if ok {
            let keep = self.selected_key();
            for r in &mut self.repos {
                r.worktrees.retain(|w| w.path != path);
            }
            self.removed.insert(path);
            self.reindex();
            self.rebuild_rows(keep);
        }
        if done && let Some(batch) = self.batches.remove(&batch_id) {
            self.finish_batch(batch);
        }
    }

    fn finish_batch(&mut self, batch: Batch) {
        let mut parts = Vec::new();
        match batch.removed.as_slice() {
            [] => {}
            [t] if batch.total == 1 => {
                let name = file_name(&t.path);
                parts.push(if t.branch.starts_with('(') {
                    format!("✓ Removed {name}")
                } else {
                    format!("✓ Removed {name}, branch {} kept", t.branch)
                });
            }
            many => parts.push(format!(
                "✓ Removed {} worktree{}",
                many.len(),
                plural(many.len())
            )),
        }
        let failed = batch.errors.len();
        if failed > 0 {
            parts.push(format!(
                "✗ {failed} failed: {}",
                batch.errors.last().cloned().unwrap_or_default()
            ));
        }
        if !parts.is_empty() {
            self.notify(parts.join("  "), failed > 0);
        }
        if !batch.dirty.is_empty() {
            self.confirms.push_back(Confirm {
                targets: batch.dirty,
                force: true,
            });
        }
    }

    fn find_wt(&self, path: &Path) -> Option<&Worktree> {
        let &(r, w) = self.index.get(path)?;
        self.repos.get(r)?.worktrees.get(w)
    }

    fn find_wt_mut(&mut self, path: &Path) -> Option<&mut Worktree> {
        let &(r, w) = self.index.get(path)?;
        self.repos.get_mut(r)?.worktrees.get_mut(w)
    }

    fn resolve(&self, row: Row) -> Option<Item<'_>> {
        Some(match row {
            Row::Repo(r) => Item::Repo(self.repos.get(r)?),
            Row::Wt { repo, wt, last } => {
                let repo = self.repos.get(repo)?;
                Item::Wt {
                    repo,
                    wt: repo.worktrees.get(wt)?,
                    last,
                }
            }
        })
    }

    fn selected_item(&self) -> Option<Item<'_>> {
        self.selected_row().and_then(|row| self.resolve(row))
    }

    fn row_key(&self, i: usize) -> Option<RowKey> {
        Some(match self.resolve(*self.rows.get(i)?)? {
            Item::Repo(r) => RowKey::Repo(r.path.clone()),
            Item::Wt { wt, .. } => RowKey::Wt(wt.path.clone()),
        })
    }

    fn selected_key(&self) -> Option<RowKey> {
        self.list.selected().and_then(|i| self.row_key(i))
    }

    fn selected_row(&self) -> Option<Row> {
        self.list.selected().and_then(|i| self.rows.get(i).copied())
    }

    fn text_matches(&self, hay: &str) -> bool {
        self.filter.is_empty() || hay.to_lowercase().contains(&self.filter)
    }

    fn wt_visible(&self, repo_match: bool, w: &Worktree) -> bool {
        self.state_filter.matches(w)
            && (repo_match
                || self.text_matches(&format!("{} {}", display_path(&w.path), w.branch_label())))
    }

    /// Paths of the worktrees of `repo` that the current filters show.
    fn visible_paths(&self, repo: &Repo) -> Vec<PathBuf> {
        let repo_match = self.text_matches(&display_path(&repo.path));
        repo.worktrees
            .iter()
            .filter(|w| self.wt_visible(repo_match, w))
            .map(|w| w.path.clone())
            .collect()
    }

    fn rebuild_rows(&mut self, keep: Option<RowKey>) {
        let previous = self.list.selected();
        self.rows.clear();
        for (ri, repo) in self.repos.iter().enumerate() {
            let repo_match = self.text_matches(&display_path(&repo.path));
            let wts: Vec<usize> = repo
                .worktrees
                .iter()
                .enumerate()
                .filter(|(_, w)| self.wt_visible(repo_match, w))
                .map(|(i, _)| i)
                .collect();
            if wts.is_empty() {
                continue;
            }
            self.rows.push(Row::Repo(ri));
            if self.collapsed.contains(&repo.path) {
                continue;
            }
            let n = wts.len();
            self.rows
                .extend(wts.into_iter().enumerate().map(|(k, wt)| Row::Wt {
                    repo: ri,
                    wt,
                    last: k + 1 == n,
                }));
        }
        let found =
            keep.and_then(|k| (0..self.rows.len()).find(|&i| self.row_key(i) == Some(k.clone())));
        let index = match found {
            Some(i) => Some(i),
            None if self.rows.is_empty() => None,
            None => Some(previous.unwrap_or(0).min(self.rows.len() - 1)),
        };
        self.list.select(index);
    }

    // ----- input -----------------------------------------------------------

    fn on_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return self.request_quit();
        }
        if self.show_help {
            self.show_help = false;
            return;
        }
        if !self.confirms.is_empty() {
            return self.on_confirm_key(key.code);
        }
        if self.editing_filter {
            return self.on_filter_key(key.code);
        }
        match key.code {
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::PageDown => self.move_by(page(self.list_height)),
            KeyCode::PageUp => self.move_by(-page(self.list_height)),
            KeyCode::Home | KeyCode::Char('g') => self.select(0),
            KeyCode::End | KeyCode::Char('G') => self.select(self.rows.len().saturating_sub(1)),
            KeyCode::Left | KeyCode::Char('h') => self.collapse_or_parent(),
            KeyCode::Right | KeyCode::Char('l') => self.expand_or_child(),
            KeyCode::Enter => self.toggle_repo(),
            KeyCode::Char('-') => self.collapse_all(),
            KeyCode::Char('+' | '=') => self.expand_all(),
            KeyCode::Char(' ') => self.toggle_mark(),
            KeyCode::Char('a') => self.toggle_mark_all(),
            KeyCode::Char('/') => self.editing_filter = true,
            // `if let` guards need a newer compiler than the declared MSRV.
            KeyCode::Char(c @ '1'..='4') => {
                if let Some(sf) = StateFilter::from_key(c) {
                    self.set_state_filter(sf);
                }
            }
            KeyCode::Tab | KeyCode::Char('f') => {
                self.set_state_filter(self.state_filter.cycle(true));
            }
            KeyCode::BackTab => self.set_state_filter(self.state_filter.cycle(false)),
            KeyCode::Esc => self.clear_filters(),
            KeyCode::Char('r') => {
                self.rescan();
                self.notify("Rescanning…", false);
            }
            KeyCode::Char('d') | KeyCode::Delete => self.ask_remove(),
            _ => {}
        }
    }

    fn on_filter_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => {
                self.filter.clear();
                self.editing_filter = false;
            }
            KeyCode::Enter | KeyCode::Down | KeyCode::Up => self.editing_filter = false,
            KeyCode::Backspace => {
                self.filter.pop();
            }
            // Stored lowercased: matching is case-insensitive.
            KeyCode::Char(c) => self.filter.extend(c.to_lowercase()),
            _ => return,
        }
        let keep = self.selected_key();
        self.rebuild_rows(keep);
    }

    fn set_state_filter(&mut self, filter: StateFilter) {
        self.state_filter = filter;
        let keep = self.selected_key();
        self.rebuild_rows(keep);
    }

    /// Esc: drop the selection first, then the filters.
    fn clear_filters(&mut self) {
        if !self.marked.is_empty() {
            self.marked.clear();
            return self.notify("Selection cleared", false);
        }
        if self.filter.is_empty() && self.state_filter == StateFilter::All {
            return;
        }
        self.filter.clear();
        self.state_filter = StateFilter::All;
        let keep = self.selected_key();
        self.rebuild_rows(keep);
    }

    fn request_quit(&mut self) {
        if self.removing.is_empty() {
            self.exit = true;
        } else {
            self.quitting = true;
            let n = self.removing.len();
            self.notify(
                format!("Waiting for {n} removal{} to finish…", plural(n)),
                false,
            );
        }
    }

    fn select(&mut self, i: usize) {
        if !self.rows.is_empty() {
            self.list.select(Some(i.min(self.rows.len() - 1)));
        }
    }

    fn move_by(&mut self, delta: isize) {
        let cur = self.list.selected().unwrap_or(0);
        self.select(cur.saturating_add_signed(delta));
    }

    fn collapse_or_parent(&mut self) {
        match self.selected_row() {
            Some(Row::Wt { repo, .. }) => {
                if let Some(i) = self
                    .rows
                    .iter()
                    .position(|r| matches!(r, Row::Repo(x) if *x == repo))
                {
                    self.select(i);
                }
            }
            Some(Row::Repo(_)) => {
                let Some(Item::Repo(repo)) = self.selected_item() else {
                    return;
                };
                let path = repo.path.clone();
                if self.collapsed.insert(path.clone()) {
                    self.rebuild_rows(Some(RowKey::Repo(path)));
                }
            }
            None => {}
        }
    }

    fn expand_or_child(&mut self) {
        if let Some(Item::Repo(repo)) = self.selected_item() {
            let path = repo.path.clone();
            if self.collapsed.remove(&path) {
                self.rebuild_rows(Some(RowKey::Repo(path)));
            } else {
                self.move_by(1);
            }
        }
    }

    fn toggle_repo(&mut self) {
        let Some(Item::Repo(repo)) = self.selected_item() else {
            return;
        };
        let path = repo.path.clone();
        if !self.collapsed.remove(&path) {
            self.collapsed.insert(path.clone());
        }
        self.rebuild_rows(Some(RowKey::Repo(path)));
    }

    fn collapse_all(&mut self) {
        let keep = match self.selected_item() {
            Some(Item::Wt { repo, .. } | Item::Repo(repo)) => Some(RowKey::Repo(repo.path.clone())),
            None => None,
        };
        self.collapsed = self.repos.iter().map(|r| r.path.clone()).collect();
        self.rebuild_rows(keep);
    }

    fn expand_all(&mut self) {
        self.collapsed.clear();
        let keep = self.selected_key();
        self.rebuild_rows(keep);
    }

    /// Why a worktree cannot be removed from here, if it cannot.
    fn refusal(&self, w: &Worktree) -> Option<&'static str> {
        if w.is_main || w.bare {
            Some("The primary worktree cannot be removed")
        } else if self.removing.contains(&w.path) {
            Some("This worktree is already being removed")
        } else if w.missing || w.prunable.is_some() {
            Some("Directory is gone: run `boscaiolo prune` to clean up")
        } else {
            None
        }
    }

    fn toggle_mark(&mut self) {
        match self.selected_item() {
            Some(Item::Wt { wt, .. }) => {
                if let Some(reason) = self.refusal(wt) {
                    return self.notify(reason, true);
                }
                let path = wt.path.clone();
                if !self.marked.remove(&path) {
                    self.marked.insert(path);
                }
                self.move_by(1);
            }
            Some(Item::Repo(repo)) => {
                let paths = self.visible_paths(repo);
                self.toggle_marks(paths);
            }
            None => {}
        }
    }

    fn toggle_mark_all(&mut self) {
        let paths: Vec<PathBuf> = self
            .repos
            .iter()
            .flat_map(|r| self.visible_paths(r))
            .collect();
        self.toggle_marks(paths);
    }

    /// Marks every removable worktree among `paths`, or unmarks them all if they already are.
    fn toggle_marks(&mut self, paths: Vec<PathBuf>) {
        let removable: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| self.find_wt(p).is_some_and(|w| self.refusal(w).is_none()))
            .collect();
        if removable.is_empty() {
            return self.notify("Nothing removable here", true);
        }
        if removable.iter().all(|p| self.marked.contains(p)) {
            for p in &removable {
                self.marked.remove(p);
            }
        } else {
            self.marked.extend(removable);
        }
    }

    fn ask_remove(&mut self) {
        if !self.marked.is_empty() {
            let mut targets: Vec<Target> = self
                .repos
                .iter()
                .flat_map(|r| r.worktrees.iter().map(move |w| (r, w)))
                .filter(|(_, w)| self.marked.contains(&w.path) && self.refusal(w).is_none())
                .map(|(r, w)| Target::new(r, w))
                .collect();
            targets.sort_by(|a, b| a.path.cmp(&b.path));
            if targets.is_empty() {
                self.marked.clear();
                return self.notify("Nothing left to remove in the selection", true);
            }
            return self.confirms.push_back(Confirm {
                targets,
                force: false,
            });
        }
        let Some(Item::Wt { repo, wt, .. }) = self.selected_item() else {
            return self.notify("Select a worktree to remove (Space marks several)", true);
        };
        if let Some(reason) = self.refusal(wt) {
            return self.notify(reason, true);
        }
        let target = Target::new(repo, wt);
        self.confirms.push_back(Confirm {
            targets: vec![target],
            force: false,
        });
    }

    fn on_confirm_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('y' | 'Y') => {
                if let Some(c) = self.confirms.pop_front() {
                    self.start_remove(c);
                }
            }
            KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => {
                self.confirms.pop_front();
                self.notify("Removal cancelled", false);
            }
            _ => {}
        }
    }

    fn start_remove(&mut self, c: Confirm) {
        let id = self.next_batch;
        self.next_batch += 1;
        self.batches.insert(
            id,
            Batch {
                total: c.targets.len(),
                pending: c.targets.len(),
                ..Batch::default()
            },
        );
        // One thread per repository: removals in the same repository run one after another.
        let mut by_repo: HashMap<PathBuf, Vec<Target>> = HashMap::new();
        for t in c.targets {
            self.marked.remove(&t.path);
            self.removing.insert(t.path.clone());
            by_repo.entry(t.repo.clone()).or_default().push(t);
        }
        for (_, targets) in by_repo {
            let tx = self.tx.clone();
            let force = c.force;
            thread::spawn(move || {
                for target in targets {
                    let result = git::worktree_remove(&target.repo, &target.path, force);
                    let msg = Msg::Removed {
                        batch: id,
                        target,
                        force,
                        result,
                    };
                    if tx.send(msg).is_err() {
                        return;
                    }
                }
            });
        }
    }

    // ----- drawing ---------------------------------------------------------

    fn spinner(&self) -> &'static str {
        let frame = self.started.elapsed().as_millis() / 80 % SPINNER.len() as u128;
        SPINNER
            .get(usize::try_from(frame).unwrap_or(0))
            .copied()
            .unwrap_or(" ")
    }

    fn draw(&mut self, f: &mut Frame) {
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(f.area());
        let [list, detail] = if body.width >= 100 {
            Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(body)
        } else {
            Layout::vertical([Constraint::Percentage(60), Constraint::Percentage(40)]).areas(body)
        };
        self.draw_header(f, header);
        self.draw_list(f, list);
        self.draw_detail(f, detail);
        self.draw_footer(f, footer);
        if let Some(c) = self.confirms.front() {
            draw_confirm(f, c);
        } else if self.show_help {
            draw_help(f);
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let all: Vec<&Worktree> = self.repos.iter().flat_map(|r| &r.worktrees).collect();
        let dirty = all.iter().filter(|w| w.is_dirty()).count();
        let missing = all
            .iter()
            .filter(|w| w.missing || w.prunable.is_some())
            .count();
        let mut left = vec![
            Span::raw(" boscaiolo ").bold().fg(Color::Black).bg(ACCENT),
            Span::raw("  "),
        ];
        let mut right = Vec::new();
        if !self.marked.is_empty() {
            right.push(chip(
                &format!("{} selected", self.marked.len()),
                Color::Magenta,
            ));
        }
        if !self.filter.is_empty() && !self.editing_filter {
            right.push(chip(&format!("/{}", self.filter), ACCENT));
        }
        let right = Line::from(right);
        if !self.repos.is_empty() {
            let room = (area.width as usize).saturating_sub(right.width() + 16);
            let (n, d, m) = (self.repos.len(), dirty, missing);
            let full = [
                format!("{n} repos · {} worktrees", all.len()),
                format!(" · ● {d} with changes"),
                format!(" · ✗ {m} missing"),
            ];
            let short = [
                format!("{n} repos · {} wt", all.len()),
                format!(" · ●{d}"),
                format!(" · ✗{m}"),
            ];
            let width = |p: &[String; 3]| {
                p[0].chars().count()
                    + if d > 0 { p[1].chars().count() } else { 0 }
                    + if m > 0 { p[2].chars().count() } else { 0 }
            };
            let parts = if width(&full) <= room { full } else { short };
            let [summary, changed, gone] = parts;
            left.push(Span::raw(summary));
            if d > 0 {
                left.push(Span::raw(changed).yellow());
            }
            if m > 0 {
                left.push(Span::raw(gone).red());
            }
        }
        let [l, r] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(cells(right.width()))])
                .areas(area);
        f.render_widget(Line::from(left), l);
        f.render_widget(right, r);
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect) {
        let all: Vec<&Worktree> = self.repos.iter().flat_map(|r| &r.worktrees).collect();
        let mut tabs = vec![Span::raw(" ")];
        for (i, sf) in StateFilter::ALL.into_iter().enumerate() {
            let n = all.iter().filter(|w| sf.matches(w)).count();
            let text = format!(" {} {} {n} ", i + 1, sf.label());
            tabs.push(if sf == self.state_filter {
                Span::raw(text).bold().fg(Color::Black).bg(sf.color())
            } else {
                Span::raw(text).fg(sf.color())
            });
            tabs.push(Span::raw(" "));
        }
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(ACCENT))
            .title(Line::from(tabs));
        if !self.marked.is_empty() {
            block = block.title(
                Line::from(
                    Span::raw(format!(" ◆ {} selected ", self.marked.len()))
                        .bold()
                        .magenta(),
                )
                .right_aligned(),
            );
        }
        let inner = block.inner(area);
        self.list_height = inner.height.max(1) as usize;
        if self.rows.is_empty() {
            f.render_widget(block, area);
            let lines = self.empty_state();
            let height = cells(lines.len());
            let [mid] = Layout::vertical([Constraint::Length(height)])
                .flex(Flex::Center)
                .areas(inner);
            f.render_widget(Paragraph::new(lines).centered(), mid);
            return;
        }
        let width = inner.width as usize;
        let items: Vec<ListItem<'static>> = self
            .rows
            .iter()
            .map(|row| ListItem::new(self.row_line(*row, width)))
            .collect();
        let list = List::new(items)
            .block(block)
            .highlight_style(Style::new().bg(SELECTED_BG).add_modifier(Modifier::BOLD))
            .scroll_padding(2);
        f.render_stateful_widget(list, area, &mut self.list);
    }

    fn empty_state(&self) -> Vec<Line<'static>> {
        if let Phase::Discovering(p) = &self.phase {
            let roots = self
                .cfg
                .root_paths()
                .iter()
                .map(|r| display_path(r))
                .collect::<Vec<_>>()
                .join(", ");
            return vec![
                Line::from(vec![
                    Span::raw(self.spinner()).fg(ACCENT),
                    Span::raw("  Scanning for repositories").bold(),
                ]),
                Line::raw(""),
                Line::raw(format!(
                    "{} directories visited · {} repositories found",
                    thousands(p.dirs.load(Ordering::Relaxed)),
                    p.repos.load(Ordering::Relaxed)
                ))
                .dark_gray(),
                Line::raw(roots).dark_gray(),
            ];
        }
        if self.repos.is_empty() {
            return vec![
                Line::raw("No repository found under the configured roots").bold(),
                Line::raw(""),
                Line::raw("Check `roots` and `max_depth` in the config file").dark_gray(),
            ];
        }
        vec![
            Line::raw("No worktree matches").bold(),
            Line::raw(""),
            Line::from(vec![
                key_span("Esc"),
                Span::raw(" clears the filters").dark_gray(),
            ]),
        ]
    }

    fn row_line(&self, row: Row, width: usize) -> Line<'static> {
        let Some(item) = self.resolve(row) else {
            return Line::default();
        };
        match item {
            Item::Repo(repo) => {
                let arrow = if self.collapsed.contains(&repo.path) {
                    "▸ "
                } else {
                    "▾ "
                };
                let dirty = repo.worktrees.iter().filter(|w| w.is_dirty()).count();
                let missing = repo
                    .worktrees
                    .iter()
                    .filter(|w| w.missing || w.prunable.is_some())
                    .count();
                let mut right = vec![Span::raw(format!("{} wt", repo.worktrees.len())).dark_gray()];
                if dirty > 0 {
                    right.push(Span::raw(format!("  ●{dirty}")).yellow());
                }
                if missing > 0 {
                    right.push(Span::raw(format!("  ✗{missing}")).red());
                }
                let marked = repo
                    .worktrees
                    .iter()
                    .filter(|w| self.marked.contains(&w.path))
                    .count();
                if marked > 0 {
                    right.push(Span::raw(format!("  ◆{marked}")).magenta());
                }
                right.push(Span::raw(" "));
                let right_w: usize = right.iter().map(Span::width).sum();
                let name_w = width.saturating_sub(right_w + 5);
                let name = truncate_start(&display_path(&repo.path), name_w);
                let left = vec![
                    Span::raw(" "),
                    Span::raw(arrow).fg(ACCENT),
                    Span::raw(name).fg(ACCENT).bold(),
                ];
                justify(left, right, width)
            }
            Item::Wt { wt: w, last, .. } => {
                let removing = self.removing.contains(&w.path);
                let (sym, color) = if removing {
                    (self.spinner(), Color::Magenta)
                } else {
                    marker(w)
                };
                let right = self.badge(w, removing);
                let right_w: usize = right.iter().map(Span::width).sum();
                let marked = self.marked.contains(&w.path);
                let mut left = vec![
                    if marked {
                        Span::raw(" ◆ ").magenta().bold()
                    } else {
                        Span::raw("   ")
                    },
                    Span::raw(if last { "└ " } else { "├ " }).dark_gray(),
                    Span::raw(sym).fg(color),
                    Span::raw(" "),
                ];
                if w.is_main {
                    left.push(Span::raw("⌂ ").dark_gray());
                }
                let used: usize = left.iter().map(Span::width).sum();
                let avail = width.saturating_sub(used + right_w + 2);
                let branch = truncate(&w.branch_label(), avail);
                let rest = avail.saturating_sub(branch.chars().count());
                let mut branch_span = Span::raw(branch);
                if removing {
                    branch_span = branch_span.dark_gray().crossed_out();
                } else if marked {
                    branch_span = branch_span.magenta();
                }
                left.push(branch_span);
                let dir = w
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                if !w.is_main && Some(dir.as_str()) != w.branch.as_deref() && rest > 4 {
                    left.push(Span::raw(format!("  {}", truncate(&dir, rest - 2))).dark_gray());
                }
                justify(left, right, width)
            }
        }
    }

    fn badge(&self, w: &Worktree, removing: bool) -> Vec<Span<'static>> {
        let mut out = Vec::new();
        if removing {
            out.push(Span::raw("removing…").magenta());
        } else if w.bare {
            out.push(Span::raw("bare").dark_gray());
        } else if w.missing || w.prunable.is_some() {
            out.push(Span::raw("missing").red());
        } else if w.error.is_some() {
            out.push(Span::raw("error").red());
        } else if let Some(st) = &w.status {
            out.extend(status_spans(st));
            if out.is_empty() {
                out.push(Span::raw("clean").dark_gray());
            }
            if w.locked.is_some() {
                out.push(Span::raw(" locked").yellow());
            }
        } else {
            out.push(Span::raw(self.spinner()).dark_gray());
        }
        out.push(Span::raw(" "));
        out
    }

    fn draw_detail(&self, f: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().dark_gray())
            .padding(Padding::horizontal(1));
        let (title, lines) = match self.selected_item() {
            None => (" Details ".to_string(), Vec::new()),
            Some(Item::Repo(repo)) => Self::repo_detail(repo),
            Some(Item::Wt { repo, wt, .. }) => self.wt_detail(repo, wt),
        };
        f.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(block.title(Line::from(title).bold())),
            area,
        );
    }

    fn repo_detail(repo: &Repo) -> (String, Vec<Line<'static>>) {
        let name = repo
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let dirty = repo.worktrees.iter().filter(|w| w.is_dirty()).count();
        let mut lines = vec![
            field("Path", Span::raw(display_path(&repo.path))),
            field(
                "Type",
                Span::raw(if repo.bare {
                    "bare repository"
                } else {
                    "repository"
                }),
            ),
            field("Worktrees", Span::raw(repo.worktrees.len().to_string())),
            field(
                "Changes",
                if dirty > 0 {
                    Span::raw(format!("{dirty} worktree{} with changes", plural(dirty))).yellow()
                } else {
                    Span::raw("none").dark_gray()
                },
            ),
            Line::raw(""),
        ];
        for w in &repo.worktrees {
            let (sym, color) = marker(w);
            lines.push(Line::from(vec![
                Span::raw(format!(" {sym} ")).fg(color),
                Span::raw(w.branch_label()).bold(),
                Span::raw(format!("  {}", state_summary(w))).dark_gray(),
            ]));
        }
        (format!(" {name} "), lines)
    }

    fn wt_detail(&self, repo: &Repo, w: &Worktree) -> (String, Vec<Line<'static>>) {
        let mut lines = vec![
            field("Path", Span::raw(display_path(&w.path))),
            field("Repository", Span::raw(display_path(&repo.path))),
            field(
                "Kind",
                Span::raw(match (w.bare, w.is_main) {
                    (true, _) => "bare",
                    (false, true) => "primary worktree",
                    (false, false) => "linked worktree",
                }),
            ),
            field(
                "Branch",
                if w.detached {
                    Span::raw("detached HEAD").yellow()
                } else {
                    Span::raw(w.branch_label()).bold()
                },
            ),
        ];
        if let Some(h) = &w.head {
            lines.push(field(
                "HEAD",
                Span::raw(scan::short_hash(h, 12).to_string()).yellow(),
            ));
        }
        if self.removing.contains(&w.path) {
            lines.push(field("State", Span::raw("removal in progress…").magenta()));
        } else if w.missing || w.prunable.is_some() {
            lines.push(field("State", Span::raw("directory is gone").red()));
            if let Some(p) = &w.prunable {
                lines.push(field("", Span::raw(p.clone()).dark_gray()));
            }
        } else if let Some(e) = &w.error {
            lines.push(field("Error", Span::raw(e.clone()).red()));
        } else if let Some(st) = &w.status {
            let upstream = match &st.upstream {
                Some(u) => Line::from(vec![
                    Span::raw(format!("{:<LABEL_WIDTH$}", "Upstream")).dark_gray(),
                    Span::raw(u.clone()),
                    Span::raw(format!("  ↑{}", st.ahead)).fg(if st.ahead > 0 {
                        ACCENT
                    } else {
                        Color::DarkGray
                    }),
                    Span::raw(format!(" ↓{}", st.behind)).fg(if st.behind > 0 {
                        Color::Magenta
                    } else {
                        Color::DarkGray
                    }),
                ]),
                None => field("Upstream", Span::raw("none").dark_gray()),
            };
            lines.push(upstream);
            lines.push(Line::raw(""));
            if st.is_dirty() {
                for (n, label, color) in [
                    (st.staged, "staged", Color::Green),
                    (st.modified, "modified", Color::Yellow),
                    (st.untracked, "untracked", Color::Blue),
                    (st.conflicts, "conflicted", Color::Red),
                ] {
                    if n > 0 {
                        lines.push(field(
                            label,
                            Span::raw(format!("{n} file{}", plural(n))).fg(color),
                        ));
                    }
                }
            } else {
                lines.push(field("Changes", Span::raw("working tree clean").green()));
            }
        } else {
            lines.push(field(
                "State",
                Span::raw(format!("{} loading…", self.spinner())).dark_gray(),
            ));
        }
        if let Some(l) = &w.locked {
            let reason = if l.is_empty() {
                "yes".into()
            } else {
                l.clone()
            };
            lines.push(field("Locked", Span::raw(reason).yellow()));
        }
        if let Some(c) = &w.last_commit {
            lines.push(Line::raw(""));
            lines.push(Line::from(vec![
                Span::raw(format!("{:<LABEL_WIDTH$}", "Last commit")).dark_gray(),
                Span::raw(c.hash.clone()).yellow(),
                Span::raw(format!("  {}", c.when)).dark_gray(),
            ]));
            lines.push(Line::raw(c.subject.clone()));
        }
        (format!(" {} ", w.branch_label()), lines)
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let status = self.footer_status();
        let candidates: &[&[(&str, &str)]] = if self.editing_filter {
            &[&[("Enter", "apply"), ("Esc", "clear")], &[]]
        } else {
            &[
                &[
                    ("/", "search"),
                    ("1-4", "state"),
                    ("Space", "select"),
                    ("d", "remove"),
                    ("?", "help"),
                    ("q", "quit"),
                ],
                &[
                    ("Space", "select"),
                    ("d", "remove"),
                    ("?", "help"),
                    ("q", "quit"),
                ],
                &[("d", "remove"), ("?", "help"), ("q", "quit")],
                &[("?", "help")],
                &[],
            ]
        };
        let room = (area.width as usize).saturating_sub(status.width() + 2);
        let hints = candidates
            .iter()
            .map(|c| Line::from(hint_spans(c)))
            .find(|h| h.width() <= room)
            .unwrap_or_default();
        let [l, r] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(cells(hints.width()))])
                .areas(area);
        f.render_widget(status, l);
        f.render_widget(hints, r);
    }

    fn footer_status(&self) -> Line<'static> {
        if self.editing_filter {
            return Line::from(vec![
                Span::raw(" / ").bold().fg(Color::Black).bg(ACCENT),
                Span::raw(" "),
                Span::raw(self.filter.clone()),
                Span::raw("▏").fg(ACCENT),
            ]);
        }
        let mut spans = vec![Span::raw(" ")];
        let spin = self.spinner();
        match &self.phase {
            Phase::Discovering(p) => spans.extend([
                Span::raw(spin).fg(ACCENT),
                Span::raw(format!(
                    " Scanning · {} dirs · {} repos",
                    thousands(p.dirs.load(Ordering::Relaxed)),
                    p.repos.load(Ordering::Relaxed)
                )),
            ]),
            Phase::LoadingStatus { done, total } => spans.extend([
                Span::raw(spin).fg(ACCENT),
                Span::raw(" Status "),
                Span::raw(bar(*done, *total, 12)).fg(ACCENT),
                Span::raw(format!(" {done}/{total}")),
            ]),
            Phase::Idle => {}
        }
        if !self.removing.is_empty() {
            if spans.len() > 1 {
                spans.push(Span::raw("   "));
            }
            let label = if self.removing.len() == 1 {
                let p = self
                    .removing
                    .iter()
                    .next()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                format!(" Removing {p}")
            } else {
                format!(" Removing {} worktrees", self.removing.len())
            };
            spans.extend([Span::raw(spin).magenta(), Span::raw(label)]);
        }
        if let Some(n) = &self.notice {
            if spans.len() > 1 {
                spans.push(Span::raw("   "));
            }
            let style = if n.error {
                Style::new().fg(Color::Red)
            } else {
                Style::new().fg(Color::Green)
            };
            spans.push(Span::styled(n.text.clone(), style));
        }
        Line::from(spans)
    }
}

fn draw_confirm(f: &mut Frame, c: &Confirm) {
    const WIDTH: u16 = 76;
    const MAX_LISTED: usize = 8;
    let inner = WIDTH as usize - 4;
    let accent = if c.force { Color::Red } else { Color::Yellow };
    let n = c.targets.len();
    let mut lines = vec![Line::raw("")];
    if let [t] = c.targets.as_slice() {
        lines.extend([
            field(
                "Path",
                Span::raw(truncate_start(&display_path(&t.path), inner - LABEL_WIDTH)),
            ),
            field("Branch", Span::raw(t.branch.clone()).bold()),
            field("State", Span::raw(t.state.clone())),
        ]);
    } else {
        let branch_w = c
            .targets
            .iter()
            .map(|t| t.branch.chars().count())
            .max()
            .unwrap_or(0)
            .min(inner / 3);
        for t in c.targets.iter().take(MAX_LISTED) {
            let state = truncate(&t.state, inner / 3);
            let path_w = inner.saturating_sub(branch_w + state.chars().count() + 6);
            lines.push(Line::from(vec![
                Span::raw("• ").fg(accent),
                Span::raw(format!("{:<branch_w$}", truncate(&t.branch, branch_w))).bold(),
                Span::raw(format!(
                    "  {:<path_w$}",
                    truncate_start(&display_path(&t.path), path_w)
                ))
                .dark_gray(),
                Span::raw(format!("  {state}")),
            ]));
        }
        if n > MAX_LISTED {
            lines.push(Line::raw(format!("  … and {} more", n - MAX_LISTED)).dark_gray());
        }
    }
    lines.push(Line::raw(""));
    let (it, these) = if n == 1 {
        ("this worktree".to_string(), "Its branch is")
    } else {
        (format!("these {n} worktrees"), "Their branches are")
    };
    if c.force {
        lines.push(
            Line::raw("git refused because of local changes.")
                .red()
                .bold(),
        );
        lines.push(
            Line::raw(format!(
                "Force removal of {it}? These changes will be lost."
            ))
            .red(),
        );
    } else {
        let question = format!("Remove {it}? {these} kept.");
        lines.push(Line::raw(question).bold());
    }
    lines.push(Line::raw(""));
    lines.push(
        Line::from(vec![
            Span::raw(" y ").bold().fg(Color::Black).bg(accent),
            Span::raw(if c.force {
                " force remove    "
            } else {
                " remove    "
            }),
            Span::raw(" n ").bold().fg(Color::Black).bg(Color::Gray),
            Span::raw(" cancel"),
        ])
        .centered(),
    );
    let title = match (c.force, n) {
        (false, 1) => " Remove worktree ".to_string(),
        (false, n) => format!(" Remove {n} worktrees "),
        (true, 1) => " Force removal ".to_string(),
        (true, n) => format!(" Force removal of {n} worktrees "),
    };
    let area = centered(f.area(), WIDTH, wrapped_height(&lines, inner) + 2);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(accent))
                .title(Line::from(title).bold())
                .padding(Padding::horizontal(1)),
        ),
        area,
    );
}

fn draw_help(f: &mut Frame) {
    let section = |s: &'static str| Line::raw(s).bold().fg(ACCENT);
    let row = |k: &'static str, d: &'static str| {
        Line::from(vec![
            Span::raw(format!("{k:<12}")).bold(),
            Span::raw(d).dark_gray(),
        ])
    };
    let left = vec![
        section("Navigation"),
        row("↑ ↓  k j", "move"),
        row("PgUp PgDn", "page up / down"),
        row("g G", "first / last"),
        row("← →  h l", "fold / unfold"),
        row("Enter", "toggle a repository"),
        row("-  +", "fold / unfold all"),
        Line::raw(""),
        section("Selection"),
        row("Space", "select worktree"),
        row("", "(on a repo: all of it)"),
        row("a", "select all shown"),
        row("Esc", "clear selection"),
    ];
    let right = vec![
        section("Actions"),
        row("d  Del", "remove selection"),
        row("", "or current worktree"),
        row("r", "rescan the roots"),
        row("q", "quit"),
        Line::raw(""),
        section("Filters"),
        row("/", "search path, branch"),
        row("1 2 3 4", "all, changes,"),
        row("", "missing, clean"),
        row("Tab  f", "next state filter"),
        row("Esc", "clear filters"),
    ];
    let legend = vec![
        Line::raw(""),
        section("Legend"),
        Line::from(vec![
            Span::raw("✓").green(),
            Span::raw(" clean  "),
            Span::raw("●").yellow(),
            Span::raw(" changes  "),
            Span::raw("↕").fg(ACCENT),
            Span::raw(" ahead/behind  "),
            Span::raw("✗").red(),
            Span::raw(" missing  "),
            Span::raw("⌂").dark_gray(),
            Span::raw(" primary  "),
            Span::raw("◆").magenta(),
            Span::raw(" selected"),
        ]),
        Line::from(vec![
            Span::raw("+").green(),
            Span::raw(" staged  "),
            Span::raw("~").yellow(),
            Span::raw(" modified  "),
            Span::raw("?").blue(),
            Span::raw(" untracked  "),
            Span::raw("!").red(),
            Span::raw(" conflicts  "),
            Span::raw("↑↓").fg(ACCENT),
            Span::raw(" ahead/behind"),
        ]),
        Line::raw(""),
        Line::raw("press any key to close").dark_gray().centered(),
    ];
    let columns = cells(left.len().max(right.len()));
    let area = centered(
        f.area(),
        78,
        columns
            .saturating_add(cells(legend.len()))
            .saturating_add(2),
    );
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(Line::from(" Help ").bold())
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [top, bottom] =
        Layout::vertical([Constraint::Length(columns), Constraint::Min(0)]).areas(inner);
    let [l, r] = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
        .spacing(2)
        .areas(top);
    f.render_widget(Paragraph::new(left), l);
    f.render_widget(Paragraph::new(right), r);
    f.render_widget(Paragraph::new(legend), bottom);
}

fn marker(wt: &Worktree) -> (&'static str, Color) {
    if wt.bare {
        ("◇", Color::DarkGray)
    } else if wt.missing || wt.prunable.is_some() || wt.error.is_some() {
        ("✗", Color::Red)
    } else {
        match &wt.status {
            None => ("·", Color::DarkGray),
            Some(st) if st.is_dirty() => ("●", Color::Yellow),
            Some(st) if st.ahead > 0 || st.behind > 0 => ("↕", ACCENT),
            Some(_) => ("✓", Color::Green),
        }
    }
}

fn status_spans(st: &Status) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    for (n, prefix, color) in [
        (st.conflicts, "!", Color::Red),
        (st.staged, "+", Color::Green),
        (st.modified, "~", Color::Yellow),
        (st.untracked, "?", Color::Blue),
        (st.ahead as usize, "↑", ACCENT),
        (st.behind as usize, "↓", Color::Magenta),
    ] {
        if n > 0 {
            if !out.is_empty() {
                out.push(Span::raw(" "));
            }
            out.push(Span::raw(format!("{prefix}{n}")).fg(color));
        }
    }
    out
}

fn field(label: &str, value: Span<'static>) -> Line<'static> {
    Line::from(vec![
        Span::raw(format!("{label:<LABEL_WIDTH$}")).dark_gray(),
        value,
    ])
}

fn chip(text: &str, color: Color) -> Span<'static> {
    Span::raw(format!(" {text} ")).fg(Color::Black).bg(color)
}

fn key_span(k: &str) -> Span<'static> {
    Span::raw(k.to_string()).bold().fg(ACCENT)
}

fn hint_spans(hints: &[(&str, &str)]) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    for (k, label) in hints {
        out.push(key_span(k));
        out.push(Span::raw(format!(" {label}  ")).dark_gray());
    }
    out
}

/// Lays out `left` and `right` on one line of `width` cells.
fn justify(mut left: Vec<Span<'static>>, right: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let used: usize = left.iter().chain(&right).map(Span::width).sum();
    left.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    left.extend(right);
    Line::from(left)
}

/// A count of terminal cells, clamped to what a layout can hold.
fn cells(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

/// How far `PgUp` / `PgDn` move for a list `height` rows tall.
fn page(height: usize) -> isize {
    isize::try_from(height.max(1)).unwrap_or(isize::MAX)
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// Like [`truncate`], keeping the end: the last path components matter most.
fn truncate_start(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::from("…");
    out.extend(s.chars().skip(n - (max - 1)));
    out
}

fn bar(done: usize, total: usize, width: usize) -> String {
    let filled = (done * width)
        .checked_div(total)
        .unwrap_or(width)
        .min(width);
    format!("{}{}", "━".repeat(filled), "╌".repeat(width - filled))
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Rows needed to show `lines` wrapped at `width` cells.
fn wrapped_height(lines: &[Line], width: usize) -> u16 {
    let width = width.max(1);
    lines
        .iter()
        .map(|l| cells(l.width().div_ceil(width).max(1)))
        .fold(0, u16::saturating_add)
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let [v] = Layout::vertical([Constraint::Length(height.min(area.height))])
        .flex(Flex::Center)
        .areas(area);
    let [h] = Layout::horizontal([Constraint::Length(width.min(area.width))])
        .flex(Flex::Center)
        .areas(v);
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc");
        assert_eq!(truncate_start("abcdef", 4), "…def");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(12), "12");
        assert_eq!(bar(5, 10, 4), "━━╌╌");
        assert_eq!(bar(0, 0, 3), "━━━");
        assert_eq!(truncate("", 0), "");
        assert_eq!(truncate("abc", 0), "");
        assert_eq!(truncate_start("abc", 0), "");
        assert_eq!(truncate("éèà", 2), "é…");
        assert_eq!(bar(20, 10, 4), "━━━━");
        assert_eq!(cells(usize::MAX), u16::MAX);
        assert_eq!(page(0), 1);
    }

    const CLEAN: Option<Status> = Some(Status {
        staged: 0,
        modified: 0,
        untracked: 0,
        conflicts: 0,
        upstream: None,
        ahead: 0,
        behind: 0,
    });

    const DIRTY: Option<Status> = Some(Status {
        staged: 0,
        modified: 2,
        untracked: 0,
        conflicts: 0,
        upstream: None,
        ahead: 0,
        behind: 0,
    });

    fn wt(path: &str, branch: &str, is_main: bool, status: Option<Status>) -> Worktree {
        Worktree {
            path: PathBuf::from(path),
            branch: Some(branch.to_string()),
            head: Some("0123456789abcdef".into()),
            detached: false,
            bare: false,
            is_main,
            locked: None,
            prunable: None,
            missing: false,
            status,
            last_commit: None,
            error: None,
        }
    }

    fn repos() -> Vec<Repo> {
        let mut gone = wt("/r/a-gone", "gone", false, None);
        gone.missing = true;
        gone.prunable = Some("gitdir file points to non-existent location".into());
        vec![
            Repo {
                path: "/r/a".into(),
                bare: false,
                worktrees: vec![
                    wt("/r/a", "main", true, CLEAN),
                    wt("/r/a-clean", "feat", false, CLEAN),
                    wt("/r/a-dirty", "wip", false, DIRTY),
                    gone,
                    wt("/r/a-pending", "slow", false, None),
                ],
            },
            Repo {
                path: "/r/b".into(),
                bare: false,
                worktrees: vec![
                    wt("/r/b", "main", true, CLEAN),
                    wt("/r/b-x", "topic", false, CLEAN),
                ],
            },
        ]
    }

    fn app() -> App {
        App::with_repos(Config::default(), repos())
    }

    fn key(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn keys(app: &mut App, text: &str) {
        for c in text.chars() {
            key(app, KeyCode::Char(c));
        }
    }

    /// Paths of the worktree rows, in display order.
    fn shown(app: &App) -> Vec<String> {
        app.rows
            .iter()
            .filter_map(|r| match app.resolve(*r)? {
                Item::Wt { wt, .. } => Some(wt.path.display().to_string()),
                Item::Repo(_) => None,
            })
            .collect()
    }

    fn select_path(app: &mut App, path: &str) {
        let i = (0..app.rows.len())
            .find(|&i| app.row_key(i) == Some(RowKey::Wt(PathBuf::from(path))))
            .unwrap();
        app.list.select(Some(i));
    }

    fn select_repo(app: &mut App, path: &str) {
        let i = (0..app.rows.len())
            .find(|&i| app.row_key(i) == Some(RowKey::Repo(PathBuf::from(path))))
            .unwrap();
        app.list.select(Some(i));
    }

    fn removed_msg(batch: u64, app: &App, path: &str, result: Result<(), RemoveError>) -> Msg {
        let (repo, w) = app
            .repos
            .iter()
            .flat_map(|r| r.worktrees.iter().map(move |w| (r, w)))
            .find(|(_, w)| w.path == Path::new(path))
            .unwrap();
        Msg::Removed {
            batch,
            target: Target::new(repo, w),
            force: false,
            result,
        }
    }

    fn start_batch(app: &mut App, id: u64, paths: &[&str]) {
        app.batches.insert(
            id,
            Batch {
                total: paths.len(),
                pending: paths.len(),
                ..Batch::default()
            },
        );
        app.removing.extend(paths.iter().map(PathBuf::from));
    }

    #[test]
    fn state_filters() {
        let mut a = app();
        assert_eq!(a.rows.len(), 9);
        key(&mut a, KeyCode::Char('2'));
        assert_eq!(shown(&a), ["/r/a-dirty"]);
        key(&mut a, KeyCode::Char('3'));
        assert_eq!(shown(&a), ["/r/a-gone"]);
        key(&mut a, KeyCode::Char('4'));
        // A worktree whose status is still loading is neither clean nor changed.
        assert_eq!(shown(&a), ["/r/a", "/r/a-clean", "/r/b", "/r/b-x"]);
        key(&mut a, KeyCode::Tab);
        assert_eq!(a.state_filter, StateFilter::All);
        key(&mut a, KeyCode::BackTab);
        assert_eq!(a.state_filter, StateFilter::Clean);
        key(&mut a, KeyCode::Esc);
        assert_eq!(a.state_filter, StateFilter::All);
        assert_eq!(a.rows.len(), 9);
    }

    #[test]
    fn state_filter_keys() {
        assert_eq!(StateFilter::from_key('1'), Some(StateFilter::All));
        assert_eq!(StateFilter::from_key('4'), Some(StateFilter::Clean));
        assert_eq!(StateFilter::from_key('0'), None);
        assert_eq!(StateFilter::from_key('5'), None);
        assert_eq!(StateFilter::from_key('x'), None);
        for sf in StateFilter::ALL {
            assert_eq!(sf.cycle(true).cycle(false), sf);
        }
    }

    #[test]
    fn text_filter_is_case_insensitive() {
        let mut a = app();
        key(&mut a, KeyCode::Char('/'));
        keys(&mut a, "TOPIC");
        key(&mut a, KeyCode::Enter);
        assert!(!a.editing_filter);
        assert_eq!(shown(&a), ["/r/b-x"]);
        // A match on the repository path shows all of its worktrees.
        key(&mut a, KeyCode::Char('/'));
        for _ in 0..5 {
            key(&mut a, KeyCode::Backspace);
        }
        keys(&mut a, "/r/b");
        key(&mut a, KeyCode::Enter);
        assert_eq!(shown(&a), ["/r/b", "/r/b-x"]);
        // No match: no rows, no selection, and no panic on navigation.
        key(&mut a, KeyCode::Char('/'));
        keys(&mut a, "zzz");
        assert!(a.rows.is_empty());
        assert_eq!(a.list.selected(), None);
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::End);
        key(&mut a, KeyCode::Char('d'));
        key(&mut a, KeyCode::Esc);
        assert!(a.filter.is_empty());
    }

    #[test]
    fn collapse_and_expand_all() {
        let mut a = app();
        select_path(&mut a, "/r/b-x");
        key(&mut a, KeyCode::Char('-'));
        assert_eq!(a.rows.len(), 2);
        // The selection moves to the repository of the hidden worktree.
        assert_eq!(a.selected_key(), Some(RowKey::Repo("/r/b".into())));
        key(&mut a, KeyCode::Char('+'));
        assert_eq!(a.rows.len(), 9);
        key(&mut a, KeyCode::Enter);
        assert_eq!(a.rows.len(), 7);
        key(&mut a, KeyCode::Right);
        assert_eq!(a.rows.len(), 9);
    }

    #[test]
    fn navigation_stays_in_bounds() {
        let mut a = app();
        key(&mut a, KeyCode::Up);
        assert_eq!(a.list.selected(), Some(0));
        key(&mut a, KeyCode::PageDown);
        key(&mut a, KeyCode::PageDown);
        assert_eq!(a.list.selected(), Some(8));
        key(&mut a, KeyCode::Char('g'));
        assert_eq!(a.list.selected(), Some(0));
        key(&mut a, KeyCode::Char('G'));
        assert_eq!(a.list.selected(), Some(8));
        key(&mut a, KeyCode::Left);
        assert_eq!(a.selected_key(), Some(RowKey::Repo("/r/b".into())));
    }

    #[test]
    fn marks_skip_what_cannot_be_removed() {
        let mut a = app();
        select_path(&mut a, "/r/a");
        key(&mut a, KeyCode::Char(' '));
        assert!(a.marked.is_empty());
        assert!(a.notice.as_ref().is_some_and(|n| n.error));

        select_repo(&mut a, "/r/a");
        key(&mut a, KeyCode::Char(' '));
        let mut marked: Vec<_> = a.marked.iter().cloned().collect();
        marked.sort();
        assert_eq!(
            marked,
            [
                PathBuf::from("/r/a-clean"),
                "/r/a-dirty".into(),
                "/r/a-pending".into()
            ]
        );
        key(&mut a, KeyCode::Char(' '));
        assert!(a.marked.is_empty(), "a second Space on the repo unmarks");

        key(&mut a, KeyCode::Char('a'));
        assert_eq!(a.marked.len(), 4);
        key(&mut a, KeyCode::Esc);
        assert!(a.marked.is_empty(), "Esc clears the selection first");
    }

    #[test]
    fn marking_follows_the_filters() {
        let mut a = app();
        key(&mut a, KeyCode::Char('2'));
        key(&mut a, KeyCode::Char('a'));
        assert_eq!(a.marked.len(), 1);
        assert!(a.marked.contains(Path::new("/r/a-dirty")));
    }

    #[test]
    fn remove_asks_for_the_selection_or_the_current_row() {
        let mut a = app();
        select_path(&mut a, "/r/b-x");
        key(&mut a, KeyCode::Char('d'));
        let c = a.confirms.pop_front().unwrap();
        assert_eq!(c.targets.len(), 1);
        assert!(!c.force);

        select_path(&mut a, "/r/b-x");
        key(&mut a, KeyCode::Char(' '));
        select_path(&mut a, "/r/a-clean");
        key(&mut a, KeyCode::Char(' '));
        select_path(&mut a, "/r/a");
        key(&mut a, KeyCode::Char('d'));
        let c = a.confirms.front().unwrap();
        let paths: Vec<_> = c.targets.iter().map(|t| t.path.clone()).collect();
        assert_eq!(paths, [PathBuf::from("/r/a-clean"), "/r/b-x".into()]);
        // While the modal is open, other keys do nothing.
        key(&mut a, KeyCode::Char('q'));
        assert!(!a.exit);
        assert!(a.confirms.is_empty(), "q cancels the modal");
        assert_eq!(a.marked.len(), 2, "cancelling keeps the selection");
    }

    #[test]
    fn primary_and_missing_worktrees_are_refused() {
        let mut a = app();
        for path in ["/r/a", "/r/a-gone"] {
            select_path(&mut a, path);
            key(&mut a, KeyCode::Char('d'));
            assert!(a.confirms.is_empty(), "{path}");
            assert!(a.notice.as_ref().is_some_and(|n| n.error));
        }
    }

    #[test]
    fn batch_outcome() {
        let mut a = app();
        start_batch(&mut a, 7, &["/r/a-clean", "/r/a-dirty", "/r/b-x"]);
        let msgs = [
            removed_msg(7, &a, "/r/a-clean", Ok(())),
            removed_msg(7, &a, "/r/a-dirty", Err(RemoveError::Dirty("dirty".into()))),
            removed_msg(7, &a, "/r/b-x", Err(RemoveError::Other("boom".into()))),
        ];
        for (i, m) in msgs.into_iter().enumerate() {
            a.on_msg(m);
            assert_eq!(a.confirms.is_empty(), i < 2, "force prompt only at the end");
        }
        assert!(a.removing.is_empty());
        assert!(a.batches.is_empty());
        assert!(a.find_wt(Path::new("/r/a-clean")).is_none());
        assert!(!shown(&a).contains(&"/r/a-clean".to_string()));
        // The index follows the shifted positions.
        assert_eq!(
            a.find_wt(Path::new("/r/a-dirty"))
                .map(Worktree::branch_label),
            Some("wip".into())
        );
        let c = a.confirms.front().unwrap();
        assert!(c.force);
        assert_eq!(c.targets.len(), 1);
        let n = a.notice.as_ref().unwrap();
        assert!(n.error);
        assert!(n.text.contains("Removed 1 worktree"), "{}", n.text);
        assert!(n.text.contains("1 failed: boom"), "{}", n.text);
    }

    #[test]
    fn single_removal_notice_names_the_branch() {
        let mut a = app();
        start_batch(&mut a, 1, &["/r/a-clean"]);
        let m = removed_msg(1, &a, "/r/a-clean", Ok(()));
        a.on_msg(m);
        let n = a.notice.as_ref().unwrap();
        assert_eq!(n.text, "✓ Removed a-clean, branch feat kept");
        assert!(!n.error);
    }

    #[test]
    fn unknown_or_repeated_results_are_harmless() {
        let mut a = app();
        let m = removed_msg(42, &a, "/r/a-clean", Ok(()));
        a.on_msg(m);
        assert!(a.find_wt(Path::new("/r/a-clean")).is_some());
        start_batch(&mut a, 1, &["/r/b-x"]);
        let first = removed_msg(1, &a, "/r/b-x", Ok(()));
        a.on_msg(first);
        let again = Msg::Removed {
            batch: 1,
            target: Target {
                repo: "/r/b".into(),
                path: "/r/b-x".into(),
                branch: "topic".into(),
                state: String::new(),
            },
            force: false,
            result: Ok(()),
        };
        a.on_msg(again);
        assert_eq!(a.repos.iter().map(|r| r.worktrees.len()).sum::<usize>(), 6);
    }

    #[test]
    fn quitting_waits_for_removals_and_does_not_prompt() {
        let mut a = app();
        start_batch(&mut a, 3, &["/r/a-dirty"]);
        key(&mut a, KeyCode::Char('q'));
        assert!(a.quitting);
        assert!(!a.exit);
        let m = removed_msg(3, &a, "/r/a-dirty", Err(RemoveError::Dirty("x".into())));
        a.on_msg(m);
        assert!(a.removing.is_empty());
        assert!(a.confirms.is_empty());
    }

    #[test]
    fn stale_scans_are_ignored_and_statuses_carried_over() {
        let mut a = app();
        a.generation = 5;
        a.on_msg(Msg::Repos(4, Vec::new()));
        assert_eq!(a.repos.len(), 2);
        a.on_msg(Msg::Status(
            4,
            Box::new(wt("/r/a-pending", "slow", false, DIRTY)),
        ));
        assert!(
            a.find_wt(Path::new("/r/a-pending"))
                .unwrap()
                .status
                .is_none()
        );

        // A fresh scan without statuses keeps the known ones on screen, and
        // hides a worktree removed while it ran.
        a.removed.insert("/r/a-clean".into());
        let mut fresh = repos();
        for w in fresh.iter_mut().flat_map(|r| &mut r.worktrees) {
            w.status = None;
        }
        a.on_msg(Msg::Repos(5, fresh));
        assert!(a.find_wt(Path::new("/r/a-clean")).is_none());
        assert!(a.find_wt(Path::new("/r/a-dirty")).unwrap().is_dirty());
        assert!(matches!(
            a.phase,
            Phase::LoadingStatus { done: 0, total: 5 }
        ));

        a.on_msg(Msg::Status(
            5,
            Box::new(wt("/r/a-pending", "slow", false, DIRTY)),
        ));
        assert!(a.find_wt(Path::new("/r/a-pending")).unwrap().is_dirty());
        assert!(matches!(a.phase, Phase::LoadingStatus { done: 1, .. }));
        a.on_msg(Msg::StatusDone(5));
        assert!(matches!(a.phase, Phase::Idle));
    }

    #[test]
    fn stale_rows_resolve_to_nothing() {
        let a = app();
        assert!(
            a.resolve(Row::Wt {
                repo: 9,
                wt: 0,
                last: true
            })
            .is_none()
        );
        assert!(a.resolve(Row::Repo(9)).is_none());
        assert_eq!(a.row_line(Row::Repo(9), 40), Line::default());
    }

    fn render(a: &mut App, w: u16, h: u16) -> String {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| a.draw(f)).unwrap();
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_at_any_size() {
        let mut a = app();
        a.marked.insert("/r/a-clean".into());
        a.removing.insert("/r/b-x".into());
        a.notify("hello", false);
        for (w, h) in [(1, 1), (10, 3), (40, 10), (80, 24), (200, 60)] {
            render(&mut a, w, h);
            a.show_help = true;
            render(&mut a, w, h);
            a.show_help = false;
            key(&mut a, KeyCode::Char('d'));
            render(&mut a, w, h);
            a.confirms.clear();
        }
        let screen = render(&mut a, 120, 30);
        assert!(screen.contains("2 Changes 1"), "{screen}");
        assert!(screen.contains("1 selected"), "{screen}");
        assert!(screen.contains("removing…"), "{screen}");
    }

    #[test]
    fn renders_the_loader_and_empty_states() {
        let mut a = App::with_repos(Config::default(), Vec::new());
        a.phase = Phase::Discovering(Arc::new(Progress::default()));
        assert!(render(&mut a, 80, 24).contains("Scanning for repositories"));
        a.phase = Phase::Idle;
        assert!(render(&mut a, 80, 24).contains("No repository found"));
        let mut a = app();
        key(&mut a, KeyCode::Char('/'));
        keys(&mut a, "zzz");
        key(&mut a, KeyCode::Enter);
        assert!(render(&mut a, 80, 24).contains("No worktree matches"));
    }
}
