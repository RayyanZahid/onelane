# onelane

onelane gives every Claude Code session its own git worktree and lets one lander move your trunk branch. You can run many sessions against one repository at once, and none of them commits another session's edits.

It is a single Rust binary with no runtime to install. It needs git 2.40 or newer.

## What problem does it solve?

Several Claude Code sessions in one checkout share one index, one branch and one git identity. One session's `git add` picks up another session's half-finished edits. Commits land under the wrong message. Two sessions race on `index.lock`.

onelane removes the sharing. Each session works in its own worktree on its own branch, with its own author address. When a session ends a turn with a clean tree, a hook submits its commits to the lander. The lander replays them onto trunk, runs the gates and fast-forwards your main checkout.

## What's new in each version

### 0.7.1

- The Stop hook never reuses the name of a `wip/` ref, so a bounced commit can't lose its only name.
- A submission whose commits landed as part of a newer one ends as landed, and no longer as `overtaken`.
- A bounce notice stays until the work it is about has landed or the session has replaced it.
- The lander waits for a merge that an earlier lander left running, however long it takes.
- A commit that reaches a branch just before onelane deletes it keeps the branch.
- On Windows, removing a worktree no longer makes other git commands fail with "Permission denied" on `.git/config`.
- A gate given with one submission no longer runs for other sessions' commits, and `lander run` refuses `--gate-cmd`.

### 0.7.0

- Two sessions that start at the same moment never get the same ready-made worktree.
- The cleanup removes folders that an interrupted deletion left behind, after comparing every file with its commit.
- Files that git ignores are kept when a subagent's worktree is removed.
- Checks given with a submission always run, whichever process lands it.
- A dead process or an empty queue entry no longer stops the queue.
- Your checks get the full list of changed files, however long it is.
- On Windows, `onelane start` no longer holds up the program that called it.

### 0.6

- Resume a session from any folder.
- Keep one worktree ready, so the next session starts faster.
- Write an event for each submit, land, bounce, open and remove.
- Share trunk with another landing tool through a common lock.
- Subagents' work lands from the worktrees Claude Code makes.
- A worktree that is locked or in use is never deleted without `--force`.
- A broken settings file stops landing, so your checks can't be skipped.
- Amending a commit that already landed is reported, with the fix.

### 0.5

- A worktree is deleted only when its work is proven to be on trunk.
- A commit counts as landed only when trunk holds it.

### 0.4

- Each session gets its own `.env` copy, ports and setup step.
- Checks run on a separate copy of the code before it lands.
- Two sessions can't add a migration with the same number.
- A subagent's commits land when it finishes.

### 0.2 and 0.3

- A single Rust program with no runtime to install.
- One worktree per session, and one queue that moves trunk.
- Signed releases with checksums.
- A setup checklist your coding agent can follow.

## Why we built it

Parallel agents need what parallel engineers have always had: a checkout each, and a queue that merges their work one change at a time. Git assumes one writer per working tree. Two Claude Code sessions in one folder break that assumption at once. Instructions in a prompt can't repair it, because the failure happens inside git's shared index, where no session can see what another one staged. The fix has to be structural. onelane gives every session its own worktree and identity, and lets exactly one process move trunk.

### What kept going wrong

We ran about 119 Claude Code sessions a month in our main repository, often several at the same moment, all in one checkout. They shared one index, one branch and one git identity, and three failures kept coming back.

The first was the sweep. One session ran `git add -A` and committed another session's half-finished edits under its own message.

The second was the wrong-branch commit. One session switched the shared checkout to another branch, and the next session committed there without knowing.

The third was torn config. Several sessions wrote `user.email` and branch settings into the shared `.git/config` at once and corrupted it, on 2026-08-12 among other days.

We tried rules first. Sessions were told to stage only their own files, never to stash and never to reset in the shared tree. Each rule held until a busy day, because a session can't follow a rule about edits it can't see.

### How onelane came about

On 2026-10-17, after reading Anthropic's post about Scion, we built this design as a Python pilot in that repository. Before shipping it we simulated dense overlap. With a shared checkout, 32% of commits swept in someone else's work. With a worktree per session and one lander, none did.

The first nine days ran 167 sessions and 316 lands, with a median land of 1.75 seconds and no sweeps. Those days also found the failures the safety rules in this README now guard against. A session resumed into another session's worktree, and the cleanup removed the folder under it. `git worktree remove` followed a directory junction and emptied the shared `node_modules`. A clean worktree was deleted with its ignored output inside, and that output was lost. Each of these has a test in this repository.

Over the 30 days to 2026-11-30, the pilot ran 545 sessions and made 713 lands from 913 submissions. The lander's own work took a median of 0.78 seconds a land, and a submission waited a median of 3.2 seconds in the queue.

On 2026-11-30 we ported it to Rust as one binary, so friends can use it without our setup. A line-by-line audit against the original found six places where the port relied on a scheduler we run and a friend wouldn't. Those are fixed, and each has a test. CI on Windows then caught one more bug, where the Stop hook waited for its own background worker. That one is fixed and tested too.

### What it doesn't solve

Two sessions that edit the same lines still conflict. onelane bounces the second one with the file list and the fix, and a person or an agent resolves it. In our last 30 days, 22% of submissions bounced. 116 were real conflicts, mostly in a few files that several projects edit. 84 came from uncommitted edits in the main checkout, and 1 came from a gate.

Sweeps were also rarer than they felt. When we checked the month before the pilot, we confirmed one sweep in about 1,000 commits, and we don't know how many our detector missed. So the case for onelane rests mostly on how it works. With one writer per worktree, a sweep has nowhere to happen.

## How it works

onelane has three moving parts. Each session gets a worktree, which is a second working folder that shares the repository's history. The hooks are small commands Claude Code runs when a turn ends, when you send a prompt and when a session exits. The lander is the only process that moves trunk, and it takes one submission at a time.

### Where everything lives

Sessions never write trunk. Each one commits on its own branch in its own worktree, and the Stop hook hands the lander a pointer to that branch. The lander is the only writer of trunk, so it is the one box drawn in color.

```mermaid
flowchart LR
    A["Session A"] -- "edits and commits" --> WA["Worktree A<br/>branch s/aaaa1111"]
    B["Session B"] -- "edits and commits" --> WB["Worktree B<br/>branch s/bbbb2222"]
    WA -- "Stop hook submits<br/>wip/aaaa1111/1" --> Q[("Queue<br/>.git/onelane/entries")]
    WB -- "Stop hook submits<br/>wip/bbbb2222/1" --> Q
    Q -- "one at a time" --> L["Lander<br/>replays and gates"]
    L -- "merge --ff-only" --> M["Main checkout<br/>on trunk"]
    L -. "on failure" .-> BO["Bounce file<br/>shown to its session<br/>on the next prompt"]

    classDef lander stroke:#7c3aed,stroke-width:3px
    class L lander
```

### One session, start to finish

This is one session's path and the hook that acts at each step. The submit runs in a background worker, so a turn never waits for a land.

```mermaid
sequenceDiagram
    autonumber
    actor You
    participant C as Claude Code
    participant WT as Session worktree
    participant H as onelane hooks
    participant L as Lander
    participant M as Main checkout

    You->>WT: onelane start creates worktree and branch s/sid
    You->>C: onelane start opens Claude in the worktree
    C->>WT: edits files
    C->>H: Stop, end of turn
    opt tree has uncommitted changes
        H-->>C: blocks, with the commit rules
        C->>WT: commits, one logical change each
        C->>H: Stop again
    end
    H-)L: submits wip/sid/n in the background
    H-->>C: turn ends at once
    alt land succeeds
        L->>M: merge --ff-only moves branch and files together
    else land bounces
        L-->>H: writes bounces/sid.json
        You->>C: next prompt
        H-->>C: shows the bounce and its fix, once
        C->>WT: onelane wt sync, resolves, commits
    end
    You->>C: exit
    C->>H: SessionEnd
    H->>WT: if fully landed, keeps ignored files and removes the worktree
```

### How the lander decides

Every submission ends landed or bounced. Green marks the landed end, red the bounces and amber the wait, where a submission stays queued and tries again.

```mermaid
flowchart TD
    IN(["Submission wip/sid/n"]) --> R["Replay commits onto trunk<br/>git merge-tree, no checkout"]
    R -- "textual conflict" --> BC[["Bounce: conflict"]]
    R -- "clean" --> G["Gates<br/>no conflict markers<br/>no credentials added<br/>your gate commands pass"]
    G -- "a gate fails" --> BG[["Bounce: gate_failed"]]
    G -- "all pass" --> FF["git merge --ff-only<br/>in the main checkout"]
    FF -- "fast-forwarded" --> OK(["Landed"])
    FF -- "trunk moved meanwhile,<br/>up to 3 times" --> R
    FF -- "main has overlapping edits,<br/>is off trunk or is busy" --> W["Wait and retry<br/>2, 4, 8, 16, 32 s"]
    W -- "retry" --> R
    W -- "sixth try fails" --> BM[["Bounce: main_dirty_overlap<br/>or main_not_on_trunk"]]

    classDef landed stroke:#2e8b57,stroke-width:3px
    classDef bounced stroke:#d0453a,stroke-width:3px
    classDef waiting stroke:#c8920a,stroke-width:3px
    class OK landed
    class BC,BG,BM bounced
    class W waiting
```

A submission already on trunk lands at once, and one whose commit was deleted bounces with `ref_gone`.

When several submissions wait at once and batching is on, the lander replays them as one group and gates once. If the group fails, it retries each submission alone, so a bad one bounces by itself.

## Install

To have your coding agent install it, give it this prompt. It follows [AGENT-INSTALL.md](AGENT-INSTALL.md), a checklist that verifies the download, runs a smoke test and asks you before it touches your settings or a real repository.

> Install onelane by following AGENT-INSTALL.md in https://github.com/RayyanZahid/onelane. Work through it step by step and ask me at every step marked Ask.

To install it by hand, download the binary for your system from the Releases page. Rename it to `onelane`, or `onelane.exe` on Windows, and put it in a folder on your `PATH`.

| system | file |
|---|---|
| Windows | `onelane-windows-x86_64.exe` |
| macOS on Apple silicon | `onelane-macos-arm64` |
| Linux | `onelane-linux-x86_64` |

On macOS and Linux, make the file executable.

```
chmod +x onelane
```

The binaries are unsigned. macOS may refuse the first run, and this command clears the block.

```
xattr -d com.apple.quarantine onelane
```

Windows may show a SmartScreen warning the first time. Choose "More info" and "Run anyway".

Each release also has a `SHA256SUMS` file, written by the same CI run that built the binaries. To check your download matches, run `sha256sum -c SHA256SUMS --ignore-missing` on Linux, or `shasum -a 256 -c SHA256SUMS --ignore-missing` on macOS, in the folder that holds both files. On Windows, compare the output of `Get-FileHash onelane-windows-x86_64.exe` with the line in the file. Release tags are signed, and GitHub shows them as Verified.

Check the install with `onelane version`. It prints `onelane 0.7.1`.

To build it yourself, install Rust and run this in the repository.

```
cargo install --path .
```

## Set up a repository

Run this once in the repository you want to use.

```
onelane init
```

It turns on git's per-worktree config, which onelane needs so a session identity never lands in the shared config. It also prints what onelane detected: the main checkout, the trunk branch and the folder for worktrees.

`onelane init` pins trunk to the branch your main checkout is on at that moment and saves it in `.git/onelane/trunk`. If you later check out another branch in the main checkout, onelane won't treat that branch as trunk. Lands wait instead, and bounce with `main_not_on_trunk` if you don't switch back. To change trunk on purpose, run `onelane init --trunk <branch>`.

Next, register the hooks. Add this to `~/.claude/settings.json`, or merge it into the hooks you already have.

```json
{
  "hooks": {
    "Stop": [{ "hooks": [{ "type": "command", "command": "onelane hook stop" }] }],
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "onelane hook prompt" }] }],
    "PostToolUse": [{ "hooks": [{ "type": "command", "command": "onelane hook post-tool" }] }],
    "SessionEnd": [{ "hooks": [{ "type": "command", "command": "onelane hook session-end" }] }],
    "SubagentStop": [{ "hooks": [{ "type": "command", "command": "onelane hook subagent-stop" }] }],
    "WorktreeCreate": [{ "hooks": [{ "type": "command", "command": "onelane hook worktree-create", "timeout": 600 }] }],
    "WorktreeRemove": [{ "hooks": [{ "type": "command", "command": "onelane hook worktree-remove", "timeout": 330 }] }]
  }
}
```

The first four hooks do nothing in a session you started without onelane. This repository also ships the same hooks as a Claude Code plugin in `hooks/hooks.json`. The plugin install path has had no test yet, so the settings file is the sure route.

The last three are optional. Claude Code makes a worktree of its own for a subagent set to `isolation: "worktree"`, for `claude --worktree` and for a background session.

You can register `SubagentStop` without the two worktree hooks. Claude Code then keeps making each subagent's worktree itself, in `.claude/worktrees/` inside the session's worktree, and the hook lands the subagent's commits from there. Add `.claude/worktrees/` to `.gitignore`, or the Stop hook will keep asking the session to commit it. If a subagent's submission bounces, the session that started it sees the bounce at your next prompt, with the steps to fix it. The hook ignores a subagent that has no worktree of its own, because it shares the session's files.

With all three, onelane makes the worktree instead, as an ordinary session worktree branched from where the caller is. When a subagent finishes, the SubagentStop hook does for it what the Stop hook does for a session. It asks the subagent to commit any uncommitted change, then submits the commits to the lander. When the session that started the subagent ends, onelane removes the subagent's worktree once its work has landed. For `claude --worktree`, onelane lands committed work when Claude Code removes the worktree, and keeps the worktree if it holds uncommitted changes.

The two worktree hooks act in every repository. In a repository where you never ran `onelane init`, they do what Claude Code would have done itself.

We checked this against Claude Code 2.1.333 on a real session. A subagent that wrote a file without committing was asked to commit by SubagentStop, and its commit landed on trunk before the parent session finished. Note that this rule wins over the parent's instructions, the same way the Stop hook does in a session. A subagent told not to run git still commits when SubagentStop asks.

## Start a session

```
onelane start
```

That creates a worktree, starts `claude` inside it and sets the environment the hooks look for. `onelane start` reads its own flags (`--full`, `--spare`, `--no-spare`, `--session`, `--repo`) and the resume flags described below. Every other argument reaches `claude` exactly as you gave it, including quotes, newlines and empty strings, so `onelane start --model opus` works. onelane reads nothing after a `--`, so put a prompt there if its text could look like a flag.

On Windows, an npm install of Claude Code puts a `claude.cmd` file on your `PATH`, and `cmd.exe` can't pass a newline. onelane reads that file and starts the program it points at.

A new worktree gets what it needs from the main checkout. Folders like `.venv` and `node_modules` are linked, so they aren't installed twice. `.env` is copied, so a session can change it without touching main or the other sessions. Any untracked file your `.worktreeinclude` lists is copied too. That's the same file Claude Code reads, one gitignore-style pattern per line, such as `.env.local` or `certs/`. Then the `setup` commands from your settings run in the new worktree.

To give each session more environment variables, list them in the `env` setting. A value can use `{main}`, `{worktree}`, `{sid}` (the short id in the worktree's name) and `{session_id}` (the id Claude Code uses). onelane's own variables win over a setting with the same name.

Each session also gets its own block of ten ports. `onelane start` sets `ONELANE_PORT` to the first one, so start a dev server on `$ONELANE_PORT` and two sessions never fight over a port. The block is freed when the worktree is removed.

From there you work as usual. The flow goes like this.

1. Claude edits files in the worktree. When it ends a turn with uncommitted changes, the Stop hook asks it to commit.
2. When the tree is clean and holds new commits, the Stop hook submits them to the lander in the background.
3. The lander replays the commits onto trunk with `git merge-tree`, which needs no checkout. It then runs the gates.
4. The lander advances your main checkout with `git merge --ff-only`. The branch and the files on disk move together.
5. When the session ends and all its work has landed, the SessionEnd hook removes the worktree. It stays while a process is running in it, and while it is locked with `git worktree lock`.

## Resume a session

```
onelane start -c                  the newest session
onelane start -r                  choose from a list of the newest 20
onelane start -r <id>             the session with that id
onelane start -r "<words>"        the session whose title holds those words
```

`--continue` and `--resume` do the same as `-c` and `-r`. Claude Code lists only the sessions that started in the current folder. onelane looks in the main checkout and in every session worktree, and then opens the session in the folder it started in.

When several titles match your words, you get the list. A session that started in the main checkout goes on there, outside onelane. If the session's worktree has been removed, onelane makes it again from trunk at the same path. `-c` takes the session that was written to last, even when it is still open in another terminal, so use `-r` when several are running.

If you pass `--session` as well, you have chosen the worktree yourself, and the resume flags go to `claude` unchanged.

## Keep a worktree ready

In a large repository the checkout can take many seconds. onelane can keep one spare worktree ready, so a new session starts at once.

```
onelane start --spare
```

This uses the spare if there is one and makes a worktree as usual if there isn't. Two minutes later it makes the next spare in the background. Set `"spare": true` to do this on every start, and pass `--no-spare` to skip it once. A start with `--full`, `--session`, `--session-id` or a resume flag never uses the spare.

`onelane wt spare fill` makes the spare by hand, and `onelane wt spare take` hands it out and prints its path and session id.

Before a spare is handed out, onelane brings it to trunk, copies `.env` and the like again, and runs the `setup` commands again if trunk or those files have changed. So a setup command must be safe to run twice in one worktree. onelane then checks that the worktree is clean and on trunk's commit. It leaves a spare alone if anyone has edited it, committed in it or opened a session in it, and you get a fresh worktree. The sweep skips the spare.

A new worktree that already holds untracked files can't be a spare. `onelane wt spare fill` names those files, and makes no other spare until you remove that worktree.

## How should a session commit?

The lander lands commits as they are, so their shape is what your trunk history looks like. When a tree is dirty, the Stop hook shows Claude these rules, and they apply to you too.

Each commit should hold one logical change. A bug fix, a refactor and a new feature are three commits, even when one session made all of them. When changes are mixed, stage them in groups with `git add <paths>` and commit each group. Keep a formatting pass in its own commit, so a reviewer can skip it.

The subject line says what changed and the body says why. "Retry the upload on a 503" is a subject. "The storage API returns 503 during deploys and the old code gave up" is the body. Someone reading the log a month later needs the why, and the diff never holds it.

Every commit should leave the code working. A branch with three commits can land as three steps, and `git bisect` stops on each one later.

Some files are never work. Build output, caches and state that a tool writes belong in `.gitignore`, committed on their own so the reason is clear. Credentials never go in a commit. The lander refuses a land that adds one, but a refused land still means the secret sat in a commit on the session branch.

A session worktree has exactly one writer, so `git add -A` is safe there when every change belongs together. Use it only after `git status` shows nothing you'd leave out.

When another tool writes state into the worktree, the tree stays dirty and onelane keeps the worktree. Add that tool's folder to `.gitignore` once and the problem goes away.

## What happens when a land fails?

A failed land is called a bounce. The lander writes the reason, the files and the fix to `.git/onelane/bounces/<session>.json`. The session that owns it sees the bounce once, after its next tool call or at your next prompt, whichever comes first. An agent in the middle of a long task learns at once that its last submission bounced.

The usual reason is `conflict`, which means trunk changed the same lines. The fix is to run `onelane wt sync` in the worktree, resolve the files and end the turn. The Stop hook then submits again.

The reason `main_dirty_overlap` means your main checkout has uncommitted edits to a file the land touches. The lander never overwrites those edits. The background worker the Stop hook started keeps retrying after 2, 4, 8, 16 and 32 seconds, and bounces after the sixth try. The worker keeps going after the session ends, so the land goes through if you commit or undo your edit within about a minute. After the bounce, the hourly sweep below lands it once the main checkout is clean.

The reason `main_busy` means git could not move the main checkout, or a merge that an earlier lander started is still running there. In the second case nothing bounces. The detail names the process, and landing goes on when it ends.

The reason `merge_commit` means the branch holds a merge commit, which the lander can't replay. The bounce shows how to turn the branch into one plain commit with the same files. Don't rebase it, because a rebase drops the merge commit and any work only it holds.

The reason `overtaken` means a newer submission from the same session landed while this one was waiting, and this one's commits are not part of it and would still have changed trunk. Landing it could bring back something the session has since taken out. Its commits stay on the branch named in `ref`, so cherry-pick any you still want.

The reason `rewritten` means the session amended, dropped or squashed a commit after it had landed, and trunk still differs from the files the session submitted. Suppose a commit lands with a file you didn't want, and you amend the file out. The amended commit adds nothing to trunk, and the file is still there. To land your files as they are now, run `git reset --soft <landed commit> && git commit`; the bounce gives the id. The new commit holds only what changed since the land, so check it with `git show --stat`. To keep what trunk has, run `git rebase <trunk>`. `onelane wt sync` stops with the same advice, because a rebase would drop the amended commit. If trunk already matches the files you submitted, the rewritten commit counts as landed and nothing bounces.

The reason `gate_failed` means a gate refused the commit. The detail field says which one.

## The gates

Every land passes these checks before trunk moves.

- No file may contain merge conflict markers.
- No added line may hold a credential. The check matches common token shapes such as AWS keys, GitHub tokens and private key headers.
- In each folder listed in `sequence_dirs`, no two files may start with the same number.
- Every gate command you configured must exit 0.

The sequence check is for numbered files such as database migrations. Two sessions that each add `migrations/0004-...sql` under different names merge with no conflict in git, and trunk would end up with two migrations numbered 0004. With `"sequence_dirs": ["migrations"]`, the second one bounces with `gate_failed` and a detail that names the next free number.

A gate command runs on the candidate, which is trunk with the submission replayed onto it. The lander checks the candidate out into a temporary worktree at `<root>.gate`, gives it the same links and copies a session gets, and runs each gate command there. So a command like `npm test` or `pytest` tests the code that's about to land. The lander removes the folder after the gates finish, unlinking the shared folders first.

A gate given with one submission, by `--gate-cmd` or `ONELANE_GATE_CMD`, is stored with it. It runs whichever process lands that submission, and for no other, except that a batch runs the gates of all its members. If a session submits a commit that is still queued again with another gate, both submissions' gates run. `lander run` submits nothing, so it refuses `--gate-cmd` and ignores `ONELANE_GATE_CMD`.

A gate command is done when it exits. A process it leaves running in the background doesn't hold up the queue. On Windows such a process can keep the folder in use, and then the next land uses `<root>.gate2`.

Each gate command receives `ONELANE_GATE_DIR` (the folder it runs in), `ONELANE_BASE`, `ONELANE_CANDIDATE`, `ONELANE_CHANGED_FILES`, `ONELANE_CHANGED_FILES_PATH`, `ONELANE_GIT_DIR` and `ONELANE_MAIN`.

`ONELANE_CHANGED_FILES` holds one path per line. An environment variable has a size limit, so above 30,000 characters it holds a sentence that points to the file instead. The file at `ONELANE_CHANGED_FILES_PATH` always holds the full list.

Before version 0.4, gate commands ran in the main checkout, which still holds the old trunk. A test gate there tested code that had already passed, so a change that broke the tests could land. If you wrote gate commands for 0.3 that check out `$ONELANE_CANDIDATE` themselves, they still work. Set `"gate_on_candidate": false` only if a command must run in the main checkout.

## Settings

onelane works with no settings. To change a default, add `.onelane.json` to the root of your main checkout. If that file doesn't parse, or a setting that decides what may land has the wrong type, onelane stops with an error, nothing lands, and queued submissions wait until you fix it.

```json
{
  "trunk": "main",
  "root": "C:\\wt\\myrepo",
  "sparse_exclude": ["big-assets"],
  "dir_links": [".venv"],
  "copy_files": [".env"],
  "link_node_modules": true,
  "setup": ["npm run codegen"],
  "sequence_dirs": ["migrations"],
  "gate_cmds": ["npm test"],
  "secret_scan": true
}
```

| key | default | meaning |
|---|---|---|
| `trunk` | the branch pinned by `onelane init` | the branch the lander moves |
| `root` | `C:\wt\<repo>` on Windows, `~/wt/<repo>` elsewhere | where session worktrees live |
| `sparse_exclude` | none | top-level folders to leave out of each worktree |
| `dir_links` | `.venv` | folders linked from the main checkout into each worktree |
| `copy_files` | `.env` | files copied into each worktree (`.worktreeinclude` adds more) |
| `file_links` | none | files hard-linked into each worktree, so every session shares one copy |
| `link_node_modules` | true | link every `node_modules` folder too |
| `setup` | none | shell commands run once in each new worktree; a failure is reported and stops the list |
| `ports` | true | give each session ten ports of its own, starting at `ONELANE_PORT` |
| `port_base` | 20000 | the first port onelane hands out |
| `sequence_dirs` | none | folders whose files start with a number no two files may share |
| `gate_cmds` | none | shell commands that must pass before a land |
| `gate_on_candidate` | true | run gate commands in a checkout of the candidate (false runs them in the main checkout) |
| `secret_scan` | true | run the credential check |
| `node_modules_skip` | none | names of folders not searched for `node_modules` |
| `extra_lock` | none | a lock file another program holds while it moves trunk; a relative path is inside the main checkout |
| `session_email` | your address with `+{sid}` added | the author address of a session's commits; it must contain `{sid}` |
| `session_name` | `<your name> (claude {sid})` | the author name of a session's commits |
| `lander_email` | your address with `+lander` added | the committer address of a land |
| `lander_name` | `onelane-lander` | the committer name of a land |
| `env` | none | extra environment variables for `onelane start`, as an object |
| `spare` | false | use and refill a spare worktree on every `onelane start` |
| `events` | none | a file that gets one JSON line per event; a relative path is inside the main checkout |
| `event_fields` | none | constant fields added to every event, as an object |

Choose the identity settings before you have open sessions. `onelane wt find` looks up a session's commits by its address, so it can't find commits made under an older template.

These environment variables override the file: `ONELANE_TRUNK`, `ONELANE_ROOT`, `ONELANE_GATE_CMD`, `ONELANE_GATE_ON_CANDIDATE` (0 or 1), `ONELANE_PORTS` (0 or 1), `ONELANE_PORT_BASE`, `ONELANE_MAX_TRIES`, `ONELANE_RETRY_BASE_S`, `ONELANE_BATCH` and `ONELANE_EVENTS` (a path, or 0 for off).

A setup command receives `ONELANE_SESSION_WT`, `ONELANE_SESSION_ID`, `ONELANE_MAIN` and `ONELANE_PORT`.

## Share trunk with another lander

Another program may move the same trunk, for example while you replace an older merge script with onelane. If that program holds a lock file while it works, name the file in `extra_lock`. The lander then takes the lock before it reads trunk and releases it once the main checkout is refreshed, so the two never move trunk at the same time.

While the other program holds the lock, a submission stays queued with the reason `waiting_for_lock`. That wait doesn't count toward the six tries.

The lock is `flock` on Linux and macOS, and `LockFileEx` over the whole file on Windows. It works with a Python program that uses `fcntl.flock` or `msvcrt.locking` on the first byte. The other program must release the lock between lands, because onelane lands nothing while it is held.

## Events

Set `events` to a file path and onelane appends one JSON line for each submission, land, bounce, opened worktree and removed worktree. Use it to measure how long lands take and why they bounce. Add the file to `.gitignore` if it is inside the repository.

```json
{"ts":"2026-12-20T06:50:07.515+00:00","verb":"git.land","ok":true,"elapsed_s":3.2,"error_kind":null,
 "session_id":"aaaa1111","subject":"<commit>","magnitude":2,
 "extra":{"entry_id":"aaaa1111/4","queue_wait_s":2.4,"gate_s":0.5,"batch_size":1}}
```

| `verb` | `subject` | `extra` |
|---|---|---|
| `git.submit` | the submitted commit | `entry_id`, `ref` |
| `git.land` | the new commit on trunk | `entry_id`, `queue_wait_s`, `gate_s`, `batch_size` |
| `git.bounce` | the submitted commit | `entry_id`, `queue_wait_s`, `gate_s`, `batch_size` |
| `git.worktree_open` | the branch | `reused`, and for a new worktree `sparse` and `links` |
| `git.worktree_remove` | the branch | `unlinked`, `branch_deleted`, `forced` |

For a land or a bounce, `elapsed_s` runs from the submission to the result, and `magnitude` is the number of files. A bounce has `"ok": false`, `"outcome": "expected"` and its reason in `error_kind`. Fields you list in `event_fields` are added to every line, and onelane's own fields win over them.

If the file can't be written, the event is lost and the land goes on.

## Commands

Every command prints one JSON document. A result with `"ok": false` exits 1.

```
onelane wt create --session <id>     make or reuse a worktree
onelane wt list                      every session worktree with its state
onelane wt sync                      rebase this worktree onto trunk
onelane wt remove --session <id>     remove a worktree whose work has landed
onelane wt sweep                     remove worktrees of sessions that are gone
onelane wt spare fill|take           make the spare worktree, or hand it out
onelane wt find "<words>"            which session made a file, and where it is now

onelane lander submit --session <id> [--wait]
onelane lander status --session <id>
onelane lander run [--once]          drain the queue
onelane lander stop                  pause landing; submissions only queue
onelane lander resume
```

`onelane wt sweep --submit-unlanded` also lands the committed work of a session that crashed. A crashed session never runs its Stop or SessionEnd hook, so nothing else picks that work up. Run the sweep from a scheduler every hour: Task Scheduler on Windows, cron on Linux, launchd on macOS. Run it from the main checkout. A session counts as gone once it has written nothing for 6 hours, so the sweep never touches a live session.

The deletion of a worktree can be interrupted, for example when the computer shuts down. That can leave an empty index and a folder with most files missing, and git then reports every file as changed. The sweep removes such a worktree when its session is gone, its commits have landed, and nothing locks or uses it. It first compares every file with the worktree's commit. A file may be missing, or have zero bytes where the commit has content. Any other difference keeps the worktree, and so does a new file that git doesn't ignore. `onelane wt remove` still refuses such a worktree without `--force`.

## What onelane protects

Removing a worktree is the risky step, so onelane is careful there.

It refuses to remove a worktree with uncommitted changes or with commits that are missing from trunk. It checks the commit the worktree is on as well as its branch, so work on a detached HEAD counts. When git can't answer, the worktree stays. The flag `--force` overrides that, and even then the branch stays unless you add `--force-branch`. A forced removal first saves a commit that isn't on trunk under `refs/rescue/`.

Versions before 0.5 could delete committed work in three cases: a merge commit that held its own edits, a commit on a detached HEAD, and a worktree whose branch had been deleted. Versions before 0.5.1 could also delete a commit that only changed whitespace, such as indentation. Please upgrade.

A commit counts as landed only when trunk holds it, or when the lander recorded the trunk commit that carries it. If you put a session's work on trunk another way, such as a squash merge, submit the session once and the lander records it.

It unlinks every junction and symlink before it deletes anything. On Windows, `git worktree remove` follows a junction and empties the folder it points at. That would wipe your shared `.venv` or `node_modules`.

It copies gitignored files a session wrote into `<root>/../_kept/<repo>/<session>/` before removal, including the ones in a subagent's worktree inside the session's. Git calls a tree clean even when it holds ignored output, so those files would vanish otherwise. Folders anyone can rebuild are skipped, and so is anything that looks like a credential. Kept folders are pruned after 30 days. Set `ONELANE_NO_KEEP=1` to turn this off.

The lander never pushes. You push trunk yourself when you choose to.

## Upgrading from berth

onelane was called berth until version 0.3.0. If you installed berth, three things change.

Replace the `berth` binary with `onelane`, and change the three hook commands in `~/.claude/settings.json` from `berth hook ...` to `onelane hook ...`.

Rename any `BERTH_*` environment variables you set to `ONELANE_*`, and rename `.berth.json` to `.onelane.json`. onelane still reads `.berth.json` when `.onelane.json` is missing.

You don't need to move any state. The first time onelane runs in a repository, it moves `.git/berth` to `.git/onelane`, with its queue, bounces and trunk pin.

## Upgrading to 0.4

Three things change in 0.4.

Gate commands run in a checkout of the candidate instead of the main checkout. See the gates section above.

`.env` is copied into each new worktree instead of hard-linked. Before, one session's edit to `.env` changed it in main and in every other session at once. Worktrees made before 0.4 keep their link. If you want the old shared file, set `"file_links": [".env"]` and `"copy_files": []`.

There are more hooks to register: `post-tool`, and the optional `subagent-stop`, `worktree-create` and `worktree-remove`. See "Set up a repository".

## Upgrading from a version before 0.5.1

When trunk has moved, the lander replays a session's commit under a new id. Since 0.5.1 it writes that id to `.git/onelane/landed/<commit>`, and that record is how onelane knows the commit has landed. Commits replayed by an older version have no record, which matters for a session that was already open when you upgraded.

If somebody reverts one of those older commits on trunk, that session's next submission can bring it back. So can `onelane wt sweep --submit-unlanded`. To avoid it, finish your open sessions before you upgrade, and remove a worktree whose work is all on trunk with `onelane wt remove --session <id> --force --force-branch`.

## How to turn it off

Start `claude` the normal way, without `onelane start`, and the hooks stay silent. Setting `ONELANE=0` makes `onelane start` open `claude` in the main checkout.

`onelane lander stop` pauses all landing. Nothing needs unwinding after that. Every landed commit is an ordinary linear commit on trunk. Unlanded work stays on its `s/<session>` branch and its `wip/<session>/<n>` refs.

## Where state lives

All of it sits under `.git/onelane/` in the main checkout, so git never sees it as a change.

| path | holds |
|---|---|
| `entries/<session>/<n>.json` | one file per submission |
| `bounces/<session>.json` | the latest bounce and its history |
| `landed/<commit>` | the trunk commits that carry a session's commit |
| `worktrees/<session>.json` | what onelane knows about each worktree |
| `ports.json` | which session holds which block of ports |
| `spare.json`, `spare.lock` | the spare worktree, and the lock held while one is made |
| `spare-take.lock` | held for a moment while a session takes the spare, so only one gets it |
| `changed-files.txt` | the files of the last submission that reached a gate command |
| `worktree.lock` | held while git adds or removes a worktree |
| `timings.jsonl` | one line per finished submission |
| `made.jsonl` | what each removed session committed and kept |
| `hook.jsonl` | what the hooks did |
| `STOP`, `lander.lock`, `daemon.json` | pause flag, queue lock and the running drain loop |
| `merge.json` | there while the lander moves trunk, so the next lander waits for that merge if this one dies |

## Limits in version 0.7

A branch with a merge commit bounces unless trunk can fast-forward to it. Flatten it first, with the steps the bounce shows.

Two sessions that edit the same lines find out only when the second one lands and bounces. onelane gives no warning while they work.

Before onelane deletes a worktree it checks for uncommitted edits. An edit made in the few milliseconds between that check and the delete is lost. A commit made then is refused, so you see the error.

The credential check is small. Add your own scanner as a gate command if you need wider coverage.

## What is proven, and what is tested?

The rules that decide whether a worktree may be deleted, whether a commit counts as landed, and whether a session's commit is submitted are in `src/rules.rs`. [Verus](https://github.com/verus-lang/verus) proves that a worktree is removed only when it is clean, its commit and branch are both on trunk, nobody locked it and no process is running in it, and that an unclear answer keeps it. It proves that a replay starts after the session's newest landed commit, that an older submission never adds anything to trunk after a newer one from the same session, and that a session which rewrote a landed commit is told so unless trunk holds the state it submitted. It also proves that the spare is reset only when nobody has used it and it holds no work, and that it is handed out only when it is clean and on trunk's commit. The program runs the same functions that were proven.

The proof doesn't cover git itself, or whether onelane asks git the right question. A test covers that by running random sessions against a real git and checking after every step that each piece of work can still be found.

`bash proofs/prove.sh` runs the proof on Linux. It then breaks the rules in 71 ways, one at a time, and fails unless Verus refuses every one.

## Tests

```
cargo test
```

The suite builds throwaway repositories and drives the real binary. CI runs it on Linux, Windows and macOS.

## Licence

Apache License 2.0. See `LICENSE` and `NOTICE`. You can use, change and share onelane, including in commercial work, as long as you keep the licence and notice files with it.
