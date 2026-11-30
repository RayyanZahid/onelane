# berth

berth gives every Claude Code session its own git worktree and lets one lander move your trunk branch. You can run many sessions against one repository at once, and none of them commits another session's edits.

It is a single Rust binary with no runtime to install. It needs git 2.40 or newer.

## What problem does it solve?

Several Claude Code sessions in one checkout share one index, one branch and one git identity. One session's `git add` picks up another session's half-finished edits. Commits land under the wrong message. Two sessions race on `index.lock`.

berth removes the sharing. Each session works in its own worktree on its own branch, with its own author address. When a session ends a turn with a clean tree, a hook submits its commits to the lander. The lander replays them onto trunk, runs the gates and fast-forwards your main checkout.

## Install

Download the binary for your system from the Releases page. Rename it to `berth`, or `berth.exe` on Windows, and put it in a folder on your `PATH`.

| system | file |
|---|---|
| Windows | `berth-windows-x86_64.exe` |
| macOS on Apple silicon | `berth-macos-arm64` |
| Linux | `berth-linux-x86_64` |

On macOS and Linux, make the file executable.

```
chmod +x berth
```

The binaries are unsigned. macOS may refuse the first run, and this command clears the block.

```
xattr -d com.apple.quarantine berth
```

Windows may show a SmartScreen warning the first time. Choose "More info" and "Run anyway".

Check the install with `berth version`. It prints `berth 0.1.0`.

To build it yourself, install Rust and run this in the repository.

```
cargo install --path .
```

## Set up a repository

Run this once in the repository you want to use.

```
berth init
```

It turns on git's per-worktree config, which berth needs so a session identity never lands in the shared config. It also prints what berth detected: the main checkout, the trunk branch and the folder for worktrees.

Next, register the three hooks. Add this to `~/.claude/settings.json`, or merge it into the hooks you already have.

```json
{
  "hooks": {
    "Stop": [{ "hooks": [{ "type": "command", "command": "berth hook stop" }] }],
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "berth hook prompt" }] }],
    "SessionEnd": [{ "hooks": [{ "type": "command", "command": "berth hook session-end" }] }]
  }
}
```

The hooks do nothing in a session you started without berth. This repository also ships the same hooks as a Claude Code plugin in `hooks/hooks.json`. The plugin install path has had no test yet, so the settings file is the sure route.

## Start a session

```
berth start
```

That creates a worktree, starts `claude` inside it and sets the environment the hooks look for. Any other argument goes straight to `claude`, so `berth start --model opus` works.

From there you work as usual. The flow goes like this.

1. Claude edits files in the worktree. When it ends a turn with uncommitted changes, the Stop hook asks it to commit.
2. When the tree is clean and holds new commits, the Stop hook submits them to the lander in the background.
3. The lander replays the commits onto trunk with `git merge-tree`, which needs no checkout. It then runs the gates.
4. The lander advances your main checkout with `git merge --ff-only`. The branch and the files on disk move together.
5. When the session ends and all its work has landed, the SessionEnd hook removes the worktree.

## What happens when a land fails?

A failed land is called a bounce. The lander writes the reason, the files and the fix to `.git/berth/bounces/<session>.json`. The UserPromptSubmit hook shows that bounce to the session that owns it, once.

The usual reason is `conflict`, which means trunk changed the same lines. The fix is to run `berth wt sync` in the worktree, resolve the files and end the turn. The Stop hook then submits again.

The reason `main_dirty_overlap` means your main checkout has uncommitted edits to a file the land touches. The lander never overwrites those edits. It retries with a growing wait and bounces after six tries.

The reason `gate_failed` means a gate refused the commit. The detail field says which one.

## The gates

Every land passes three checks before trunk moves.

- No file may contain merge conflict markers.
- No added line may hold a credential. The check matches common token shapes such as AWS keys, GitHub tokens and private key headers.
- Every gate command you configured must exit 0.

A gate command runs in the main checkout. It receives `BERTH_BASE`, `BERTH_CANDIDATE`, `BERTH_CHANGED_FILES`, `BERTH_GIT_DIR` and `BERTH_MAIN`. The candidate commit exists in the object store and is checked out nowhere, so read files with `git show $BERTH_CANDIDATE:path`.

## Settings

berth works with no settings. To change a default, add `.berth.json` to the root of your main checkout.

```json
{
  "trunk": "main",
  "root": "C:\\wt\\myrepo",
  "sparse_exclude": ["big-assets"],
  "dir_links": [".venv"],
  "file_links": [".env"],
  "link_node_modules": true,
  "gate_cmds": ["./scripts/lint-changed.sh"],
  "secret_scan": true
}
```

| key | default | meaning |
|---|---|---|
| `trunk` | the branch your main checkout is on | the branch the lander moves |
| `root` | `C:\wt\<repo>` on Windows, `~/wt/<repo>` elsewhere | where session worktrees live |
| `sparse_exclude` | none | top-level folders to leave out of each worktree |
| `dir_links` | `.venv` | folders linked from the main checkout into each worktree |
| `file_links` | `.env` | files hard-linked into each worktree |
| `link_node_modules` | true | link every `node_modules` folder too |
| `gate_cmds` | none | shell commands that must pass before a land |
| `secret_scan` | true | run the credential check |

These environment variables override the file: `BERTH_TRUNK`, `BERTH_ROOT`, `BERTH_GATE_CMD`, `BERTH_MAX_TRIES`, `BERTH_RETRY_BASE_S` and `BERTH_BATCH`.

## Commands

Every command prints one JSON document. A result with `"ok": false` exits 1.

```
berth wt create --session <id>     make or reuse a worktree
berth wt list                      every session worktree with its state
berth wt sync                      rebase this worktree onto trunk
berth wt remove --session <id>     remove a worktree whose work has landed
berth wt sweep                     remove worktrees of sessions that are gone
berth wt find "<words>"            which session made a file, and where it is now

berth lander submit --session <id> [--wait]
berth lander status --session <id>
berth lander run [--once]          drain the queue
berth lander stop                  pause landing; submissions only queue
berth lander resume
```

`berth wt sweep --submit-unlanded` also lands the committed work of a session that crashed. Run it from a scheduler every hour if your sessions die often.

## What berth protects

Removing a worktree is the risky step, so berth is careful there.

It refuses to remove a worktree with uncommitted changes or with commits that are missing from trunk. The flag `--force` overrides that, and even then the branch stays unless you add `--force-branch`.

It unlinks every junction and symlink before it deletes anything. On Windows, `git worktree remove` follows a junction and empties the folder it points at. That would wipe your shared `.venv` or `node_modules`.

It copies gitignored files a session wrote into `<root>/../_kept/<repo>/<session>/` before removal. Git calls a tree clean even when it holds ignored output, so those files would vanish otherwise. Folders anyone can rebuild are skipped, and so is anything that looks like a credential. Kept folders are pruned after 30 days. Set `BERTH_NO_KEEP=1` to turn this off.

The lander never pushes. You push trunk yourself when you choose to.

## How to turn it off

Start `claude` the normal way, without `berth start`, and the hooks stay silent. Setting `BERTH=0` makes `berth start` open `claude` in the main checkout.

`berth lander stop` pauses all landing. Nothing needs unwinding after that. Every landed commit is an ordinary linear commit on trunk. Unlanded work stays on its `s/<session>` branch and its `wip/<session>/<n>` refs.

## Where state lives

All of it sits under `.git/berth/` in the main checkout, so git never sees it as a change.

| path | holds |
|---|---|
| `entries/<session>/<n>.json` | one file per submission |
| `bounces/<session>.json` | the latest bounce and its history |
| `worktrees/<session>.json` | what berth knows about each worktree |
| `timings.jsonl` | one line per finished submission |
| `made.jsonl` | what each removed session committed and kept |
| `hook.jsonl` | what the hooks did |
| `STOP`, `lander.lock`, `daemon.json` | pause flag, queue lock and the running drain loop |

## Limits in version 0.1

A branch with a merge commit bounces. Rebase it into a straight line first.

`berth start` passes `--resume` through to `claude`, and Claude Code lists transcripts by starting folder. A session started in one worktree therefore shows up only when you resume from that worktree.

The credential check is small. Add your own scanner as a gate command if you need wider coverage.

## Tests

```
cargo test
```

The suite builds throwaway repositories and drives the real binary. CI runs it on Linux, Windows and macOS.

## Licence

MIT. See `LICENSE`.
