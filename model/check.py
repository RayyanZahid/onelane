#!/usr/bin/env python3
"""Check OneLane.tla: the design that holds, then every deliberate fault.

    python3 check.py --java <java> --jar <tla2tools.jar> [--only NAME ...] [--workers N] [--heap GB]
    python3 check.py --list-large

Exit code 0 only if every real run passes, every action and situation is reached,
and every fault is rejected by the rule it was aimed at. Without --only it checks the
small sizes and every fault. --list-large prints the other runs as a JSON list, and CI
makes one job of each. --workers and --heap are limits for all of TLC together.
Writes configs/.
"""
import argparse, hashlib, json, pathlib, re, shutil, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor

HERE = pathlib.Path(__file__).resolve().parent
JAR_SHA256 = "b6cd3c359d6b9f5ee8af6699fb8e0e87606cbbff644954fbe79fd8f4b68da6f7"  # v1.8.0
INV = ["TypeOK", "R1_NoCommitLost", "R3_OneLander", "R4_LandedIsTrue", "R5b_QueuedHasRef", "R7_LandsOnce"]
PROP = ["R1b_NoEditLost", "R2_TrunkForward", "R5_WipKept", "R6_NoFalseBounce"]
R8 = "R8_EntriesEnd"


def size(s, p, c, e, h, t=2):
    """sessions, lander processes, commits and entries per session, person commits, tries"""
    return dict(s=s, p=p, c=c, e=e, h=h, t=t)


# quick=True runs and the faults make the short check. Each other run is a job of its own in CI.
REAL = [
    dict(name="safe-1s2l1c2e1h", **size(1, 2, 1, 2, 1), inv=INV, prop=PROP, reach=True, quick=True),
    dict(name="safe-1s1l2c2e0h", **size(1, 1, 2, 2, 0), inv=INV, prop=PROP, quick=True),
    dict(name="safe-2s1l1c1e0h", **size(2, 1, 1, 1, 0), inv=INV, prop=PROP, quick=True),
    dict(name="safe-1s2l2c2e1h", **size(1, 2, 2, 2, 1), inv=INV, prop=PROP, reach=True),
    dict(name="safe-1s2l1c2e2h", **size(1, 2, 1, 2, 2), inv=INV, prop=PROP),
    dict(name="safe-1s1l2c3e0h", **size(1, 1, 2, 3, 0), inv=INV, prop=PROP),
    dict(name="safe-2s1l1c1e1h", **size(2, 1, 1, 1, 1), inv=INV, prop=PROP),
    dict(name="safe-2s2l1c1e0h", **size(2, 2, 1, 1, 0), inv=INV, prop=PROP),
    dict(name="live-1s1l1c1e1h", **size(1, 1, 1, 1, 1), prop=[R8], live=True, quick=True),
    dict(name="live-1s2l1c1e1h", **size(1, 2, 1, 1, 1), prop=[R8], live=True),
    dict(name="live-1s1l1c2e0h", **size(1, 1, 1, 2, 0), prop=[R8], live=True),
]
# Everything 0.7.0 does differently from the design, all at once, and the rules it still keeps.
V070 = ["OvertakenBounce", "LateShortcut", "OrphanMerge", "EditInGap"]
KEPT = dict(inv=["TypeOK", "R1_NoCommitLost", "R4_LandedIsTrue", "R7_LandsOnce"], prop=["R2_TrunkForward", "R5_WipKept"])
# The same without the two that need a merge of over five minutes or a newer entry: then a bounce
# is never false and one lander runs at a time.
USUAL = dict(inv=KEPT["inv"] + ["R3_OneLander"], prop=KEPT["prop"] + ["R6_NoFalseBounce"])
REAL += [
    dict(name="v070-1s2l1c2e1h", fault=V070, code=True, **size(1, 2, 1, 2, 1), **KEPT, quick=True),
    dict(name="v070-1s1l2c2e0h", fault=V070, code=True, **size(1, 1, 2, 2, 0), **KEPT, quick=True),
    dict(name="v070-1s2l2c2e1h", fault=V070, code=True, **size(1, 2, 2, 2, 1), **KEPT),
    dict(name="v070-2s1l1c1e1h", fault=V070, code=True, **size(2, 1, 1, 1, 1), **KEPT),
    dict(name="v070-usual-1s2l2c2e1h", fault=["LateShortcut", "EditInGap"], code=True, **size(1, 2, 2, 2, 1), **USUAL),
    dict(name="v070-live-1s2l1c1e1h", fault=V070, code=True, **size(1, 2, 1, 1, 1), prop=[R8], live=True),
    dict(name="v070-live-1s1l1c2e0h", fault=V070, code=True, **size(1, 1, 1, 2, 0), prop=[R8], live=True),
]
S1, S2 = size(1, 1, 1, 1, 1), size(1, 1, 2, 2, 1)
R6 = "R6_NoFalseBounce"
# Each run checks one rule, so the rejection can only come from that rule.
# code=True marks what 0.7.0 does, and past-* what an earlier version did. `needs` are steps the
# trace must show.
FAULTS = [
    dict(name="code-overtaken-entry", fault=["OvertakenBounce"], code=True, **size(1, 1, 2, 2, 0),
         prop=[R6], constraint="NoCrash", needs=["DecideOvertaken"]),
    dict(name="code-unlocked-landed-record", fault=["LateShortcut"], code=True, **size(1, 1, 1, 2, 0), inv=["R5b_QueuedHasRef"]),
    dict(name="code-merge-outlives-lander", fault=["OrphanMerge"], code=True, **size(1, 2, 1, 1, 1), inv=["R3_OneLander"], needs=["Crash"]),
    dict(name="code-merge-outlives-lander-b", fault=["OrphanMerge"], code=True, **size(1, 2, 1, 1, 1), prop=[R6]),
    dict(name="code-edit-after-check", fault=["EditInGap"], code=True, **size(1, 1, 2, 1, 0), prop=["R1b_NoEditLost"]),
    dict(name="past-overtaken-entry", fault=["LateProof", "ProofByHead"], **size(1, 1, 2, 2, 0),
         prop=[R6], constraint="NoCrash"),
    dict(name="past-lands-twice", fault=["LateProof"], **S2, inv=["R7_LandsOnce"], constraint="NoCrash"),
    dict(name="past-lands-twice-crash", fault=["LateProof"], **S1, inv=["R7_LandsOnce"], needs=["Crash"]),
    dict(name="past-equality-after-merge", fault=["EqualityCheck", "BlindBounce"], **S1,
         prop=[R6], constraint="NoCrash", needs=["PersonCommits"]),
    dict(name="past-blind-last-bounce", fault=["BlindBounce"], **S1, prop=[R6]),
    dict(name="past-unref-after-failed-save", fault=["UnrefUnsaved"], **S1, prop=[R6]),
    dict(name="past-stale-daemon-pid", fault=["StaleDaemon"], **S1, prop=[R8], live=True),
    dict(name="past-commit-after-check", fault=["CommitInGap"], **size(1, 1, 2, 1, 0), inv=["R1_NoCommitLost"]),
    dict(name="past-no-record-after-crash", fault=["NaiveReplay"], **S1, prop=[R6], needs=["Crash"]),
    dict(name="fault-remove-unchecked", fault=["RemoveUnchecked"], **S1, inv=["R1_NoCommitLost"]),
    dict(name="fault-unknown-is-yes", fault=["UnknownIsYes"], **S1, inv=["R1_NoCommitLost"]),
    dict(name="fault-branch-not-head", fault=["BranchOnly"], **S1, inv=["R1_NoCommitLost"]),
    dict(name="fault-unref-before-recording", fault=["UnrefFirst"], **S1, inv=["R5b_QueuedHasRef"]),
    dict(name="fault-unref-before-recording-b", fault=["UnrefFirst"], **S1, prop=[R6], needs=["DecideGone"]),
    dict(name="fault-unref-before-landing", fault=["UnrefEarly"], **S1, prop=["R5_WipKept"]),
    dict(name="fault-no-lock", fault=["NoLock"], **size(1, 2, 1, 1, 0), inv=["R3_OneLander"]),
    dict(name="fault-no-compare-and-swap", fault=["NoCAS"], **S1, prop=["R2_TrunkForward"]),
    dict(name="fault-no-gate", fault=["SkipGate"], **S1, prop=["R2_TrunkForward"]),
    dict(name="fault-landed-before-advance", fault=["RecordBeforeAdvance"], **S1, inv=["R4_LandedIsTrue"]),
    dict(name="fault-advance-without-journal", fault=["AdvanceUnjournaled"], **S1, prop=[R6]),
    dict(name="fault-journal-keeps-one", fault=["JournalLastOnly", "OrphanMerge"], **size(1, 2, 1, 1, 1), prop=[R6]),
    dict(name="fault-bounce-on-crash", fault=["BounceOnCrash"], **S1, prop=[R6]),
    dict(name="fault-no-fairness", **size(1, 1, 1, 1, 0), prop=[R8], spec="LiveUnfair", live=True),
    # The guard itself: with no commits allowed almost nothing is reachable.
    dict(name="fault-empty-search", **size(1, 2, 0, 1, 0), inv=["R1_NoCommitLost"], reach=True, guard=True),
]


def config(r):
    ss, ps = [f"s{i+1}" for i in range(r["s"])], [f"p{i+1}" for i in range(r["p"])]
    out = [f"SPECIFICATION {r.get('spec') or ('Live' if r.get('live') else 'Safe')}",
           "CHECK_DEADLOCK FALSE", "CONSTANTS"] + [f"  {x} = {x}" for x in ss + ps]
    out += [f"  Sessions = {{{', '.join(ss)}}}", f"  Procs = {{{', '.join(ps)}}}",
            f"  MaxCommits = {r['c']}", f"  MaxEntries = {r['e']}", f"  MaxPerson = {r['h']}",
            f"  MaxTries = {r['t']}", "  Faults = {%s}" % ", ".join(f'"{f}"' for f in r.get("fault", []))]
    if not r.get("live"):  # symmetry is not sound for liveness
        out.append("SYMMETRY Sym")
    out += [f"INVARIANT {i}" for i in r.get("inv", [])] + [f"PROPERTY {p}" for p in r.get("prop", [])]
    if r.get("reach"):
        out += ["INVARIANT Seen", "POSTCONDITION AllSeen"]
    if r.get("bound"):
        out.append(f"CONSTRAINT {r['bound']}")
    if r.get("constraint"):
        out.append(f"ACTION_CONSTRAINT {r['constraint']}")
    return "\n".join(out) + "\n"


def actions():
    spec = (HERE / "OneLane.tla").read_text(encoding="utf-8")
    body = spec.split("\nNext ==\n")[1].split("\n\n")[0]
    return set(re.findall(r"^  \\/ (?:\\E [^:\n]*: )?(\w+)", body, re.M))


# SubDone runs only with the LateShortcut fault, DecideOvertaken only with OvertakenBounce. DecideGone ("the submitted commit no
# longer exists") cannot happen in the design, because a queued entry keeps its ref;
# fault-unref-before-recording-b must show it.
FAULT_ONLY = {"SubDone", "DecideGone", "DecideOvertaken"}


def run(r, java, jar, workers, heap):
    cfg = HERE / "configs" / f"{r['name']}.cfg"
    cfg.write_bytes(config(r).encode())
    meta = tempfile.mkdtemp(prefix="tlc-")
    # The "was it visited" register is kept per worker, so those runs use one.
    cmd = [java, f"-Xmx{heap}g", "-XX:+UseParallelGC" if workers > 1 else "-XX:+UseSerialGC", "-cp", jar, "tlc2.TLC",
           "-workers", "1" if r.get("reach") else str(workers),
           "-metadir", meta, "-noGenerateSpecTE", "-config", str(cfg)]
    if r.get("reach") and not r.get("guard"):
        cmd += ["-coverage", "60"]
    t = time.time()
    p = subprocess.run(cmd + [str(HERE / "OneLane.tla")], capture_output=True, text=True, cwd=HERE)
    shutil.rmtree(meta, ignore_errors=True)
    out = p.stdout + p.stderr
    res = dict(name=r["name"], faults=r.get("fault", []), code_today=bool(r.get("code")),
               checks=r.get("inv", []) + r.get("prop", []),
               size="%(s)d session(s), %(p)d lander(s), %(c)d commit(s), %(e)d entr(ies), %(h)d person commit(s), %(t)d tries" % r,
               seconds=round(time.time() - t, 1), exit=p.returncode)
    m = re.findall(r"([\d,]+) distinct states found", out)
    res["distinct_states"] = int(m[-1].replace(",", "")) if m else None
    m = re.search(r"depth of the complete state graph search is (\d+)", out)
    res["depth"] = int(m[1]) if m else None
    res["clean"] = "No error has been found" in out and p.returncode == 0
    res["trace"] = re.findall(r"^State \d+: <(\w+)", out, re.M)
    loop = re.search(r"^(?:Back to state \d+.*|State \d+: Stuttering)$", out, re.M)
    if loop:
        res["trace"].append(loop[0])
    if r.get("reach") and not r.get("guard"):
        hits = {}
        for a, d, g in re.findall(r"^<(\w+) line [^>]*>: (\d+):(\d+)", out, re.M):
            hits[a] = max(hits.get(a, 0), int(g))
        res["actions_taken"] = {a: n for a, n in hits.items() if a in actions() - FAULT_ONLY}
    return res, out


def verdict(r, res, out):
    if r in REAL:
        if not res["clean"]:
            return False, "expected no error"
        if r.get("reach"):
            want = actions() - FAULT_ONLY
            never = sorted(a for a in want if not res["actions_taken"].get(a))
            if never:
                return False, f"actions never taken: {never}"
            return True, f"holds, all {len(want)} actions ran"
        return True, "holds"
    if r.get("guard"):
        ok = not res["clean"] and "NOT REACHED" in out
        return ok, "empty search noticed" if ok else "empty search NOT noticed"
    rule = res["checks"][0]
    named = re.search(rf"(Invariant|[Pp]ropert(y|ies)) {rule} (is|was|of)", out)
    temporal = r.get("live") and re.search(r"Temporal propert\w+ .*violated", out)
    ok = not res["clean"] and bool(named or temporal) and bool(res["trace"])
    ok = ok and all(a in res["trace"] for a in r.get("needs", []))
    return ok, f"rejected by {rule}" if ok else "NOT rejected as expected"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--java", default="java")
    ap.add_argument("--jar")
    ap.add_argument("--list-large", action="store_true")
    ap.add_argument("--workers", type=int, default=2)
    ap.add_argument("--heap", type=int, default=2)
    ap.add_argument("--only", nargs="*")
    ap.add_argument("--show", action="store_true", help="print TLC's whole output")
    a = ap.parse_args()
    if a.list_large:
        print(json.dumps([r["name"] for r in REAL if not r.get("quick")]))
        return 0
    unknown = set(a.only or []) - {r["name"] for r in REAL + FAULTS}
    if unknown or not a.jar:
        sys.exit(f"no such run: {sorted(unknown)}" if unknown else "--jar is needed")
    got = hashlib.sha256(pathlib.Path(a.jar).read_bytes()).hexdigest()
    if got != JAR_SHA256:
        sys.exit(f"tla2tools.jar has sha256 {got}, expected {JAR_SHA256}")
    (HERE / "configs").mkdir(exist_ok=True)
    rows, bad = [], 0
    chosen = [r for r in REAL + FAULTS if (r["name"] in a.only if a.only else r.get("quick") or r in FAULTS)]
    small = [r for r in chosen if r.get("quick") or r in FAULTS]
    large = [r for r in chosen if r not in small]

    def results():
        many = min(a.workers, a.heap)
        with ThreadPoolExecutor(many) as pool:
            yield from zip(small, pool.map(lambda r: run(r, a.java, a.jar, 1, a.heap // many), small))
        for r in large:
            yield r, run(r, a.java, a.jar, a.workers, a.heap)

    for r, (res, out) in results():
        ok, why = verdict(r, res, out)
        res.update(ok=ok, verdict=why)
        rows.append(res)
        bad += not ok
        print(f"{'ok  ' if ok else 'FAIL'} {r['name']:33} {why:38} "
              f"{res['distinct_states'] or 0:>9} states {res['seconds']:>6}s", flush=True)
        if a.show or not ok:
            print(out if a.show else "\n".join(l for l in out.splitlines() if re.search(
                r"^(Error|State \d+|Finished)|NOT REACHED|violated|distinct", l)))
    print(f"{len(rows) - bad} of {len(rows)} as expected")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
