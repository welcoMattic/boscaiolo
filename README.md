<p align="center">
  <img src="assets/logo.svg" alt="boscaiolo, an isometric pixel-art lumberjack" width="160">
</p>

<h1 align="center">boscaiolo</h1>

<p align="center">
  <em>One look at every git worktree on your machine, and an axe for the ones you no longer need.</em>
</p>

<p align="center">
  <a href="https://github.com/welcoMattic/boscaiolo/actions/workflows/ci.yml"><img src="https://github.com/welcoMattic/boscaiolo/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/welcoMattic/boscaiolo/releases/latest"><img src="https://img.shields.io/github/v/release/welcoMattic/boscaiolo" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>

`git worktree` makes it cheap to have many checkouts side by side, and just as easy to forget them:
a branch reviewed last month, an experiment, a hotfix long merged. **boscaiolo** (Italian for
*lumberjack*) walks the directories you point it at, finds every repository and all of its
worktrees, shows their state at a glance, and lets you remove them, one by one or in batches.

```
 boscaiolo   3 repos · 7 wt · ●1 · ✗1                                1 selected
╭  1 All 7   2 Changes 1   3 Missing 1   4 Clean 5  ───────────── ◆ 1 selected ╮
│ ▾ ~/code/api                                                    3 wt  ●1  ◆1 │
│   ├ ✓ ⌂ main                                                           clean │
│ ◆ ├ ● feat/oauth-login  api-oauth                                      ~1 ?1 │
│   └ ✓ fix/timeout  api-timeout                                         clean │
│ ▾ ~/code/cli                                                            1 wt │
│   └ ✓ ⌂ main                                                           clean │
│ ▾ ~/code/web                                                        3 wt  ✗1 │
│   ├ ✓ ⌂ main                                                           clean │
│   ├ ✓ feat/dark-mode  web-dark                                         clean │
│   └ ✗ chore/deps  web-deps                                           missing │
╰──────────────────────────────────────────────────────────────────────────────╯
╭ fix/timeout ─────────────────────────────────────────────────────────────────╮
│ Path       ~/code/api-timeout                                                │
│ Repository ~/code/api                                                        │
│ Kind       linked worktree                                                   │
│ Branch     fix/timeout                                                       │
│ HEAD       40d857f744ec                                                      │
│ Upstream   none                                                              │
╰──────────────────────────────────────────────────────────────────────────────╯
                   / search  1-4 state  Space select  d remove  ? help  q quit
```

## Features

- **Finds everything**: every repository under your roots, bare ones included, with all their
  worktrees, even those checked out outside the roots.
- **Shows the state** of each worktree: staged, modified, untracked and conflicted files,
  ahead/behind its upstream, detached HEAD, locked, or directory gone.
- **Filters** by state (changes, missing, clean) and by path or branch.
- **Removes safely**: always asks first, never touches the primary worktree, keeps branches,
  and asks a second time before discarding local changes.
- **Batch removal** in the background: select many, confirm once, keep browsing while it runs.
- **Scriptable**: `boscaiolo list --json`.
- **Fast**: a parallel walk and one `git` call per repository; ~100 repositories load in about
  two seconds.

## Installation

### Homebrew (macOS, Linux)

```sh
brew install welcoMattic/tap/boscaiolo
```

### Prebuilt binaries

Each [release](https://github.com/welcoMattic/boscaiolo/releases/latest) ships binaries for:

| Platform | Archive |
| --- | --- |
| macOS, Apple Silicon | `boscaiolo-vX.Y.Z-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `boscaiolo-vX.Y.Z-x86_64-apple-darwin.tar.gz` |
| Linux, x86_64 (static) | `boscaiolo-vX.Y.Z-x86_64-unknown-linux-musl.tar.gz` |
| Linux, ARM64 (static) | `boscaiolo-vX.Y.Z-aarch64-unknown-linux-musl.tar.gz` |
| Windows, x86_64 | `boscaiolo-vX.Y.Z-x86_64-pc-windows-msvc.zip` |

On macOS or Linux, for example:

```sh
VERSION=v0.1.0
TARGET=aarch64-apple-darwin   # pick yours from the table above
curl -LO "https://github.com/welcoMattic/boscaiolo/releases/download/$VERSION/boscaiolo-$VERSION-$TARGET.tar.gz"
tar xzf "boscaiolo-$VERSION-$TARGET.tar.gz"
sudo mv "boscaiolo-$VERSION-$TARGET/boscaiolo" /usr/local/bin/
```

Checksums are in `SHA256SUMS`, next to the archives. On Windows, unzip the archive and put
`boscaiolo.exe` somewhere on your `PATH`.

### From source

With Rust 1.88 or later:

```sh
cargo install --git https://github.com/welcoMattic/boscaiolo --locked
```

boscaiolo drives the `git` command, which must be on your `PATH`.

## Getting started

1. **Create a config file**, then tell it where your code lives:

   ```sh
   boscaiolo init
   # config created: ~/.config/boscaiolo/config.toml
   ```

   ```toml
   roots = ["~/code", "~/work"]
   ```

2. **Open the interface**:

   ```sh
   boscaiolo
   ```

3. **Clean up**: press `2` to see the worktrees with changes, `4` for the clean ones, `Space` to
   select a few, `d` to remove them. Press `?` at any time for help.

## Usage

```
boscaiolo [--config <FILE>] [COMMAND]
```

| Command | What it does |
| --- | --- |
| *(none)*, `tui` | Opens the interactive interface. |
| `list` | Prints every repository and its worktrees. `--json` for scripts, `--dirty` for worktrees with changes only. |
| `rm <PATH>` | Removes one worktree after confirmation. `--force` also discards its local changes. |
| `prune` | Forgets worktrees whose directory is gone (`git worktree prune`), after confirmation. |
| `init` | Writes an example config file, unless one exists. |

For example, the paths of all clean linked worktrees:

```sh
boscaiolo list --json | jq -r '.[].worktrees[]
  | select(.is_main | not) | select(.status and .status.staged + .status.modified + .status.untracked + .status.conflicts == 0)
  | .path'
```

### Configuration

Read from `--config`, else `$XDG_CONFIG_HOME/boscaiolo/config.toml`, else
`~/.config/boscaiolo/config.toml` (on Windows, `~` is `%USERPROFILE%`).

```toml
# Directories searched for git repositories. `~` is your home directory.
roots = ["~/code"]

# How deep to search below each root. A repository stops the search: the
# directories inside it are not searched.
max_depth = 4

# Directory names never searched.
exclude = ["node_modules", "vendor", "target"]
```

Unknown keys are rejected, to catch typos; roots that do not exist are reported.

### Keys

| Keys | Action |
| --- | --- |
| `↑` `↓`, `k` `j`, `PgUp` `PgDn`, `g` `G` | Move |
| `←` `→`, `h` `l`, `Enter` | Fold / unfold a repository, go to its parent |
| `-` / `+` | Fold / unfold all |
| `Space` | Select the worktree (on a repository: all of its worktrees) |
| `a` | Select every worktree shown |
| `d`, `Del` | Remove the selection, or the current worktree |
| `1` `2` `3` `4`, `Tab` | Show all, with changes, missing, clean |
| `/` | Search paths and branches |
| `Esc` | Clear the selection, then the filters |
| `r` | Rescan |
| `?` | Help |
| `q` | Quit (waits for running removals) |

### Legend

| Mark | Meaning |
| --- | --- |
| `✓` | clean |
| `●` | local changes |
| `↕` | ahead or behind its upstream |
| `✗` | directory gone (see `prune`) |
| `⌂` | primary worktree |
| `◆` | selected |
| `+2 ~1 ?3 !1 ↑1 ↓2` | staged, modified, untracked, conflicted files; commits ahead, behind |

## What removal does, and does not do

Removing runs `git worktree remove <path>`: it deletes the worktree's directory and git's record
of it. It **does not** delete the branch, which you can still check out or delete yourself. git
refuses when the worktree has local changes; boscaiolo then asks whether to force it, which
loses those changes. The primary worktree of a repository is never removed.

## Development

```sh
make check   # cargo fmt --check, clippy (pedantic, -D warnings), tests
make logo    # regenerate assets/logo.svg and assets/logo.png
```

The tests create real repositories and worktrees in temporary directories, with git isolated
from your own configuration.

Releases are built by GitHub Actions: bump `version` in `Cargo.toml`, then push a matching tag
(`v0.2.0`). The workflow builds the binaries, publishes the release with its checksums and a
Homebrew formula, and updates the
[`welcoMattic/homebrew-tap`](https://github.com/welcoMattic/homebrew-tap) repository when a
`HOMEBREW_TAP_TOKEN` secret is set.

## License

[MIT](LICENSE)
