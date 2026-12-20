# The landing queue: the model, and where 0.7.0 differs

Every rule holds in the model at the sizes below, and every deliberate fault is caught. The code of 0.7.0 still differs from the model in 12 ways. Six were shown by running the program, and six come from reading the code. One of them can lose a commit, and it needs a git command to fail at the wrong moment.

This is a bounded check. TLC, the program that checks TLA+ models, visited every state up to the sizes below. It says nothing certain about larger ones, and it proves nothing about the Rust code.

Checked on 2026-12-20 on GitHub's hosted Ubuntu runners, with TLC release v1.8.0 and Temurin Java 21.0.13.1. The code is commit `8d80d43`.

## How do you run it?

The `model` workflow runs when a pull request changes `model/`, `src/lander.rs`, `src/rules.rs` or the workflow, and when you start it by hand. On Linux x64 you can also run `sh model/check.sh`. The top of that file lists its options.

- [`OneLane.tla`](OneLane.tla) is the model.
- [`check.py`](check.py) names every run and what it must show.
- [`code_differences.py`](code_differences.py) holds 34 cases that drive the real program. `RECORDED` says which ones differ. When you fix one, take its name out, or the job fails.

## What does the model say?

Sessions commit on their branch or on a detached HEAD, and submit. A lander takes the lock, decides, runs the gates, writes the candidate down, starts `git merge`, reads the result and records it. Each of these is its own step.

A lander or a submitter can die between any two steps. Any state write and any git answer can fail. A person can commit to trunk at any time, and the main checkout can refuse the merge at any time. Something can decide to remove a worktree at any time.

| Rule | Name in the model |
|---|---|
| Every commit is on trunk, on a ref, or in an existing worktree | `R1_NoCommitLost` |
| No uncommitted edit is deleted | `R1b_NoEditLost` |
| Trunk only moves forward, to a gated candidate or a person's commit | `R2_TrunkForward` |
| Only one lander moves trunk at a time | `R3_OneLander` |
| An entry recorded as landed is on trunk | `R4_LandedIsTrue` |
| A wip ref is deleted only when its commit is on trunk | `R5_WipKept` |
| A queued entry has its wip ref | `R5b_QueuedHasRef` |
| A bounce is never recorded for work that is on trunk | `R6_NoFalseBounce` |
| No commit is put on trunk twice | `R7_LandsOnce` |
| Every queued entry ends landed or bounced | `R8_EntriesEnd` |

## Which sizes were checked?

Each entry gets two tries. These runs check every rule except the last one:

| Sessions | Landers | Commits per session | Entries per session | Person commits | States |
|---:|---:|---:|---:|---:|---:|
| 1 | 2 | 2 | 2 | 1 | 417,601 |
| 1 | 2 | 1 | 2 | 2 | 92,210 |
| 1 | 1 | 2 | 3 | 0 | 1,973,132 |
| 2 | 1 | 1 | 1 | 1 | 1,139,198 |
| 2 | 2 | 1 | 1 | 0 | 196,337 |

`R8_EntriesEnd` was checked with one session at three sizes, up to 19,216 states. The short job repeats smaller sizes of both kinds.

The runs named `v070-*` put differences 2, 8, 9 and 4 below into the model all at once. These rules still hold: `R1`, `R2`, `R4`, `R5`, `R7` and `R8`. The largest of those runs has 36,053,434 states. Without 2 and 9, `R3` and `R6` hold as well.

The pass is not empty. All 36 actions of the design ran, 34 named situations had to be visited, and a run with no commits allowed is reported as a failure.

## Were the deliberate faults caught?

Yes, all 28 runs with a fault, each by the rule it was aimed at. Five put in what 0.7.0 does, nine put in what earlier versions did, and 14 are our own, such as dropping the lock, skipping the gate or treating an unknown answer as yes. `FAULTS` in `check.py` lists them.

The cases can see faults too. On 0.4.0, 32 of the 34 differ. The other two describe harm that came in with 0.5.

## Where does 0.7.0 differ?

28 of the 34 cases match the model. The rest are ranked here by harm.

### Shown by running the program

**1. A failed git command can make Stop overwrite a wip ref. Serious, and rare.** `src/hook.rs:272` lists the session's wip refs to pick the next number and does not look at whether the listing worked. `:284` then sets the ref without naming the old value. If the session's first submission bounced and it then amended the commit, that ref can be the only one that holds the old commit. The submit command in `src/lander.rs` does check this. Case `failed_listing_overwrites_a_wip_ref`.

**2. A bounce can be recorded for work that is on trunk. Medium, and it needs no failure.** The session's first entry waits for a retry, the session commits more, and the second entry lands both commits by replay. The first entry then ends as `overtaken`. `src/lander.rs:1103` asks only whether that exact commit has a record, and the record is under the newer one. Nothing is lost, but the session is told to pick a commit that has landed. Case `overtaken_entry_false_bounce`.

**3. A session may never hear of a bounce. Medium.** The first entry waits for a retry and the second one bounces. When the first one lands, `src/lander.rs:1171` marks the session's notice as resolved, although it was about the second. The second commit stays on its ref and does not land. Case `older_land_hides_a_bounce`.

**4. An edit saved between the last check and the delete is lost. Low.** The gap is a few milliseconds, and the README says so. No git lock can stop an editor. Case `edit_after_the_check_deleted`.

**5. A merge killed half way stops every later land. Medium, and rare.** It takes the death of the lander and its `git merge` together, as in a power cut. Git leaves `index.lock` and half-written files in the main checkout. Other sessions then bounce as `main_busy` until a person cleans up. Nothing committed is lost. Case `killed_merge_blocks_later_lands`.

**6. A commit landed by a version before 0.5.1 can come back after a revert. Low.** Those versions wrote no landing record. The README explains it under "Upgrading from a version before 0.5.1". Case `upgrade_undoes_a_revert`.

### From reading only

**7. Nobody may be left to retry. Medium.** The background worker gives up after 600 seconds (`src/hook.rs:324`), and one slow gate can use all of that. If the session has ended, its entry waits for another land or for `onelane wt sweep --submit-unlanded`.

**8. The submitter records an entry as landed without the lock. Low.** `submit` in `src/lander.rs:263` does this when the commit is already on trunk. A lander that holds the same entry can write "queued" over it after the wip ref is gone. The model shows this state, and also that no rule about lost or false results breaks.

**9. After five minutes a lander stops waiting for an old merge. Low.** When a lander dies, the next one waits for its `git merge`, and ignores it once it is 300 seconds old (`src/lander.rs:127`). Two merges can then run at once. The model shows that a false bounce can follow.

**10. The branch delete names no expected commit. Low.** `src/wt.rs:869` checks the branch and then runs `git branch -D`. A commit added to that branch in between would lose its name.

**11. The sweep uses an old answer about who is alive. Low.** It lists every worktree once and may then spend minutes on the first ones. The check for processes inside the folder still protects a session that is running there.

**12. Most state files are not forced to disk. Low.** `src/util.rs:251` writes and renames without a sync, so a power cut can lose a queue entry. Landing records are synced.

## What is not covered?

- Uncommitted edits: every rule above assumes nobody saves one in the gap of difference 4.
- A person only adds commits to trunk, and nobody resets it.
- `R8_EntriesEnd` assumes that failures stop at some point, that something keeps starting a lander, and that every git and gate command ends.
- Amended and rebased history, batches larger than one, bounce notices, ports, kept files and nested worktrees are not in the model. Some cases cover them.
- The cases ran on Linux only.
- Time is not modelled, so nothing here says how soon an entry ends.
