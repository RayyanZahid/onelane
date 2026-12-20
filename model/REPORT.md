# The landing queue: the model, and where 0.7.1 differs

Every rule holds in the model at the sizes below, and every deliberate fault is caught. The code of 0.7.1 still differs from the model in nine ways. Four were shown by running the program, and five come from reading the code. None of them loses a commit.

This is a bounded check. TLC, the program that checks TLA+ models, visited every state up to the sizes below. It says nothing certain about larger ones, and it proves nothing about the Rust code.

Checked on 2026-12-20 on GitHub's hosted Ubuntu runners, with TLC release v1.8.0 and Temurin Java 21.0.13.1. The code is version 0.7.1.

## How do you run it?

The `model` workflow runs when a pull request changes `model/`, `src/lander.rs`, `src/rules.rs`, `src/hook.rs`, `src/wt.rs` or the workflow, and when you start it by hand. On Linux x64 you can also run `sh model/check.sh`. The top of that file lists its options.

- [`OneLane.tla`](OneLane.tla) is the model.
- [`check.py`](check.py) names every run and what it must show.
- [`code_differences.py`](code_differences.py) holds 37 cases that drive the real program. `RECORDED` says which ones differ. When you fix one, take its name out, or the job fails.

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

The runs named `v071-*` put differences 3 and 6 below into the model together. Every rule still holds except `R1b_NoEditLost` and `R5b_QueuedHasRef`, which those two break. The largest of these runs has 5,616,250 states.

The pass is not empty. All 36 actions of the design ran, 34 named situations had to be visited, and a run with no commits allowed is reported as a failure.

## Were the deliberate faults caught?

Yes, all 28 runs with a fault, each by the rule it was aimed at. Two put in what 0.7.1 does, 12 put in what earlier versions did, and 14 are our own, such as dropping the lock, skipping the gate or treating an unknown answer as yes. `FAULTS` in `check.py` lists them.

The cases can see faults too. On 0.4.0, 35 of the 37 differ, and the other two describe harm that came in with 0.5. On 0.7.0, 9 differ.

## Where does 0.7.1 differ?

33 of the 37 cases match the model. The rest are ranked here by harm. None of them loses a commit.

### Shown by running the program

**1. The gate of one submission can bounce another. Medium, and it needs no failure.** A gate given with `--gate-cmd` is stored with its own entry. The process that submitted it also adds that gate to every entry it lands while it drains the queue (`src/lander.rs:1030`). If it fails, another session's commit bounces as `gate_failed` for a gate that session never asked for. Gates in `.onelane.json` are meant for everyone and are not affected. Case `gate_of_one_submission_bounces_another`.

**2. A merge killed half way stops every later land. Medium, and rare.** It takes the death of the lander and its `git merge` together, as in a power cut. Git leaves `index.lock` and half-written files in the main checkout. Other sessions then bounce as `main_busy` until a person cleans up. Nothing committed is lost. Case `killed_merge_blocks_later_lands`.

**3. An edit saved between the last check and the delete is lost. Low.** The gap is a few milliseconds, and the README says so. No git lock can stop an editor. Case `edit_after_the_check_deleted`.

**4. A commit landed by a version before 0.5.1 can come back after a revert. Low.** Those versions wrote no landing record. The README explains it under "Upgrading from a version before 0.5.1". Case `upgrade_undoes_a_revert`.

### From reading only

**5. Nobody may be left to retry. Medium.** The background worker gives up after 600 seconds (`src/hook.rs:333`), and one slow gate can use all of that. If the session has ended, its entry waits for another land or for `onelane wt sweep --submit-unlanded`.

**6. The submitter records an entry as landed without the lock. Low.** `submit` (`src/lander.rs:285`) does this when the commit is already on trunk. A lander that holds the same entry can write "queued" over it after the wip ref is gone. The model shows this state, and also that no rule about lost or false results breaks.

**7. The sweep uses an old answer about who is alive. Low.** It lists every worktree once and may then spend minutes on the first ones. The check for processes inside the folder still protects a session that is running there.

**8. Most state files are not forced to disk. Low.** `src/util.rs:289` writes and renames without a sync, so a power cut can lose a queue entry. Landing records are synced.

**9. A merge whose number was never written down is trusted for five minutes only. Low.** The lander writes the number of its `git merge` right after it starts it (`src/lander.rs:746`). If the lander dies in the instant between the two, the next one waits five minutes and then goes on, because nothing can say whether that merge still runs.

## What did 0.7.1 fix?

Each of these has a case that differs on 0.7.0 and matches now.

| In 0.7.0 | Case |
|---|---|
| A failed git command made Stop overwrite a wip ref | `failed_listing_overwrites_a_wip_ref` |
| An entry that a newer one carried to trunk ended as `overtaken` | `overtaken_entry_false_bounce` |
| The land of an older entry hid the bounce of a newer one | `older_land_hides_a_bounce` |
| A lander ignored an earlier merge after five minutes | `long_merge_is_ignored` |
| A commit added to a branch during its delete lost its name | `commit_during_the_branch_delete_lost` |

## What is not covered?

- Uncommitted edits: every rule above assumes nobody saves one in the gap of difference 3.
- A person only adds commits to trunk, and nobody resets it.
- `R8_EntriesEnd` assumes that failures stop at some point, that something keeps starting a lander, and that every git and gate command ends.
- Amended and rebased history, batches larger than one, bounce notices, ports, kept files and nested worktrees are not in the model. Some cases cover them.
- The cases ran on Linux only.
- Time is not modelled, so nothing here says how soon an entry ends.
