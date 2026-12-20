#!/usr/bin/env python3
"""Where onelane's code differs from OneLane.tla, each shown on the real binary.

    python3 code_differences.py <onelane binary> [--as 0.7.1] [--only NAME ...]

Every case builds a throwaway repository and drives the binary through its command
line. "DIFFERS" means the harm happened. The exit code is 0 when every case does what
RECORDED says for that version, so a fix or a relapse shows up. `--as 0.4.0` and
`--as 0.7.0` are for binaries of those versions, which had faults that are fixed now.
They show that the cases can see a fault at all.

Some cases put a small `git` wrapper first on PATH, to stop or kill a process at an
exact step. The wrapper runs the real git for everything else.
"""
import argparse, json, os, pathlib, shutil, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor

GIT = shutil.which("git")
CASES = []


def case(f):
    CASES.append(f)
    return f


class Repo:
    def __init__(self, binary, name):
        self.bin = binary
        self.dir = pathlib.Path(tempfile.mkdtemp(prefix=f"onelane-diff-{name[:12]}-"))
        self.main = self.dir / "main"
        self.main.mkdir()
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "ONELANE"))}
        self.env.update(HOME=str(self.dir), ONELANE_ROOT=str(self.dir / "wt"), ONELANE_KEPT=str(self.dir / "kept"),
                        GIT_CONFIG_NOSYSTEM="1")
        for a in (["init", "-q", "-b", "main"], ["config", "user.email", "dev@example.com"], ["config", "user.name", "Dev"]):
            self.git(self.main, *a)
        self.commit(self.main, {"a.txt": "one\ntwo\nthree\n", "x.txt": "start\n"}, "base")
        self.ol("init")
        self.state = self.main / ".git" / "onelane"

    def git(self, cwd, *a, ok=True):
        p = subprocess.run([GIT, "-C", str(cwd), *a], env=self.env, capture_output=True, text=True)
        if ok and p.returncode:
            raise RuntimeError(f"git {a}: {p.stderr}")
        return p.stdout.strip() if ok else p

    def commit(self, cwd, files, msg):
        for f, text in files.items():
            (pathlib.Path(cwd) / f).write_text(text)
        self.git(cwd, "add", "-A")
        self.git(cwd, "commit", "-q", "-m", msg)
        return self.git(cwd, "rev-parse", "HEAD")

    def popen(self, *a, cwd=None, env=None, stdin=None):
        return subprocess.Popen([self.bin, *a], cwd=cwd or self.main, env={**self.env, **(env or {})}, text=True,
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def ol(self, *a, cwd=None, env=None, stdin="", timeout=120):
        p = self.popen(*a, cwd=cwd, env=env)
        out, err = p.communicate(stdin, timeout=timeout)
        lines = [l for l in out.splitlines() if l.strip()]
        try:
            return json.loads(lines[-1])
        except (IndexError, ValueError):
            return {"out": out, "err": err, "exit": p.returncode}

    def session(self, sid):
        r = self.ol("wt", "create", "--session", sid)
        return r["sid"], pathlib.Path(r["path"])

    def submit(self, sid, *more, env=None):
        return self.ol("lander", "submit", "--session", sid, "--ref", f"s/{sid}", *more, env=env)

    def land(self, sid, env=None):
        return self.submit(sid, "--wait", "--timeout", "20", env=env)

    def hook(self, name, path, sid, data=None):
        env = {"ONELANE": "1", "ONELANE_MAIN": str(self.main), "ONELANE_SESSION_WT": str(path), "ONELANE_SESSION_ID": sid}
        return self.ol("hook", name, cwd=path, env=env, stdin=json.dumps({"cwd": str(path), "reason": "exit", **(data or {})}))

    def entries(self, sid):
        return self.ol("lander", "status", "--session", sid)

    def trunk(self, path):
        p = self.git(self.main, "show", f"main:{path}", ok=False)
        return p.stdout if p.returncode == 0 else None

    def reachable(self, sha):
        """True when some ref still holds the commit."""
        p = self.git(self.main, "for-each-ref", "--contains", sha, ok=False)
        return p.returncode == 0 and bool(p.stdout.strip())

    def shim(self, script):
        """A git wrapper. `$*` is git's arguments; fall through to run the real git."""
        d = self.dir / "shim"
        d.mkdir(exist_ok=True)
        (d / "git").write_text(f"#!/bin/sh\nREAL={GIT}\nD={self.dir}\n{script}\nexec $REAL \"$@\"\n")
        (d / "git").chmod(0o755)
        return {"PATH": f"{d}:{self.env['PATH']}"}

    def wait_gone(self, path, secs=15):
        end = time.time() + secs
        while time.time() < end and pathlib.Path(path).exists():
            time.sleep(0.2)
        time.sleep(1.5)  # the branch goes after the folder
        return not pathlib.Path(path).exists()

    def close(self):
        for root, dirs, _ in os.walk(self.dir):
            for d in dirs:
                p = os.path.join(root, d)
                if not os.path.islink(p):
                    os.chmod(p, 0o755)
        shutil.rmtree(self.dir, ignore_errors=True)


# ---------------------------------------------------------------- work is lost

@case
def whitespace_commit_deleted(r):
    """A commit that indents a line further has the same patch id as the landed one before it."""
    sid, p = r.session("aaaa0001")
    r.commit(p, {"a.txt": "one\n  two\nthree\n"}, "indent")
    r.commit(r.main, {"y.txt": "person\n"}, "trunk moves")
    assert r.land(sid)["state"] == "landed"
    sha = r.commit(p, {"a.txt": "one\n    two\nthree\n"}, "indent more")
    r.hook("stop", p, sid)
    time.sleep(1)
    n = len(r.entries(sid))
    r.hook("session-end", p, sid)
    gone = r.wait_gone(p)
    return n == 1 and gone and not r.reachable(sha) and "    two" not in r.trunk("a.txt"), \
        f"Stop submitted it={n > 1}, session end removed the worktree={gone}, commit on a ref={r.reachable(sha)}"


@case
def merge_commit_deleted(r):
    """Work that is only in a merge commit. `git cherry` never lists merges."""
    sid, p = r.session("aaaa0002")
    r.commit(p, {"a.txt": "one\nTWO\nthree\n"}, "edit")
    assert r.land(sid)["state"] == "landed"
    r.commit(r.main, {"y.txt": "person\n"}, "trunk moves")
    r.git(p, "merge", "-q", "--no-ff", "--no-commit", "main")
    sha = r.commit(p, {"new_work.txt": "written while merging\n"}, "merge main")
    r.hook("stop", p, sid)
    time.sleep(1)
    n = len(r.entries(sid))
    r.hook("session-end", p, sid)
    gone = r.wait_gone(p)
    return n == 1 and gone and not r.reachable(sha) and r.trunk("new_work.txt") is None, \
        f"Stop submitted it={n > 1}, session end removed the worktree={gone}, commit on a ref={r.reachable(sha)}"


@case
def detached_head_deleted(r):
    """Commits on a detached HEAD. Only the branch is checked. Already known."""
    sid, p = r.session("aaaa0003")
    r.git(p, "checkout", "-q", "--detach")
    sha = r.commit(p, {"d.txt": "detached\n"}, "detached work")
    v = r.ol("wt", "remove", "--session", sid)
    return v["ok"] and not r.reachable(sha), f"remove ok={v['ok']}, commit on a ref={r.reachable(sha)}"


@case
def unreadable_status_deleted(r):
    """`git status` fails, so nobody knows whether the tree is clean. Already known."""
    sid, p = r.session("aaaa0004")
    (p / "a.txt").write_text("an uncommitted edit\n")
    idx = pathlib.Path(r.git(p, "rev-parse", "--path-format=absolute", "--git-dir")) / "index"
    idx.write_bytes(b"not an index")
    v = r.ol("wt", "remove", "--session", sid, env={"ONELANE_NO_KEEP": "1"})
    return not p.exists(), f"remove said {v.get('ok')}, worktree exists={p.exists()}"


@case
def work_after_the_check_deleted(r):
    """A commit made between the landed check and the delete."""
    sid, p = r.session("aaaa0005")
    env = r.shim(f'''case "$*" in *"worktree remove"*)
  $REAL -C {p} checkout -q --detach; echo late > {p}/late.txt
  $REAL -C {p} add -A; $REAL -C {p} commit -qm late; $REAL -C {p} rev-parse HEAD > $D/late;; esac''')
    v = r.ol("wt", "remove", "--session", sid, env=env)
    sha = (r.dir / "late").read_text().strip()
    return not p.exists() and not r.reachable(sha), f"remove ok={v.get('ok')}, commit on a ref={r.reachable(sha)}"


@case
def edit_after_the_check_deleted(r):
    """An uncommitted edit made between the clean check and the delete, which uses --force."""
    sid, p = r.session("aaaa0006")
    env = r.shim(f'case "$*" in *"worktree remove"*) echo edited > {p}/late.txt;; esac')
    v = r.ol("wt", "remove", "--session", sid, env=env)
    return not p.exists(), f"remove ok={v.get('ok')}, worktree exists={p.exists()}"


@case
def nested_ignored_files_deleted(r):
    """A subagent's worktree inside the session's holds ignored output. Only the outer one's is kept."""
    (r.main / ".gitignore").write_text("out/\n.claude/\n")
    r.commit(r.main, {"z.txt": "z\n"}, "ignore out")
    sid, p = r.session("aaaa0009")
    inner = p / ".claude" / "worktrees" / "sub"
    r.git(p, "worktree", "add", "-q", "-b", "worktree-sub", str(inner))
    for d in (p, inner):
        (d / "out").mkdir()
        (d / "out" / f"{d.name}.txt").write_text("result\n")
    r.ol("wt", "remove", "--session", sid)
    kept = sorted(f.name for f in (r.dir / "kept").rglob("*.txt"))
    return not inner.exists() and "sub.txt" not in kept, f"nested worktree exists={inner.exists()}, ignored files kept: {kept}"


@case
def live_child_worktree_deleted(r):
    """The parent session ends while a background session it started is still running."""
    sid, p = r.session("aaaa0007")
    out = r.ol("hook", "worktree-create", cwd=p, stdin=json.dumps({"cwd": str(p), "name": "bg", "session_id": "c"}))
    child = pathlib.Path(out["out"].strip().splitlines()[-1])
    live = subprocess.Popen(["sleep", "60"], cwd=child)
    try:
        r.hook("session-end", p, sid)
        gone = r.wait_gone(child)
        return gone and live.poll() is None, f"child worktree removed={gone} while a process was running in it"
    finally:
        live.kill()
        live.wait()


@case
def locked_worktree_deleted(r):
    """`git worktree lock` asks for a worktree to be kept. The fallback delete ignores it."""
    sid, p = r.session("aaaa0008")
    r.git(r.main, "worktree", "lock", str(p))
    r.ol("wt", "remove", "--session", sid)
    return not p.exists(), f"locked worktree exists={p.exists()}"


# ---------------------------------------------------------------- trunk is wrong

@case
def landed_commit_undoes_a_revert(r):
    """No crash. A session lands by replay, a person reverts it, the session lands something else."""
    sid, p = r.session("bbbb0001")
    r.commit(p, {"x.txt": "session value\n"}, "change x")
    r.commit(r.main, {"y.txt": "person\n"}, "trunk moves")
    assert r.land(sid)["state"] == "landed"
    r.git(r.main, "revert", "--no-edit", "HEAD")
    assert r.trunk("x.txt") == "start\n"
    r.commit(p, {"other.txt": "unrelated\n"}, "unrelated")
    v = r.land(sid)
    return v["state"] == "landed" and r.trunk("x.txt") == "session value\n", \
        f"second land {v['state']}, x.txt on trunk is {r.trunk('x.txt')!r} after the revert"


@case
def crash_then_revert_is_undone(r):
    """The lander dies after advancing trunk, a person reverts, the next lander lands it again."""
    sid, p = r.session("bbbb0002")
    r.commit(p, {"x.txt": "session value\n"}, "change x")
    r.commit(r.main, {"y.txt": "person\n"}, "trunk moves")
    r.submit(sid, env=r.shim(KILL_AFTER_MERGE))
    assert r.trunk("x.txt") == "session value\n"
    r.git(r.main, "revert", "--no-edit", "HEAD")
    r.ol("lander", "run", "--once")
    return r.trunk("x.txt") == "session value\n", f"x.txt on trunk is {r.trunk('x.txt')!r} after the revert"


@case
def amend_after_landing_reported_landed(r):
    """No crash. A session lands a file, amends it out, and is told the amended commit landed."""
    sid, p = r.session("bbbb0007")
    r.commit(p, {"good.txt": "good\n", "unwanted.txt": "remove me\n"}, "first version")
    assert r.land(sid)["state"] == "landed"
    r.git(p, "rm", "-q", "unwanted.txt")
    r.git(p, "commit", "-q", "--amend", "-m", "second version")
    sha = r.git(p, "rev-parse", "HEAD")
    v = r.land(sid)
    still = r.trunk("unwanted.txt") is not None
    rm = r.ol("wt", "remove", "--session", sid)
    return v["state"] == "landed" and still and not r.reachable(sha), \
        f"amended commit {v['state']} ({v.get('note')}), unwanted.txt on trunk={still}, then removal ok={rm['ok']}, amended commit on a ref={r.reachable(sha)}"


@case
def upgrade_undoes_a_revert(r):
    """A land made by 0.4.0 or 0.5.0 has no record. The sweep submits it again after a revert."""
    sid, p = r.session("bbbb0008")
    r.commit(p, {"x.txt": "session value\n"}, "change x")
    r.commit(r.main, {"y.txt": "person\n"}, "trunk moves")
    assert r.land(sid)["state"] == "landed"
    shutil.rmtree(r.state / "landed", ignore_errors=True)  # what an older version leaves
    r.git(r.main, "revert", "--no-edit", "HEAD")
    r.ol("wt", "sweep", "--submit-unlanded", "--idle-hours", "0", env={"ONELANE_ACTIVE_HOURS": "0"})
    return r.trunk("x.txt") == "session value\n", f"x.txt on trunk is {r.trunk('x.txt')!r} after the revert"


@case
def withdrawn_commit_lands_later(r):
    """A deferred entry is retried after the session amended a file out of it and landed that."""
    sid, p = r.session("bbbb0003")
    r.commit(p, {"a.txt": "ONE\ntwo\nthree\n", "unwanted.txt": "remove me\n"}, "first version")
    (r.main / "a.txt").write_text("dirty\n")
    assert r.submit(sid, "--retry-base", "3")["state"] == "queued"
    r.git(p, "rm", "-q", "unwanted.txt")
    r.git(p, "commit", "-q", "--amend", "-m", "second version")
    r.git(r.main, "checkout", "--", "a.txt")
    v = r.land(sid)
    before = r.trunk("unwanted.txt")
    time.sleep(3.2)
    r.ol("lander", "run", "--once")
    return v["state"] == "landed" and before is None and r.trunk("unwanted.txt") is not None, \
        f"unwanted.txt on trunk: {before!r} after the amended land, {r.trunk('unwanted.txt')!r} after the retry"


@case
def broken_config_skips_the_gates(r):
    """.onelane.json is half edited in the main checkout, so it does not parse."""
    sid, p = r.session("bbbb0004")
    r.commit(p, {"b.txt": "b\n"}, "b")
    (r.main / ".onelane.json").write_text('{"gate_cmds": ["false"]')
    r.land(sid)
    landed = r.trunk("b.txt") is not None
    return landed, f"commit on trunk={landed}, with no gate run"


@case
def gates_of_whoever_drains(r):
    """The gate command given with a submission is not stored with it."""
    sid, p = r.session("bbbb0005")
    r.commit(p, {"b.txt": "b\n"}, "b")
    r.ol("lander", "stop")
    r.submit(sid, "--gate-cmd", "false")
    r.ol("lander", "resume")
    r.ol("lander", "run", "--once")
    st = r.entries(sid)[0]["state"]
    return st == "landed", f"submitted with --gate-cmd false, {st} by another process"


@case
def gate_of_one_submission_bounces_another(r):
    """One session waits in the queue. Another submits with a gate of its own, and lands both."""
    sid, p = r.session("bbbb0009")
    r.commit(p, {"b.txt": "b\n"}, "b")
    r.ol("lander", "stop")
    assert r.submit(sid)["state"] == "queued"
    r.ol("lander", "resume")
    sid2, p2 = r.session("bbbb000a")
    r.commit(p2, {"c.txt": "c\n"}, "c")
    r.submit(sid2, "--wait", "--timeout", "20", "--gate-cmd", "false")
    e = r.entries(sid)[0]
    return e["state"] == "bounced", f"the entry submitted with no gate: {e['state']} ({e.get('reason')})"


@case
def gate_added_to_a_queued_commit_skipped(r):
    """A commit waits in the queue. Its session submits it again with a gate, and another process lands it."""
    sid, p = r.session("bbbb000d")
    r.commit(p, {"b.txt": "b\n"}, "b")
    r.ol("lander", "stop")
    r.submit(sid)
    r.submit(sid, "--gate-cmd", "false")
    r.ol("lander", "resume")
    r.ol("lander", "run", "--once")
    states = [e["state"] for e in r.entries(sid)]
    return (r.main / "b.txt").exists(), f"submitted again with --gate-cmd false: {states}"


@case
def gates_of_a_batch_skipped(r):
    """Two entries with a gate each land in one batch. Both gates must see the commit that lands."""
    for sid, name in (("bbbb000b", "b"), ("bbbb000c", "c")):
        sid, p = r.session(sid)
        r.commit(p, {f"{name}.txt": "x\n"}, name)
        r.ol("lander", "stop")
        r.submit(sid, "--gate-cmd", f"git rev-parse HEAD >> '{r.dir}/{name}.saw'")
        r.ol("lander", "resume")
    r.ol("lander", "run", "--once", env={"ONELANE_BATCH": "2"})
    tip = r.git(r.main, "rev-parse", "HEAD").strip()
    assert (r.main / "b.txt").exists() and (r.main / "c.txt").exists(), "both should have landed"
    saw = [f.read_text().split() if (f := r.dir / f"{n}.saw").exists() else [] for n in "bc"]
    return any(tip not in s for s in saw), f"the commits the two gates saw: {saw}, landed {tip}"


@case
def secret_scan_passes_when_git_fails(r):
    """The scan reads the output of `git diff` without looking at its exit code."""
    sid, p = r.session("bbbb0006")
    r.commit(p, {"k.txt": "aws_key = AKIA" + "Q3EGZ7WXN5LDT2RB\n"}, "key")
    control = r.land(sid)
    v = r.land(sid, env=r.shim('case "$*" in *"--unified=0"*) exit 128;; esac'))
    return control["state"] == "bounced" and v["state"] == "landed", \
        f"{control['state']} normally, {v['state']} when git diff fails"


# ---------------------------------------------------------------- the outcome is false

KILL_AFTER_MERGE = 'case "$*" in *"merge --ff-only"*) $REAL "$@"; kill -9 $PPID; exit 0;; esac'


@case
def crash_then_false_bounce(r):
    """The lander dies between advancing trunk and recording. Two commits touch one line."""
    sid, p = r.session("cccc0001")
    r.commit(p, {"x.txt": "v1\n"}, "v1")
    r.commit(p, {"x.txt": "v2\n"}, "v2")
    r.commit(r.main, {"y.txt": "person\n"}, "trunk moves")
    r.submit(sid, env=r.shim(KILL_AFTER_MERGE))
    on_trunk = r.trunk("x.txt") == "v2\n"
    r.ol("lander", "run", "--once")
    e = r.entries(sid)[0]
    return on_trunk and e["state"] == "bounced", f"on trunk={on_trunk}, recorded {e['state']} ({e.get('reason')})"


@case
def crash_then_false_bounce_new_context(r):
    """The same crash, when trunk had also changed a nearby line, so patch ids do not match either."""
    body = [f"line {i}\n" for i in range(12)]
    r.commit(r.main, {"c.txt": "".join(body)}, "c")
    sid, p = r.session("cccc0008")
    theirs, one, two = body[:], body[:], body[:]
    theirs[3], one[5], two[5] = "theirs\n", "v1\n", "v2\n"
    r.commit(p, {"c.txt": "".join(one)}, "v1")
    r.commit(p, {"c.txt": "".join(two)}, "v2")
    r.commit(r.main, {"c.txt": "".join(theirs)}, "theirs")
    r.submit(sid, env=r.shim(KILL_AFTER_MERGE))
    on_trunk = "v2\n" in r.trunk("c.txt")
    r.ol("lander", "run", "--once")
    e = r.entries(sid)[0]
    return on_trunk and e["state"] == "bounced", f"on trunk={on_trunk}, recorded {e['state']} ({e.get('reason')})"


@case
def overtaken_entry_false_bounce(r):
    """No crash. An entry is deferred, the session's next submission lands both commits first."""
    sid, p = r.session("cccc0002")
    r.commit(r.main, {"y.txt": "person\n"}, "trunk moves")
    r.commit(p, {"x.txt": "v1\n"}, "v1")
    (r.main / "x.txt").write_text("dirty\n")
    assert r.submit(sid, "--retry-base", "3")["state"] == "queued"
    r.commit(p, {"x.txt": "v2\n"}, "v2")
    r.git(r.main, "checkout", "--", "x.txt")
    time.sleep(1.1)  # two replays of one commit within a second have the same id
    v = r.land(sid)
    time.sleep(3.2)
    r.ol("lander", "run", "--once")
    e = r.entries(sid)[0]
    return v["state"] == "landed" and e["state"] == "bounced", f"second entry {v['state']}, first entry {e['state']} ({e.get('reason')})"


@case
def commit_after_merge_false_bounce(r):
    """A person commits (here: a post-merge hook) before the lander reads trunk back."""
    h = r.main / ".git" / "hooks" / "post-merge"
    h.write_text("#!/bin/sh\necho stamp >> stamp.txt; git add stamp.txt; git commit -qm stamp\n")
    h.chmod(0o755)
    sid, p = r.session("cccc0003")
    r.commit(p, {"x.txt": "v1\n"}, "v1")
    r.commit(p, {"x.txt": "v2\n"}, "v2")
    r.commit(r.main, {"y.txt": "person\n"}, "trunk moves")
    v = r.submit(sid, "--wait", "--timeout", "15", "--retry-base", "0.2")
    on_trunk = r.trunk("x.txt") == "v2\n"
    return on_trunk and v["state"] == "bounced", f"on trunk={on_trunk}, recorded {v['state']} ({v.get('reason')})"


@case
def last_try_false_bounce(r):
    """The same race on the last try: the bounce does not ask whether the work is on trunk."""
    h = r.main / ".git" / "hooks" / "post-merge"
    h.write_text("#!/bin/sh\necho stamp >> stamp.txt; git add stamp.txt; git commit -qm stamp\n")
    h.chmod(0o755)
    sid, p = r.session("cccc0009")
    r.commit(p, {"b.txt": "b\n"}, "b")
    v = r.submit(sid, "--max-tries", "1")
    on_trunk = r.trunk("b.txt") == "b\n"
    return on_trunk and v["state"] == "bounced", f"on trunk={on_trunk}, recorded {v['state']} ({v.get('reason')})"


@case
def git_hiccup_says_commit_gone(r):
    """One failed git command is read as "the commit no longer exists" and bounces at once."""
    sid, p = r.session("cccc0004")
    sha = r.commit(p, {"b.txt": "b\n"}, "b")
    env = r.shim(f'case "$*" in *"rev-parse --verify -q {sha}^"* | *"cat-file -e {sha}"*) [ -f $D/once ] || {{ touch $D/once; exit 128; }};; esac')
    v = r.land(sid, env=env)
    return v["state"] == "bounced" and v["reason"] == "ref_gone", f"{v['state']} ({v.get('reason')}), commit on a ref={r.reachable(sha)}"


@case
def failed_save_then_false_bounce(r):
    """"landed" cannot be saved, the wip ref is deleted anyway, and the entry is still queued."""
    sid, p = r.session("cccc0005")
    sha = r.commit(p, {"b.txt": "b\n"}, "b")
    r.commit(r.main, {"y.txt": "person\n"}, "trunk moves")
    r.ol("lander", "stop")
    r.submit(sid)
    r.ol("lander", "resume")
    d = r.state / "entries" / sid
    d.chmod(0o555)
    r.ol("lander", "run", "--once")
    d.chmod(0o755)
    on_trunk, st = r.trunk("b.txt") == "b\n", r.entries(sid)[0]["state"]
    ref = r.git(r.main, "for-each-ref", f"refs/heads/wip/{sid}")
    r.ol("wt", "remove", "--session", sid)
    r.git(r.main, "reflog", "expire", "--expire=now", "--all")
    r.git(r.main, "gc", "-q", "--prune=now")
    r.ol("lander", "run", "--once")
    e = r.entries(sid)[0]
    return on_trunk and st == "queued" and not ref and e["state"] == "bounced", \
        f"on trunk={on_trunk}, entry {st} with no wip ref, later {e['state']} ({e.get('reason')})"


@case
def bounce_nobody_hears(r):
    """The entry says bounced, the notice file could not be written, the session is not told."""
    sid, p = r.session("cccc0006")
    r.commit(p, {"a.txt": "SESSION\ntwo\nthree\n"}, "mine")
    r.commit(r.main, {"a.txt": "PERSON\ntwo\nthree\n"}, "theirs")
    (r.state / "bounces").write_text("in the way")
    v = r.land(sid)
    told = r.hook("prompt", p, sid)
    return v["state"] == "bounced" and not told.get("hookSpecificOutput"), f"entry {v['state']}, session told={bool(told.get('hookSpecificOutput'))}"


@case
def own_landed_work_conflicts(r):
    """No crash. After a land by replay, the session's next commit conflicts with its own earlier ones."""
    sid, p = r.session("cccc0007")
    r.commit(p, {"x.txt": "v1\n"}, "v1")
    r.commit(p, {"x.txt": "v2\n"}, "v2")
    r.commit(r.main, {"y.txt": "person\n"}, "trunk moves")
    assert r.land(sid)["state"] == "landed"
    r.commit(p, {"other.txt": "unrelated\n"}, "unrelated")
    v = r.land(sid)
    return v["state"] == "bounced", f"{v['state']} ({v.get('reason')}, {v.get('files')}) though nobody else touched the file"


@case
def older_land_hides_a_bounce(r):
    """An older entry waits for its retry. The newer one bounces. Then the older one lands."""
    sid, p = r.session("cccc0010")
    r.commit(p, {"a.txt": "ONE\ntwo\nthree\n"}, "first")
    (r.main / "a.txt").write_text("dirty\n")
    assert r.submit(sid, "--retry-base", "3")["state"] == "queued"
    r.commit(p, {"c.txt": "c\n"}, "second")
    v = r.submit(sid, "--gate-cmd", "false")
    r.git(r.main, "checkout", "--", "a.txt")
    time.sleep(3.2)
    r.ol("lander", "run", "--once")
    first = r.entries(sid)[0]["state"]
    told = bool(r.hook("prompt", p, sid).get("hookSpecificOutput"))
    return v["state"] == "bounced" and first == "landed" and not told, \
        f"second entry {v['state']}, then first entry {first}, session told of the bounce={told}"


@case
def failed_listing_overwrites_a_wip_ref(r):
    """Stop picks the next wip number from a list of refs. The list fails, and it takes a used one."""
    sid, p = r.session("cccc0011")
    sha = r.commit(p, {"b.txt": "first try\n"}, "first")
    assert r.submit(sid, "--gate-cmd", "false")["state"] == "bounced"
    r.git(p, "commit", "-q", "--amend", "-m", "second")
    before = r.reachable(sha)
    shim = r.shim('case "$*" in *"for-each-ref --format=%(refname) refs/heads/wip/"*"/") exit 128;; esac')
    env = {"ONELANE": "1", "ONELANE_MAIN": str(r.main), "ONELANE_SESSION_WT": str(p), "ONELANE_SESSION_ID": sid, **shim}
    r.ol("hook", "stop", cwd=p, env=env, stdin=json.dumps({"cwd": str(p)}))
    time.sleep(2)
    return before and not r.reachable(sha), f"bounced commit on a ref before={before}, after={r.reachable(sha)}"


@case
def commit_during_the_branch_delete_lost(r):
    """The branch gets one more commit after its landed check and before it is deleted."""
    sid, p = r.session("cccc0012")
    late = r.git(r.main, "commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "late")
    shim = r.shim(f'case "$*" in *"branch -D s/{sid}"* | *"update-ref"*"-d refs/heads/s/{sid}"*) $REAL -C {r.main} update-ref refs/heads/s/{sid} {late};; esac')
    v = r.ol("wt", "remove", "--session", sid, env=shim)
    return not r.reachable(late), f"remove ok={v['ok']}, branch deleted={v['branch_deleted']}, late commit on a ref={r.reachable(late)}"


# ---------------------------------------------------------------- something is stuck

@case
def killed_merge_blocks_later_lands(r):
    """The lander and its git merge are both killed while git writes the main checkout."""
    (r.main / ".git" / "info").mkdir(exist_ok=True)
    (r.main / ".git" / "info" / "attributes").write_text("z.txt filter=slow\n")
    r.git(r.main, "config", "filter.slow.smudge", "sleep 5; cat")
    sid, p = r.session("dddd0006")
    r.commit(p, {"m.txt": "m\n", "z.txt": "z\n"}, "two files")
    one = r.popen("lander", "submit", "--session", sid, "--ref", f"s/{sid}")
    end = time.time() + 20
    while not (r.main / "m.txt").exists() and time.time() < end:
        time.sleep(0.02)
    assert (r.main / "m.txt").exists(), "git merge never wrote m.txt"
    kids = [int(x) for x in subprocess.run(["pgrep", "-P", str(one.pid)], capture_output=True, text=True).stdout.split()]
    assert kids, "the merge had already ended"
    for pid in [one.pid, *kids]:
        os.kill(pid, 9)
    one.wait()
    assert r.trunk("m.txt") is None, "the merge had already moved trunk"
    sid2, p2 = r.session("dddd0007")
    r.commit(p2, {"other.txt": "o\n"}, "unrelated")
    v = r.submit(sid2, "--wait", "--timeout", "20", "--max-tries", "3", "--retry-base", "0.3")
    left = (r.main / ".git" / "index.lock").exists()
    return v["state"] != "landed", f"another session's land: {v['state']} ({v.get('reason')}), index.lock left={left}"


@case
def reused_daemon_pid_stops_the_queue(r):
    """daemon.json survives a killed daemon, and its pid now belongs to another program."""
    other = subprocess.Popen(["sleep", "60"])
    try:
        (r.state / "daemon.json").write_text(json.dumps({"pid": other.pid, "started": 0}))
        sid, p = r.session("dddd0001")
        r.commit(p, {"b.txt": "b\n"}, "b")
        v = r.submit(sid, "--wait", "--timeout", "6")
        return v["state"] == "queued", f"{v['state']} after 6 s with the lock free and no daemon running"
    finally:
        other.kill()
        other.wait()


@case
def gate_background_process_holds_the_queue(r):
    """The gate command ends at once but leaves a process holding its output open."""
    sid, p = r.session("dddd0002")
    r.commit(p, {"b.txt": "b\n"}, "b")
    t = time.time()
    r.land(sid, env={"ONELANE_GATE_CMD": "sleep 12 & exit 0"})
    took = time.time() - t
    return took > 11, f"a gate that exits at once held the lander for {took:.1f} s, as long as its background process lived"


@case
def merge_outlives_its_lander(r):
    """The lander is killed while git merge runs. The lock is free and a second lander starts."""
    sid, p = r.session("dddd0003")
    r.commit(p, {"b.txt": "b\n"}, "b")
    env = r.shim('''case "$*" in *"merge --ff-only"*)
  if [ ! -f $D/first ]; then touch $D/first; sleep 4; $REAL "$@"; echo "first $?" >> $D/log; exit 0; fi
  echo "second starts" >> $D/log;; esac''')
    one = r.popen("lander", "submit", "--session", sid, "--ref", f"s/{sid}", env=env)
    while not (r.dir / "first").exists():
        time.sleep(0.05)
    one.kill()
    one.wait()
    r.ol("lander", "run", "--once", env=env)
    time.sleep(4.5)
    log = (r.dir / "log").read_text().split("\n")
    return log[0] == "second starts" and log[1].startswith("first"), f"order of events: {[l for l in log if l]}"


@case
def long_merge_is_ignored(r):
    """As above, and that merge has been running for more than five minutes."""
    sid, p = r.session("dddd0008")
    r.commit(p, {"b.txt": "b\n"}, "b")
    env = r.shim('''case "$*" in *"merge --ff-only"*)
  if [ ! -f $D/first ]; then touch $D/first; sleep 36; $REAL "$@"; echo "first $?" >> $D/log; exit 0; fi
  echo "second starts" >> $D/log;; esac''')
    one = r.popen("lander", "submit", "--session", sid, "--ref", f"s/{sid}", env=env)
    while not (r.dir / "first").exists():
        time.sleep(0.05)
    time.sleep(0.5)  # for the mark to name the process
    one.kill()
    one.wait()
    mark = r.state / "merge.json"
    if mark.exists():
        m = json.loads(mark.read_text())
        mark.write_text(json.dumps({**m, "started": m["started"] - 400}))
    r.ol("lander", "run", "--once", env=env)
    e = r.entries(sid)[0]
    time.sleep(7)
    log = (r.dir / "log").read_text().split("\n") if (r.dir / "log").exists() else [""]
    return log[0] == "second starts", f"first in the log: {log[0]!r}, the entry meanwhile: {e['state']} ({e.get('reason')})"


@case
def landed_worktree_never_removed(r):
    """Trunk changed near the edit, so the replayed patch has other context and another patch id."""
    body = [f"line {i}\n" for i in range(12)]
    r.commit(r.main, {"c.txt": "".join(body)}, "c")
    sid, p = r.session("dddd0004")
    mine, theirs = body[:], body[:]
    mine[5], theirs[3] = "mine\n", "theirs\n"
    r.commit(p, {"c.txt": "".join(mine)}, "mine")
    r.commit(r.main, {"c.txt": "".join(theirs)}, "theirs")
    assert r.land(sid)["state"] == "landed"
    v = r.ol("wt", "remove", "--session", sid)
    for _ in range(3):
        # no launcher pid was recorded for this worktree, so the sweep needs --idle-hours
        r.ol("wt", "sweep", "--submit-unlanded", "--idle-hours", "0", env={"ONELANE_ACTIVE_HOURS": "0"})
    n = len(r.entries(sid))
    return v["ok"] is False and p.exists() and n > 2, f"remove says {v.get('reason')!r}; {n} entries after 3 sweeps, worktree still there={p.exists()}"


@case
def empty_entry_file_slows_everything(r):
    """A submit that died right after creating its entry file leaves an empty one for good."""
    sid, p = r.session("dddd0005")
    d = r.state / "entries" / "gone0001"
    d.mkdir(parents=True)
    t = time.time(); r.ol("lander", "run", "--once"); base = time.time() - t
    (d / "1.json").write_text("")
    os.utime(d / "1.json", (t - 60, t - 60))  # left a minute ago
    t = time.time(); r.ol("lander", "run", "--once"); slow = time.time() - t
    return slow - base > 0.8 and (d / "1.json").exists(), f"each read of the queue takes {slow - base:.1f} s longer, and the file stays"


# The cases that differ, by version.
RECORDED = {
    "0.7.1": {
        "edit_after_the_check_deleted", "upgrade_undoes_a_revert", "killed_merge_blocks_later_lands",
    },
    "0.7.0": {
        "edit_after_the_check_deleted", "upgrade_undoes_a_revert", "overtaken_entry_false_bounce",
        "older_land_hides_a_bounce", "failed_listing_overwrites_a_wip_ref", "killed_merge_blocks_later_lands",
        "long_merge_is_ignored", "commit_during_the_branch_delete_lost", "gate_of_one_submission_bounces_another",
        "gate_added_to_a_queued_commit_skipped",
    },
    # These two came later. 0.4.0 refused to remove the amended worktree, and its patch comparison
    # took the reverted commit for landed.
    "0.4.0": {f.__name__ for f in CASES} - {"amend_after_landing_reported_landed", "upgrade_undoes_a_revert"},
}


def one(binary, f):
    r = Repo(binary, f.__name__)
    try:
        return f(r)
    except Exception as ex:  # a case that could not run proves nothing
        return None, f"{type(ex).__name__}: {ex}"
    finally:
        r.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary")
    ap.add_argument("--only", nargs="*")
    ap.add_argument("--as", dest="version", default="0.7.1", choices=RECORDED)
    a = ap.parse_args()
    binary = str(pathlib.Path(a.binary).resolve())
    cases = [f for f in CASES if not a.only or f.__name__ in a.only]
    differs = news = errors = 0
    with ThreadPoolExecutor(4) as pool:  # the cases mostly wait
        for f, (bad, detail) in zip(cases, pool.map(lambda f: one(binary, f), cases)):
            word = {True: "DIFFERS", False: "matches", None: "ERROR"}[bad]
            new = bad is not None and bad != (f.__name__ in RECORDED[a.version])
            differs, news, errors = differs + bool(bad), news + new, errors + (bad is None)
            print(f"{word:8} {f.__name__:40} {detail}{'  <- not as recorded' if new else ''}", flush=True)
    print(f"{differs} differ, {len(cases) - differs - errors} match the model, {errors} could not run, {news} not as recorded")
    return 1 if errors or news else 0


if __name__ == "__main__":
    sys.exit(main())
