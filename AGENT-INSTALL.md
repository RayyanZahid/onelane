# Installing onelane with an agent

This file is a checklist for a coding agent such as Claude Code. To use it, give your agent this prompt.

> Install onelane by following AGENT-INSTALL.md in https://github.com/RayyanZahid/onelane. Work through it step by step and ask me at every step marked Ask.

The rest of this file is written to the agent.

## Rules for the agent

Work through the steps in order. Each step ends with a check. Run the check and confirm it passes before you start the next step.

If a check fails, stop. Tell the person the command you ran, its full output and what you expected. Don't work around a failed check by skipping it or changing the command.

At a step marked **Ask**, tell the person what you're about to do and wait for their yes.

Never overwrite `~/.claude/settings.json`. Back it up and merge into it, as step 7 describes.

Run `onelane init` only in the repository the person names in step 6.

Run every command in a bash shell. On Windows, use Git Bash, which Claude Code already uses.

## 1. Check the prerequisites

```bash
git --version
claude --version
curl --version
```

Check: git is 2.40 or newer, `claude` prints a version, and `curl` is installed. The repository is public, so the download needs no GitHub account.

## 2. Pick the binary for this machine

```bash
uname -s
uname -m
```

| `uname -s` | `uname -m` | file |
|---|---|---|
| starts with `MINGW` or `MSYS` | `x86_64` | `onelane-windows-x86_64.exe` |
| `Darwin` | `arm64` | `onelane-macos-arm64` |
| `Linux` | `x86_64` | `onelane-linux-x86_64` |

Check: the machine matches a row. If it doesn't, for example an Intel Mac or an ARM Linux machine, there's no prebuilt binary. If `cargo --version` works, build from source with `cargo install --git https://github.com/RayyanZahid/onelane` and continue at step 4's check. Otherwise stop and tell the person.

## 3. Download and verify

Download the binary and the checksum file into a new, empty folder. Replace `<file>` with the file from step 2.

```bash
DL="$(mktemp -d)"
cd "$DL"
BASE=https://github.com/RayyanZahid/onelane/releases/latest/download
curl -fsSLO "$BASE/<file>"
curl -fsSLO "$BASE/SHA256SUMS"
sha256sum -c SHA256SUMS --ignore-missing 2>/dev/null || shasum -a 256 -c SHA256SUMS --ignore-missing
```

Check: the last command prints `<file>: OK`. If it prints `FAILED`, delete the folder and stop. A failed checksum means the download is not the file CI built.

## 4. Install the binary

Put it in `~/.local/bin`, which Claude Code's own installer adds to `PATH`.

```bash
mkdir -p ~/.local/bin
# Windows
cp "$DL/onelane-windows-x86_64.exe" ~/.local/bin/onelane.exe
# macOS or Linux
cp "$DL/<file>" ~/.local/bin/onelane && chmod +x ~/.local/bin/onelane
```

On macOS, clear the download quarantine so the first run isn't blocked.

```bash
xattr -d com.apple.quarantine ~/.local/bin/onelane 2>/dev/null || true
```

Check: both commands work and the version is the latest release.

```bash
command -v onelane
onelane version
```

If `command -v onelane` prints nothing, `~/.local/bin` isn't on `PATH`. Tell the person, and use the full path `~/.local/bin/onelane` for the rest of this checklist.

## 5. Run the smoke test

This test builds a throwaway repository in a temporary folder, lands one commit through onelane and removes the worktree. It touches nothing else.

```bash
B="$(command -v onelane || echo ~/.local/bin/onelane)"
T="$(cd "$(mktemp -d)" && (pwd -W 2>/dev/null || pwd))"
export ONELANE_ROOT="$T/wt" ONELANE_KEPT="$T/kept"
git init -q -b main "$T/repo" && cd "$T/repo"
git config user.email smoke@example.com && git config user.name "onelane smoke test"
echo one > a.txt && git add a.txt && git commit -q -m base
"$B" init
"$B" wt create --session smoke001
echo hi > "$T/wt/smoke001/b.txt"
git -C "$T/wt/smoke001" add b.txt
git -C "$T/wt/smoke001" commit -q -m "add b"
"$B" lander submit --session smoke001 --ref s/smoke001 --wait --timeout 60
test -f b.txt && echo "SMOKE LANDED"
"$B" wt remove --session smoke001
test ! -e "$T/wt/smoke001" && echo "SMOKE REMOVED"
cd ~ && rm -rf "$T"
unset ONELANE_ROOT ONELANE_KEPT
```

Check: the output includes `"state":"landed"`, `SMOKE LANDED` and `SMOKE REMOVED`.

## 6. Ask: set up the person's repository

Ask the person which repository they want onelane in, and which branch is their trunk. Trunk is the branch onelane lands work onto, usually `main`.

Make sure that repository's main checkout is on its trunk branch with no uncommitted changes, then run this from inside it.

```bash
git status --short --branch
onelane init
```

Check: `onelane init` prints `"ok":true`, and its `trunk` field is the branch the person named. If the trunk is wrong, run `onelane init --trunk <branch>` and check again.

`onelane init` turns on git's per-worktree config and saves the trunk branch in `.git/onelane/trunk`. It doesn't change any tracked file.

## 7. Ask: register the hooks

onelane needs four Claude Code hooks, and offers two optional ones. Show the person the change below and wait for their yes before you write anything.

First, find the absolute path of the binary. Use it in the hooks, so they work whatever `PATH` the hook process gets.

```bash
command -v onelane
```

On Windows, write that path with forward slashes and a drive letter, such as `C:/Users/<name>/.local/bin/onelane.exe`. In Git Bash, `cygpath -m "$(command -v onelane)"` prints it that way.

Back up the settings file before you change it.

```bash
cp ~/.claude/settings.json ~/.claude/settings.json.before-onelane 2>/dev/null || echo "no settings file yet"
```

Merge these four entries into the `hooks` object of `~/.claude/settings.json`, with `<onelane>` replaced by the absolute path. If an event such as `Stop` already has entries, add onelane's entry to that array and keep every existing entry. If the file doesn't exist, create it with only this content.

```json
{
  "hooks": {
    "Stop": [{ "hooks": [{ "type": "command", "command": "<onelane> hook stop" }] }],
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "<onelane> hook prompt" }] }],
    "PostToolUse": [{ "hooks": [{ "type": "command", "command": "<onelane> hook post-tool" }] }],
    "SessionEnd": [{ "hooks": [{ "type": "command", "command": "<onelane> hook session-end" }] }]
  }
}
```

These four hooks do nothing in a session that wasn't started with `onelane start`, so the person's other sessions behave as before.

Then ask the person whether they also want the three subagent and worktree hooks. Explain that the two worktree hooks act in every repository on the machine. In a repository set up with `onelane init`, they make the worktrees Claude Code creates for subagents and `claude --worktree` into onelane session worktrees, and SubagentStop lands a subagent's commits when it finishes. In any other repository, they do what Claude Code does by default. Add them only if the person says yes.

If the person wants subagent commits to land but doesn't want worktree creation to change in other repositories, add only `SubagentStop`. Then add `.claude/worktrees/` to the repository's `.gitignore`.

```json
"SubagentStop": [{ "hooks": [{ "type": "command", "command": "<onelane> hook subagent-stop" }] }],
"WorktreeCreate": [{ "hooks": [{ "type": "command", "command": "<onelane> hook worktree-create", "timeout": 600 }] }],
"WorktreeRemove": [{ "hooks": [{ "type": "command", "command": "<onelane> hook worktree-remove", "timeout": 330 }] }]
```

Check all four of these.

1. The file is valid JSON. Run `python -m json.tool ~/.claude/settings.json > /dev/null` or `node -e "JSON.parse(require('fs').readFileSync(process.argv[1]))" ~/.claude/settings.json`.
2. The file holds `hook stop`, `hook prompt`, `hook post-tool` and `hook session-end` once each, plus `hook subagent-stop` and the two worktree hooks once each if the person chose them.
3. Every hook that was in the backup is still in the file.
4. Every other key in the backup, such as `permissions` or `model`, is unchanged.

## 8. Ask: tell the person about the optional extras

Don't set any of these up unless the person asks.

The first is an hourly sweep. A session that crashes never runs its end-of-session hooks, so its committed work waits in its worktree. `onelane wt sweep --submit-unlanded`, run every hour from the main checkout, lands that work and removes finished worktrees. On Windows this is a Task Scheduler task, on Linux a cron line, and on macOS a launchd job.

The second is about other hooks. If the person already has hooks that write files inside the repository, those files keep a session's worktree dirty, and onelane won't remove a dirty worktree. Adding those paths to the repository's `.gitignore` fixes it.

The third is a spare worktree, for a repository whose checkout is slow. With `"spare": true` in `.onelane.json`, onelane keeps one worktree ready and a new session starts in it at once. Run `onelane wt spare fill` to make the first one. Check: it prints `"ok":true`. If it prints `"ok":false`, the `reason` field names the files to add to `.gitignore`.

The fourth is an event log. With `"events": "<path>"` in `.onelane.json`, onelane appends one JSON line to that file for each submission, land, bounce, opened worktree and removed worktree.

## 9. Hand over

Tell the person these five things.

- Start a session with `onelane start` from inside the repository. Any extra arguments go straight to `claude`.
- Go on with an earlier session with `onelane start -c` for the newest one, or `onelane start -r` to choose from a list.
- Each session works in its own folder under the worktree root that `onelane init` printed. When a turn ends with a clean tree, its commits land on trunk in the main checkout.
- onelane never pushes. They push trunk themselves.
- The README in the onelane repository explains bounces, settings and every command.

## Undo everything

To remove onelane from this machine, do these steps in order.

1. Restore the settings backup with `cp ~/.claude/settings.json.before-onelane ~/.claude/settings.json`. Or delete only the onelane hook entries, if the person changed settings since.
2. In each repository that used onelane, run `onelane wt list`. Land or keep any work it shows, then run `onelane wt remove --session <id>` for each worktree.
3. Delete `.git/onelane` in that repository once `onelane wt list` prints `[]`.
4. Delete the binary from `~/.local/bin`.

Nothing else on the machine changes. Every landed commit is an ordinary commit on trunk.
