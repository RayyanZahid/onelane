"""Write one broken copy of the rules per planted break. A break that no longer fits the source is an error."""
import pathlib, sys

BREAKS = {
    "unrecorded-is-landed": ("Answer::No => recorded,", "Answer::No => Answer::Yes,"),
    "unknown-ancestor-is-yes": ("Answer::Unknown => Answer::Unknown,\n        Answer::No => recorded", "Answer::Unknown => Answer::Yes,\n        Answer::No => recorded"),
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
    "spare-swept": ("if spare {\n        return Sweep::Spare;\n    }", ""),
    "used-spare-reset": ("if own_branch && unused && f.exists {", "if own_branch && f.exists {"),
    "foreign-spare-reset": ("if own_branch && unused && f.exists {", "if unused && f.exists {"),
    "spare-with-work-reset": ("            None => true,\n            Some(_) => false,", "            None => true,\n            Some(_) => true,"),
    "dirty-spare-handed-out": ("            Answer::Yes => true,\n            _ => false,\n        },\n        _ => false,", "            Answer::Yes => true,\n            _ => false,\n        },\n        _ => true,"),
    "old-spare-handed-out": ("            Answer::Yes => true,\n            _ => false,\n        },", "            Answer::Yes => true,\n            _ => true,\n        },"),
    "locked-removed": ("pub fn removal(f: Facts, in_use: Answer, forced: bool) -> (r: Option<Keep>)\n    ensures\n        r is None <==> !f.locked && (forced || (nothing_to_lose(f) && in_use is No)),\n{\n    if f.locked {", "pub fn removal(f: Facts, in_use: Answer, forced: bool) -> (r: Option<Keep>)\n    ensures\n        r is None <==> !f.locked && (forced || (nothing_to_lose(f) && in_use is No)),\n{\n    if f.locked && !forced {"),
    "locked-swept": ("Some(Keep::Locked) => Sweep::Locked,", "Some(Keep::Locked) => Sweep::Remove,"),
    "in-use-removed": ("Answer::Yes => Some(Keep::InUse),", "Answer::Yes => None,"),
    "use-unknown-removed": ("Answer::Unknown => Some(Keep::UseUnknown),", "Answer::Unknown => None,"),
    "deleted-without-the-lock": ("None => if held || forced {", "None => if true {"),
    "gits-lock-cleared": ("    ours && !owner_alive\n}", "    !owner_alive\n}"),
    "live-lock-cleared": ("    ours && !owner_alive\n}", "    ours\n}"),
    "unclear-commit-replayed": ("Answer::Unknown => return From::Unclear,", "Answer::Unknown => {},"),
    "landed-commit-replayed": ("Answer::Yes => return From::After(i),", "Answer::Yes => {},"),
    "older-lands-after-newer": ("Answer::Yes => if adds {", "Answer::Yes => if false {"),
    "unclear-order-lands": ("Answer::Unknown => if adds {", "Answer::Unknown => if false {"),
    "rewritten-is-landed": ("Answer::Yes => Turn::Rewritten,", "Answer::Yes => Turn::Go,"),
    "unclear-rewrite-lands": ("Answer::Yes => Turn::Rewritten,\n            Answer::Unknown => Turn::Unclear,", "Answer::Yes => Turn::Rewritten,\n            Answer::Unknown => Turn::Go,"),
    "unclear-history-is-kept": ("            Answer::Unknown => Answer::Unknown,\n            Answer::Yes => match whole {", "            Answer::Unknown => Answer::No,\n            Answer::Yes => match whole {"),
    "unclear-state-is-whole": ("                Answer::No => Answer::Yes,\n                _ => Answer::Unknown,", "                Answer::No => Answer::Yes,\n                _ => Answer::No,"),
    "old-rewrite-lands-after-newer": ("                Answer::Yes => Turn::Overtaken,\n", "                Answer::Yes => Turn::Go,\n"),
    "unreadable-settings-absent": ("Answer::Unknown => Settings::Broken,", "Answer::Unknown => Settings::Absent,"),
    "broken-settings-good": ("        } else {\n            Settings::Broken\n        },", "        } else {\n            Settings::Good\n        },"),
    "one-retry-too-many": ("max_tries - tries_so_far > 1", "max_tries - tries_so_far >= 1"),
    "hiccup-says-gone": ("    match exists {\n        Answer::No => true,\n        _ => false,", "    match exists {\n        Answer::Yes => false,\n        _ => true,"),
    "landed-entry-bounced": ("        Answer::Yes => false,\n        _ => told,", "        _ => told,"),
    "bounce-nobody-hears": ("        Answer::Yes => false,\n        _ => told,", "        Answer::Yes => false,\n        _ => true,"),
    "wip-dropped-unsaved": ("Answer::Yes => saved,", "Answer::Yes => true,"),
    "gate-skipped": ("    passed >= due\n}", "    passed >= 0\n}"),
    "two-merges-at-once": ("!marked || !running || old", "!marked || running || old"),
    "landed-without-proof": ("match on_trunk {\n        Answer::Yes => true,\n        _ => false,", "match on_trunk {\n        Answer::Yes => true,\n        _ => true,"),
}

src = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
out = pathlib.Path(sys.argv[2])
for name, (old, new) in BREAKS.items():
    if src.count(old) != 1:
        sys.exit(f"{name}: the text to break occurs {src.count(old)} times")
    (out / f"{name}.rs").write_text(src.replace(old, new), encoding="utf-8")
