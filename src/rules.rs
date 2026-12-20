//! The decisions that could lose a session's work, with no git, files or clock in them.
//!
//! Verus proves the `ensures` clauses below, and the program calls these same functions, so the
//! code that was proven is the code that runs. `proofs/prove.sh` runs the proof and then plants
//! one break at a time to show the proof refuses it.
//!
//! What this does not prove: that git answered truthfully, or that the caller asked git the right
//! question. `tests/` covers that side with a real git.

use vstd::prelude::*;

verus! {

/// What git told us. `Unknown` means the command failed, and it never counts as a yes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    Yes,
    No,
    Unknown,
}

/// Is everything a commit holds on trunk?
///
/// `recorded`: the lander wrote down a trunk commit that carries this one, and trunk holds that
/// commit now. Nothing else counts. `git cherry` was used before and is no proof: it ignores
/// whitespace, so a commit that only changes indentation read as landed, and it skips merges.
pub fn landed(ancestor: Answer, recorded: Answer) -> (r: Answer)
    ensures
        r is Yes <==> (ancestor is Yes || (ancestor is No && recorded is Yes)),
{
    match ancestor {
        Answer::Yes => Answer::Yes,
        Answer::Unknown => Answer::Unknown,
        Answer::No => recorded,
    }
}

/// What is known about one worktree.
#[derive(Clone, Copy, Debug)]
pub struct Facts {
    /// Somebody asked git to keep it, with `git worktree lock`.
    pub locked: bool,
    /// The folder is on disk.
    pub exists: bool,
    /// `git status` lists nothing.
    pub clean: Answer,
    /// git knows which commit the worktree is on.
    pub head_known: bool,
    /// That commit is landed.
    pub head: Answer,
    /// The worktree's branch is landed. None when the branch does not exist.
    pub branch: Option<Answer>,
}

/// Deleting this worktree and its branch loses nothing.
pub open spec fn nothing_to_lose(f: Facts) -> bool {
    &&& !f.locked
    &&& f.exists ==> f.clean is Yes && f.head_known
    &&& f.head_known ==> f.head is Yes
    &&& f.branch matches Some(b) ==> b is Yes
}

/// Why a worktree stays.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Keep {
    Locked,
    InUse,
    UseUnknown,
    /// Another git command is moving its HEAD, or just died doing so.
    HeadHeld,
    Dirty,
    StatusUnreadable,
    BranchUnlanded,
    BranchUnknown,
    HeadUnlanded,
    HeadUnknown,
}

/// None means the worktree may go. Anything unclear keeps it.
pub fn keep_reason(f: Facts) -> (r: Option<Keep>)
    ensures
        r is None <==> nothing_to_lose(f),
        // The reason given is the true one: the sweep acts on it.
        r == Some(Keep::Dirty) ==> f.exists && f.clean is No,
        r == Some(Keep::BranchUnlanded) ==> f.branch == Some(Answer::No),
{
    if f.locked {
        return Some(Keep::Locked);
    }
    if f.exists {
        match f.clean {
            Answer::No => return Some(Keep::Dirty),
            Answer::Unknown => return Some(Keep::StatusUnreadable),
            Answer::Yes => {},
        }
    }
    match f.branch {
        Some(Answer::No) => return Some(Keep::BranchUnlanded),
        Some(Answer::Unknown) => return Some(Keep::BranchUnknown),
        _ => {},
    }
    if f.head_known {
        match f.head {
            Answer::Yes => None,
            Answer::No => Some(Keep::HeadUnlanded),
            Answer::Unknown => Some(Keep::HeadUnknown),
        }
    } else if f.exists {
        Some(Keep::HeadUnknown)
    } else {
        None
    }
}

/// May a worktree go, as far as can be seen? `in_use`: a process is working in it. Force gives up the
/// work in it, but a lock holds until a person takes it off.
pub fn removal(f: Facts, in_use: Answer, forced: bool) -> (r: Option<Keep>)
    ensures
        r is None <==> !f.locked && (forced || (nothing_to_lose(f) && in_use is No)),
{
    if f.locked {
        return Some(Keep::Locked);
    }
    if forced {
        return None;
    }
    match keep_reason(f) {
        Some(k) => Some(k),
        None => match in_use {
            Answer::No => None,
            Answer::Yes => Some(Keep::InUse),
            Answer::Unknown => Some(Keep::UseUnknown),
        },
    }
}

/// The last word before a folder is deleted. `held`: this process holds the worktree's HEAD.lock and
/// took it before it looked at the facts, so no commit can be made in there any more.
pub fn last_word(f: Facts, in_use: Answer, held: bool, forced: bool) -> (r: Option<Keep>)
    ensures
        r is None <==> !f.locked && (forced || (nothing_to_lose(f) && in_use is No && held)),
{
    match removal(f, in_use, forced) {
        Some(k) => Some(k),
        None => if held || forced {
            None
        } else {
            Some(Keep::HeadHeld)
        },
    }
}

/// A HEAD.lock may be cleared only when onelane wrote it and the process that did is gone. Any other
/// one belongs to git.
pub fn may_clear_lock(ours: bool, owner_alive: bool) -> (r: bool)
    ensures
        r <==> (ours && !owner_alive),
{
    ours && !owner_alive
}

/// A forced removal deletes the folder whatever it holds. A commit that is not proven landed gets
/// a rescue ref first, so it stays findable.
pub fn needs_rescue(head_known: bool, head: Answer) -> (r: bool)
    ensures
        r <==> (head_known && !(head is Yes)),
{
    match head {
        Answer::Yes => false,
        _ => head_known,
    }
}

/// A branch is deleted only when its commits are proven landed, or a person forced it. Never while a
/// worktree is on it (`used`), because that worktree would be left with no commit.
pub fn may_delete_branch(branch: Answer, used: bool, forced: bool) -> (r: bool)
    ensures
        r <==> !used && (forced || branch is Yes),
{
    if used {
        return false;
    }
    match branch {
        Answer::Yes => true,
        _ => forced,
    }
}

/// One way a worktree's files differ from its HEAD.
#[derive(Clone, Copy, Debug)]
pub enum Diff {
    /// HEAD has the file and the disk does not.
    Missing,
    /// The file is on disk with other content. `size` is None when it is no plain file or can't be read.
    Changed { size: Option<u64>, empty_in_head: bool },
    /// A new file, or anything else.
    Other,
}

/// What an interrupted deletion leaves behind. HEAD still has the whole file.
pub open spec fn damage(d: Diff) -> bool {
    match d {
        Diff::Missing => true,
        Diff::Changed { size, empty_in_head } => size == Some(0u64) && !empty_in_head,
        Diff::Other => false,
    }
}

fn is_damage(d: Diff) -> (r: bool)
    ensures
        r <==> damage(d),
{
    match d {
        Diff::Missing => true,
        Diff::Changed { size, empty_in_head } => match size {
            Some(n) => n == 0 && !empty_in_head,
            None => false,
        },
        Diff::Other => false,
    }
}

/// Was this worktree's deletion started and never finished? `compared`: git compared every file with
/// HEAD, and `diffs` is all it found.
pub fn half_deleted(index_empty: Answer, compared: bool, diffs: &Vec<Diff>) -> (r: bool)
    ensures
        r <==> (index_empty is Yes && compared && forall|i: int| 0 <= i < diffs.len() ==> damage(#[trigger] diffs[i])),
{
    match index_empty {
        Answer::Yes => {},
        _ => return false,
    }
    if !compared {
        return false;
    }
    let mut i: usize = 0;
    while i < diffs.len()
        invariant
            i <= diffs.len(),
            forall|j: int| 0 <= j < i ==> damage(#[trigger] diffs[j]),
        decreases diffs.len() - i,
    {
        if !is_damage(diffs[i]) {
            assert(!damage(diffs[i as int]));
            return false;
        }
        i += 1;
    }
    true
}

/// The facts the sweep goes by. In a half-deleted worktree the uncommitted changes are the deletion's
/// own, so they are no work to lose. Every other reason to keep it still holds.
pub fn sweep_facts(f: Facts, half: bool) -> (r: Facts)
    ensures
        r.clean is Yes <==> (f.clean is Yes || (f.clean is No && half)),
        r.clean is No ==> f.clean is No,
        r.locked == f.locked && r.exists == f.exists && r.head_known == f.head_known && r.head == f.head && r.branch == f.branch,
{
    let clean = match f.clean {
        Answer::No => if half {
            Answer::Yes
        } else {
            Answer::No
        },
        seen => seen,
    };
    Facts { clean, ..f }
}

/// What the sweep does with one worktree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sweep {
    /// It is kept ready for the next session, or a session is taking it.
    Spare,
    /// Its session is running.
    Live,
    /// No process is recorded and it was used recently.
    Recent,
    /// Somebody locked it with git.
    Locked,
    Dirty,
    Unreadable,
    /// The branch holds commits trunk lacks: the lander gets them.
    Unlanded,
    /// Commits sit outside the session's branch, or git cannot say. A person decides.
    OffBranch,
    Remove,
}

pub fn sweep(spare: bool, alive: Option<bool>, recent: bool, f: Facts) -> (r: Sweep)
    ensures
        r is Remove ==> nothing_to_lose(f) && !spare && alive != Some(true) && !(alive is None && recent),
        // Nothing that may go is left behind for a person.
        nothing_to_lose(f) && !spare && alive == Some(false) ==> r is Remove,
        // Only a branch that exists and has unlanded commits is submitted.
        r is Unlanded ==> f.branch == Some(Answer::No),
{
    if spare {
        return Sweep::Spare;
    }
    match alive {
        Some(true) => return Sweep::Live,
        None => if recent {
            return Sweep::Recent;
        },
        Some(false) => {},
    }
    match keep_reason(f) {
        None => Sweep::Remove,
        Some(Keep::Locked) => Sweep::Locked,
        Some(Keep::Dirty) => Sweep::Dirty,
        Some(Keep::StatusUnreadable) => Sweep::Unreadable,
        Some(Keep::BranchUnlanded) => Sweep::Unlanded,
        Some(_) => Sweep::OffBranch,
    }
}

/// May the spare worktree be brought to trunk? That resets its branch and overwrites its files.
///
/// `own_branch`: it is a worktree of this repository, on the branch it was made with. `unused`: no
/// session opened it and nobody edited a file that was copied into it.
pub fn may_refresh_spare(own_branch: bool, unused: bool, f: Facts) -> (r: bool)
    ensures
        r <==> (own_branch && unused && f.exists && nothing_to_lose(f)),
{
    if own_branch && unused && f.exists {
        match keep_reason(f) {
            None => true,
            Some(_) => false,
        }
    } else {
        false
    }
}

/// May a session start in the spare? Only when it is clean and on trunk's commit.
pub fn may_hand_out(clean: Answer, at_trunk: Answer) -> (r: bool)
    ensures
        r <==> (clean is Yes && at_trunk is Yes),
{
    match clean {
        Answer::Yes => match at_trunk {
            Answer::Yes => true,
            _ => false,
        },
        _ => false,
    }
}

/// What the Stop hook does at the end of a turn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stop {
    /// Ask the session to commit.
    Block,
    Submit,
    Quiet,
}

/// `blocked_already`: this turn was blocked once, so a second block would loop.
/// `handled`: this exact commit was already submitted and answered.
pub fn stop(clean: Answer, blocked_already: bool, head: Answer, handled: bool) -> (r: Stop)
    ensures
        // Committed work that is not proven landed is always handed to the lander once.
        r is Submit <==> (clean is Yes && !(head is Yes) && !handled),
        r is Block <==> (clean is No && !blocked_already),
{
    match clean {
        Answer::No => if blocked_already {
            Stop::Quiet
        } else {
            Stop::Block
        },
        Answer::Unknown => Stop::Quiet,
        Answer::Yes => match head {
            Answer::Yes => Stop::Quiet,
            _ => if handled {
                Stop::Quiet
            } else {
                Stop::Submit
            },
        },
    }
}

/// Where the replay of a session's commits starts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum From {
    /// After this commit, counted from the newest.
    After(usize),
    /// At the point where the session branched from trunk: none of its commits has landed.
    Branch,
    /// It is not clear whether a commit has landed. Replaying one that has would undo what was done
    /// to it on trunk since, such as a revert.
    Unclear,
}

/// `landed`: for each commit trunk lacks, newest first, whether it is proven landed under another id.
pub fn replay_from(landed: &Vec<Answer>) -> (r: From)
    ensures
        r matches From::After(i) ==> i < landed.len() && landed[i as int] is Yes
            && forall|j: int| 0 <= j < i ==> landed[j] is No,
        r is Branch <==> forall|j: int| 0 <= j < landed.len() ==> landed[j] is No,
{
    let mut i: usize = 0;
    while i < landed.len()
        invariant
            i <= landed.len(),
            forall|j: int| 0 <= j < i ==> landed[j] is No,
        decreases landed.len() - i,
    {
        match landed[i] {
            Answer::Yes => return From::After(i),
            Answer::Unknown => return From::Unclear,
            Answer::No => {},
        }
        i += 1;
    }
    From::Branch
}

/// What the lander does with an entry, once it knows what the entry would add to trunk.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Turn {
    Go,
    /// A newer submission of the same session has landed. Landing this one now would bring back what
    /// the session has changed or taken out since.
    Overtaken,
    /// The session rewrote a commit that had landed, and trunk would still hold what it changed or
    /// took out. The session has to say what it wants.
    Rewritten,
    Unclear,
}

/// `newer_landed`: whether a newer submission of the same session has landed. `adds`: the entry would
/// change trunk, or conflicts with it. `gone`: the session's last landed commit is no longer in the
/// history of this entry, because it was amended, dropped or squashed. `whole`: trunk would hold
/// everything the session changed since that commit. An entry that adds nothing is no proof of that.
pub fn turn(newer_landed: Answer, adds: bool, gone: Answer, whole: Answer) -> (r: Turn)
    ensures
        r is Go <==> (gone is No || whole is Yes) && (!adds || newer_landed is No),
        r is Overtaken <==> newer_landed is Yes && (adds || (gone is Yes && whole is No)),
        r is Rewritten <==> newer_landed is No && gone is Yes && whole is No,
{
    let lost = match whole {
        Answer::Yes => Answer::No,
        _ => match gone {
            Answer::No => Answer::No,
            Answer::Unknown => Answer::Unknown,
            Answer::Yes => match whole {
                Answer::No => Answer::Yes,
                _ => Answer::Unknown,
            },
        },
    };
    match newer_landed {
        Answer::Yes => if adds {
            Turn::Overtaken
        } else {
            match lost {
                Answer::No => Turn::Go,
                Answer::Yes => Turn::Overtaken,
                Answer::Unknown => Turn::Unclear,
            }
        },
        Answer::No => match lost {
            Answer::No => Turn::Go,
            Answer::Yes => Turn::Rewritten,
            Answer::Unknown => Turn::Unclear,
        },
        Answer::Unknown => if adds {
            Turn::Unclear
        } else {
            match lost {
                Answer::No => Turn::Go,
                _ => Turn::Unclear,
            }
        },
    }
}

/// The settings file, which names the gates a land must pass.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Settings {
    /// There is no file, so the defaults hold.
    Absent,
    Good,
    /// It exists and can't be used. Nothing lands, because its gates are not known.
    Broken,
}

/// `exists`: whether the file is there. `sound`: it was read, and its landing settings have the right types.
pub fn settings(exists: Answer, sound: bool) -> (r: Settings)
    ensures
        r is Absent <==> exists is No,
        r is Good <==> (exists is Yes && sound),
{
    match exists {
        Answer::No => Settings::Absent,
        Answer::Unknown => Settings::Broken,
        Answer::Yes => if sound {
            Settings::Good
        } else {
            Settings::Broken
        },
    }
}

/// May an entry that could not land now be tried again? Otherwise it bounces.
pub fn may_retry(tries_so_far: u64, max_tries: u64) -> (r: bool)
    ensures
        r <==> tries_so_far + 1 < max_tries,
{
    tries_so_far < max_tries && max_tries - tries_so_far > 1
}

/// May a submission be bounced because its commit is gone? A git command that failed says nothing.
pub fn may_say_gone(exists: Answer) -> (r: bool)
    ensures
        r <==> exists is No,
{
    match exists {
        Answer::No => true,
        _ => false,
    }
}

/// Did a newer submission of the session bring this commit to trunk? A land brings every commit in the
/// history of the one submitted. `holds`: the newer commit has this one in its history. `landed`: the
/// newer commit has landed.
pub fn carried(holds: Answer, landed: Answer) -> (r: Answer)
    ensures
        r is Yes <==> holds is Yes && landed is Yes,
        r is No <==> holds is No || landed is No,
{
    match holds {
        Answer::Yes => landed,
        Answer::No => Answer::No,
        Answer::Unknown => match landed {
            Answer::No => Answer::No,
            _ => Answer::Unknown,
        },
    }
}

/// Has a commit landed, by itself (`alone`) or in a newer submission (`carried`)?
pub fn landed_in(alone: Answer, carried: Answer) -> (r: Answer)
    ensures
        r is Yes <==> alone is Yes || carried is Yes,
        r is No <==> alone is No && carried is No,
{
    match alone {
        Answer::Yes => Answer::Yes,
        Answer::No => carried,
        Answer::Unknown => match carried {
            Answer::Yes => Answer::Yes,
            _ => Answer::Unknown,
        },
    }
}

/// May an entry end as bounced? Only when trunk is known not to hold its commit, and once the notice for
/// its session is written, because a bounced entry is not looked at again.
pub fn may_bounce(on_trunk: Answer, told: bool) -> (r: bool)
    ensures
        r <==> (told && on_trunk is No),
{
    match on_trunk {
        Answer::No => told,
        _ => false,
    }
}

/// Does a land settle the session's bounce notice? `same`: the entry that landed is the one that
/// bounced. `newer`: it was submitted later. `holds`: it has the bounced commit in its history.
/// `replaced`: no branch has the bounced commit any more, so the session amended or rebased it.
pub fn settles_notice(same: bool, newer: bool, holds: Answer, replaced: Answer) -> (r: bool)
    ensures
        r <==> same || (newer && (holds is Yes || replaced is Yes)),
{
    if same {
        return true;
    }
    if !newer {
        return false;
    }
    match holds {
        Answer::Yes => true,
        _ => match replaced {
            Answer::Yes => true,
            Answer::No | Answer::Unknown => false,
        },
    }
}

/// May the wip ref of a landed entry go? Until the entry is saved as landed it will be tried again,
/// and needs its commit.
pub fn may_drop_wip(on_trunk: Answer, saved: bool) -> (r: bool)
    ensures
        r <==> (on_trunk is Yes && saved),
{
    match on_trunk {
        Answer::Yes => saved,
        _ => false,
    }
}

/// Did the gate commands pass? `due`: how many the settings and the submissions ask for together.
/// `passed`: how many ran and exited 0.
pub fn gates_passed(due: usize, passed: usize) -> (r: bool)
    ensures
        r <==> passed >= due,
{
    passed >= due
}

/// May a lander move trunk, when the one before it left a mark that its `git merge` had started?
/// `running`: that very process still runs, so it may be writing the main checkout, however long it
/// takes. Unknown when its number is in use and nothing says by whom. Only then does the age of the
/// mark count (`old`), so a number that another program got cannot stop the queue for good.
pub fn may_merge(marked: bool, running: Answer, old: bool) -> (r: bool)
    ensures
        r <==> !marked || running is No || (running is Unknown && old),
{
    if !marked {
        return true;
    }
    match running {
        Answer::No => true,
        Answer::Yes => false,
        Answer::Unknown => old,
    }
}

/// An entry may be recorded as landed, and its wip ref deleted, only when trunk holds its commit.
pub fn may_record_landed(on_trunk: Answer) -> (r: bool)
    ensures
        r <==> on_trunk is Yes,
{
    match on_trunk {
        Answer::Yes => true,
        _ => false,
    }
}

/// May a new submission take this `wip/` name? `taken`: the name holds another commit, and it can be
/// the only name that commit has.
pub fn may_take_ref(taken: Answer) -> (r: bool)
    ensures
        r <==> taken is No,
{
    match taken {
        Answer::No => true,
        _ => false,
    }
}

/// The number of the session's next `wip/` ref. `listed`: git listed the refs it has. `highest`: the
/// highest number in that list. `used`: the last number the hook gave out. None: submit nothing now.
pub fn next_wip(listed: bool, highest: u64, used: u64) -> (r: Option<u64>)
    ensures
        r matches Some(n) ==> listed && n > highest && n > used,
        r is None ==> !listed || highest == u64::MAX || used == u64::MAX,
{
    if !listed {
        return None;
    }
    let top = if highest > used { highest } else { used };
    if top == u64::MAX { None } else { Some(top + 1) }
}

} // verus!
