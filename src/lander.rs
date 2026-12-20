//! The lander: the one serialized process that moves trunk.
//!
//! Sessions work in their own worktree and submit commits here. A land replays the
//! commits onto trunk with `git merge-tree` (no checkout), runs the gates, and then
//! advances the main checkout with `git merge --ff-only`. That moves the branch and
//! the main working tree together. `merge --ff-only` is also the compare-and-swap:
//! if someone committed in the main checkout meanwhile, the lander recomputes.
//!
//! State lives under the common git dir, in `<main>/.git/onelane/`:
//! `entries/<sid>/<n>.json`, `bounces/<sid>.json`, `lander.lock`, `STOP`,
//! `daemon.json`, `timings.jsonl`.
//!
//! The lander never pushes.

use crate::config::Cfg;
use crate::events::{emit, Event};
use crate::rules::{self, Answer, From, Turn};
use crate::secrets;
use crate::util::*;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::Write;

const MAX_CAS_TRIES: usize = 3;

/// Turn a branch that holds a merge commit into one plain commit with the same files. The reset goes
/// to the trunk commit that was merged, so a trunk that moves in between is never undone.
pub const FLATTEN: &str = "git merge {trunk} && git reset --soft \"$(git merge-base HEAD {trunk})\" && git commit";
/// Put the files a session has now into one commit on top of `{landed}`, its landed commit. What it
/// changed or took out since then is in that commit, and nobody else's work is touched.
pub const RESTATE: &str = "git reset --soft {landed} && git commit";

/// The session id of a worktree that Claude Code made for a subagent, from the name of its branch.
pub fn nested_sid(branch: &str) -> String {
    format!("sa{}", &sha1_hex(branch)[..8])
}

/// How `replay` marks a commit it cannot replay. A file name never starts this way in its list.
const NOT_LINEAR: &str = "(commit ";

pub fn s(e: &Value, k: &str) -> String {
    e.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

fn f(e: &Value, k: &str) -> f64 {
    e.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0)
}

fn u(e: &Value, k: &str) -> u64 {
    e.get(k).and_then(|v| v.as_u64()).unwrap_or(0)
}

/// The gate commands an entry was submitted with.
fn gates_of(e: &Value) -> Vec<String> {
    let list = e.get("gate_cmds").and_then(|v| v.as_array());
    list.into_iter().flatten().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn is_terminal(e: &Value) -> bool {
    let st = s(e, "state");
    st == "landed" || st == "bounced"
}

pub struct Lander<'a> {
    pub c: &'a Cfg,
    pub state: String,
    pub entries_dir: String,
    pub bounce_dir: String,
}

impl<'a> Lander<'a> {
    pub fn new(c: &'a Cfg) -> Lander<'a> {
        let state = c.state_dir();
        let entries_dir = pj(&state, "entries");
        let bounce_dir = pj(&state, "bounces");
        let _ = std::fs::create_dir_all(&entries_dir);
        Lander { c, state, entries_dir, bounce_dir }
    }

    // --- git -----------------------------------------------------------------
    fn g(&self, args: &[&str]) -> Out {
        git(args, &G { git_dir: Some(&self.c.common), ..Default::default() })
    }

    fn go(&self, args: &[&str]) -> Res<String> {
        let o = self.g(args);
        if o.ok() {
            Ok(o.text())
        } else {
            Err(format!("git {} -> {}: {}", args.join(" "), o.code, o.err()))
        }
    }

    pub fn rev(&self, r: &str) -> Option<String> {
        let o = self.g(&["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")]);
        if o.ok() {
            Some(o.text())
        } else {
            None
        }
    }

    fn is_ancestor(&self, a: &str, b: &str) -> bool {
        self.holds(b, a) == Answer::Yes
    }

    /// Does the history of `of` hold `commit`?
    fn holds(&self, of: &str, commit: &str) -> Answer {
        match self.g(&["merge-base", "--is-ancestor", commit, of]).code {
            0 => Answer::Yes,
            1 => Answer::No,
            _ => Answer::Unknown,
        }
    }

    /// Does git still have this commit?
    fn exists(&self, commit: &str) -> Answer {
        match self.g(&["cat-file", "-e", commit]).code {
            0 => Answer::Yes,
            1 => Answer::No,
            _ => Answer::Unknown,
        }
    }

    fn changed(&self, a: &str, b: &str) -> Res<Vec<String>> {
        let t = self.go(&["-c", "core.quotepath=false", "diff", "--name-only", "--no-renames", a, b])?;
        Ok(t.lines().filter(|l| !l.is_empty()).map(|l| l.to_string()).collect())
    }

    // --- flags -----------------------------------------------------------------
    pub fn stopped(&self) -> bool {
        std::path::Path::new(&pj(&self.state, "STOP")).exists()
    }

    fn lock_path(&self) -> String {
        pj(&self.state, "lander.lock")
    }

    /// Did a merge that a dead lander started end? Two at once would leave the main checkout with files
    /// of both. Waits up to 30 seconds. The caller holds the lander lock, so the mark is not its own.
    fn merge_ended(&self) -> Res<()> {
        let t0 = now();
        loop {
            let mark = read_json(&self.merge_mark());
            // Pid 0: the lander died while it started git, and nobody knows the number.
            let (pid, born, age) = mark.as_ref().map_or((0, String::new(), 0.0), |m| (u(m, "pid") as u32, s(m, "born"), now() - f(m, "started")));
            let running = same_process(pid, &born);
            if rules::may_merge(mark.is_some(), running, age > 300.0) {
                return Ok(());
            }
            if now() - t0 > 30.0 {
                return Err(if running == Answer::Yes {
                    format!("a git merge that an earlier lander started still runs in the main checkout, as process {pid}. Nothing lands until it ends")
                } else {
                    "an earlier lander died while its git merge ran, and that merge may still run. Landing goes on when it has ended, or after five minutes".to_string()
                });
            }
            sleep(0.1);
        }
    }

    fn merge_mark(&self) -> String {
        pj(&self.state, "merge.json")
    }

    fn daemon_alive(&self) -> bool {
        match read_json(&pj(&self.state, "daemon.json")) {
            Some(d) => pid_alive(u(&d, "pid") as u32),
            None => false,
        }
    }

    // --- entries ---------------------------------------------------------------
    fn entry_path(&self, sid: &str, n: u64) -> String {
        pj(&pj(&self.entries_dir, sid), &format!("{n}.json"))
    }

    fn save(&self, e: &Value) -> Res<()> {
        write_json_atomic(&self.entry_path(&s(e, "session"), u(e, "n")), e)
    }

    /// An entry file that stays empty is left by a submit that died. Reading it again would not help.
    fn read_entry(&self, sid: &str, n: u64) -> Option<Value> {
        let p = self.entry_path(sid, n);
        let empty = std::fs::metadata(&p).map_or(false, |m| m.len() == 0);
        if empty && mtime(&p).map_or(false, |t| now() - t > 5.0) {
            return None;
        }
        read_json(&p).filter(|v| v.is_object())
    }

    fn load(&self, entry_id: &str) -> Option<Value> {
        let (sid, n) = entry_id.rsplit_once('/')?;
        let n: u64 = n.parse().ok()?;
        self.read_entry(sid, n)
    }

    fn entry_numbers(&self, sid: &str) -> Vec<u64> {
        list_dir_names(&pj(&self.entries_dir, sid))
            .iter()
            .filter_map(|nm| nm.strip_suffix(".json").and_then(|stem| stem.parse::<u64>().ok()))
            .collect()
    }

    pub fn entries(&self, sid: Option<&str>) -> Vec<Value> {
        let sids: Vec<String> = match sid {
            Some(x) => vec![x.to_string()],
            None => list_dir_names(&self.entries_dir),
        };
        let mut out = Vec::new();
        for sd in sids {
            for n in self.entry_numbers(&sd) {
                out.extend(self.read_entry(&sd, n));
            }
        }
        out.sort_by_key(|e| (u(e, "seq"), u(e, "n")));
        out
    }

    fn create_entry(&self, sid: &str, head: &str, rf: Option<&str>) -> Res<Value> {
        let d = pj(&self.entries_dir, sid);
        std::fs::create_dir_all(&d).map_err(es)?;
        let mut n = self.entry_numbers(sid).into_iter().max().unwrap_or(0) + 1;
        let named = rf.map_or(false, |r| r.starts_with("wip/"));
        loop {
            // The hooks number their wip refs too. One that holds another commit is left alone,
            // because it can be the only name that commit has.
            if !named {
                let name = format!("refs/heads/wip/{sid}/{n}");
                let o = self.g(&["show-ref", "--verify", "--hash", &name]);
                let taken = match (o.ok(), o.text() == head) {
                    (true, true) => Answer::No,
                    (true, false) => Answer::Yes,
                    // git fails the same way for a missing name and for a broken one. Only a missing one is free.
                    _ => match self.g(&["for-each-ref", "--format=%(refname)", &name]) {
                        l if l.ok() && l.text().is_empty() && l.err().is_empty() => Answer::No,
                        _ => Answer::Unknown,
                    },
                };
                if taken == Answer::Unknown {
                    return Err(format!("git could not say what {name} holds"));
                }
                if !crate::rules::may_take_ref(taken) {
                    n += 1;
                    continue;
                }
            }
            match std::fs::OpenOptions::new().write(true).create_new(true).open(self.entry_path(sid, n)) {
                Ok(mut f) => {
                    // Not queued until its wip ref exists.
                    let _ = f.write_all(json!({"entry_id": format!("{sid}/{n}"), "session": sid, "n": n, "head": head, "state": "preparing"}).to_string().as_bytes());
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
                Err(e) => return Err(e.to_string()),
            }
        }
        let wip = match rf {
            Some(r) if r.starts_with("wip/") => r.to_string(),
            _ => format!("wip/{sid}/{n}"),
        };
        let full = format!("refs/heads/{wip}");
        if self.rev(&full).as_deref() != Some(head) {
            let o = self.g(&["update-ref", "-m", &format!("onelane submit {sid}/{n}"), &full, head, ""]); // "": only when there is no such ref
            if !o.ok() {
                let _ = std::fs::remove_file(self.entry_path(sid, n));
                return Err(format!("update-ref {full}: {}", o.err()));
            }
        }
        let branch = rf.filter(|r| !r.starts_with("wip/") && self.rev(&format!("refs/heads/{r}")).is_some());
        let e = json!({
            "entry_id": format!("{sid}/{n}"), "session": sid, "n": n, "ref": wip, "head": head, "branch": branch,
            "gate_cmds": self.c.given_gates,
            "seq": now_ns(), "t_submit": now(), "state": "queued", "tries": 0, "next_try_at": 0.0,
        });
        self.save(&e)?;
        Ok(e)
    }

    // --- submit ------------------------------------------------------------------
    pub fn submit(&self, sid: &str, rf: Option<&str>, cwd: Option<&str>, wait: bool, timeout: f64, lock_wait: f64) -> Value {
        let t0 = now();
        let fail = |reason: &str, detail: String| json!({"ok": false, "state": "bounced", "entry_id": null, "reason": reason, "detail": detail});
        let sid = match sanitize_sid(sid) {
            Ok(x) => x,
            Err(e) => return fail("bad_session", e),
        };
        let head = match rf {
            Some(r) => match self.rev(&format!("refs/heads/{r}")).or_else(|| self.rev(r)) {
                Some(h) => h,
                None => return fail("ref_not_found", format!("no commit for ref {r:?}")),
            },
            None => {
                let o = git_in(cwd.unwrap_or("."), &["rev-parse", "HEAD"]);
                if !o.ok() {
                    return fail("ref_not_found", o.err());
                }
                o.text()
            }
        };
        for e in self.entries(Some(&sid)) {
            // idempotent: the same head is already queued, with the same gates
            if s(&e, "state") == "queued" && s(&e, "head") == head && gates_of(&e) == self.c.given_gates {
                return self.finish_submit(e, wait, timeout, lock_wait, t0);
            }
        }
        let e = match self.create_entry(&sid, &head, rf) {
            Ok(x) => x,
            Err(err) => return fail("internal", err),
        };
        self.event("git.submit", &e, now() - t0, &head, None, None, json!({"entry_id": e["entry_id"], "ref": e["ref"]}));
        if let Some(trunk) = self.rev(&self.c.trunk_ref()) {
            if self.is_ancestor(&head, &trunk) {
                let (_, saved) = self.terminal(&e, "landed", json!({"sha": trunk, "files": [], "note": "already on trunk"}));
                if rules::may_drop_wip(Answer::Yes, saved) {
                    self.del_wip(&e);
                }
            }
        }
        self.finish_submit(e, wait, timeout, lock_wait, t0)
    }

    #[allow(clippy::too_many_arguments)]
    fn event(&self, verb: &str, e: &Value, elapsed_s: f64, subject: &str, files: Option<usize>, error_kind: Option<&str>, extra: Value) {
        emit(self.c, Event { verb, ok: error_kind.is_none(), elapsed_s, session: &s(e, "session"), subject, files, error_kind, extra });
    }

    fn finish_submit(&self, e: Value, wait: bool, timeout: f64, lock_wait: f64, t0: f64) -> Value {
        let eid = s(&e, "entry_id");
        let deadline = t0 + if wait { timeout } else { lock_wait };
        loop {
            let mut cur = self.load(&eid).unwrap_or_else(|| e.clone());
            if is_terminal(&cur) {
                break;
            }
            if !self.stopped() {
                // A running daemon holds the lock. When nobody does, drain the queue here. The pid in
                // daemon.json alone proves nothing: the daemon may be dead and its number reused.
                if let Some(lk) = Lock::acquire(&self.lock_path()) {
                    self.drain_once();
                    drop(lk);
                    cur = self.load(&eid).unwrap_or_else(|| e.clone());
                    if is_terminal(&cur) || !wait {
                        break;
                    }
                } else if !wait && self.daemon_alive() {
                    break;
                }
            } else if !wait {
                break;
            }
            if now() >= deadline {
                break;
            }
            let nxt = f(&cur, "next_try_at");
            sleep(if wait { (nxt - now()).max(0.05).min(0.25) } else { 0.1 });
        }
        Self::public(&self.load(&eid).unwrap_or(e))
    }

    pub fn public(e: &Value) -> Value {
        let st = s(e, "state");
        let mut o = serde_json::Map::new();
        o.insert("ok".to_string(), json!(st != "bounced"));
        for k in ["state", "entry_id", "ref", "head"] {
            o.insert(k.to_string(), e.get(k).cloned().unwrap_or(Value::Null));
        }
        for k in ["files", "reason", "detail", "sha", "fix", "bounce_file", "tries", "note", "next_try_at"] {
            if let Some(v) = e.get(k) {
                let empty = v.is_null() || v.as_str() == Some("") || v.as_array().map(|a| a.is_empty()).unwrap_or(false);
                if !empty || k == "files" {
                    o.insert(k.to_string(), v.clone());
                }
            }
        }
        if st != "queued" {
            o.remove("next_try_at");
        }
        Value::Object(o)
    }

    // --- drain ---------------------------------------------------------------------
    /// Land everything eligible right now. The caller holds the lock. Deferred entries stay queued.
    pub fn drain_once(&self) -> Vec<Value> {
        let mut done: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        while !self.stopped() {
            let t = now();
            let todo: Vec<Value> = self
                .entries(None)
                .into_iter()
                .filter(|e| s(e, "state") == "queued" && f(e, "next_try_at") <= t && !seen.contains(&s(e, "entry_id")))
                .collect();
            if todo.is_empty() {
                break;
            }
            let group: Vec<Value> = todo.into_iter().take(self.c.batch.max(1)).collect();
            for e in &group {
                seen.insert(s(e, "entry_id"));
            }
            // The entries stay queued, and this does not count as a try.
            let hold = |reason: &str, detail: String| -> Vec<Value> {
                group.iter().map(|e| {
                    let mut cur = self.load(&s(e, "entry_id")).unwrap_or_else(|| e.clone());
                    cur["reason"] = json!(reason);
                    cur["detail"] = json!(detail);
                    let _ = self.save(&cur);
                    cur
                }).collect()
            };
            // The file can break while a lander runs, and then its gates are not known any more.
            if let Err(why) = crate::config::settings(&self.c.main) {
                done.extend(hold("settings_broken", why));
                break;
            }
            if let Err(why) = self.merge_ended() {
                done.extend(hold("main_busy", why));
                break;
            }
            // Another program may move the same trunk. Its lock is held from reading trunk to the
            // refresh of the main checkout, and no longer, so it gets its turn between two lands.
            let shared = match self.c.extra_lock.as_deref().map(|p| Lock::wait_open(p, 2.0)) {
                None => Ok(None),
                Some(Ok(None)) => {
                    // Its turn.
                    done.extend(hold("waiting_for_lock", format!("another program holds {}", self.c.extra_lock.as_deref().unwrap_or(""))));
                    break;
                }
                Some(r) => r,
            };
            match shared.and_then(|_held| self.land_group(group.clone())) {
                Ok(mut r) => done.append(&mut r),
                Err(ex) => {
                    // A lander fault is never the session's fault: defer, do not bounce.
                    for e in &group {
                        let cur = self.load(&s(e, "entry_id")).unwrap_or_else(|| e.clone());
                        if s(&cur, "state") == "queued" {
                            done.push(self.defer(&cur, "internal", Vec::new(), &ex));
                        } else {
                            done.push(cur);
                        }
                    }
                }
            }
        }
        done
    }

    pub fn run(&self, once: bool) -> i32 {
        let lk = match Lock::acquire(&self.lock_path()) {
            Some(l) => l,
            None => {
                println!("{}", json!({"ok": false, "reason": "another lander holds the lock"}));
                return 2;
            }
        };
        let dpath = pj(&self.state, "daemon.json");
        if !once {
            let _ = write_json_atomic(&dpath, &json!({"pid": std::process::id(), "started": now()}));
        }
        loop {
            if self.stopped() {
                break;
            }
            for e in self.drain_once() {
                println!("{}", Self::public(&e));
            }
            if once {
                break;
            }
            sleep(0.25);
        }
        if !once {
            let _ = std::fs::remove_file(&dpath);
        }
        drop(lk);
        0
    }

    // --- replay ----------------------------------------------------------------------
    /// Cherry-pick base..head onto `onto`, one commit at a time, with merge-tree.
    /// Returns (None, files) on a textual conflict.
    fn replay(&self, onto: &str, base: &str, head: &str) -> Res<(Option<String>, Vec<String>)> {
        let commits = self.go(&["rev-list", "--reverse", "--topo-order", &format!("{base}..{head}")])?;
        let mut tip = onto.to_string();
        for c in commits.split_whitespace() {
            let o = self.g(&["show", "-s", "--date=raw", "--format=%an%x00%ae%x00%ad%x00%P", c]);
            if !o.ok() {
                return Err(o.err());
            }
            let raw = o.raw();
            let raw = raw.trim_end_matches(['\n', '\r']);
            let parts: Vec<&str> = raw.split('\0').collect();
            if parts.len() < 4 {
                return Err(format!("could not read commit {c}"));
            }
            let ps: Vec<&str> = parts[3].split_whitespace().collect();
            if ps.len() != 1 {
                let short = head_chars(c, 8);
                return Ok((None, vec![format!("{NOT_LINEAR}{short} is a merge or a root commit: flatten the branch into plain commits and resubmit)")]));
            }
            let msg = self.g(&["log", "-1", "--format=%B", c]).stdout;
            let mb = format!("--merge-base={}", ps[0]);
            let p = self.g(&["-c", "core.quotepath=false", "merge-tree", "--write-tree", "--name-only", "--no-messages", &mb, &tip, c]);
            let text = p.raw();
            let lines: Vec<&str> = text.lines().collect();
            if p.code == 1 {
                let mut files: Vec<String> = lines.iter().skip(1).filter(|l| !l.trim().is_empty()).map(|l| l.to_string()).collect();
                files.sort();
                files.dedup();
                return Ok((None, files));
            }
            if p.code != 0 {
                return Err(format!("merge-tree failed on {}: {}", head_chars(c, 8), p.err()));
            }
            let tree = lines.first().map(|l| l.trim().to_string()).unwrap_or_default();
            if tree == self.go(&["rev-parse", &format!("{tip}^{{tree}}")])? {
                continue; // already upstream
            }
            let env = vec![
                ("GIT_AUTHOR_NAME", parts[0].to_string()),
                ("GIT_AUTHOR_EMAIL", parts[1].to_string()),
                ("GIT_AUTHOR_DATE", parts[2].to_string()),
                ("GIT_COMMITTER_NAME", self.c.lander_name.clone()),
                ("GIT_COMMITTER_EMAIL", self.c.lander_email()),
            ];
            let o = git(
                &["commit-tree", &tree, "-p", &tip],
                &G { git_dir: Some(&self.c.common), env, input: Some(msg.as_slice()), ..Default::default() },
            );
            if !o.ok() {
                return Err(format!("commit-tree: {}", o.err()));
            }
            tip = o.text();
        }
        Ok((Some(tip), Vec::new()))
    }

    // --- gates -------------------------------------------------------------------------
    /// Conflict markers, then the credential check on added lines, then each gate command.
    /// `cmds`: the gate commands of the settings and of the submissions in the candidate.
    fn run_gates(&self, base: &str, cand: &str, cmds: &[String]) -> Res<(bool, String)> {
        let listed = self.go(&["-c", "core.quotepath=false", "diff", "--name-only", "--no-renames", "--diff-filter=d", base, cand])?;
        let changed: Vec<String> = listed.lines().filter(|l| !l.is_empty()).map(|l| l.to_string()).collect();

        let mut hits: Vec<String> = Vec::new();
        for file in &changed {
            let o = self.g(&["cat-file", "-p", &format!("{cand}:{file}")]);
            if !o.ok() {
                // A submodule's commit is not in this repository. Anything else unreadable stops the land.
                let mode = self.go(&["ls-tree", cand, "--", file])?;
                if mode.starts_with("160000 ") {
                    continue;
                }
                return Err(format!("could not read {file} from the candidate: {}", o.err()));
            }
            if o.stdout.iter().take(8192).any(|b| *b == 0) {
                continue;
            }
            for (i, line) in o.raw().lines().enumerate() {
                let marker = line.starts_with("<<<<<<< ")
                    || line.starts_with(">>>>>>> ")
                    || line.starts_with("||||||| ")
                    || line == "<<<<<<<"
                    || line == ">>>>>>>";
                if marker {
                    hits.push(format!("{}:{}: {}", file, i + 1, head_chars(line, 80)));
                }
            }
        }
        if !hits.is_empty() {
            hits.truncate(20);
            return Ok((false, format!("conflict markers:\n{}", hits.join("\n"))));
        }

        if self.c.secret_scan {
            let o = self.g(&["diff", "--unified=0", "--no-color", "--no-ext-diff", "--no-textconv", "--text", "--diff-filter=ACMR", base, cand]);
            if !o.ok() {
                return Err(format!("secret scan: git diff failed: {}", o.err())); // unread is not clean
            }
            for line in o.raw().lines() {
                if line.starts_with('+') && !line.starts_with("+++ ") {
                    if let Some(kind) = secrets::find(&line[1..]) {
                        return Ok((false, format!("secret scan: the added lines hold what looks like {kind}")));
                    }
                }
            }
        }

        if let Some(why) = self.sequence_clash(cand, &changed) {
            return Ok((false, why));
        }

        if cmds.is_empty() {
            return Ok((true, String::new()));
        }
        // The main checkout still holds the old trunk, so a test run there tests code that already
        // passed. Check the candidate out into its own worktree and run the gate commands there.
        let dir = if self.c.gate_on_candidate { self.gate_tree(cand)? } else { self.c.main.clone() };
        let list = changed.join("\n");
        let list_path = pj(&self.state, "changed-files.txt");
        std::fs::write(&list_path, format!("{list}\n")).map_err(es)?;
        // One variable holds 32,767 characters on Windows and 128 KB on Linux, and a longer one stops
        // the command from starting. This text is no file name, so a command that needs the list fails.
        let list = if list.len() > 30_000 { "(too many to list here: read the file at ONELANE_CHANGED_FILES_PATH)".to_string() } else { list };
        let mut why = String::new();
        let mut passed = 0;
        for cmd in cmds {
            let env = [
                ("ONELANE_GIT_DIR", self.c.common.clone()),
                ("ONELANE_MAIN", self.c.main.clone()),
                ("ONELANE_GATE_DIR", dir.clone()),
                ("ONELANE_BASE", base.to_string()),
                ("ONELANE_CANDIDATE", cand.to_string()),
                ("ONELANE_CHANGED_FILES", list.clone()),
                ("ONELANE_CHANGED_FILES_PATH", list_path.clone()),
            ];
            let (code, out) = shell(cmd, &env, &dir, 600.0);
            if code != 0 {
                why = format!("gate command `{cmd}` exit {code}: {}", tail_chars(&out, 2000));
                break;
            }
            passed += 1;
        }
        if self.c.gate_on_candidate {
            self.drop_gate_tree(&dir);
        }
        Ok((rules::gates_passed(cmds.len(), passed), why))
    }

    /// Two sessions that each add migration 0004 under different names merge with no conflict,
    /// and trunk ends up with two files numbered 0004. For each folder in `sequence_dirs`, refuse
    /// a candidate where a number this submission touched starts more than one file name.
    fn sequence_clash(&self, cand: &str, changed: &[String]) -> Option<String> {
        fn number(name: &str) -> &str {
            let end = name.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(name.len());
            &name[..end]
        }
        for dir in &self.c.sequence_dirs {
            let d = dir.trim_matches(|ch| ch == '/' || ch == '\\').replace('\\', "/");
            let ours: Vec<&str> = changed
                .iter()
                .filter_map(|f| f.strip_prefix(&format!("{d}/")))
                .filter(|rest| !rest.contains('/') && !number(rest).is_empty())
                .collect();
            if ours.is_empty() {
                continue;
            }
            let listed = self.g(&["-c", "core.quotepath=false", "ls-tree", "--name-only", &format!("{cand}:{d}")]);
            let names: Vec<String> = listed.raw().lines().filter(|l| !l.is_empty()).map(|l| l.to_string()).collect();
            let highest = names.iter().map(|n| number(n)).filter(|n| !n.is_empty()).max_by_key(|n| n.parse::<u64>().unwrap_or(0)).unwrap_or("0");
            for mine in &ours {
                let n = number(mine);
                let same: Vec<&String> = names.iter().filter(|x| number(x) == n).collect();
                if same.len() > 1 {
                    let width = n.len();
                    let next = highest.parse::<u64>().unwrap_or(0) + 1;
                    let shown: Vec<&str> = same.iter().map(|s| s.as_str()).collect();
                    return Some(format!(
                        "sequence number {n} in {d}/ is used by more than one file: {}. \
                         Another session landed its number first. Rename {mine} to start with {next:0width$}, \
                         the next free number, and update anything that refers to it.",
                        shown.join(", ")
                    ));
                }
            }
        }
        None
    }

    /// Where the candidate is checked out for the gate commands: beside the worktree root, so
    /// `wt list` and `wt sweep` never mistake it for a session.
    pub fn gate_dir(&self) -> String {
        format!("{}.gate", norm(&self.c.root).trim_end_matches(['/', '\\']))
    }

    /// Check `cand` out, detached, into a fresh gate worktree with the same dependency links a
    /// session gets. A leftover from a crashed land is removed first.
    fn gate_tree(&self, cand: &str) -> Res<String> {
        // On Windows a process that an earlier gate left behind holds its folder, so there can be a few.
        let free = (1..10)
            .map(|n| if n == 1 { self.gate_dir() } else { format!("{}{n}", self.gate_dir()) })
            .filter(|d| {
                self.drop_gate_tree(d);
                std::fs::symlink_metadata(d).is_err()
            })
            .collect::<Vec<_>>();
        let dir = free.first().cloned().ok_or_else(|| {
            format!("the gate worktrees at {} are left from earlier lands and could not be removed", self.gate_dir())
        })?;
        let main = &self.c.main;
        let admin = crate::wt::admin_lock(self.c)?;
        git_must(main, &["worktree", "add", "-q", "--no-checkout", "--detach", &dir, cand])?;
        // Per-worktree settings before anything reads the tree, as for a session.
        let _ = git_in(&dir, &["config", "--worktree", "core.fsmonitor", "false"]);
        let _ = git_in(&dir, &["config", "--worktree", "core.longpaths", "true"]);
        drop(admin);
        let filled = git_must(&dir, &["reset", "-q", "--hard", cand]).and_then(|_| crate::wt::link_shared(self.c, &dir, false));
        if let Err(e) = filled {
            self.drop_gate_tree(&dir);
            return Err(format!("could not check out the candidate for the gates: {e}"));
        }
        crate::wt::copy_in(self.c, &dir);
        Ok(dir)
    }

    /// Remove the gate worktree. Links go first, so the delete never reaches into the main
    /// checkout's node_modules or .venv. If a link will not unlink, nothing is deleted.
    fn drop_gate_tree(&self, dir: &str) {
        if std::fs::symlink_metadata(dir).is_ok() {
            for link in crate::wt::find_dir_links(dir) {
                if crate::wt::unlink_dir_link(&link).is_err() {
                    return;
                }
            }
            let admin = crate::wt::admin_lock(self.c).ok();
            let _ = git_in(&self.c.main, &["worktree", "remove", "--force", dir]);
            if std::path::Path::new(dir).is_dir() && crate::wt::find_dir_links(dir).is_empty() {
                let _ = std::fs::remove_dir_all(dir);
            }
            let _ = git_in(&self.c.main, &["worktree", "prune"]);
            drop(admin);
        }
    }

    // --- advance the main checkout -------------------------------------------------------
    /// Returns (kind, files, detail). kind: ok | moved | dirty_overlap | busy | not_on_trunk.
    fn advance_main(&self, old: &str, new: &str) -> (&'static str, Vec<String>, String) {
        let head_ref = git_in(&self.c.main, &["symbolic-ref", "-q", "HEAD"]).text();
        if head_ref != self.c.trunk_ref() {
            let shown = if head_ref.is_empty() { "detached".to_string() } else { head_ref };
            return ("not_on_trunk", Vec::new(), format!("main checkout HEAD is {shown}, not {}", self.c.trunk));
        }
        if self.rev(&self.c.trunk_ref()).as_deref() != Some(old) {
            return ("moved", Vec::new(), String::new());
        }
        // LC_ALL=C keeps git's messages in English, because the refusal is read below.
        // The merge can outlive this process, so leave a mark for the next lander.
        let mark = |pid: u32| {
            let _ = write_json_atomic(&self.merge_mark(), &json!({"pid": pid, "born": process_born(pid), "started": now()}));
        };
        mark(0);
        let p = git(
            &["merge", "--ff-only", "--no-autostash", "--no-stat", "-q", new],
            &G { cwd: Some(&self.c.main), env: vec![("LC_ALL", "C".to_string())], started: Some(&mark), ..Default::default() },
        );
        let _ = std::fs::remove_file(self.merge_mark());
        let err = p.both();
        // git moves trunk last, so trunk says whether it landed, whatever git said about itself.
        if self.is_ancestor(new, &self.c.trunk_ref()) {
            return ("ok", Vec::new(), String::new());
        }
        if err.contains("would be overwritten") {
            let mut files: Vec<String> = Vec::new();
            let mut grab = false;
            for line in err.lines() {
                if line.contains("would be overwritten") {
                    grab = true;
                    continue;
                }
                if grab {
                    if (line.starts_with('\t') || line.starts_with("  ")) && !line.trim().is_empty() {
                        files.push(line.trim().to_string());
                    } else if !line.trim().is_empty() {
                        grab = false;
                    }
                }
            }
            files.sort();
            files.dedup();
            return ("dirty_overlap", files, tail_chars(err.trim(), 1500));
        }
        let low = err.to_lowercase();
        if low.contains("not possible to fast-forward") || low.contains("non-fast-forward") || low.contains("diverging") {
            return ("moved", Vec::new(), err.trim().to_string());
        }
        let detail = tail_chars(err.trim(), 1500);
        ("busy", Vec::new(), if detail.is_empty() { format!("merge exit {}", p.code) } else { detail })
    }

    // --- land ------------------------------------------------------------------------------
    /// The newest commit of `head` that trunk holds under another id, or None when there is none.
    fn newest_landed(&self, tip: &str, head: &str) -> Res<Option<String>> {
        let listed = self.go(&["rev-list", "--topo-order", &format!("{tip}..{head}")])?;
        let mine: Vec<&str> = listed.lines().collect();
        let answers: Vec<Answer> = mine.iter().map(|x| crate::wt::recorded(self.c, x)).collect();
        match rules::replay_from(&answers) {
            From::After(i) => Ok(Some(mine[i].to_string())),
            From::Branch => Ok(None),
            From::Unclear => Err("git could not say which of the session's commits have landed".to_string()),
        }
    }

    /// Has a newer submission of the same session landed, written down as landed or not?
    fn newer_landed(&self, e: &Value) -> Answer {
        let mut answer = Answer::No;
        for x in self.entries(Some(&s(e, "session"))).iter().filter(|x| u(x, "n") > u(e, "n")) {
            if s(x, "state") == "landed" {
                return Answer::Yes;
            }
            match crate::wt::landed_commit(self.c, &s(x, "head")) {
                Answer::Yes => return Answer::Yes,
                // Its commit is gone, so it never landed.
                Answer::Unknown if self.g(&["cat-file", "-e", &s(x, "head")]).code != 1 => answer = Answer::Unknown,
                _ => {}
            }
        }
        answer
    }

    /// Has the commit of this entry landed, by itself or in a newer submission of the same session?
    fn landed_anyhow(&self, e: &Value) -> Answer {
        let head = s(e, "head");
        let exists = self.exists(&head);
        let alone = match (crate::wt::recorded(self.c, &head), exists) {
            (Answer::Yes, _) => Answer::Yes,
            (r, Answer::No) => r, // trunk can't hold a commit that is gone
            _ => crate::wt::landed_commit(self.c, &head),
        };
        let mut carried = Answer::No;
        if alone != Answer::Yes && exists != Answer::No {
            for x in self.entries(Some(&s(e, "session"))).iter().filter(|x| u(x, "n") > u(e, "n")) {
                let newer = s(x, "head");
                if self.exists(&newer) == Answer::No {
                    continue; // and git can never say what it held
                }
                match rules::carried(self.holds(&newer, &head), crate::wt::landed_commit(self.c, &newer)) {
                    Answer::Yes => {
                        carried = Answer::Yes;
                        break;
                    }
                    Answer::Unknown => carried = Answer::Unknown,
                    Answer::No => {}
                }
            }
        }
        rules::landed_in(alone, carried)
    }

    /// The newest commit that landed from this branch before `seq`, when `head` does not hold it any
    /// more: Yes and the commit. `sids`: the sessions that may have submitted the branch.
    fn gone(&self, sids: &[String], branch: &str, seq: u64, head: &str) -> (Answer, String) {
        let mut mine: Vec<Value> = sids.iter().flat_map(|x| self.entries(Some(x))).filter(|x| u(x, "seq") < seq).collect();
        mine.sort_by_key(|x| u(x, "seq"));
        for x in mine.iter().rev() {
            let (was, at) = (s(x, "branch"), s(x, "head"));
            if !was.is_empty() && !branch.is_empty() && was != branch {
                continue; // a session may submit several branches, and they need not hold each other
            }
            if s(x, "state") != "landed" {
                match crate::wt::landed_commit(self.c, &at) {
                    Answer::Yes => {}
                    Answer::Unknown if self.g(&["cat-file", "-e", &at]).code != 1 => return (Answer::Unknown, at),
                    _ => continue,
                }
            }
            let record = std::fs::read_to_string(crate::wt::landed_record(self.c, &at)).unwrap_or_default();
            let carriers = [at.clone(), s(x, "sha")].into_iter().chain(record.lines().map(|l| l.trim().to_string()));
            if !carriers.filter(|k| !k.is_empty()).any(|k| self.is_ancestor(&k, head)) {
                return (Answer::Yes, at);
            }
            // A commit that was on trunk when it was submitted can be older than the last real land.
            if s(x, "note") != "already on trunk" {
                return (Answer::No, at);
            }
        }
        (Answer::No, String::new())
    }

    /// Would `new`, which is trunk with this entry, hold everything the session changed since `landed`?
    /// Those changes are merged onto trunk for comparison, so a file or a line that was taken out counts.
    fn whole(&self, landed: &str, tip: &str, head: &str, new: Option<&str>) -> Answer {
        let new = match new {
            Some(n) => n,
            None => return Answer::No, // it conflicts
        };
        let m = self.g(&["merge-tree", "--write-tree", "--no-messages", &format!("--merge-base={landed}"), tip, head]);
        let tree = self.g(&["rev-parse", "--verify", "-q", &format!("{new}^{{tree}}")]);
        match m.code {
            1 => Answer::No,
            0 if tree.ok() => if m.text() == tree.text() { Answer::Yes } else { Answer::No },
            _ => Answer::Unknown,
        }
    }

    /// `head` on top of `tip`: the new commit, or None and the files that conflict.
    fn put_on(&self, tip: &str, head: &str, done: Option<String>) -> Res<(Option<String>, Vec<String>)> {
        let from = match done {
            Some(d) => d,
            None => self.go(&["merge-base", tip, head])?,
        };
        if from == tip { Ok((Some(head.to_string()), Vec::new())) } else { self.replay(tip, &from, head) }
    }

    /// The landed commit that the worktree at `path` has rewritten, when a rebase onto trunk would
    /// lose what the session changed in it.
    pub fn rewritten_in(&self, path: &str) -> Res<Option<String>> {
        let head = git_must(path, &["rev-parse", "HEAD"])?;
        let tip = self.rev(&self.c.trunk_ref()).ok_or_else(|| format!("trunk {} not found", self.c.trunk))?;
        if self.is_ancestor(&head, &tip) {
            return Ok(None);
        }
        let branch = git_in(path, &["symbolic-ref", "--short", "-q", "HEAD"]).text();
        let sids = match branch.strip_prefix("s/") {
            Some(x) => vec![x.to_string()],
            None => vec![basename(&canon(path)), nested_sid(&branch)],
        };
        let (gone, landed) = self.gone(&sids, &branch, u64::MAX, &head);
        if gone == Answer::No {
            return Ok(None);
        }
        let done = self.newest_landed(&tip, &head)?;
        let (new, _) = self.put_on(&tip, &head, done)?;
        let whole = if gone == Answer::Yes { self.whole(&landed, &tip, &head, new.as_deref()) } else { Answer::Unknown };
        match rules::turn(Answer::No, new.as_deref() != Some(tip.as_str()), gone, whole) {
            Turn::Go => Ok(None),
            Turn::Rewritten => Ok(Some(landed)),
            _ => Err("git could not say whether a landed commit was rewritten here".to_string()),
        }
    }

    /// Is an older entry of a session in this group that a newer one no longer holds? Only once the
    /// older one has landed can the newer one be judged.
    fn rewritten_within(&self, group: &[Value]) -> bool {
        group.iter().enumerate().any(|(i, a)| {
            group[i + 1..].iter().any(|b| s(a, "session") == s(b, "session") && !self.is_ancestor(&s(a, "head"), &s(b, "head")))
        })
    }

    /// Replay a FIFO group onto one candidate, gate once, advance main once.
    ///
    /// An entry that conflicts with trunk plus the entries ahead of it bounces alone. If the
    /// combined gate fails, or the main checkout refuses the combined fast-forward, fall back
    /// to one entry at a time so a bad entry only ever affects itself.
    fn land_group(&self, group: Vec<Value>) -> Res<Vec<Value>> {
        let t_start = now();
        let mut group = group;
        let mut results: Vec<Value> = Vec::new();
        if self.rewritten_within(&group) {
            for e in group {
                results.extend(self.land_group(vec![e])?);
            }
            return Ok(results);
        }
        for _ in 0..MAX_CAS_TRIES {
            let old = self.rev(&self.c.trunk_ref()).ok_or_else(|| format!("trunk {} not found", self.c.trunk))?;
            let mut tip = old.clone();
            let mut members: Vec<(Value, String, Vec<String>)> = Vec::new();
            for e in &group {
                let head = s(e, "head");
                let exists = self.exists(&head);
                if rules::may_say_gone(exists) {
                    // `bounce` records it as landed when trunk holds it under another id.
                    results.push(self.bounce(e, "ref_gone", Vec::new(), "submitted commit no longer exists", t_start, 0.0));
                    continue;
                }
                if exists == Answer::Unknown {
                    return Err("git could not say whether the submitted commit exists".to_string());
                }
                if self.is_ancestor(&head, &tip) {
                    members.push((e.clone(), tip.clone(), Vec::new()));
                    continue;
                }
                // Only what comes after the newest landed commit is replayed. Trunk may have changed or
                // reverted the landed ones since, and replaying them would undo that.
                let done = self.newest_landed(&tip, &head)?;
                if done.as_deref() == Some(head.as_str()) {
                    // A lander died after moving trunk and before writing down that this entry landed.
                    results.push(self.landed(e, &old, Vec::new(), t_start, 0.0, 1, Some("already on trunk")));
                    continue;
                }
                let (new, conflicts) = self.put_on(&tip, &head, done)?;
                let branch = s(e, "branch");
                let (gone, landed) = self.gone(&[s(e, "session"), nested_sid(&branch)], &branch, u(e, "seq"), &head);
                let whole = match gone {
                    Answer::Yes => self.whole(&landed, &tip, &head, new.as_deref()),
                    _ => Answer::Unknown,
                };
                match rules::turn(self.newer_landed(e), new.as_deref() != Some(tip.as_str()), gone, whole) {
                    Turn::Go => {}
                    Turn::Overtaken => {
                        let why = "a newer submission of this session has landed, so this older one is not landed after it";
                        results.push(self.bounce(e, "overtaken", Vec::new(), why, t_start, 0.0));
                        continue;
                    }
                    Turn::Rewritten => {
                        let why = format!(
                            "commit {} of this session has landed, and the branch no longer holds it: it was amended, dropped or \
                             squashed. {} still differs from the files submitted, so nothing was landed",
                            head_chars(&landed, 8), self.c.trunk
                        );
                        let files = self.changed(&landed, &head)?;
                        let mut e = e.clone();
                        e["rewrote"] = json!(landed);
                        results.push(self.bounce(&e, "rewritten", files, &why, t_start, 0.0));
                        continue;
                    }
                    Turn::Unclear => return Err("git could not say what else of this session has landed".to_string()),
                }
                match new {
                    None if conflicts.first().map_or(false, |x| x.starts_with(NOT_LINEAR)) => {
                        let detail = conflicts[0].trim_matches(|ch| ch == '(' || ch == ')').to_string();
                        results.push(self.bounce(e, "merge_commit", Vec::new(), &detail, t_start, 0.0))
                    }
                    None => results.push(self.bounce(e, "conflict", conflicts, "textual conflict with trunk", t_start, 0.0)),
                    Some(n) => {
                        let ch = self.changed(&tip, &n)?;
                        members.push((e.clone(), n.clone(), ch));
                        tip = n;
                    }
                }
            }
            if members.is_empty() {
                return Ok(results);
            }
            if tip == old {
                for (e, _, _) in &members {
                    let rec = crate::wt::landed_record(self.c, &s(e, "head"));
                    std::fs::create_dir_all(parent(&rec)).map_err(es)?;
                    write_text_synced(&rec, &format!("{old}\n"))?;
                    results.push(self.landed(e, &old, Vec::new(), t_start, 0.0, group.len(), Some("nothing new")));
                }
                return Ok(results);
            }
            let tg = now();
            let mut cmds = self.c.gate_cmds.clone();
            for (e, _, _) in &members {
                // A session can submit a commit again with a gate while the first submission still waits.
                // This land puts the commit on trunk for both, so the later one's gates run here too.
                let again = self.entries(Some(&s(e, "session"))).into_iter().filter(|x| {
                    u(x, "n") > u(e, "n") && s(x, "state") == "queued" && s(x, "head") == s(e, "head")
                });
                for cmd in gates_of(e).into_iter().chain(again.flat_map(|x| gates_of(&x))) {
                    if !cmds.contains(&cmd) {
                        cmds.push(cmd);
                    }
                }
            }
            let (ok, why) = self.run_gates(&old, &tip, &cmds)?;
            let gate_s = now() - tg;
            if !ok {
                if members.len() > 1 {
                    for (e, _, _) in members {
                        results.extend(self.land_group(vec![e])?);
                    }
                    return Ok(results);
                }
                let ch = self.changed(&old, &tip)?;
                results.push(self.bounce(&members[0].0, "gate_failed", ch, &why, t_start, gate_s));
                return Ok(results);
            }
            // Written before trunk moves, so a crash right after the move still leaves the proof.
            for (e, sha, _) in &members {
                let rec = crate::wt::landed_record(self.c, &s(e, "head"));
                let seen = std::fs::read_to_string(&rec).unwrap_or_default();
                if !seen.lines().any(|l| l == sha) {
                    std::fs::create_dir_all(parent(&rec)).map_err(es)?;
                    write_text_synced(&rec, &format!("{seen}{sha}\n"))?;
                }
            }
            let (kind, files, detail) = self.advance_main(&old, &tip);
            if kind == "ok" {
                let n = members.len();
                for (e, sha, fl) in &members {
                    results.push(self.landed(e, sha, fl.clone(), t_start, gate_s, n, None));
                }
                return Ok(results);
            }
            if kind == "moved" {
                // Trunk moved under us: recompute.
                group = members.into_iter().map(|m| m.0).collect();
                continue;
            }
            if members.len() > 1 {
                for (e, _, _) in members {
                    results.extend(self.land_group(vec![e])?);
                }
                return Ok(results);
            }
            let reason = match kind {
                "dirty_overlap" => "main_dirty_overlap",
                "not_on_trunk" => "main_not_on_trunk",
                _ => "main_busy",
            };
            let fl = if files.is_empty() { self.changed(&old, &tip)? } else { files };
            results.push(self.defer(&members[0].0, reason, fl, &detail));
            return Ok(results);
        }
        for e in &group {
            results.push(self.defer(e, "trunk_kept_moving", Vec::new(), "trunk moved during every attempt"));
        }
        Ok(results)
    }

    // --- outcomes ----------------------------------------------------------------------------
    fn del_wip(&self, e: &Value) {
        let _ = self.g(&["update-ref", "-d", &format!("refs/heads/{}", s(e, "ref")), &s(e, "head")]);
    }

    /// Returns the entry, and whether it is saved.
    fn terminal(&self, e: &Value, state: &str, extra: Value) -> (Value, bool) {
        let mut cur = self.load(&s(e, "entry_id")).unwrap_or_else(|| e.clone());
        if let Some(o) = cur.as_object_mut() {
            // Why it had to wait says nothing about how it ended.
            o.remove("reason");
            o.remove("detail");
            if let Some(x) = extra.as_object() {
                for (k, v) in x {
                    o.insert(k.clone(), v.clone());
                }
            }
            o.insert("state".to_string(), json!(state));
            o.insert("t_end".to_string(), json!(now()));
            o.remove("next_try_at");
        }
        let saved = self.save(&cur).is_ok();
        let mut row = serde_json::Map::new();
        for k in ["entry_id", "state", "reason", "sha", "t_submit", "t_start", "t_end", "gate_s", "batch_size", "tries"] {
            row.insert(k.to_string(), cur.get(k).cloned().unwrap_or(Value::Null));
        }
        append_line(&pj(&self.state, "timings.jsonl"), &Value::Object(row).to_string());
        (cur, saved)
    }

    fn landed(&self, e: &Value, sha: &str, files: Vec<String>, t_start: f64, gate_s: f64, batch_size: usize, note: Option<&str>) -> Value {
        let n_files = files.len();
        let mut extra = json!({"sha": sha, "files": files, "t_start": t_start, "gate_s": round3(gate_s), "batch_size": batch_size});
        if let Some(n) = note {
            extra["note"] = json!(n);
        }
        let on_trunk = if self.is_ancestor(sha, &self.c.trunk_ref()) { Answer::Yes } else { Answer::Unknown };
        if !crate::rules::may_record_landed(on_trunk) {
            return self.defer(e, "internal", Vec::new(), &format!("{sha} is not on {} after the land", self.c.trunk));
        }
        let (r, saved) = self.terminal(e, "landed", extra);
        if rules::may_drop_wip(on_trunk, saved) {
            self.del_wip(e);
        }
        self.resolve_bounce(e);
        let waited = t_start - f(e, "t_submit");
        self.event("git.land", e, f(&r, "t_end") - f(e, "t_submit"), sha, Some(n_files), None,
            json!({"queue_wait_s": round3(waited), "gate_s": round3(gate_s), "batch_size": batch_size, "entry_id": e["entry_id"]}));
        r
    }

    fn bounce_file(&self, sid: &str) -> String {
        pj(&self.bounce_dir, &format!("{sid}.json"))
    }

    fn bounce(&self, e: &Value, reason: &str, files: Vec<String>, detail: &str, t_start: f64, gate_s: f64) -> Value {
        let sid = s(e, "session");
        let on_trunk = self.landed_anyhow(e);
        if on_trunk == Answer::Yes {
            if let Some(trunk) = self.rev(&self.c.trunk_ref()).filter(|t| self.is_ancestor(t, &self.c.trunk_ref())) {
                return self.landed(e, &trunk, Vec::new(), t_start, gate_s, 1, Some("already on trunk"));
            }
        }
        // It stays queued and is tried again soon. This does not count as a try.
        let wait = |why: String| -> Value {
            let mut cur = self.load(&s(e, "entry_id")).unwrap_or_else(|| e.clone());
            cur["reason"] = json!(reason);
            cur["files"] = json!(files);
            cur["detail"] = json!(format!("{detail} ({why})"));
            cur["next_try_at"] = json!(now() + (self.c.retry_base_s * 4.0).min(self.c.retry_cap_s));
            let _ = self.save(&cur);
            cur
        };
        if on_trunk != Answer::No {
            return wait(format!("git could not say whether {} already holds this commit, so this is tried again", self.c.trunk));
        }
        let fix = self.bounce_fix(&sid, reason, &s(e, "rewrote"));
        let bfile = self.bounce_file(&sid);
        let mut hist: Vec<Value> = read_json(&bfile)
            .and_then(|rec| rec.get("history").and_then(|h| h.as_array().cloned()))
            .unwrap_or_default();
        if hist.len() > 19 {
            hist = hist.split_off(hist.len() - 19);
        }
        let latest = json!({
            "session": sid, "entry_id": s(e, "entry_id"), "ref": s(e, "ref"), "head": s(e, "head"), "reason": reason,
            "files": files, "detail": detail, "fix": fix, "rewrote": s(e, "rewrote"), "bounced_at": now(), "resolved": false,
        });
        hist.push(latest.clone());
        let mut rec = latest;
        rec["history"] = Value::Array(hist);
        let told = write_json_atomic(&bfile, &rec);
        if !rules::may_bounce(on_trunk, told.is_ok()) {
            return wait(format!("the notice for the session could not be written to {bfile}, so this is tried again: {}", told.err().unwrap_or_default()));
        }
        let (r, _) = self.terminal(
            e,
            "bounced",
            json!({"reason": reason, "files": files, "detail": detail, "fix": fix, "bounce_file": bfile,
                   "t_start": t_start, "gate_s": round3(gate_s)}),
        );
        let waited = t_start - f(e, "t_submit");
        self.event("git.bounce", e, f(&r, "t_end") - f(e, "t_submit"), &s(e, "head"), Some(files.len()), Some(reason),
            json!({"queue_wait_s": round3(waited), "gate_s": round3(gate_s), "batch_size": 1, "entry_id": e["entry_id"]}));
        r
    }

    fn bounce_fix(&self, sid: &str, reason: &str, landed: &str) -> String {
        let resubmit = format!("onelane lander submit --session {sid}");
        if reason == "rewritten" {
            return format!("in the session worktree: {} && {resubmit}   (to keep what {} has: git rebase {})",
                RESTATE.replace("{landed}", landed), self.c.trunk, self.c.trunk);
        }
        if reason == "merge_commit" {
            return format!("in the session worktree: {} && {resubmit}", FLATTEN.replace("{trunk}", &self.c.trunk));
        }
        if reason == "overtaken" {
            return format!("the commits are kept on the branch in `ref`. If one of them is still wanted: git cherry-pick <commit>, then {resubmit}");
        }
        if ["conflict", "main_dirty_overlap", "ref_gone", "internal"].contains(&reason) {
            return format!(
                "in the session worktree: onelane wt sync && {resubmit}   (if the rebase stops: resolve, `git rebase --continue`, \
                 then resubmit. If it bounces again, trunk moved again: sync again before resubmitting.)"
            );
        }
        format!("fix the gate failure in `detail`, commit, then: {resubmit}")
    }

    /// Has the session amended or rebased a bounced commit, so that only its wip refs still hold it?
    fn replaced(&self, commit: &str) -> Answer {
        let o = self.g(&["for-each-ref", "--contains", commit, "--format=%(refname)", "refs/heads"]);
        if !o.ok() {
            return if self.exists(commit) == Answer::No { Answer::Yes } else { Answer::Unknown };
        }
        if o.text().lines().all(|l| l.starts_with("refs/heads/wip/")) { Answer::Yes } else { Answer::No }
    }

    /// `e` has landed. Mark the session's bounce notice as settled, if this land answers it.
    fn resolve_bounce(&self, e: &Value) {
        let bfile = self.bounce_file(&s(e, "session"));
        if let Some(mut rec) = read_json(&bfile) {
            if rec.is_object() && rec.get("resolved").and_then(|v| v.as_bool()) != Some(true) {
                let (about, commit) = (s(&rec, "entry_id"), s(&rec, "head"));
                let same = about == s(e, "entry_id");
                let newer = about.rsplit_once('/').and_then(|x| x.1.parse::<u64>().ok()).map_or(false, |n| u(e, "n") > n);
                let (holds, replaced) = if same || !newer {
                    (Answer::Unknown, Answer::Unknown) // the answer does not depend on them
                } else {
                    (self.holds(&s(e, "head"), &commit), self.replaced(&commit))
                };
                if !rules::settles_notice(same, newer, holds, replaced) {
                    return;
                }
                rec["resolved"] = json!(true);
                rec["resolved_by"] = json!(s(e, "entry_id"));
                rec["resolved_at"] = json!(now());
                let _ = write_json_atomic(&bfile, &rec);
            }
        }
    }

    fn defer(&self, e: &Value, reason: &str, files: Vec<String>, detail: &str) -> Value {
        let mut cur = self.load(&s(e, "entry_id")).unwrap_or_else(|| e.clone());
        let tries = u(&cur, "tries") + 1;
        if !crate::rules::may_retry(tries - 1, self.c.max_tries as u64) {
            cur["tries"] = json!(tries);
            let _ = self.save(&cur);
            return self.bounce(&cur, reason, files, detail, now(), 0.0);
        }
        let delay = (self.c.retry_base_s * 2f64.powi(tries as i32 - 1)).min(self.c.retry_cap_s);
        cur["tries"] = json!(tries);
        cur["next_try_at"] = json!(now() + delay);
        cur["reason"] = json!(reason);
        cur["files"] = json!(files);
        cur["detail"] = json!(detail);
        let _ = self.save(&cur);
        cur
    }

    pub fn set_stopped(&self, stop: bool) {
        let p = pj(&self.state, "STOP");
        if stop {
            let _ = std::fs::write(&p, "");
        } else {
            let _ = std::fs::remove_file(&p);
        }
    }
}
