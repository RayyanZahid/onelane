"""Write one broken copy of the rules per planted break. A break that no longer fits the source is an error."""
import pathlib, sys

BREAKS = {
    "merge-ignored": ("Answer::Yes => Answer::No,\n            Answer::Unknown => Answer::Unknown,\n            Answer::No => all_replayed,",
                      "Answer::Yes => all_replayed,\n            Answer::Unknown => Answer::Unknown,\n            Answer::No => all_replayed,"),
    "unknown-ancestor-is-yes": ("Answer::Unknown => Answer::Unknown,\n        Answer::No => match has_merge", "Answer::Unknown => Answer::Yes,\n        Answer::No => match has_merge"),
    "dirty-removed": ("Answer::No => return Some(Keep::Dirty),", "Answer::No => {},"),
    "unreadable-status-removed": ("Answer::Unknown => return Some(Keep::StatusUnreadable),", "Answer::Unknown => {},"),
    "branch-unlanded-removed": ("Some(Answer::No) => return Some(Keep::BranchUnlanded),", "Some(Answer::No) => {},"),
    "branch-unknown-removed": ("Some(Answer::Unknown) => return Some(Keep::BranchUnknown),", "Some(Answer::Unknown) => {},"),
    "head-unlanded-removed": ("Answer::No => Some(Keep::HeadUnlanded),", "Answer::No => None,"),
    "head-unknown-removed": ("Answer::Unknown => Some(Keep::HeadUnknown),", "Answer::Unknown => None,"),
    "missing-head-removed": ("} else if f.exists {\n        Some(Keep::HeadUnknown)", "} else if f.exists {\n        None"),
    "no-rescue-for-unknown": ("Answer::Yes => false,\n        _ => head_known,", "Answer::No => head_known,\n        _ => false,"),
    "branch-deleted-unlanded": ("Answer::Yes => true,\n        _ => forced,", "Answer::Yes => true,\n        _ => true,"),
    "live-session-swept": ("Some(true) => return Sweep::Live,", "Some(true) => {},"),
    "recent-session-swept": ("None => if recent {", "None => if false {"),
    "dirty-swept": ("Some(Keep::Dirty) => Sweep::Dirty,", "Some(Keep::Dirty) => Sweep::Remove,"),
    "off-branch-submitted": ("Some(_) => Sweep::OffBranch,", "Some(_) => Sweep::Unlanded,"),
    "unknown-never-submitted": ("Answer::Yes => Stop::Quiet,\n            _ => if handled", "Answer::Yes | Answer::Unknown => Stop::Quiet,\n            _ => if handled"),
    "block-loops": ("Answer::No => if blocked_already {", "Answer::No => if false {"),
    "one-retry-too-many": ("max_tries - tries_so_far > 1", "max_tries - tries_so_far >= 1"),
    "landed-without-proof": ("match on_trunk {\n        Answer::Yes => true,\n        _ => false,", "match on_trunk {\n        Answer::Yes => true,\n        _ => true,"),
}

src = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
out = pathlib.Path(sys.argv[2])
for name, (old, new) in BREAKS.items():
    if src.count(old) != 1:
        sys.exit(f"{name}: the text to break occurs {src.count(old)} times")
    (out / f"{name}.rs").write_text(src.replace(old, new), encoding="utf-8")
