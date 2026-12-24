use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

use boscaiolo::config::{self, Config, display_path};
use boscaiolo::{cli, tui};

/// Overview of every git worktree on this machine.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Config file (default: ~/.config/boscaiolo/config.toml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Writes an example config file.
    Init,
    /// Lists repositories and their worktrees.
    List {
        /// JSON output.
        #[arg(long)]
        json: bool,
        /// Only worktrees with local changes.
        #[arg(long)]
        dirty: bool,
    },
    /// Removes a worktree after confirmation.
    Rm {
        path: PathBuf,
        /// Remove even with local changes.
        #[arg(long)]
        force: bool,
    },
    /// Prunes entries of worktrees whose directory is gone.
    Prune,
    /// Interactive interface (default command).
    Tui,
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        // `boscaiolo list | head`: the reader went away, which is not an error.
        Err(e) if is_broken_pipe(&e) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn is_broken_pipe(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
    })
}

fn load(path: &Path) -> Result<Config> {
    let cfg = Config::load(path)?;
    for root in cfg.missing_roots() {
        eprintln!("warning: root not found: {}", display_path(&root));
    }
    Ok(cfg)
}

fn run(args: Args) -> Result<()> {
    let path = match args.config {
        Some(p) => p,
        None => config::default_path()?,
    };
    match args.command.unwrap_or(Cmd::Tui) {
        Cmd::Init => {
            if config::init(&path)? {
                println!("config created: {}", display_path(&path));
            } else {
                println!("config already exists: {}", display_path(&path));
            }
            Ok(())
        }
        Cmd::Rm {
            path: target,
            force,
        } => cli::rm(&target, force),
        Cmd::List { json, dirty } => cli::list(&load(&path)?, json, dirty),
        Cmd::Prune => cli::prune(&load(&path)?),
        Cmd::Tui => tui::run(load(&path)?),
    }
}
