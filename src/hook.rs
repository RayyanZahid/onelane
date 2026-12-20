//! Claude Code hooks. Each one reads the hook's JSON on stdin and does nothing unless the
//! session was started by `onelane start` (ONELANE=1) and its cwd is that session's worktree.
//!
//!   onelane hook stop          Stop: ask for a commit when the tree is dirty, else submit
//!                            the branch to the lander in the background.
//!   onelane hook prompt        UserPromptSubmit: show a bounce to the session that owns it, once.
//!   onelane hook session-end   SessionEnd: remove the worktree once its work has landed.
//!
//! Every hook fails open: an error exits 0 and prints nothing. A settings file that can't be used is
//! the exception. Nothing lands then, so the person is told.

use crate::config::{Cfg, Over};
use crate::lander::Lander;
use crate::rules::{self, Answer, Stop};
use crate::util::*;
use crate::wt;
use serde_json::{json, Value};
use std::io::Read;

pub struct Wt {
    pub wt: String,
    pub main: String,
    pub sid: String,
    pub branch: String,
}

fn on() -> bool {
    std::env::var("ONELANE").ok().as_deref() == Some("1")
}

fn stdin_json() -> Value {
    let mut s = String::new();
    let _ = std::io::stdin().read_to_string(&mut s);
    serde_json::from_str(&s).unwrap_or_else(|_| json!({}))
}

fn cwd_of(data: &Value) -> String {
    data["cwd"]
        .as_str()
        .map(|x| x.to_string())
        .or_else(|| std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| ".".to_string())
}

fn sid_ok(sid: &str) -> bool {
    !sid.is_empty() && sid.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

/// The session worktree at `cwd`, or None. The landing path is active only when all hold:
///   * ONELANE=1, set by `onelane start`;
///   * cwd is a linked git worktree;
///   * when ONELANE_SESSION_WT is set, the worktree's top level is that path. This keeps a
///     subagent's isolated worktree, which inherits the environment, out of the landing path.
pub fn detect(cwd: &str) -> Option<Wt> {
    if !on() {
        return None;
    }
    let o = git_in(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir", "--show-toplevel", "--symbolic-full-name", "HEAD"],
    );
    if !o.ok() {
        return None;
    }
    let text = o.text();
    let l: Vec<&str> = text.lines().map(|x| x.trim()).collect();
    if l.len() < 3 {
        return None;
    }
    if ckey(l[0]) == ckey(l[1]) {
        return None; // the main checkout
    }
    let head = l.get(3).copied().unwrap_or("");
    if let Some(want) = envs("ONELANE_SESSION_WT") {
        if ckey(&want) != ckey(l[2]) && !made_for_claude(l[1], head) {
            return None; // some other worktree
        }
    }
    let sid = head.strip_prefix("refs/heads/s/").map(|x| x.to_string()).or_else(|| envs("ONELANE_SESSION_ID"))?;
    if !sid_ok(&sid) {
        return None;
    }
    let main = envs("ONELANE_MAIN").map(|m| canon(&m)).unwrap_or_else(|| parent(&canon(l[1])));
    Some(Wt { wt: canon(l[2]), main, sid, branch: head.strip_prefix("refs/heads/").unwrap_or(head).to_string() })
}

/// A worktree Claude Code made itself for a subagent, directly under the session worktree's
/// `.claude/worktrees/`. Its branch can have any name, so its sid is made from that name: "sa" and
/// eight hex digits, the same at every call.
fn detect_nested(cwd: &str) -> Option<Wt> {
    if !on() {
        return None;
    }
    let session = envs("ONELANE_SESSION_WT")?;
    let o = git_in(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir", "--show-toplevel", "--symbolic-full-name", "HEAD"],
    );
    let text = o.text();
    let l: Vec<&str> = text.lines().map(|x| x.trim()).collect();
    if !o.ok() || l.len() < 4 || ckey(l[0]) == ckey(l[1]) {
        return None;
    }
    let top = canon(l[2]);
    if ckey(&parent(&top)) != ckey(&pj(&pj(&session, ".claude"), "worktrees")) {
        return None;
    }
    let branch = l[3].strip_prefix("refs/heads/")?.to_string(); // None on a detached HEAD
    let sid = crate::lander::nested_sid(&branch);
    let main = envs("ONELANE_MAIN").map(|m| canon(&m)).unwrap_or_else(|| parent(&canon(l[1])));
    Some(Wt { wt: top, main, sid, branch })
}

/// True when `hook worktree-create` made this worktree for Claude Code, such as a subagent's.
/// The subagent inherits its parent's ONELANE_SESSION_WT, so the path check alone would skip
/// it, and its commits would never be submitted.
fn made_for_claude(common: &str, head: &str) -> bool {
    let sid = match head.strip_prefix("refs/heads/s/") {
        Some(s) if sid_ok(s) => s,
        _ => return false,
    };
    let meta = pj(&pj(&pj(common, "onelane"), "worktrees"), &format!("{sid}.json"));
    read_json(&meta).map(|m| m["kind"].as_str() == Some("claude-worktree")).unwrap_or(false)
}

fn cfg_for(w: &Wt) -> Res<Cfg> {
    Cfg::load(&Over { repo: Some(w.main.clone()), root: None, trunk: None })
}

/// Claude Code shows `systemMessage` to the person.
fn tell_person(why: &str) -> i32 {
    println!("{}", json!({"systemMessage": format!("onelane: {why} Your commits stay in this worktree, and the first turn that ends after the fix submits them.")}));
    0
}

fn log(c: &Cfg, rec: Value) {
    let mut r = rec;
    r["ts"] = json!(now());
    r["pid"] = json!(std::process::id());
    append_line(&pj(&c.state_dir(), "hook.jsonl"), &r.to_string());
}

fn state_path(c: &Cfg, kind: &str, sid: &str) -> String {
    pj(&pj(&pj(&c.state_dir(), "hook"), kind), &format!("{sid}.json"))
}

/// The commit the worktree is on, and whether everything it holds is on trunk.
fn head_landed(c: &Cfg, cwd: &str) -> (String, Answer) {
    let o = git_in(cwd, &["rev-parse", "--verify", "-q", "HEAD^{commit}"]);
    if !o.ok() {
        return (String::new(), Answer::Unknown);
    }
    let a = wt::landed_commit(c, &o.text());
    (o.text(), a)
}

// ------------------------------------------------------------------ Stop

/// SubagentStop: Claude Code sends it with `cwd` set to the subagent's worktree. For a worktree
/// onelane made, and for one Claude Code made inside the session's, it does what Stop does for a
/// session: ask for a commit while the tree is dirty, and submit the commits once it is clean.
/// Claude Code keeps a subagent's worktree and never sends WorktreeRemove for it, so without this
/// its work would wait for the sweep.
///
/// A subagent with no worktree of its own runs in the session's. Uncommitted changes there can be
/// the session's unfinished work, so the session's own Stop deals with them.
pub fn subagent_stop() -> i32 {
    if !on() {
        return 0;
    }
    let data = stdin_json();
    let cwd = cwd_of(&data);
    let w = match detect_nested(&cwd).or_else(|| detect(&cwd)) {
        Some(w) => w,
        None => return 0,
    };
    if let Some(session) = envs("ONELANE_SESSION_WT") {
        if ckey(&session) == ckey(&w.wt) {
            return 0;
        }
        // The parent session shows a bounce of this subagent, which is gone by then.
        if let (Some(p), Ok(c)) = (detect(&session), cfg_for(&w)) {
            let rec = json!({"sid": w.sid, "wt": w.wt, "branch": w.branch, "ts": now()});
            let _ = write_json_atomic(&pj(&children_dir(&c.state_dir(), &p.sid), &format!("{}.json", w.sid)), &rec);
        }
    }
    stop_in(&data, w)
}

/// One file for each subagent worktree of session `sid`.
fn children_dir(state: &str, sid: &str) -> String {
    pj(&pj(&pj(state, "hook"), "children"), sid)
}

pub fn stop() -> i32 {
    if !on() {
        return 0;
    }
    let data = stdin_json();
    let w = match detect(&cwd_of(&data)) {
        Some(w) => w,
        None => return 0,
    };
    stop_in(&data, w)
}

fn stop_in(data: &Value, w: Wt) -> i32 {
    let c = match cfg_for(&w) {
        Ok(c) => c,
        Err(e) => return tell_person(&e),
    };
    wt::clear_stale_lock(&c, &w.wt);
    let st = git_in(&w.wt, &["status", "--porcelain"]);
    if !st.ok() {
        log(&c, json!({"event": "status-failed", "sid": w.sid, "error": st.err()}));
        return 0;
    }
    let raw = st.raw();
    let lines: Vec<&str> = raw.lines().filter(|l| !l.is_empty()).collect();
    let blocked_already = data["stop_hook_active"].as_bool() == Some(true);
    if !lines.is_empty() {
        if rules::stop(Answer::No, blocked_already, Answer::Unknown, false) != Stop::Block {
            // Already blocked once this turn and still dirty: don't loop. The next Stop blocks again.
            eprintln!("[onelane] {} file(s) still uncommitted in {}; not blocking again this turn", lines.len(), w.wt);
            return 0;
        }
        let list: Vec<String> = lines.iter().take(10).map(|l| format!("  {l}")).collect();
        let more = if lines.len() > 10 { format!("\n  ... and {} more", lines.len() - 10) } else { String::new() };
        let reason = format!(
            "UNCOMMITTED CHANGES ({} files) in session worktree {} (branch {}).\n\n\
             Commit them before you stop. This session is the only writer in this worktree, so every change below is yours.\n\n\
             Make each commit one logical change:\n\
             - If the changes serve different purposes, split them: `git add <paths>` for one change, commit, then the next.\n\
             - Write the subject as what changed, and use the body for why. A reader should not need the diff to know the reason.\n\
             - Keep a refactor apart from a behaviour change, and a formatting pass apart from both.\n\
             - Each commit should leave the code working, because the lander may land them one at a time.\n\n\
             Leave out what is not work:\n\
             - Generated output, caches and state a tool wrote: add the path to .gitignore and commit that on its own.\n\
             - Credentials, keys and tokens: never commit them. The lander refuses a land that adds one.\n\n\
             When every change belongs together: git add -A && git commit -m \"<what changed>\" -m \"<why>\"\n\n\
             When the tree is clean, the next Stop submits the branch to the lander in the background. \
             Do not push, and do not commit in the main checkout.\n\n{}{}",
            lines.len(),
            w.wt,
            w.branch,
            list.join("\n"),
            more
        );
        println!("{}", json!({"decision": "block", "reason": reason}));
        return 0;
    }

    let (head, landed) = head_landed(&c, &w.wt);
    if head.is_empty() {
        return 0; // no commit to land
    }
    let sp = state_path(&c, "submitted", &w.sid);
    let prev = read_json(&sp).unwrap_or_else(|| json!({}));
    let same_head = prev["head"].as_str() == Some(head.as_str());
    // A worker that never started, or died before writing its result, leaves "spawned"
    // behind. After ten minutes that state no longer means a submit is under way.
    let stale_spawn = prev["state"].as_str() == Some("spawned") && now() - prev["ts"].as_f64().unwrap_or(0.0) > 600.0;
    let handled = same_head && prev["state"].as_str() != Some("queued") && !stale_spawn;
    if rules::stop(Answer::Yes, blocked_already, landed, handled) != Stop::Submit {
        return 0; // nothing ahead of trunk, or this exact commit was already answered
    }
    let (n, rf) = if same_head {
        // Still queued (a dirty main checkout, say): submit is idempotent and drains the queue again.
        (prev["n"].as_u64().unwrap_or(1), prev["ref"].as_str().unwrap_or("").to_string())
    } else {
        let mut highest = 0;
        let refs = git_in(&w.wt, &["for-each-ref", "--format=%(refname)", &format!("refs/heads/wip/{}/", w.sid)]);
        for r in refs.raw().lines() {
            if let Some(x) = r.trim().rsplit('/').next().and_then(|t| t.parse::<u64>().ok()) {
                highest = highest.max(x);
            }
        }
        // Without the list, the next number can belong to a ref that is the only name of a commit.
        let n = match rules::next_wip(refs.ok(), highest, prev["n"].as_u64().unwrap_or(0)) {
            Some(n) => n,
            None => {
                log(&c, json!({"event": "wip-list-failed", "sid": w.sid, "head": head, "error": refs.err()}));
                eprintln!("[onelane] git could not list the wip refs; nothing submitted, the next Stop tries again");
                return 0;
            }
        };
        (n, format!("wip/{}/{n}", w.sid))
    };
    if rf.is_empty() {
        return 0;
    }
    if !same_head {
        let o = git_in(&w.wt, &["update-ref", &format!("refs/heads/{rf}"), &head, ""]); // "": only when there is no such ref
        if !o.ok() {
            log(&c, json!({"event": "update-ref-failed", "sid": w.sid, "ref": rf, "error": o.err()}));
            eprintln!("[onelane] update-ref {rf} failed; nothing submitted");
            return 0;
        }
    }
    let _ = write_json_atomic(&sp, &json!({"sid": w.sid, "head": head, "n": n, "ref": rf, "state": "spawned", "ts": now()}));
    let job = json!({"sid": w.sid, "ref": rf, "head": head, "main": w.main});
    // cwd is the main checkout, so the worker never pins the session worktree open.
    let pid = spawn_detached(&["hook".to_string(), "worker-submit".to_string(), job.to_string()], &w.main);
    log(&c, json!({"event": "spawned", "job": job, "worker_pid": pid}));
    eprintln!("[onelane] submitted {rf} in the background");
    0
}

pub fn worker_submit(job_text: &str) -> i32 {
    let job: Value = match serde_json::from_str(job_text) {
        Ok(j) => j,
        Err(_) => return 0,
    };
    let (sid, rf, head, main) = (
        job["sid"].as_str().unwrap_or("").to_string(),
        job["ref"].as_str().unwrap_or("").to_string(),
        job["head"].as_str().unwrap_or("").to_string(),
        job["main"].as_str().unwrap_or("").to_string(),
    );
    let c = match Cfg::load(&Over { repo: Some(main.clone()), root: None, trunk: None }) {
        Ok(c) => c,
        Err(_) => {
            // Forget that this commit was handed over, so the next Stop tries again or says why not.
            let state = pj(&pj(&main, ".git"), "onelane");
            let _ = std::fs::remove_file(pj(&pj(&pj(&state, "hook"), "submitted"), &format!("{sid}.json")));
            return 0;
        }
    };
    let t0 = now();
    // Wait until the entry lands or bounces. A deferred entry (a dirty main checkout, say) is
    // retried after 2, 4, 8, 16 and 32 s, so six tries fit well inside ten minutes. Without the
    // wait, a deferral at the end of a session would sit in the queue with nobody to retry it.
    let res = Lander::new(&c).submit(&sid, Some(&rf), None, true, 600.0, 3.0);
    log(&c, json!({"event": "result", "sid": sid, "ref": rf, "head": head, "duration_s": now() - t0, "result": res}));
    let sp = state_path(&c, "submitted", &sid);
    let prev = read_json(&sp).unwrap_or_else(|| json!({}));
    if prev["head"].as_str() == Some(head.as_str()) {
        let reason = res["reason"].as_str().unwrap_or("");
        if res["entry_id"].is_null() || reason == "internal" {
            // A failed submit must not suppress the retry on the next Stop.
            let _ = std::fs::remove_file(&sp);
        } else {
            let mut p = prev;
            p["state"] = res["state"].clone();
            p["entry_id"] = res["entry_id"].clone();
            p["ts"] = json!(now());
            let _ = write_json_atomic(&sp, &p);
        }
    }
    0
}

// ------------------------------------------------------------------ UserPromptSubmit

/// The session id of a linked worktree, read from its files with no git process.
fn sid_without_git(cwd: &str) -> Option<String> {
    let dotgit = std::fs::read_to_string(pj(cwd, ".git")).ok()?; // a linked worktree has a .git file
    let gitdir = dotgit.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim().to_string();
    let gitdir = if std::path::Path::new(&gitdir).is_absolute() { gitdir } else { pj(cwd, &gitdir) };
    let head = std::fs::read_to_string(pj(&gitdir, "HEAD")).ok()?;
    head.trim().strip_prefix("ref: refs/heads/s/").map(|s| s.to_string()).filter(|s| sid_ok(s))
}

/// True when there is certainly no bounce to show. Nearly every prompt takes this path, so it
/// reads two small files and starts no git process. Anything it cannot read falls through to
/// the full check, so it can only skip, never wrongly show.
fn quiet_without_git(cwd: &str, with_children: bool) -> bool {
    let main = match envs("ONELANE_MAIN") {
        Some(m) => m,
        None => return false,
    };
    let sid = match sid_without_git(cwd) {
        Some(s) => s,
        None => return false,
    };
    let dotgit = pj(&main, ".git");
    if !std::path::Path::new(&dotgit).is_dir() {
        return false;
    }
    let state = pj(&dotgit, "onelane");
    let quiet = |sid: &str| {
        let bounce = pj(&pj(&state, "bounces"), &format!("{sid}.json"));
        if !std::path::Path::new(&bounce).exists() {
            return true;
        }
        match read_json(&bounce) {
            Some(b) => b["resolved"].as_bool() == Some(true) || b["acked"].as_bool() == Some(true),
            None => false,
        }
    };
    quiet(&sid) && (!with_children || list_dir_names(&children_dir(&state, &sid)).iter().all(|n| quiet(n.trim_end_matches(".json"))))
}

pub fn prompt() -> i32 {
    show_bounce("UserPromptSubmit")
}

/// PostToolUse: the same bounce, shown after the agent's next tool call. An agent in the middle
/// of a long task learns its last submission bounced without waiting for the next prompt.
/// The acknowledgement is shared, so each bounce appears once, by whichever hook fires first.
pub fn post_tool() -> i32 {
    show_bounce("PostToolUse")
}

fn show_bounce(event: &str) -> i32 {
    if !on() {
        return 0;
    }
    let data = stdin_json();
    // A subagent's tool calls in the session worktree reach PostToolUse too, and it could take in a
    // bounce meant for the session. So another subagent's bounce waits for the person's next prompt.
    let with_children = event == "UserPromptSubmit";
    if let Some(Err(why)) = envs("ONELANE_MAIN").filter(|_| with_children).map(|m| crate::config::settings(&m)) {
        return tell_person(&why);
    }
    if quiet_without_git(&cwd_of(&data), with_children) {
        return 0;
    }
    let w = match detect(&cwd_of(&data)) {
        Some(w) => w,
        None => return 0,
    };
    let c = match cfg_for(&w) {
        Ok(c) => c,
        Err(_) => return 0,
    };
    let mut shown: Vec<(String, String, String)> = Vec::new(); // text, ack file, entry
    let mut add = |w: &Wt, child: bool| {
        if let Some((text, id)) = bounce_text(&c, w, child) {
            shown.push((text, state_path(&c, "bounce-ack", &w.sid), id));
        }
    };
    add(&w, false);
    if with_children {
        let dir = children_dir(&c.state_dir(), &w.sid);
        for k in list_dir_names(&dir).iter().filter_map(|n| read_json(&pj(&dir, n))) {
            let field = |key: &str| k[key].as_str().unwrap_or("").to_string();
            let child = Wt { wt: field("wt"), main: w.main.clone(), sid: field("sid"), branch: field("branch") };
            if sid_ok(&child.sid) {
                add(&child, true);
            }
        }
    }
    if shown.is_empty() {
        return 0;
    }
    let ctx = shown.iter().map(|x| x.0.as_str()).collect::<Vec<_>>().join("\n\n");
    // Output first, ack second: a hook killed in between shows the bounce again next prompt.
    println!("{}", json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": ctx}}));
    for (_, ack_path, id) in shown {
        let _ = write_json_atomic(&ack_path, &json!({"entry_id": id, "ts": now()}));
    }
    0
}

/// How a session that rewrote a landed commit says what it wants.
fn restate(c: &Cfg, bounce: &Value) -> String {
    format!(
        "To land the files as they are now, put them in a new commit on top of the landed one:\n  {}\n  \
         # then `git show --stat` must list only changes you want on {}\n\
         To keep what {} has instead: git rebase {}",
        crate::lander::RESTATE.replace("{landed}", bounce["rewrote"].as_str().unwrap_or("<landed commit>")),
        c.trunk, c.trunk, c.trunk
    )
}

/// What to tell the session about the bounce of worktree `w`, and the entry it is about. None when
/// there is nothing new. `child`: `w` belongs to a subagent of the session, which has finished.
fn bounce_text(c: &Cfg, w: &Wt, child: bool) -> Option<(String, String)> {
    let bounce = read_json(&pj(&pj(&c.state_dir(), "bounces"), &format!("{}.json", w.sid)))?;
    if bounce["resolved"].as_bool() == Some(true) || bounce["acked"].as_bool() == Some(true) {
        return None;
    }
    let id = bounce["entry_id"].as_str().unwrap_or("").to_string();
    let ack = read_json(&state_path(c, "bounce-ack", &w.sid)).unwrap_or_else(|| json!({}));
    if !id.is_empty() && ack["entry_id"].as_str() == Some(id.as_str()) {
        return None;
    }
    if let Some(h) = bounce["head"].as_str() {
        let cur = git_in(&w.wt, &["rev-parse", "HEAD"]);
        if cur.ok() && cur.text() != h {
            return None; // the worktree has moved past the bounced commit
        }
    }
    let files: Vec<String> = bounce["files"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
    let file_list = if files.is_empty() {
        "  (the lander did not list files)".to_string()
    } else {
        let mut v: Vec<String> = files.iter().take(20).map(|x| format!("  - {x}")).collect();
        if files.len() > 20 {
            v.push(format!("  ... and {} more", files.len() - 20));
        }
        v.join("\n")
    };
    let reason = bounce["reason"].as_str().unwrap_or("unknown");
    let detail = bounce["detail"].as_str().map(|d| format!(" ({})", head_chars(d, 300))).unwrap_or_default();
    let fix = bounce["fix"].as_str().map(|f| format!("Lander's fix: {}\n\n", head_chars(f, 400))).unwrap_or_default();
    if child {
        let steps = match reason {
            "merge_commit" => format!(
                "The branch holds a merge commit, which the lander can't replay. Flatten it there:\n  cd \"{}\" && {}\n\
                 Do not rebase: a rebase drops the merge commit and any work only it holds.",
                w.wt,
                crate::lander::FLATTEN.replace("{trunk}", &c.trunk)
            ),
            "gate_failed" => "Fix the failure there and commit.".to_string(),
            "rewritten" => format!("Work in that folder: cd \"{}\"\n{}", w.wt, restate(c, &bounce)),
            _ => format!(
                "Bring it up to date:\n  onelane wt sync --path \"{}\"\n  \
                 # if it stops, resolve each file there, then: git add <file> && git rebase --continue",
                w.wt
            ),
        };
        let text = format!(
            "LANDING BOUNCE for a subagent of this session: the commits on branch {} did not land on {}. Reason: {}{}.\nFiles:\n{}\n\n\
             The subagent has finished, so fix it yourself in its worktree ({}).\n{}\n\
             Then submit it again:\n  onelane lander submit --session {} --ref {} --wait\n\
             Don't force anything onto {}, and don't commit in the main checkout.",
            w.branch, c.trunk, reason, detail, file_list, w.wt, steps, w.sid, w.branch, c.trunk
        );
        return Some((text, id));
    }
    let steps = if reason == "overtaken" {
        "Nothing to do, unless one of those commits is still wanted.".to_string()
    } else if reason == "rewritten" {
        format!("Work in this worktree ({}).\n{}\nThen end your turn: the Stop hook submits the result.", w.wt, restate(c, &bounce))
    } else if reason == "merge_commit" {
        format!(
            "This branch holds a merge commit, which the lander can't replay. Flatten it in this worktree ({}):\n  {}\n\
             Do not rebase: a rebase drops the merge commit and any work only it holds.\n\
             Then end your turn: the Stop hook submits the new commit.",
            w.wt,
            crate::lander::FLATTEN.replace("{trunk}", &c.trunk)
        )
    } else {
        format!(
            "Trunk moved after you branched. Fix it in this worktree ({}):\n  onelane wt sync\n  \
             # resolve each file listed above, then: git add <file> && git rebase --continue\n  \
             # (a gate failure, as opposed to a conflict: fix the failure and commit)\n\
             Then end your turn: the Stop hook resubmits the rebased branch.\n\
             If it bounces again, trunk moved again; sync once more.",
            w.wt
        )
    };
    let ctx = format!(
        "LANDING BOUNCE: your submission {} did not land on {}. Reason: {}{}.\nFiles:\n{}\n\n{}{} Don't force anything onto {}, and don't commit in the main checkout.",
        bounce["ref"].as_str().unwrap_or(""),
        c.trunk,
        reason,
        detail,
        file_list,
        fix,
        steps,
        c.trunk
    );
    Some((ctx, id))
}

// ------------------------------------------------------------------ WorktreeCreate / WorktreeRemove

/// The main checkout of the repository at `cwd`.
fn main_of(cwd: &str) -> Option<String> {
    let o = git_in(cwd, &["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    if !o.ok() {
        return None;
    }
    let gd = canon(&o.text());
    if basename(&gd) != ".git" {
        return None;
    }
    Some(parent(&gd))
}

/// A repository where `onelane init` ran: per-worktree config is on and trunk is pinned. Settings that
/// can't be used are an error, because without them it would look like a repository without onelane.
fn onelane_repo(main: &str) -> Res<Option<Cfg>> {
    let c = Cfg::load(&Over { repo: Some(main.to_string()), root: None, trunk: None })?;
    let on = wt::ext_on(&c.main) && std::path::Path::new(&pj(&c.state_dir(), "trunk")).is_file();
    Ok(Some(c).filter(|_| on))
}

fn hex8(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf29ce484222325; // FNV-1a
    for p in parts {
        for b in p.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
    }
    format!("{:08x}", (h ^ (h >> 32)) as u32)
}

/// WorktreeCreate: Claude Code asks for a worktree for a subagent with `isolation: "worktree"`,
/// for `claude --worktree`, or for a background session. In a repository set up for onelane the
/// worktree is an ordinary onelane session worktree, branched from the caller's HEAD, so its
/// commits land through the lander like any session's. Elsewhere this does what Claude Code
/// would have done itself. Prints the path as the last line of stdout; any failure exits 1.
pub fn worktree_create() -> i32 {
    let data = stdin_json();
    let cwd = cwd_of(&data);
    let name = data["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("worktree").to_string();
    let main = match main_of(&cwd) {
        Some(m) => m,
        None => {
            eprintln!("onelane: {cwd} is not inside a git checkout with a .git folder");
            return 1;
        }
    };
    let head = git_in(&cwd, &["rev-parse", "HEAD"]).text();
    let repo = match onelane_repo(&main) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("onelane: no worktree made for {name}: {e}");
            return 1;
        }
    };
    match repo {
        Some(c) => {
            let claude_sid = data["session_id"].as_str().unwrap_or("").to_string();
            let sid = hex8(&[&claude_sid, &name, &now_ns().to_string()]);
            let base = if head.is_empty() { c.trunk.clone() } else { head };
            let res = match wt::create(&c, &sid, Some(&base), false, None, None, true) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("onelane: could not create a worktree for {name}: {e}");
                    return 1;
                }
            };
            let path = res["path"].as_str().unwrap_or("").to_string();
            let mpath = pj(&wt::meta_dir(&c), &format!("{sid}.json"));
            if let Some(mut meta) = read_json(&mpath) {
                meta["kind"] = json!("claude-worktree");
                meta["name"] = json!(name);
                meta["parent"] = json!(sid_without_git(&cwd));
                meta["requested_by"] = json!(claude_sid);
                let _ = write_json_atomic(&mpath, &meta);
            }
            log(&c, json!({"event": "worktree-create", "sid": sid, "name": name, "path": path, "base": base}));
            eprintln!("[onelane] {name}: worktree {path} on branch s/{sid}");
            println!("{path}");
            0
        }
        None => {
            // Claude Code's own behaviour: <repo>/.claude/worktrees/<name> on branch worktree-<name>.
            let top = git_in(&cwd, &["rev-parse", "--show-toplevel"]).text();
            let top = if top.is_empty() { main.clone() } else { canon(&top) };
            let path = pj(&pj(&pj(&top, ".claude"), "worktrees"), &name);
            let branch = format!("worktree-{name}");
            let exists = git_in(&main, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")]).ok();
            let o = if exists {
                git_in(&main, &["worktree", "add", "-q", &path, &branch])
            } else {
                let base = if head.is_empty() { "HEAD".to_string() } else { head };
                git_in(&main, &["worktree", "add", "-q", "--no-track", "-b", &branch, &path, &base])
            };
            if !o.ok() {
                eprintln!("onelane: git worktree add {path}: {}", o.err());
                return 1;
            }
            println!("{path}");
            0
        }
    }
}

/// WorktreeRemove: Claude Code is done with a worktree WorktreeCreate made. For an onelane
/// worktree, committed work is landed first and the worktree is removed only once nothing would
/// be lost. Uncommitted or unlandable work keeps it on disk and exits 1, so Claude Code reports it.
pub fn worktree_remove() -> i32 {
    let data = stdin_json();
    let path = match data["worktree_path"].as_str().filter(|p| !p.is_empty()) {
        Some(p) => norm(p),
        None => return 0,
    };
    if !std::path::Path::new(&path).exists() {
        return 0;
    }
    let main = match main_of(&path).or_else(|| main_of(&cwd_of(&data))) {
        Some(m) => m,
        None => {
            eprintln!("onelane: cannot find the repository of {path}");
            return 1;
        }
    };
    let repo = match onelane_repo(&main) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("onelane: {path} kept: {e}");
            return 1;
        }
    };
    if let Some(c) = repo {
        let rows = wt::list_wt(&c).unwrap_or_default();
        if let Some(row) = rows.iter().find(|r| r["path"].as_str().map(ckey) == Some(ckey(&path))) {
            let sid = row["sid"].as_str().unwrap_or("").to_string();
            let branch = row["branch"].as_str().unwrap_or("").to_string();
            if row["dirty"].as_bool() == Some(true) {
                eprintln!("onelane: {path} has uncommitted changes; kept. Commit them, then remove it with `onelane wt remove --session {sid}`.");
                return 1;
            }
            if row["landed"].as_bool() == Some(false) && !branch.is_empty() {
                let res = Lander::new(&c).submit(&sid, Some(&branch), None, true, 300.0, 3.0);
                log(&c, json!({"event": "worktree-remove-submit", "sid": sid, "result": res}));
                if res["state"].as_str() != Some("landed") {
                    eprintln!(
                        "onelane: the commits in {path} did not land ({}); kept. See `onelane lander status --session {sid}`.",
                        res["reason"].as_str().unwrap_or("not landed")
                    );
                    return 1;
                }
            }
            return match wt::remove(&c, Some(&sid), Some(&path), false, false) {
                Ok(v) if v["ok"].as_bool() == Some(true) => 0,
                Ok(v) => {
                    eprintln!("onelane: {path} kept: {}", v["reason"].as_str().unwrap_or("refused"));
                    1
                }
                Err(e) => {
                    eprintln!("onelane: {path} kept: {e}");
                    1
                }
            };
        }
    }
    let o = git_in(&main, &["worktree", "remove", &path]);
    if !o.ok() {
        eprintln!("onelane: git worktree remove {path}: {}", o.err());
        return 1;
    }
    let name = basename(&path);
    let _ = wt::delete_branch_if(&main, &format!("worktree-{name}"), false, |at| wt::held_by(&main, at, "HEAD"), "HEAD");
    0
}

// ------------------------------------------------------------------ SessionEnd

pub fn session_end() -> i32 {
    if !on() {
        return 0;
    }
    let data = stdin_json();
    let why = data["reason"].as_str().unwrap_or("").to_string();
    if why == "clear" || why == "resume" {
        return 0; // the same process keeps running in this directory
    }
    let w = match detect(&cwd_of(&data)) {
        Some(w) => w,
        None => return 0,
    };
    let c = match cfg_for(&w) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("onelane: {} kept: {e}", w.wt);
            return 0;
        }
    };
    // Only the session that owns the worktree may retire it. A nested claude inherits this
    // session's environment, and its SessionEnd must not remove the worktree its parent is using.
    if let Some(owner) = envs("ONELANE_CLAUDE_SESSION_ID") {
        if data["session_id"].as_str() != Some(owner.as_str()) {
            log(&c, json!({"event": "kept", "sid": w.sid, "why": "not_owner", "reason": why}));
            return 0;
        }
    }
    let st = git_in(&w.wt, &["status", "--porcelain"]);
    let clean = st.ok() && st.text().is_empty();
    let (_, landed) = head_landed(&c, &w.wt);
    // The worker asks wt::remove, which checks all of this again. This only saves a pointless start.
    let keep_own = !clean || landed != Answer::Yes;
    if keep_own {
        log(&c, json!({"event": "kept", "sid": w.sid, "clean": clean, "landed": format!("{landed:?}"), "reason": why}));
    }
    // The worker also retires the worktrees this session's subagents worked in, once landed.
    let job = json!({"sid": w.sid, "wt": w.wt, "main": w.main, "children_only": keep_own});
    let pid = spawn_detached(&["hook".to_string(), "worker-remove".to_string(), job.to_string()], &w.main);
    log(&c, json!({"event": "remove-spawned", "job": job, "worker_pid": pid, "reason": why}));
    0
}

pub fn worker_remove(job_text: &str) -> i32 {
    let job: Value = match serde_json::from_str(job_text) {
        Ok(j) => j,
        Err(_) => return 0,
    };
    // Wait for the exiting claude process to let go of the directory. Windows refuses to
    // delete a directory that is some process's cwd.
    sleep(5.0);
    let main = job["main"].as_str().unwrap_or("").to_string();
    let sid = job["sid"].as_str().unwrap_or("").to_string();
    let c = match Cfg::load(&Over { repo: Some(main), root: None, trunk: None }) {
        Ok(c) => c,
        Err(_) => return 0,
    };
    for child in children_of(&c, &sid) {
        // wt::remove refuses a dirty or unlanded worktree, so a child still working is left alone.
        // A child whose last submit is still landing gets up to a minute.
        let mut res = json!({});
        for _ in 0..12 {
            res = wt::remove(&c, Some(&child), None, false, false).unwrap_or_else(|e| json!({"ok": false, "reason": e}));
            let landing = res["reason"].as_str().map(|r| r.starts_with("unlanded")).unwrap_or(false);
            if !landing {
                break;
            }
            sleep(5.0);
        }
        log(&c, json!({"event": "removed-child", "sid": child, "parent": sid, "result": res}));
    }
    if job["children_only"].as_bool() == Some(true) {
        return 0;
    }
    let mut res = json!({});
    for _ in 0..6 {
        res = wt::remove(&c, Some(&sid), job["wt"].as_str(), false, false).unwrap_or_else(|e| json!({"ok": false, "reason": e}));
        if !res["reason"].as_str().map_or(false, |r| r.starts_with("in use")) {
            break;
        }
        sleep(5.0); // claude can take a while to exit
    }
    log(&c, json!({"event": "removed", "sid": sid, "result": res}));
    0
}

/// The worktrees `hook worktree-create` made for subagents of session `sid`.
fn children_of(c: &Cfg, sid: &str) -> Vec<String> {
    let md = wt::meta_dir(c);
    list_dir_names(&md)
        .into_iter()
        .filter(|n| n.ends_with(".json"))
        .filter_map(|n| read_json(&pj(&md, &n)))
        .filter(|m| m["kind"].as_str() == Some("claude-worktree") && m["parent"].as_str() == Some(sid))
        .filter_map(|m| m["sid"].as_str().map(|s| s.to_string()))
        .collect()
}
