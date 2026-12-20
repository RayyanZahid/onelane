//! End-to-end tests. Each one builds a throwaway repository in the temp directory and
//! drives the real `onelane` binary through its command line.

use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Env {
    dir: PathBuf,
    main: PathBuf,
    root: PathBuf,
    kept: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(args);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            c.env_remove(&k);
        }
    }
    let o = c.output().expect("git runs");
    assert!(o.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn setup(name: &str) -> Env {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("onelane-{}-{}-{}-{}", name, std::process::id(), n, nanos % 1_000_000));
    let main = dir.join("main");
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "user.email", "dev@example.com"]);
    git(&main, &["config", "user.name", "Dev"]);
    git(&main, &["config", "core.autocrlf", "false"]);
    git(&main, &["config", "commit.gpgsign", "false"]);
    std::fs::write(main.join(".gitignore"), ".venv\nout/\n").unwrap();
    std::fs::write(main.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    git(&main, &["add", "-A"]);
    git(&main, &["commit", "-q", "-m", "base"]);
    let e = Env { root: dir.join("wt"), kept: dir.join("kept"), main, dir };
    let (code, v) = onelane(&e, &["init"]);
    assert_eq!(code, 0, "init: {v}");
    e
}

fn run(e: &Env, cwd: &Path, args: &[&str], extra: &[(&str, &str)], stdin: Option<&str>) -> (i32, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_onelane"));
    c.args(args).current_dir(cwd);
    for k in ["ONELANE", "ONELANE_MAIN", "ONELANE_SESSION_WT", "ONELANE_SESSION_ID", "ONELANE_CLAUDE_SESSION_ID", "ONELANE_TRUNK", "ONELANE_GATE_CMD"] {
        c.env_remove(k);
    }
    c.env("ONELANE_ROOT", &e.root).env("ONELANE_KEPT", &e.kept);
    for (k, v) in extra {
        c.env(k, v);
    }
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().expect("onelane runs");
    if let Some(mut si) = child.stdin.take() {
        if let Some(text) = stdin {
            let _ = si.write_all(text.as_bytes());
        }
    }
    let o = child.wait_with_output().unwrap();
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string())
}

fn onelane(e: &Env, args: &[&str]) -> (i32, Value) {
    let (code, out) = run(e, &e.main, args, &[], None);
    let last = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("null");
    let v: Value = serde_json::from_str(last).unwrap_or_else(|_| panic!("not JSON from {args:?}: {out}"));
    (code, v)
}

/// Create a session worktree. Returns (sid, path).
fn session(e: &Env, id: &str) -> (String, PathBuf) {
    let (code, v) = onelane(e, &["wt", "create", "--session", id]);
    assert_eq!(code, 0, "create: {v}");
    (v["sid"].as_str().unwrap().to_string(), PathBuf::from(v["path"].as_str().unwrap()))
}

fn commit(path: &Path, file: &str, text: &str, msg: &str) {
    std::fs::write(path.join(file), text).unwrap();
    git(path, &["add", "-A"]);
    git(path, &["commit", "-q", "-m", msg]);
}

fn submit(e: &Env, sid: &str, more: &[&str]) -> (i32, Value) {
    let branch = format!("s/{sid}");
    let mut args = vec!["lander", "submit", "--session", sid, "--ref", &branch, "--wait", "--timeout", "60"];
    args.extend_from_slice(more);
    onelane(e, &args)
}

#[test]
fn state_from_before_the_rename_carries_over() {
    let e = setup("migrate");
    // A repository set up under the old name has .git/berth and no .git/onelane.
    let git_dir = e.main.join(".git");
    std::fs::rename(git_dir.join("onelane"), git_dir.join("berth")).unwrap();
    let (code, v) = onelane(&e, &["wt", "list"]);
    assert_eq!(code, 0, "{v}");
    assert!(git_dir.join("onelane").join("trunk").is_file(), "the trunk pin moved with the folder");
    assert!(!git_dir.join("berth").exists());
}

#[test]
fn a_clean_commit_lands_and_the_worktree_is_removed() {
    let e = setup("land");
    let (sid, path) = session(&e, "aaaa1111-2222-3333");
    assert_eq!(sid, "aaaa1111");
    assert_eq!(git(&path, &["config", "user.email"]), "dev+aaaa1111@example.com");
    commit(&path, "b.txt", "hello\n", "add b");

    let (code, v) = submit(&e, &sid, &[]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["state"], "landed", "{v}");
    assert!(e.main.join("b.txt").is_file(), "the main working tree moved with the branch");

    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["branch_deleted"], true, "{v}");
    assert!(!path.exists());
}

#[test]
fn a_second_session_is_replayed_onto_moved_trunk() {
    let e = setup("replay");
    let (s1, p1) = session(&e, "bbbb0001");
    let (s2, p2) = session(&e, "bbbb0002");
    commit(&p1, "b.txt", "from one\n", "add b");
    commit(&p2, "c.txt", "from two\n", "add c");

    let (_, v1) = submit(&e, &s1, &[]);
    assert_eq!(v1["state"], "landed", "{v1}");
    let (_, v2) = submit(&e, &s2, &[]);
    assert_eq!(v2["state"], "landed", "{v2}");
    assert_ne!(v2["sha"], v2["head"], "a replayed land makes a new commit");
    assert!(e.main.join("b.txt").is_file() && e.main.join("c.txt").is_file());
    assert_eq!(git(&e.main, &["log", "-1", "--format=%ae"]), "dev+bbbb0002@example.com");
    assert_eq!(git(&e.main, &["log", "-1", "--format=%cn"]), "onelane-lander");

    // The branch is not an ancestor of trunk, yet every patch is on trunk: removal is allowed.
    let (code, v) = onelane(&e, &["wt", "remove", "--session", &s2]);
    assert_eq!(code, 0, "{v}");
    assert!(!p2.exists());
}

#[test]
fn a_conflict_bounces_and_keeps_the_work() {
    let e = setup("conflict");
    let (s1, p1) = session(&e, "cccc0001");
    let (s2, p2) = session(&e, "cccc0002");
    commit(&p1, "a.txt", "ONE from first\ntwo\nthree\n", "edit a");
    commit(&p2, "a.txt", "ONE from second\ntwo\nthree\n", "edit a differently");

    let (_, v1) = submit(&e, &s1, &[]);
    assert_eq!(v1["state"], "landed", "{v1}");
    let (code, v2) = submit(&e, &s2, &[]);
    assert_eq!(code, 1);
    assert_eq!(v2["state"], "bounced", "{v2}");
    assert_eq!(v2["reason"], "conflict", "{v2}");
    assert!(v2["files"].as_array().unwrap().iter().any(|f| f == "a.txt"), "{v2}");
    assert!(Path::new(v2["bounce_file"].as_str().unwrap()).is_file());

    let (code, v) = onelane(&e, &["wt", "remove", "--session", &s2]);
    assert_eq!(code, 1);
    assert!(v["reason"].as_str().unwrap().starts_with("unlanded"), "{v}");
    assert!(p2.exists());
}

#[test]
fn a_dirty_main_checkout_defers_then_bounces() {
    let e = setup("dirty");
    let (s1, p1) = session(&e, "dddd0001");
    commit(&p1, "a.txt", "one\ntwo\nthree\nfour\n", "append to a");
    std::fs::write(e.main.join("a.txt"), "someone is editing this in main\n").unwrap();

    let (code, v) = submit(&e, &s1, &["--max-tries", "1"]);
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["reason"], "main_dirty_overlap", "{v}");
    let on_disk = std::fs::read_to_string(e.main.join("a.txt")).unwrap();
    assert_eq!(on_disk, "someone is editing this in main\n", "the uncommitted edit in main is untouched");
}

#[test]
fn removal_spares_link_targets_and_keeps_ignored_files() {
    let e = setup("links");
    std::fs::create_dir_all(e.main.join(".venv")).unwrap();
    std::fs::write(e.main.join(".venv").join("keep.txt"), "shared\n").unwrap();

    let (sid, path) = session(&e, "eeee0001");
    assert!(path.join(".venv").join("keep.txt").is_file(), "the worktree sees main's .venv through a link");
    std::fs::create_dir_all(path.join("out")).unwrap();
    std::fs::write(path.join("out").join("report.txt"), "made by the session\n").unwrap();

    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 0, "{v}");
    assert!(!path.exists());
    assert!(e.main.join(".venv").join("keep.txt").is_file(), "the link's target survived");
    assert!(e.kept.join(&sid).join("out").join("report.txt").is_file(), "the ignored file was kept: {v}");
}

#[test]
fn a_dirty_worktree_is_not_removed() {
    let e = setup("dirtywt");
    let (sid, path) = session(&e, "ffff0001");
    std::fs::write(path.join("scratch.txt"), "not committed\n").unwrap();
    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 1);
    assert!(v["reason"].as_str().unwrap().starts_with("dirty"), "{v}");
    assert!(path.join("scratch.txt").is_file());
}

#[test]
fn the_secret_gate_bounces_a_credential() {
    let e = setup("secret");
    let (sid, path) = session(&e, "abab0001");
    let key = format!("aws_key = \"{}{}\"\n", "AKIA", "ABCDEFGHIJKLMNOP");
    commit(&path, "settings.txt", &key, "add settings");
    let (code, v) = submit(&e, &sid, &[]);
    assert_eq!(code, 1);
    assert_eq!(v["reason"], "gate_failed", "{v}");
    assert!(!e.main.join("settings.txt").exists());
}

#[test]
fn a_gate_command_can_refuse_a_land() {
    let e = setup("gate");
    let (sid, path) = session(&e, "acac0001");
    commit(&path, "b.txt", "hello\n", "add b");
    let (code, v) = submit(&e, &sid, &["--gate-cmd", "exit 3"]);
    assert_eq!(code, 1);
    assert_eq!(v["reason"], "gate_failed", "{v}");
    assert!(v["detail"].as_str().unwrap().contains("exit 3"), "{v}");
}

/// `git ls-files --error-unmatch b.txt` fails unless b.txt is in the checkout the gate runs in.
/// b.txt exists only in the candidate, so the gate passes only when it runs on the candidate.
const SEES_CANDIDATE: &str = "git ls-files --error-unmatch b.txt";

#[test]
fn gate_commands_run_on_the_candidate() {
    let e = setup("gatecand");
    std::fs::create_dir_all(e.main.join(".venv")).unwrap();
    std::fs::write(e.main.join(".venv").join("keep.txt"), "shared\n").unwrap();
    let (sid, path) = session(&e, "aeae0001");
    commit(&path, "b.txt", "hello\n", "add b");

    let (code, v) = submit(&e, &sid, &["--gate-cmd", SEES_CANDIDATE]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["state"], "landed", "{v}");
    let gate_dir = e.dir.join("wt.gate");
    assert!(!gate_dir.exists(), "the gate worktree is removed after the land");
    assert!(e.main.join(".venv").join("keep.txt").is_file(), "removing the gate worktree spared the linked .venv");
    let listed = git(&e.main, &["worktree", "list"]);
    assert!(!listed.contains("wt.gate"), "the gate worktree is unregistered: {listed}");
}

#[test]
fn gate_on_candidate_can_be_turned_off() {
    let e = setup("gatemain");
    let (sid, path) = session(&e, "afaf0001");
    commit(&path, "b.txt", "hello\n", "add b");
    let branch = format!("s/{sid}");
    let args = ["lander", "submit", "--session", &sid, "--ref", &branch, "--wait", "--timeout", "60", "--gate-cmd", SEES_CANDIDATE];
    let (code, out) = run(&e, &e.main, &args, &[("ONELANE_GATE_ON_CANDIDATE", "0")], None);
    let v: Value = serde_json::from_str(out.lines().rev().find(|l| !l.trim().is_empty()).unwrap()).unwrap();
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["reason"], "gate_failed", "in the main checkout the gate sees the old trunk: {v}");
}

#[test]
fn stop_holds_the_queue_and_resume_releases_it() {
    let e = setup("stop");
    let (sid, path) = session(&e, "adad0001");
    commit(&path, "b.txt", "hello\n", "add b");
    onelane(&e, &["lander", "stop"]);
    let branch = format!("s/{sid}");
    let (_, v) = onelane(&e, &["lander", "submit", "--session", &sid, "--ref", &branch]);
    assert_eq!(v["state"], "queued", "{v}");
    assert!(!e.main.join("b.txt").exists());

    onelane(&e, &["lander", "resume"]);
    let (code, out) = run(&e, &e.main, &["lander", "run", "--once"], &[], None);
    assert_eq!(code, 0, "{out}");
    assert!(e.main.join("b.txt").is_file());
    let (_, st) = onelane(&e, &["lander", "status", "--session", &sid]);
    assert_eq!(st[0]["state"], "landed", "{st}");
}

#[test]
fn sync_rebases_a_session_onto_trunk() {
    let e = setup("sync");
    let (s1, p1) = session(&e, "aeae0001");
    let (_s2, p2) = session(&e, "aeae0002");
    commit(&p1, "b.txt", "from one\n", "add b");
    submit(&e, &s1, &[]);
    commit(&p2, "c.txt", "from two\n", "add c");
    let p2s = p2.to_string_lossy().to_string();
    let (code, v) = onelane(&e, &["wt", "sync", "--path", &p2s]);
    assert_eq!(code, 0, "{v}");
    assert!(p2.join("b.txt").is_file(), "the session now has trunk's file");
}

#[test]
fn init_pins_trunk_against_a_checkout_in_main() {
    let e = setup("pin");
    let (sid, path) = session(&e, "baba0001");
    commit(&path, "b.txt", "hello\n", "add b");
    // Someone switches the main checkout to another branch. Trunk must stay main.
    git(&e.main, &["switch", "-q", "-c", "experiment"]);
    let (code, v) = submit(&e, &sid, &["--max-tries", "1"]);
    assert_eq!(code, 1, "{v}");
    assert_eq!(v["reason"], "main_not_on_trunk", "{v}");
    assert_eq!(git(&e.main, &["rev-parse", "experiment"]), git(&e.main, &["rev-parse", "main"]), "neither branch moved");
}

#[test]
fn the_background_worker_retries_a_deferred_land() {
    let e = setup("defer");
    let (_sid, path) = session(&e, "bcbc0001");
    let ps = path.to_string_lossy().to_string();
    let ms = e.main.to_string_lossy().to_string();
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
    let input = serde_json::json!({"cwd": ps}).to_string();

    commit(&path, "a.txt", "one\ntwo\nthree\nfour\n", "append to a");
    std::fs::write(e.main.join("a.txt"), "half-done edit in main\n").unwrap();
    let started = Instant::now();
    let (code, _) = run(&e, &path, &["hook", "stop"], &env, Some(&input));
    assert_eq!(code, 0);
    // The worker may retry for a minute. The hook itself must return at once, or Claude Code
    // waits on it at the end of the turn.
    assert!(started.elapsed() < Duration::from_secs(10), "the Stop hook waited for its worker: {:?}", started.elapsed());
    // Wait until the lander has tried once and deferred, then let the person finish their edit.
    let t0 = Instant::now();
    loop {
        let (_, st) = onelane(&e, &["lander", "status", "--session", "bcbc0001"]);
        if st[0]["tries"].as_u64().unwrap_or(0) >= 1 && st[0]["state"] == "queued" {
            assert_eq!(st[0]["reason"], "main_dirty_overlap", "{st}");
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(30), "the first try never deferred: {st}");
        std::thread::sleep(Duration::from_millis(100));
    }
    git(&e.main, &["checkout", "--", "a.txt"]);

    let t0 = Instant::now();
    let landed = || std::fs::read_to_string(e.main.join("a.txt")).unwrap_or_default().contains("four");
    while !landed() && t0.elapsed() < Duration::from_secs(90) {
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(landed(), "the worker kept retrying until the land went through");
}

#[test]
fn the_sweep_lands_a_dead_session_after_main_is_clean_again() {
    let e = setup("sweep");
    let (sid, path) = session(&e, "bebe0001");
    commit(&path, "a.txt", "one\ntwo\nthree\nfour\n", "append to a");
    std::fs::write(e.main.join("a.txt"), "half-done edit in main\n").unwrap();
    let (_, v) = submit(&e, &sid, &["--max-tries", "1"]);
    assert_eq!(v["reason"], "main_dirty_overlap", "{v}");
    git(&e.main, &["checkout", "--", "a.txt"]);

    // The session is gone (no recent activity), its commit unlanded, trunk unchanged.
    let sweep = |e: &Env| {
        let (code, out) = run(e, &e.main, &["wt", "sweep", "--submit-unlanded", "--idle-hours", "0"], &[("ONELANE_ACTIVE_HOURS", "0")], None);
        let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("not JSON: {out}"));
        (code, v)
    };
    let (_, v) = sweep(&e);
    assert_eq!(v["kept"][0]["submitted"]["state"], "landed", "{v}");
    assert!(std::fs::read_to_string(e.main.join("a.txt")).unwrap().contains("four"));

    let (code, v) = sweep(&e);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["removed"][0]["sid"], sid.as_str(), "{v}");
    assert!(!path.exists());
}

#[test]
fn a_foreign_branch_in_a_session_worktree_goes_to_a_person() {
    let e = setup("foreign");
    let (_sid, path) = session(&e, "bfbf0001");
    git(&path, &["switch", "-q", "-c", "side"]);
    commit(&path, "s.txt", "side work\n", "side work");
    let (code, out) = run(&e, &e.main, &["wt", "sweep", "--submit-unlanded", "--idle-hours", "0"], &[("ONELANE_ACTIVE_HOURS", "0")], None);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(code, 1, "a stranded worktree is reported: {v}");
    assert_eq!(v["needs_human_new"][0], "bfbf0001", "{v}");
    assert!(path.join("s.txt").is_file(), "nothing was removed");
    // Reported once. The next hourly run stays quiet about it.
    let (code, _) = run(&e, &e.main, &["wt", "sweep", "--submit-unlanded", "--idle-hours", "0"], &[("ONELANE_ACTIVE_HOURS", "0")], None);
    assert_eq!(code, 0);
}

#[test]
fn a_bounce_is_shown_once() {
    let e = setup("shown");
    let (s1, p1) = session(&e, "bdbd0001");
    let (s2, p2) = session(&e, "bdbd0002");
    commit(&p1, "a.txt", "ONE from first\ntwo\nthree\n", "edit a");
    commit(&p2, "a.txt", "ONE from second\ntwo\nthree\n", "edit a differently");
    submit(&e, &s1, &[]);
    let (_, v) = submit(&e, &s2, &[]);
    assert_eq!(v["reason"], "conflict", "{v}");

    let ps = p2.to_string_lossy().to_string();
    let ms = e.main.to_string_lossy().to_string();
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
    let input = serde_json::json!({"cwd": ps}).to_string();
    // The bounce reaches the session after its next tool call, in the middle of a turn.
    let (_, first) = run(&e, &p2, &["hook", "post-tool"], &env, Some(&input));
    let v: Value = serde_json::from_str(first.trim()).unwrap_or_else(|_| panic!("not JSON: {first}"));
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PostToolUse", "{v}");
    let ctx = v["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(ctx.contains("LANDING BOUNCE") && ctx.contains("a.txt"), "{ctx}");
    assert!(ctx.contains("Lander's fix:"), "the lander's own fix line is passed on: {ctx}");
    let (_, second) = run(&e, &p2, &["hook", "prompt"], &env, Some(&input));
    assert!(second.trim().is_empty(), "the same bounce is not shown twice: {second}");
    let (_, third) = run(&e, &p2, &["hook", "post-tool"], &env, Some(&input));
    assert!(third.trim().is_empty(), "nor after the next tool call: {third}");

    // The session that did not bounce sees nothing, and never runs git to find that out.
    let p1s = p1.to_string_lossy().to_string();
    let env1 = [("ONELANE", "1"), ("ONELANE_SESSION_WT", p1s.as_str()), ("ONELANE_MAIN", ms.as_str())];
    let (_, other) = run(&e, &p1, &["hook", "prompt"], &env1, Some(&serde_json::json!({"cwd": p1s}).to_string()));
    assert!(other.trim().is_empty(), "{other}");
}

#[test]
fn the_stop_hook_blocks_dirty_and_submits_clean() {
    let e = setup("hook");
    let (_sid, path) = session(&e, "afaf0001");
    let ps = path.to_string_lossy().to_string();
    let ms = e.main.to_string_lossy().to_string();
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
    let input = serde_json::json!({"cwd": ps}).to_string();

    std::fs::write(path.join("h.txt"), "from the hook test\n").unwrap();
    let (code, out) = run(&e, &path, &["hook", "stop"], &env, Some(&input));
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("not JSON: {out}"));
    assert_eq!(v["decision"], "block", "{v}");
    let why = v["reason"].as_str().unwrap();
    assert!(why.contains("h.txt"), "the block names the uncommitted file: {why}");
    assert!(why.contains("one logical change"), "the block carries the commit guidance: {why}");

    // Outside a onelane session the hook stays silent.
    let (code, out) = run(&e, &path, &["hook", "stop"], &[], Some(&input));
    assert_eq!(code, 0);
    assert!(out.trim().is_empty(), "{out}");

    git(&path, &["add", "-A"]);
    git(&path, &["commit", "-q", "-m", "add h"]);
    let (code, out) = run(&e, &path, &["hook", "stop"], &env, Some(&input));
    assert_eq!(code, 0);
    assert!(out.trim().is_empty(), "a clean tree is not blocked: {out}");

    // The submit runs in a background worker.
    let t0 = Instant::now();
    while !e.main.join("h.txt").is_file() && t0.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(e.main.join("h.txt").is_file(), "the background worker landed the commit");
}

// ------------------------------------------------------------------ incident tests
// Each one is ported from the original suite, where it guards a real past failure.

fn hook_env(e: &Env, wt: &Path) -> (String, String) {
    (wt.to_string_lossy().to_string(), e.main.to_string_lossy().to_string())
}

#[test]
fn the_stop_hook_blocks_only_once_per_turn() {
    let e = setup("loop");
    let (_sid, path) = session(&e, "caca0001");
    let (ps, ms) = hook_env(&e, &path);
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
    std::fs::write(path.join("x.txt"), "uncommitted\n").unwrap();
    let again = serde_json::json!({"cwd": ps, "stop_hook_active": true}).to_string();
    let (code, out) = run(&e, &path, &["hook", "stop"], &env, Some(&again));
    assert_eq!(code, 0);
    assert!(out.trim().is_empty(), "a second block in the same turn would loop forever: {out}");
}

#[test]
fn session_end_removes_only_the_owners_finished_worktree() {
    let e = setup("owner");
    let (_s1, p1) = session(&e, "cbcb0001");
    let (ps, ms) = hook_env(&e, &p1);
    let env = |owner: &str| -> Vec<(&'static str, String)> {
        vec![
            ("ONELANE", "1".to_string()),
            ("ONELANE_SESSION_WT", ps.clone()),
            ("ONELANE_MAIN", ms.clone()),
            ("ONELANE_CLAUDE_SESSION_ID", owner.to_string()),
        ]
    };
    let call = |owner: &'static str, input: Value| {
        let pairs = env(owner);
        let refs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
        run(&e, &p1, &["hook", "session-end"], &refs, Some(&input.to_string()))
    };
    let wait_gone = |p: &Path, secs: u64| {
        let t0 = Instant::now();
        while p.exists() && t0.elapsed() < Duration::from_secs(secs) {
            std::thread::sleep(Duration::from_millis(250));
        }
    };

    // A nested claude inherits the parent's environment. Its exit must not remove the parent's worktree.
    call("parent-id", serde_json::json!({"cwd": ps, "session_id": "child-id", "reason": "other"}));
    // /clear and /resume keep the same process running in this folder.
    call("parent-id", serde_json::json!({"cwd": ps, "session_id": "parent-id", "reason": "clear"}));
    call("parent-id", serde_json::json!({"cwd": ps, "session_id": "parent-id", "reason": "resume"}));
    wait_gone(&p1, 8);
    assert!(p1.exists(), "none of those may remove the worktree");

    // Unlanded work keeps the worktree, even for the owner.
    commit(&p1, "u.txt", "not landed\n", "unlanded work");
    call("parent-id", serde_json::json!({"cwd": ps, "session_id": "parent-id", "reason": "other"}));
    wait_gone(&p1, 8);
    assert!(p1.exists(), "unlanded work keeps the worktree");

    // Landed and clean: the owner's exit removes it, after the worker's short wait.
    submit(&e, "cbcb0001", &[]);
    call("parent-id", serde_json::json!({"cwd": ps, "session_id": "parent-id", "reason": "other"}));
    wait_gone(&p1, 30);
    assert!(!p1.exists(), "the owner's exit removed its landed worktree");
}

#[test]
fn create_refuses_without_per_worktree_config() {
    let e = setup("noext");
    git(&e.main, &["config", "extensions.worktreeConfig", "false"]);
    let (code, v) = onelane(&e, &["wt", "create", "--session", "cccc9999"]);
    assert_eq!(code, 1);
    assert!(v["reason"].as_str().unwrap().contains("onelane init"), "{v}");
    assert!(git(&e.main, &["config", "--get-all", "user.email"]).lines().count() == 1, "no session identity reached the shared config");
}

#[test]
fn parallel_creates_leave_the_shared_config_untouched() {
    let e = setup("parallel");
    let config = e.main.join(".git").join("config");
    let before = std::fs::read(&config).unwrap();
    std::thread::scope(|s| {
        for i in 0..5 {
            let e = &e;
            s.spawn(move || {
                let id = format!("cdcd000{i}");
                let (code, out) = run(e, &e.main, &["wt", "create", "--session", &id], &[], None);
                assert_eq!(code, 0, "{out}");
            });
        }
    });
    let after = std::fs::read(&config).unwrap();
    assert_eq!(String::from_utf8_lossy(&before), String::from_utf8_lossy(&after), "the shared .git/config changed");
    let (_, list) = onelane(&e, &["wt", "list"]);
    assert_eq!(list.as_array().unwrap().len(), 5, "{list}");
}

#[test]
fn submitting_the_same_head_twice_queues_it_once() {
    let e = setup("idem");
    let (sid, path) = session(&e, "cece0001");
    commit(&path, "b.txt", "hello\n", "add b");
    onelane(&e, &["lander", "stop"]);
    let branch = format!("s/{sid}");
    let (_, a) = onelane(&e, &["lander", "submit", "--session", &sid, "--ref", &branch]);
    let (_, b) = onelane(&e, &["lander", "submit", "--session", &sid, "--ref", &branch]);
    assert_eq!(a["entry_id"], b["entry_id"], "{a} {b}");
    let (_, st) = onelane(&e, &["lander", "status", "--session", &sid]);
    assert_eq!(st.as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn a_bad_entry_in_a_batch_bounces_alone() {
    let e = setup("batch");
    let (s1, p1) = session(&e, "cfcf0001");
    let (s2, p2) = session(&e, "cfcf0002");
    commit(&p1, "good.txt", "fine\n", "good change");
    let key = format!("aws_key = \"{}{}\"\n", "AKIA", "ABCDEFGHIJKLMNOP");
    commit(&p2, "bad.txt", &key, "bad change");
    onelane(&e, &["lander", "stop"]);
    for s in [&s1, &s2] {
        let branch = format!("s/{s}");
        let (_, v) = onelane(&e, &["lander", "submit", "--session", s, "--ref", &branch]);
        assert_eq!(v["state"], "queued", "{v}");
    }
    onelane(&e, &["lander", "resume"]);
    let (code, out) = run(&e, &e.main, &["lander", "run", "--once", "--batch", "2"], &[], None);
    assert_eq!(code, 0, "{out}");
    let (_, a) = onelane(&e, &["lander", "status", "--session", &s1]);
    let (_, b) = onelane(&e, &["lander", "status", "--session", &s2]);
    assert_eq!(a[0]["state"], "landed", "{a}");
    assert_eq!(b[0]["state"], "bounced", "{b}");
    assert_eq!(b[0]["reason"], "gate_failed", "{b}");
    assert!(e.main.join("good.txt").is_file() && !e.main.join("bad.txt").exists());
}

#[test]
fn a_session_with_recent_commits_is_alive_whatever_its_launcher_pid_says() {
    let e = setup("alive");
    // A pid that is certainly gone. A session resumed into another worktree keeps working
    // there while that worktree's recorded launcher is long dead.
    let (code, v) = onelane(&e, &["wt", "create", "--session", "d0d00001", "--pid", "4000000"]);
    assert_eq!(code, 0, "{v}");
    let path = PathBuf::from(v["path"].as_str().unwrap());
    commit(&path, "w.txt", "fresh work\n", "fresh work");
    let (code, out) = run(&e, &e.main, &["wt", "sweep", "--submit-unlanded", "--idle-hours", "0"], &[], None);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["kept"][0]["why"], "session alive", "{v}");
    assert!(e.main.join("w.txt").exists() == false, "a live session's branch is not landed for it");
    assert!(path.exists());
}

#[test]
fn env_is_copied_into_a_session() {
    let e = setup("envcopy");
    std::fs::write(e.main.join(".env"), "PORT=3000\n").unwrap();
    let (_, path) = session(&e, "baba0001");
    assert_eq!(std::fs::read_to_string(path.join(".env")).unwrap(), "PORT=3000\n");
    std::fs::write(path.join(".env"), "PORT=8001\n").unwrap();
    assert_eq!(std::fs::read_to_string(e.main.join(".env")).unwrap(), "PORT=3000\n", "a session's edit stays in the session");
}

#[test]
fn worktreeinclude_copies_untracked_files() {
    let e = setup("include");
    std::fs::write(e.main.join(".worktreeinclude"), "*.local\ncerts/\n").unwrap();
    std::fs::write(e.main.join("app.local"), "secret=1\n").unwrap();
    std::fs::create_dir_all(e.main.join("certs")).unwrap();
    std::fs::write(e.main.join("certs").join("dev.pem"), "cert\n").unwrap();
    std::fs::write(e.main.join("notes.txt"), "not listed\n").unwrap();
    let (_, path) = session(&e, "baba0002");
    assert!(path.join("app.local").is_file());
    assert!(path.join("certs").join("dev.pem").is_file());
    assert!(!path.join("notes.txt").exists(), "only files .worktreeinclude matches are copied");
}

#[test]
fn each_session_gets_its_own_ports() {
    let e = setup("ports");
    let (_, v1) = onelane(&e, &["wt", "create", "--session", "baba0003"]);
    let (_, v2) = onelane(&e, &["wt", "create", "--session", "baba0004"]);
    let (p1, p2) = (v1["port"].as_u64().unwrap(), v2["port"].as_u64().unwrap());
    assert!(p1.abs_diff(p2) >= 10, "{p1} and {p2} overlap");
    let (_, again) = onelane(&e, &["wt", "create", "--session", "baba0003"]);
    assert_eq!(again["port"].as_u64(), Some(p1), "a reused worktree keeps its port: {again}");
    let (code, r) = onelane(&e, &["wt", "remove", "--session", "baba0003"]);
    assert_eq!(code, 0, "{r}");
    let (_, v3) = onelane(&e, &["wt", "create", "--session", "baba0005"]);
    assert_eq!(v3["port"].as_u64(), Some(p1), "a removed session's ports are reused: {v3}");
}

#[test]
fn setup_commands_run_in_a_new_worktree() {
    let e = setup("setupcmd");
    let cfg = serde_json::json!({"setup": ["echo ready> setup-ran.txt", "exit 4", "echo never> never.txt"]});
    std::fs::write(e.main.join(".onelane.json"), cfg.to_string()).unwrap();
    let (code, v) = onelane(&e, &["wt", "create", "--session", "baba0006"]);
    assert_eq!(code, 0, "a failing setup step does not fail the create: {v}");
    let path = PathBuf::from(v["path"].as_str().unwrap());
    assert!(path.join("setup-ran.txt").is_file(), "{v}");
    assert_eq!(v["setup"][1]["exit"], 4, "{v}");
    assert!(!path.join("never.txt").exists(), "setup stops at the first failure: {v}");
}

#[test]
fn two_sessions_cannot_land_the_same_sequence_number() {
    let e = setup("sequence");
    let cfg = serde_json::json!({"sequence_dirs": ["migrations"]});
    std::fs::write(e.main.join(".onelane.json"), cfg.to_string()).unwrap();
    std::fs::create_dir_all(e.main.join("migrations")).unwrap();
    std::fs::write(e.main.join("migrations").join("0003-init.sql"), "init\n").unwrap();
    git(&e.main, &["add", "-A"]);
    git(&e.main, &["commit", "-q", "-m", "migrations"]);
    let (s1, p1) = session(&e, "baba0007");
    let (s2, p2) = session(&e, "baba0008");
    commit(&p1, "migrations/0004-add-users.sql", "users\n", "add users");
    commit(&p2, "migrations/0004-add-orders.sql", "orders\n", "add orders");

    let (_, v1) = submit(&e, &s1, &[]);
    assert_eq!(v1["state"], "landed", "{v1}");
    let (code, v2) = submit(&e, &s2, &[]);
    assert_eq!(code, 1, "{v2}");
    assert_eq!(v2["reason"], "gate_failed", "{v2}");
    let detail = v2["detail"].as_str().unwrap();
    assert!(detail.contains("0004") && detail.contains("0005"), "the bounce names the next free number: {detail}");
    assert!(!e.main.join("migrations").join("0004-add-orders.sql").exists());
}

fn hook_out(out: &str) -> String {
    out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string()
}

#[test]
fn a_subagent_worktree_is_a_session_that_lands() {
    let e = setup("subagent");
    let (_, parent) = session(&e, "baba0009");
    commit(&parent, "p.txt", "parent work\n", "parent work");
    let ps = parent.to_string_lossy().to_string();
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str())];

    let input = serde_json::json!({"cwd": ps, "session_id": "claude-1", "name": "agent-a1", "hook_event_name": "WorktreeCreate"}).to_string();
    let (code, out) = run(&e, &parent, &["hook", "worktree-create"], &env, Some(&input));
    assert_eq!(code, 0, "{out}");
    let child = PathBuf::from(hook_out(&out));
    // Compare names only: the temp folder can be spelled two ways on Windows (RUNNER~1).
    let child_sid = child.file_name().unwrap().to_string_lossy().to_string();
    assert_eq!(child.parent().unwrap().file_name().unwrap(), "wt", "the subagent's worktree sits with the sessions: {}", child.display());
    assert!(child.join("p.txt").is_file(), "it starts from the parent's HEAD");
    assert!(!parent.join(".claude").exists(), "nothing appears inside the parent's worktree");
    let (_, rows) = onelane(&e, &["wt", "list"]);
    let found = rows.as_array().unwrap().iter().any(|r| r["sid"].as_str() == Some(child_sid.as_str()) && r["registered"] == true);
    assert!(found, "{rows}");

    commit(&child, "c.txt", "subagent work\n", "subagent work");
    let cs = child.to_string_lossy().to_string();
    let input = serde_json::json!({"cwd": ps, "worktree_path": cs, "hook_event_name": "WorktreeRemove"}).to_string();
    let (code, out) = run(&e, &parent, &["hook", "worktree-remove"], &env, Some(&input));
    assert_eq!(code, 0, "{out}");
    assert!(e.main.join("c.txt").is_file(), "the subagent's commit landed before removal");
    assert!(!child.exists());
}

/// Measured with Claude Code 2.1.333 on 2026-12-01: SubagentStop arrives with `cwd` set to the
/// subagent's worktree and the parent's ONELANE_SESSION_WT still in the environment, and
/// WorktreeRemove never comes for a subagent.
#[test]
fn subagent_stop_asks_for_a_commit_then_lands_it() {
    let e = setup("substop");
    let (_, parent) = session(&e, "baba0010");
    let ps = parent.to_string_lossy().to_string();
    let ms = e.main.to_string_lossy().to_string();
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
    let input = serde_json::json!({"cwd": ps, "session_id": "claude-3", "name": "agent-c3"}).to_string();
    let (code, out) = run(&e, &parent, &["hook", "worktree-create"], &env, Some(&input));
    assert_eq!(code, 0, "{out}");
    let child = PathBuf::from(hook_out(&out));
    let cs = child.to_string_lossy().to_string();

    std::fs::write(child.join("draft.txt"), "draft\n").unwrap();
    let stop = serde_json::json!({"cwd": cs, "agent_id": "a1", "agent_type": "worker", "stop_hook_active": false}).to_string();
    let (_, out) = run(&e, &child, &["hook", "subagent-stop"], &env, Some(&stop));
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("not JSON: {out}"));
    assert_eq!(v["decision"], "block", "a dirty subagent is asked to commit: {v}");

    git(&child, &["add", "-A"]);
    git(&child, &["commit", "-q", "-m", "add draft"]);
    let stop = serde_json::json!({"cwd": cs, "agent_id": "a1", "agent_type": "worker", "stop_hook_active": true}).to_string();
    let (code, out) = run(&e, &child, &["hook", "subagent-stop"], &env, Some(&stop));
    assert_eq!(code, 0, "{out}");
    let t0 = Instant::now();
    while !e.main.join("draft.txt").exists() && t0.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(e.main.join("draft.txt").is_file(), "the subagent's commit landed without waiting for the sweep");

    // The parent's SessionEnd retires the landed subagent worktree along with its own.
    let end = serde_json::json!({"cwd": ps, "reason": "other"}).to_string();
    let (code, _) = run(&e, &parent, &["hook", "session-end"], &env, Some(&end));
    assert_eq!(code, 0);
    let t0 = Instant::now();
    while (child.exists() || parent.exists()) && t0.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(!child.exists(), "the subagent's worktree is removed");
    assert!(!parent.exists(), "and so is the session's own");
}

#[test]
fn a_dirty_subagent_worktree_is_kept() {
    let e = setup("subdirty");
    let ms = e.main.to_string_lossy().to_string();
    let input = serde_json::json!({"cwd": ms, "session_id": "claude-2", "name": "agent-b2"}).to_string();
    let (code, out) = run(&e, &e.main, &["hook", "worktree-create"], &[], Some(&input));
    assert_eq!(code, 0, "{out}");
    let child = PathBuf::from(hook_out(&out));
    std::fs::write(child.join("wip.txt"), "not committed\n").unwrap();
    let input = serde_json::json!({"cwd": ms, "worktree_path": child.to_string_lossy()}).to_string();
    let (code, _) = run(&e, &e.main, &["hook", "worktree-remove"], &[], Some(&input));
    assert_eq!(code, 1, "removal is refused so Claude Code reports it");
    assert!(child.join("wip.txt").is_file());
}

#[test]
fn worktree_create_outside_onelane_does_what_claude_code_would() {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("onelane-plain-{}-{}", std::process::id(), nanos % 1_000_000));
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "dev@example.com"]);
    git(&repo, &["config", "user.name", "Dev"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let e = Env { root: dir.join("wt"), kept: dir.join("kept"), main: repo.clone(), dir };

    let rs = repo.to_string_lossy().to_string();
    let input = serde_json::json!({"cwd": rs, "name": "feature-x"}).to_string();
    let (code, out) = run(&e, &repo, &["hook", "worktree-create"], &[], Some(&input));
    assert_eq!(code, 0, "{out}");
    let path = PathBuf::from(hook_out(&out));
    assert!(path.ends_with(Path::new(".claude").join("worktrees").join("feature-x")), "{}", path.display());
    assert!(path.join("a.txt").is_file());
    assert!(!repo.join(".git").join("onelane").join("trunk").exists(), "the repository was not set up for onelane");

    let input = serde_json::json!({"cwd": rs, "worktree_path": path.to_string_lossy()}).to_string();
    let (code, out) = run(&e, &repo, &["hook", "worktree-remove"], &[], Some(&input));
    assert_eq!(code, 0, "{out}");
    assert!(!path.exists());
}

// ------------------------------------------------------------------ no work is ever lost
// Each case lost a commit in 0.4.0 (2026-12-20).

/// The session merges trunk and puts a file in the merge commit that no plain commit holds.
fn merge_with_own_work(e: &Env, path: &Path) {
    commit(&e.main, "trunk.txt", "trunk\n", "trunk moves");
    git(path, &["merge", "-q", "--no-commit", "--no-ff", "main"]);
    commit(path, "only_in_merge.txt", "resolution\n", "merge main, with a fix in the merge");
}

#[test]
fn work_that_only_a_merge_commit_holds_is_kept_and_can_land() {
    let e = setup("merge");
    let (sid, path) = session(&e, "d0d00001");
    merge_with_own_work(&e, &path);
    assert_eq!(git(&path, &["cherry", "main", "HEAD"]), "", "git cherry does not see it, which is the trap");

    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 1, "{v}");
    assert!(v["reason"].as_str().unwrap().starts_with("unlanded"), "{v}");

    commit(&e.main, "trunk2.txt", "again\n", "trunk moves again");
    let (code, v) = onelane(&e, &["wt", "sync", "--path", &path.to_string_lossy()]);
    assert_eq!(code, 1);
    assert_eq!(v["step"], "merge_commit", "a rebase would drop the merge: {v}");
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["reason"], "merge_commit", "{v}");
    assert!(path.join("only_in_merge.txt").is_file());

    // The steps the bounce names keep the work, and the result lands.
    git(&path, &["merge", "-q", "main"]);
    let base = git(&path, &["merge-base", "HEAD", "main"]);
    git(&path, &["reset", "-q", "--soft", &base]);
    git(&path, &["commit", "-q", "-m", "flattened"]);
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    assert!(e.main.join("only_in_merge.txt").is_file());
    assert_eq!(onelane(&e, &["wt", "remove", "--session", &sid]).0, 0);
}

#[test]
fn the_hooks_submit_a_merge_and_keep_its_worktree() {
    let e = setup("mergehook");
    let (sid, path) = session(&e, "d0d00002");
    merge_with_own_work(&e, &path);
    commit(&e.main, "trunk2.txt", "again\n", "trunk moves again"); // so it cannot simply fast-forward
    let (ps, ms) = hook_env(&e, &path);
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str()), ("ONELANE_CLAUDE_SESSION_ID", "own")];
    let input = serde_json::json!({"cwd": ps, "session_id": "own", "reason": "other"}).to_string();
    run(&e, &path, &["hook", "stop"], &env, Some(&input));
    let bounce = e.main.join(".git").join("onelane").join("bounces").join(format!("{sid}.json"));
    let t0 = Instant::now();
    while !bounce.is_file() && t0.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let (_, shown) = run(&e, &path, &["hook", "prompt"], &env, Some(&input));
    assert!(shown.contains("merge_commit") && !shown.contains("onelane wt sync"), "never advise a rebase here: {shown}");
    run(&e, &path, &["hook", "session-end"], &env, Some(&input));
    std::thread::sleep(Duration::from_secs(7)); // the remove worker waits 5 s first
    assert!(path.join("only_in_merge.txt").is_file(), "the session's exit kept the work");
}

#[test]
fn commits_on_a_detached_head_are_kept_and_a_forced_remove_rescues_them() {
    for drop_branch in [false, true] {
        let e = setup("detached");
        let (sid, path) = session(&e, "d0d00003");
        git(&path, &["checkout", "-q", "--detach"]);
        commit(&path, "d.txt", "detached work\n", "detached work");
        let head = git(&path, &["rev-parse", "HEAD"]);
        if drop_branch {
            git(&e.main, &["branch", "-q", "-D", &format!("s/{sid}")]);
        }
        let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
        assert_eq!(code, 1, "{v}");
        assert!(v["reason"].as_str().unwrap().contains(&head[..8]), "{v}");
        let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid, "--force"]);
        assert_eq!(code, 0, "{v}");
        assert!(!path.exists());
        assert!(git(&e.main, &["for-each-ref", "--contains", &head, "refs/rescue"]).contains(&head), "{v}");
    }
}

#[test]
fn a_worktree_git_cannot_read_is_kept() {
    let e = setup("unreadable");
    let (sid, path) = session(&e, "d0d00004");
    std::fs::write(path.join("u.txt"), "untracked work\n").unwrap();
    std::fs::write(Path::new(&git(&path, &["rev-parse", "--absolute-git-dir"])).join("index"), "garbage").unwrap();
    let (code, out) = run(&e, &e.main, &["wt", "remove", "--session", &sid], &[("ONELANE_NO_KEEP", "1")], None);
    assert_eq!(code, 1);
    assert!(out.contains("status unreadable"), "{out}");
    assert!(path.join("u.txt").is_file());
}

#[test]
fn a_land_that_was_never_written_down_is_not_bounced() {
    // The lander died after moving trunk and before recording it, and trunk then changed the same line.
    let e = setup("crash");
    let (sid, path) = session(&e, "d0d00005");
    commit(&path, "a.txt", "one\nSESSION\nthree\n", "session edit");
    commit(&e.main, "other.txt", "x\n", "trunk moves");
    git(&e.main, &["cherry-pick", &format!("s/{sid}")]);
    let rec = e.main.join(".git/onelane/landed");
    std::fs::create_dir_all(&rec).unwrap();
    std::fs::write(rec.join(git(&path, &["rev-parse", "HEAD"])), git(&e.main, &["rev-parse", "HEAD"]) + "\n").unwrap();
    commit(&e.main, "a.txt", "one\nLATER\nthree\n", "a later edit of the same line");
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    assert_eq!(std::fs::read_to_string(e.main.join("a.txt")).unwrap(), "one\nLATER\nthree\n");
}

#[test]
fn the_secret_gate_reads_files_marked_binary() {
    let e = setup("binsecret");
    commit(&e.main, ".gitattributes", "*.cfg binary\n", "mark cfg files binary");
    let (sid, path) = session(&e, "d0d00006");
    let token = format!("{}{}", "ghp_", "a".repeat(36));
    commit(&path, "x.cfg", &format!("token = {token}\n"), "add config");
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["reason"], "gate_failed", "{v}");
}

/// Is this file in any ref, in any worktree's commit, or on a worktree's disk?
fn findable(e: &Env, token: &str) -> bool {
    let mut tips: Vec<String> = git(&e.main, &["for-each-ref", "--format=%(objectname)"]).lines().map(|x| x.to_string()).collect();
    for line in git(&e.main, &["worktree", "list", "--porcelain"]).lines() {
        if let Some(h) = line.strip_prefix("HEAD ") {
            tips.push(h.to_string());
        }
        if let Some(p) = line.strip_prefix("worktree ") {
            if Path::new(p).join(token).is_file() {
                return true;
            }
        }
    }
    tips.sort();
    tips.dedup();
    tips.iter().any(|t| !git(&e.main, &["ls-tree", "--name-only", t, "--", token]).is_empty())
}

/// Random sessions against a real git. Every piece of work is a file with its own name, so "nothing
/// is lost" means every name can still be found after every step. ONELANE_FUZZ_SEEDS sets how many.
#[test]
fn random_sessions_never_lose_work() {
    let seeds: u64 = std::env::var("ONELANE_FUZZ_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
    let first: u64 = std::env::var("ONELANE_FUZZ_FIRST").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let (mut removed, mut landed, mut refused, mut spares) = (0, 0, 0, 0);
    for seed in first..first + seeds {
        let e = setup("random");
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut pick = |n: u64| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng % n
        };
        let mut tokens: Vec<String> = Vec::new();
        let mut log: Vec<String> = Vec::new();
        let mut indented: Vec<String> = Vec::new(); // blobs of the whitespace-only edits
        for step in 0..28 {
            let sid = format!("ab{:06}", pick(2));
            let path = e.root.join(&sid);
            if !path.is_dir() {
                session(&e, &sid);
            }
            let file = format!("w{seed}_{step}.txt");
            // A command that git refuses in the current state is part of the test, so its failure is fine.
            let try_git = |dir: &Path, args: &[&str]| {
                let mut c = Command::new("git");
                c.arg("-C").arg(dir).args(args).stdout(Stdio::null()).stderr(Stdio::null());
                c.status().map(|s| s.success()).unwrap_or(false)
            };
            let act = pick(17);
            log.push(format!("{step}: {sid} action {act}"));
            match act {
                0 | 1 | 2 => {
                    commit(&path, &file, "work\n", "work");
                    tokens.push(file);
                }
                3 => {
                    commit(&e.main, &file, "trunk\n", "trunk work");
                    tokens.push(file);
                }
                4 => {
                    if try_git(&path, &["merge", "-q", "--no-commit", "--no-ff", "main"]) {
                        commit(&path, &file, "merge\n", "merge with its own work");
                        tokens.push(file);
                    }
                }
                5 => {
                    try_git(&path, &["checkout", "-q", "--detach"]);
                }
                6 => {
                    // Back onto the session branch, only when that drops nothing from it.
                    let own = format!("s/{sid}");
                    let exists = try_git(&e.main, &["rev-parse", "--verify", "-q", &format!("refs/heads/{own}")]);
                    if !exists || try_git(&path, &["merge-base", "--is-ancestor", &own, "HEAD"]) {
                        try_git(&path, &["checkout", "-q", "-B", &own]);
                    }
                }
                7 => {
                    // Delete the branch, as a person tidying up might. Only when the worktree still holds it.
                    if try_git(&path, &["symbolic-ref", "-q", "HEAD"]) && try_git(&path, &["checkout", "-q", "--detach"]) {
                        let _ = try_git(&e.main, &["branch", "-q", "-D", &format!("s/{sid}")]);
                    }
                }
                8 => {
                    std::fs::write(path.join(&file), "not committed\n").unwrap();
                    tokens.push(file);
                }
                9 => {
                    let (_, out) = run(&e, &path, &["lander", "submit", "--session", &sid, "--wait", "--max-tries", "1"], &[], None);
                    landed += out.contains("\"state\":\"landed\"") as u32;
                }
                10 => {
                    run(&e, &path, &["wt", "sync", "--path", &path.to_string_lossy()], &[], None);
                    try_git(&path, &["rebase", "--abort"]);
                }
                13 | 14 | 15 => {
                    // Only the indentation changes, which git's patch comparison does not see.
                    let f = format!("indent_{sid}.txt");
                    let body = format!("{}text\n", " ".repeat(step + 1));
                    commit(&path, &f, &body, "indent");
                    indented.push(git(&path, &["rev-parse", &format!("HEAD:{f}")]));
                }
                11 => {
                    let (code, _) = onelane(&e, &["wt", "remove", "--session", &sid]);
                    if code == 0 { removed += 1 } else { refused += 1 }
                }
                12 => {
                    run(&e, &e.main, &["wt", "sweep", "--submit-unlanded", "--idle-hours", "0"], &[("ONELANE_ACTIVE_HOURS", "0")], None);
                }
                _ => {
                    // Make the spare, sometimes leave work in it, and take it.
                    let made = spare(&e, "fill");
                    let at = made["path"].as_str().map(PathBuf::from);
                    let how = pick(4);
                    log.push(format!("  spare {made} {how}"));
                    if let Some(at) = at {
                        if how == 0 {
                            std::fs::write(at.join(&file), "in the spare\n").unwrap();
                            tokens.push(file);
                        } else if how == 1 {
                            commit(&at, &file, "in the spare\n", "work in the spare");
                            tokens.push(file);
                        }
                    }
                    if how != 3 {
                        let got = spare(&e, "take");
                        if got["session"].is_string() {
                            assert_ready(&e, &got);
                            spares += 1;
                        }
                    }
                }
            }
            if !indented.is_empty() {
                let mut a: Vec<String> = ["rev-list", "--objects", "--all"].iter().map(|x| x.to_string()).collect();
                for l in git(&e.main, &["worktree", "list", "--porcelain"]).lines() {
                    a.extend(l.strip_prefix("HEAD ").map(|h| h.to_string()));
                }
                let held = git(&e.main, &a.iter().map(|x| x.as_str()).collect::<Vec<_>>());
                for b in &indented {
                    assert!(held.contains(b.as_str()), "seed {seed}: indentation {b} is gone\n{}", log.join("\n"));
                }
            }
            for t in &tokens {
                assert!(findable(&e, t), "seed {seed}: {t} is gone\n{}", log.join("\n"));
            }
        }
    }
    eprintln!("{seeds} seeds: {removed} removed, {landed} landed, {refused} refused, {spares} spares taken");
    if seeds >= 6 {
        assert!(removed > 0 && landed > 0 && refused > 0 && spares > 0, "the run must reach removals, lands and refusals");
    }
}

#[test]
fn a_worktree_nested_in_the_session_is_checked_before_the_session_goes() {
    let e = setup("nested");
    commit(&e.main, ".gitignore", ".venv\nout/\n.claude/\n", "ignore .claude");
    let (sid, path) = session(&e, "d0d00007");
    let sub = path.join(".claude").join("worktrees").join("agent-a1");
    git(&e.main, &["worktree", "add", "-q", "-b", "worktree-agent-a1", &sub.to_string_lossy(), &format!("s/{sid}")]);
    std::fs::write(sub.join("draft.txt"), "draft\n").unwrap();
    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 1, "{v}");
    assert!(v["reason"].as_str().unwrap().contains("uncommitted"), "{v}");
    commit(&sub, "draft.txt", "draft\n", "subagent work");
    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 1, "{v}");
    assert!(sub.join("draft.txt").is_file(), "{v}");
    let (_, v) = onelane(&e, &["lander", "submit", "--session", "sa000001", "--ref", "worktree-agent-a1", "--wait"]);
    assert_eq!(v["state"], "landed", "{v}");
    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 0, "{v}");
    assert!(!path.exists());
    assert_eq!(git(&e.main, &["branch", "--list", "worktree-agent-a1"]), "");
}

/// A session lands an indentation by replay, then indents the same line further.
fn indent_twice(e: &Env, sid: &str, path: &Path) {
    commit(path, "x.py", "def f():\n    a()\n    b()\n", "indent b");
    commit(&e.main, "other.txt", "x\n", "trunk moves, so the land is a replay");
    let (_, v) = submit(e, sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    commit(path, "x.py", "def f():\n    a()\n        b()\n", "indent b further");
    assert!(!git(path, &["cherry", "main", "HEAD"]).contains('+'), "git cherry calls it landed, which is the trap");
}

#[test]
fn a_commit_that_only_changes_whitespace_is_kept_and_lands() {
    for sync in [false, true] {
        let e = setup("white");
        commit(&e.main, "x.py", "def f():\n    a()\nb()\n", "x.py");
        let (sid, path) = session(&e, "d0d00008");
        indent_twice(&e, &sid, &path);
        let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
        assert_eq!(code, 1, "{v}");
        if sync {
            commit(&e.main, "other2.txt", "x\n", "trunk moves again");
            let (code, v) = onelane(&e, &["wt", "sync", "--path", &path.to_string_lossy()]);
            assert_eq!(code, 0, "{v}");
        }
        let (_, v) = submit(&e, &sid, &[]);
        assert_eq!(v["state"], "landed", "{v}");
        assert_eq!(std::fs::read_to_string(e.main.join("x.py")).unwrap(), "def f():\n    a()\n        b()\n");
        assert_eq!(onelane(&e, &["wt", "remove", "--session", &sid]).0, 0);
    }
}

#[test]
fn a_landed_session_is_removed_after_trunk_changes_the_same_lines() {
    let e = setup("later");
    let (sid, path) = session(&e, "d0d00009");
    commit(&path, "a.txt", "one\nSESSION\nthree\n", "session edit");
    commit(&e.main, "other.txt", "x\n", "trunk moves");
    assert_eq!(submit(&e, &sid, &[]).1["state"], "landed");
    commit(&e.main, "a.txt", "one\nLATER\nthree\n", "a later edit of the same line");
    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 0, "{v}");
}

// ------------------------------------------------------------------ settings, start, resume, spare, events

fn settings(e: &Env, v: Value) {
    std::fs::write(e.main.join(".onelane.json"), v.to_string()).unwrap();
    // Untracked in main, so it never counts as an edit there.
    std::fs::write(e.main.join(".git").join("info").join("exclude"), ".onelane.json\n").unwrap();
}

/// The real spelling of a path: no symlink, no Windows short name, no `\\?\`.
fn plain(p: &Path) -> String {
    let s = std::fs::canonicalize(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())).to_string_lossy().to_string();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

/// A stand-in for claude. It writes down the arguments, folder and environment it got.
const FAKE_CLAUDE: &str = r#"
use std::io::Write;
fn main() {
    let out = std::path::PathBuf::from(std::env::var("FAKE_CLAUDE_OUT").unwrap());
    let args: Vec<String> = std::env::args().skip(1).map(|a| a + "\0").collect();
    let env: Vec<String> = std::env::vars().map(|(k, v)| format!("{k}={v}\0")).collect();
    std::fs::write(out.join("cwd"), std::env::current_dir().unwrap().to_str().unwrap()).unwrap();
    std::fs::write(out.join("env"), env.concat()).unwrap();
    std::fs::write(out.join("args"), args.concat()).unwrap();
    println!("fake claude ran");
    std::io::stdout().flush().unwrap();
    if let Ok(ms) = std::env::var("FAKE_CLAUDE_MS") {
        std::thread::sleep(std::time::Duration::from_millis(ms.parse().unwrap()));
    }
    std::process::exit(7);
}
"#;

fn fake_claude(e: &Env) -> PathBuf {
    static BUILT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let exe = BUILT.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("onelane-fake-claude-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fake.rs"), FAKE_CLAUDE).unwrap();
        let exe = dir.join(format!("claude{}", std::env::consts::EXE_SUFFIX));
        let st = Command::new("rustc").arg("-o").arg(&exe).arg(dir.join("fake.rs")).current_dir(env!("CARGO_MANIFEST_DIR")).status();
        assert!(st.expect("rustc runs").success());
        exe
    });
    let bin = e.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let to = bin.join(exe.file_name().unwrap());
    if !to.exists() {
        std::fs::copy(exe, &to).unwrap();
    }
    bin
}

struct Started {
    code: i32,
    out: String,
    /// None when claude was never started.
    args: Option<Vec<String>>,
    cwd: String,
    env: std::collections::HashMap<String, String>,
}

/// Run `onelane start` with the stand-in claude on the PATH.
fn start(e: &Env, args: &[&str], extra: &[(&str, &str)], stdin: Option<&str>) -> Started {
    let bin = fake_claude(e);
    let out = e.dir.join(format!("started-{}", COUNTER.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&out).unwrap();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
    let cfg = e.dir.join("claude-home");
    let mut env = vec![("PATH", path.to_str().unwrap()), ("FAKE_CLAUDE_OUT", out.to_str().unwrap()), ("CLAUDE_CONFIG_DIR", cfg.to_str().unwrap())];
    env.extend_from_slice(extra);
    let mut all = vec!["start"];
    all.extend_from_slice(args);
    let (code, text) = run(e, &e.main, &all, &env, stdin);
    let read = |n: &str| std::fs::read_to_string(out.join(n)).ok();
    let list = |t: String| -> Vec<String> { t.split_terminator('\0').map(|x| x.to_string()).collect() };
    Started {
        code,
        out: text,
        args: read("args").map(list),
        cwd: read("cwd").unwrap_or_default(),
        env: read("env").map(list).unwrap_or_default().iter().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
    }
}

impl Started {
    fn args(&self) -> Vec<&str> {
        self.args.as_ref().unwrap_or_else(|| panic!("claude never started: {}", self.out)).iter().map(|x| x.as_str()).collect()
    }
}

/// Write a transcript where Claude Code would for a session started in `cwd`, `age` seconds old.
fn transcript(e: &Env, cwd: &str, id: &str, title: &str, age: u64) {
    let name: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let dir = e.dir.join("claude-home").join("projects").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let rows = [
        serde_json::json!({"type": "mode", "sessionId": id}),
        serde_json::json!({"type": "user", "cwd": cwd, "message": {"role": "user", "content": title}}),
        serde_json::json!({"type": "user", "cwd": e.dir.to_string_lossy(), "message": {"role": "user", "content": "after a cd"}}),
    ];
    let file = dir.join(format!("{id}.jsonl"));
    std::fs::write(&file, rows.map(|r| r.to_string() + "\n").concat()).unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
}

const ID_A: &str = "a1a1a1a1-0000-4000-8000-000000000001";
const ID_B: &str = "b2b2b2b2-0000-4000-8000-000000000002";
const ID_C: &str = "c3c3c3c3-0000-4000-8000-000000000003";

#[test]
fn identities_come_from_the_settings() {
    let e = setup("identity");
    settings(&e, serde_json::json!({"session_email": "team+{sid}@example.org", "session_name": "Team ({sid})", "lander_name": "merge-bot"}));
    let (s1, p1) = session(&e, "e1e10001");
    let (s2, p2) = session(&e, "e1e10002");
    commit(&p1, "b.txt", "one\n", "add b");
    commit(&p2, "c.txt", "two\n", "add c");
    submit(&e, &s1, &[]);
    let (_, v) = submit(&e, &s2, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    let who = git(&e.main, &["log", "-1", "--format=%an|%ae|%cn|%ce"]);
    assert_eq!(who, "Team (e1e10002)|team+e1e10002@example.org|merge-bot|team+lander@example.org");

    // `find` looks a session's commits up by that address.
    let (_, v) = onelane(&e, &["wt", "remove", "--session", &s1]);
    assert_eq!(v["ok"], true, "{v}");
    let (_, v) = onelane(&e, &["wt", "find", "b.txt"]);
    assert_eq!(v[0]["sid"], s1.as_str(), "{v}");
    let (_, v) = onelane(&e, &["wt", "find", "c.txt"]);
    assert_eq!(v, serde_json::json!([]), "another session's file is not this one's");

    settings(&e, serde_json::json!({"session_email": "team@example.org"}));
    let (code, v) = onelane(&e, &["wt", "create", "--session", "e1e10003"]);
    assert_eq!(code, 1);
    assert!(v["reason"].as_str().unwrap().contains("{sid}"), "{v}");
}

#[test]
fn start_passes_every_argument_to_claude_exactly() {
    let e = setup("exact");
    let hard = ["", "say \"hi\" to 'them'", "two\nlines\r\nand a tab\t", "ends in a backslash\\", "a\\\"b \\\\\"c\"", "%PATH% $HOME `x` ^& | > <", "caf\u{e9} \u{1f980}", "  "];
    let mut args = vec!["--full", "--model", "opus"];
    args.extend_from_slice(&hard);
    args.extend_from_slice(&["--", "--full", "-c", "--repo", "", "last \"one\"\n"]);
    let r = start(&e, &args, &[], None);
    assert_eq!(r.code, 7, "claude's exit code comes back");
    assert!(r.out.contains("fake claude ran"), "claude writes to the same stdout: {:?}", r.out);
    let got = r.args();
    assert_eq!(got[0], "--session-id");
    assert_eq!(got[1], r.env["ONELANE_CLAUDE_SESSION_ID"]);
    assert_eq!(&got[2..], &args[1..], "everything but onelane's own --full, which stood before the --");
}

#[cfg(windows)]
#[test]
fn start_runs_the_program_behind_an_npm_launcher() {
    let e = setup("shim");
    let bin = fake_claude(&e);
    let real = bin.join("node_modules").join("real.exe");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::rename(bin.join("claude.exe"), &real).unwrap();
    std::fs::write(bin.join("claude.cmd"), "@ECHO off\r\n\"%dp0%\\node_modules\\real.exe\"   %*\r\n").unwrap();
    let dir = e.dir.join("other");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.to_str().unwrap();
    let path = format!("{};{}", bin.display(), std::env::var("PATH").unwrap());
    let (code, _) = run(&e, &e.main, &["start", "two\nlines \"quoted\""], &[("PATH", path.as_str()), ("FAKE_CLAUDE_OUT", out)], None);
    assert_eq!(code, 7);
    assert!(std::fs::read_to_string(dir.join("args")).unwrap().ends_with("\0two\nlines \"quoted\"\0"));
}

#[test]
fn start_sets_the_configured_environment() {
    let e = setup("envmap");
    settings(&e, serde_json::json!({"env": {
        "APP_WT": "{worktree}", "APP_MAIN": "{main}", "APP_IDS": "{sid}/{session_id}/{other}", "APP_ON": 1, "ONELANE_SESSION_ID": "not this"
    }}));
    let r = start(&e, &["--session-id", ID_A], &[], None);
    assert_eq!(r.args(), ["--session-id", ID_A]);
    assert_eq!(r.env["APP_WT"], plain(&e.root.join("a1a1a1a1")));
    assert_eq!(r.env["APP_MAIN"], plain(&e.main));
    assert_eq!(r.env["APP_IDS"], format!("a1a1a1a1/{ID_A}/{{other}}"));
    assert_eq!(r.env["APP_ON"], "1");
    assert_eq!(r.env["ONELANE_SESSION_ID"], "a1a1a1a1", "onelane's own variables win");
    assert_eq!(plain(Path::new(&r.cwd)), plain(&e.root.join("a1a1a1a1")));

    let r = start(&e, &["hi"], &[("ONELANE", "0")], None);
    assert_eq!(r.args(), ["hi"]);
    assert!(!r.env.contains_key("APP_WT"), "ONELANE=0 runs claude as without onelane");
    assert_eq!(plain(Path::new(&r.cwd)), plain(&e.main));
}

#[test]
fn a_session_is_resumed_in_the_folder_it_started_in() {
    let e = setup("resume");
    let (_, p1) = session(&e, "a1a1a1a1");
    let wt = plain(&p1);
    let main = plain(&e.main);
    // B was branched off A with /branch: its transcript is in A's folder, under its own id.
    transcript(&e, &main, ID_C, "from the main checkout", 50);
    transcript(&e, &wt, ID_A, "the first session", 40);
    transcript(&e, &wt, ID_B, "the branched session", 30);
    // A folder beside the root whose name starts the same way belongs to something else.
    transcript(&e, &format!("{}-other", plain(&e.root)), "d4d4d4d4-0000-4000-8000-000000000004", "not ours", 1);

    // Nor does one that never says where it started, when no such worktree exists.
    let stray = e.dir.join("claude-home").join("projects").join(plain(&e.root).replace(|c: char| !c.is_ascii_alphanumeric(), "-") + "-task");
    std::fs::create_dir_all(&stray).unwrap();
    std::fs::write(stray.join("f6f6f6f6-0000-4000-8000-000000000006.jsonl"), "{}\n").unwrap();

    let r = start(&e, &["--model", "opus", "-c", "go on"], &[], None);
    assert_eq!(r.args(), ["--model", "opus", "--resume", ID_B, "go on"], "the newest session of this repository");
    assert_eq!(plain(Path::new(&r.cwd)), wt, "it goes on in the folder its transcript is in");
    assert_eq!(r.env["ONELANE_SESSION_ID"], "a1a1a1a1");
    assert_eq!(r.env["ONELANE_CLAUDE_SESSION_ID"], ID_B);
    assert!(!e.root.join("b2b2b2b2").exists(), "no empty worktree is made under the session's own id");

    for args in [vec!["--resume", ID_A], vec!["-r", "a1a1a1a1"], vec!["-r", "First Session"]] {
        let r = start(&e, &args, &[], None);
        assert_eq!(r.args(), ["--resume", ID_A], "{args:?}");
    }

    // A session of the main checkout goes on there, outside onelane, whatever started this one.
    let eq = format!("--resume={ID_C}");
    let r = start(&e, &[&eq], &[("ONELANE", "1"), ("ONELANE_SESSION_WT", &wt), ("ONELANE_SESSION_ID", "a1a1a1a1")], None);
    assert_eq!(r.args(), ["--resume", ID_C]);
    assert_eq!(plain(Path::new(&r.cwd)), main);
    assert!(!r.env.contains_key("ONELANE") && !r.env.contains_key("ONELANE_SESSION_WT"), "{:?}", r.env);

    // The list: 1 is B, 2 is A, 3 is the main checkout.
    let r = start(&e, &["-r"], &[], Some("2\n"));
    assert_eq!(r.args(), ["--resume", ID_A]);
    for (args, input) in [(vec!["-r"], ""), (vec!["-r"], "9\n"), (vec!["-r", "e5e5e5e5-0000-4000-8000-000000000005"], ""), (vec!["-r", "no such words"], "")] {
        let r = start(&e, &args, &[], Some(input));
        assert_eq!(r.code, 1, "{args:?}");
        assert!(r.args.is_none(), "claude is not started: {args:?}");
    }
    let (_, rows) = onelane(&e, &["wt", "list"]);
    assert_eq!(rows.as_array().unwrap().len(), 1, "resuming made no other worktree: {rows}");
}

#[test]
fn a_session_from_a_subfolder_or_a_removed_worktree_is_resumed() {
    let e = setup("resumesub");
    let (sid, p1) = session(&e, "a1a1a1a1");
    let sub = p1.join("docs");
    std::fs::create_dir_all(&sub).unwrap();
    let cwd = plain(&sub);
    transcript(&e, &cwd, ID_B, "started in docs", 5);
    let r = start(&e, &["-c"], &[], None);
    assert_eq!(plain(Path::new(&r.cwd)), cwd, "claude finds the session only from the same subfolder");
    assert_eq!(r.env["ONELANE_SESSION_WT"], plain(&p1));

    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 0, "{v}");
    let r = start(&e, &["-c"], &[], None);
    assert_eq!(r.args(), ["--resume", ID_B]);
    assert_eq!(plain(Path::new(&r.cwd)), cwd, "the worktree is made again at the same path");
    assert!(p1.join("a.txt").is_file());
}

fn spare(e: &Env, what: &str) -> Value {
    let cfg = e.dir.join("claude-home");
    let (_, out) = run(e, &e.main, &["wt", "spare", what], &[("CLAUDE_CONFIG_DIR", cfg.to_str().unwrap())], None);
    serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("not JSON: {out}"))
}

fn assert_ready(e: &Env, v: &Value) -> PathBuf {
    let path = PathBuf::from(v["path"].as_str().unwrap_or_else(|| panic!("no spare was handed out: {v}")));
    assert_eq!(git(&path, &["status", "--porcelain"]), "", "{v}");
    assert_eq!(git(&path, &["rev-parse", "HEAD"]), git(&e.main, &["rev-parse", "main"]), "{v}");
    path
}

#[test]
fn a_spare_is_taken_once_and_is_at_trunk() {
    let e = setup("spare");
    std::fs::write(e.main.join(".gitignore"), ".venv\nout/\n.env\n.built-for\n").unwrap();
    std::fs::write(e.main.join(".env"), "KEY=old\n").unwrap();
    commit(&e.main, "x.txt", "x\n", "ignore .env");
    settings(&e, serde_json::json!({"setup": ["git rev-parse HEAD > .built-for"]}));
    assert!(spare(&e, "take")["session"].is_null(), "none yet");
    let made = spare(&e, "fill");
    assert!(made["made"].is_string(), "{made}");
    assert_eq!(spare(&e, "fill")["why"], "there is one");

    commit(&e.main, "later.txt", "landed later\n", "later");
    std::fs::write(e.main.join(".env"), "KEY=new\n").unwrap();
    let got: Vec<Value> = std::thread::scope(|s| {
        let all: Vec<_> = (0..4).map(|_| s.spawn(|| spare(&e, "take"))).collect();
        all.into_iter().map(|t| t.join().unwrap()).filter(|v| v["session"].is_string()).collect()
    });
    assert_eq!(got.len(), 1, "two sessions never share one: {got:?}");
    let path = assert_ready(&e, &got[0]);
    assert!(path.join("later.txt").is_file());
    assert_eq!(std::fs::read_to_string(path.join(".env")).unwrap(), "KEY=new\n", "the copied files are fresh");
    let built = std::fs::read_to_string(path.join(".built-for")).unwrap();
    assert_eq!(built.trim(), git(&path, &["rev-parse", "HEAD"]), "setup ran again for the new trunk");
    let (_, v) = onelane(&e, &["wt", "create", "--session", got[0]["session"].as_str().unwrap()]);
    assert_eq!(v["reused"], true, "{v}");
}

#[test]
fn many_takers_at_once_never_share_a_spare() {
    let e = setup("sparerace");
    let sid = spare(&e, "fill")["made"].as_str().unwrap().to_string();
    let state = e.main.join(".git").join("onelane");
    let files = [state.join("spare.json"), state.join("worktrees").join(format!("{sid}.json"))];
    let unused = files.each_ref().map(|f| std::fs::read(f).unwrap());
    let mut wrong = Vec::new();
    let rounds = 60;
    for round in 0..rounds {
        // Put the same spare back as it was, which is much quicker than making one each time.
        for (f, text) in files.iter().zip(&unused) {
            std::fs::write(f, text).unwrap();
        }
        let gate = std::sync::Barrier::new(8);
        let got = std::thread::scope(|s| {
            let all: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        gate.wait();
                        let (_, out) = run(&e, &e.main, &["wt", "spare", "take"], &[], None);
                        serde_json::from_str::<Value>(out.trim()).is_ok_and(|v| v["session"].is_string())
                    })
                })
                .collect();
            all.into_iter().map(|t| t.join().unwrap()).filter(|got| *got).count()
        });
        if got != 1 {
            wrong.push((round, got));
        }
    }
    assert!(wrong.is_empty(), "exactly one of 8 takers gets the spare; in {} of {rounds} rounds it was not so (round, takers that got it): {wrong:?}", wrong.len());
}

#[test]
fn a_spare_changes_hands_only_under_its_lock() {
    let e = setup("sparelock");
    let state = e.main.join(".git").join("onelane");
    let record = state.join("spare.json");
    let lock = std::fs::File::options().create(true).truncate(false).write(true).open(state.join("spare-take.lock")).unwrap();

    lock.lock().unwrap();
    std::thread::scope(|s| {
        let fill = s.spawn(|| spare(&e, "fill"));
        let t0 = Instant::now();
        while !std::fs::read_dir(state.join("worktrees")).is_ok_and(|mut d| d.next().is_some()) && t0.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_secs(2));
        let early = record.exists();
        lock.unlock().unwrap();
        let made = fill.join().unwrap();
        assert!(!early, "fill writes no record while a take is going on");
        assert!(made["made"].is_string(), "{made}");
    });
    assert!(record.is_file());

    lock.lock().unwrap();
    let v = spare(&e, "take");
    let left = record.is_file();
    lock.unlock().unwrap();
    assert!(v["session"].is_null() && left, "no lock, no spare: {v}");
    assert_ready(&e, &spare(&e, "take"));
}

#[test]
fn a_spare_that_holds_work_or_was_used_is_not_handed_out() {
    let e = setup("sparework");
    std::fs::write(e.main.join(".env"), "KEY=1\n").unwrap();
    commit(&e.main, ".gitignore", ".venv\nout/\n.env\n", "ignore .env");
    let path = |v: &Value| PathBuf::from(v["path"].as_str().unwrap());

    let p = path(&spare(&e, "fill"));
    std::fs::write(p.join("a.txt"), "somebody's edit\n").unwrap();
    assert!(spare(&e, "take")["session"].is_null());
    assert_eq!(std::fs::read_to_string(p.join("a.txt")).unwrap(), "somebody's edit\n", "and it is left as it is");

    let p = path(&spare(&e, "fill"));
    commit(&p, "w.txt", "work\n", "work on the spare");
    assert!(spare(&e, "take")["session"].is_null());
    assert!(p.join("w.txt").is_file());

    let p = path(&spare(&e, "fill"));
    std::fs::write(p.join(".env"), "KEY=edited by hand\n").unwrap();
    assert!(spare(&e, "take")["session"].is_null());
    assert_eq!(std::fs::read_to_string(p.join(".env")).unwrap(), "KEY=edited by hand\n");

    let p = path(&spare(&e, "fill"));
    git(&p, &["switch", "-q", "-c", "elsewhere"]);
    assert!(spare(&e, "take")["session"].is_null());

    let p = path(&spare(&e, "fill"));
    transcript(&e, &plain(&p), ID_A, "a session opened in the spare by hand", 1);
    assert!(spare(&e, "take")["session"].is_null());

    let v = spare(&e, "fill");
    let (code, r) = onelane(&e, &["wt", "remove", "--session", v["made"].as_str().unwrap()]);
    assert_eq!(code, 0, "{r}");
    assert!(spare(&e, "take")["session"].is_null());
    assert_ready(&e, &{ spare(&e, "fill"); spare(&e, "take") });
}

#[test]
fn a_spare_that_can_never_be_clean_is_made_once() {
    let e = setup("spareblocked");
    std::fs::write(e.main.join(".env"), "not ignored here\n").unwrap();
    for _ in 0..2 {
        let v = spare(&e, "fill");
        assert_eq!(v["ok"], false, "{v}");
        assert!(v["reason"].as_str().unwrap().contains(".env"), "it names the file to ignore: {v}");
        assert!(spare(&e, "take")["session"].is_null());
    }
    let (_, rows) = onelane(&e, &["wt", "list"]);
    assert_eq!(rows.as_array().unwrap().len(), 1, "one worktree, however often it is asked for: {rows}");
}

#[test]
fn the_sweep_leaves_the_spare() {
    let e = setup("sparesweep");
    let sid = spare(&e, "fill")["made"].as_str().unwrap().to_string();
    let sweep = || {
        let (_, out) = run(&e, &e.main, &["wt", "sweep", "--submit-unlanded", "--idle-hours", "0"], &[("ONELANE_ACTIVE_HOURS", "0")], None);
        serde_json::from_str::<Value>(out.trim()).unwrap()
    };
    let v = sweep();
    assert_eq!(v["removed"], serde_json::json!([]), "{v}");
    assert_eq!(v["kept"][0]["sid"], sid.as_str(), "{v}");
    assert_ready(&e, &spare(&e, "take"));
    let v = sweep();
    assert_eq!(v["removed"][0]["sid"], sid.as_str(), "once taken it is a worktree like any other: {v}");
}

#[test]
fn start_opens_the_spare_and_makes_the_next_one() {
    let e = setup("sparestart");
    let first = spare(&e, "fill")["made"].as_str().unwrap().to_string();
    let now = [("ONELANE_SPARE_AFTER_S", "0")];
    let r = start(&e, &["hi"], &now, None);
    assert_ne!(r.env["ONELANE_SESSION_ID"], first, "off unless asked for");
    let r = start(&e, &["--spare", "hi"], &now, None);
    assert_eq!(r.env["ONELANE_SESSION_ID"], first);
    assert_eq!(r.args(), ["--session-id", &r.env["ONELANE_CLAUDE_SESSION_ID"], "hi"]);
    assert!(r.env["ONELANE_CLAUDE_SESSION_ID"].starts_with(&first));

    let record = e.main.join(".git").join("onelane").join("spare.json");
    let t0 = Instant::now();
    while !record.is_file() && t0.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let next: Value = serde_json::from_str(&std::fs::read_to_string(&record).expect("the next spare is made in the background")).unwrap();
    assert_ne!(next["sid"], first.as_str());
    settings(&e, serde_json::json!({"spare": true}));
    let r = start(&e, &["--no-spare"], &now, None);
    assert_ne!(r.env["ONELANE_SESSION_ID"], next["sid"].as_str().unwrap());
    let r = start(&e, &[], &[("ONELANE_SPARE_AFTER_S", "3600")], None);
    assert_eq!(r.env["ONELANE_SESSION_ID"], next["sid"].as_str().unwrap(), "the setting turns it on");
}

#[test]
fn events_are_written_for_submit_land_bounce_open_and_remove() {
    let e = setup("events");
    settings(&e, serde_json::json!({"events": "out/events.jsonl", "event_fields": {"arm": "worktree", "verb": "never this"}}));
    let (s1, p1) = session(&e, "e7e70001");
    let (s2, p2) = session(&e, "e7e70002");
    session(&e, "e7e70002");
    commit(&p1, "a.txt", "ONE from first\ntwo\nthree\n", "edit a");
    commit(&p2, "a.txt", "ONE from second\ntwo\nthree\n", "edit a differently");
    let (_, landed) = submit(&e, &s1, &[]);
    let (_, bounced) = submit(&e, &s2, &[]);
    assert_eq!((landed["state"].as_str(), bounced["state"].as_str()), (Some("landed"), Some("bounced")));
    onelane(&e, &["wt", "remove", "--session", &s1]);

    let text = std::fs::read_to_string(e.main.join("out").join("events.jsonl")).unwrap();
    let rows: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let verbs: Vec<&str> = rows.iter().map(|r| r["verb"].as_str().unwrap()).collect();
    assert_eq!(verbs, ["git.worktree_open", "git.worktree_open", "git.worktree_open", "git.submit", "git.land", "git.submit", "git.bounce", "git.worktree_remove"]);
    for r in &rows {
        assert_eq!(r["arm"], "worktree", "{r}");
        assert!(r["ts"].as_str().unwrap().ends_with("+00:00") && r["elapsed_s"].as_f64().unwrap() >= 0.0, "{r}");
        assert_eq!(r["ok"], r["verb"] != "git.bounce", "{r}");
    }
    assert_eq!((&rows[0]["subject"], &rows[0]["session_id"], &rows[0]["extra"]["reused"]), (&Value::from("s/e7e70001"), &Value::from("e7e70001"), &Value::from(false)));
    assert_eq!(rows[2]["extra"]["reused"], true, "{}", rows[2]);
    assert_eq!((&rows[3]["subject"], &rows[3]["extra"]["entry_id"]), (&landed["head"], &landed["entry_id"]));
    let land = &rows[4];
    assert_eq!((&land["subject"], &land["magnitude"], &land["extra"]["batch_size"]), (&landed["sha"], &Value::from(1), &Value::from(1)), "{land}");
    assert!(land["extra"]["queue_wait_s"].is_number() && land["extra"]["gate_s"].is_number(), "{land}");
    let bounce = &rows[6];
    assert_eq!((&bounce["error_kind"], &bounce["subject"], &bounce["outcome"]), (&Value::from("conflict"), &bounced["head"], &Value::from("expected")), "{bounce}");
    assert_eq!(rows[7]["extra"]["branch_deleted"], true, "{}", rows[7]);
}

#[test]
fn an_event_that_cannot_be_written_holds_nothing_up() {
    let e = setup("eventsbad");
    // A folder can't be opened as a file. A named pipe would wait for a reader for ever.
    std::fs::create_dir_all(e.main.join("out").join("folder")).unwrap();
    let mut bad = vec!["out/folder", "a.txt/below-a-file.jsonl"];
    if cfg!(unix) {
        assert!(Command::new("mkfifo").arg(e.main.join("out").join("pipe")).status().unwrap().success());
        bad.push("out/pipe");
    }
    for (i, path) in bad.into_iter().enumerate() {
        settings(&e, serde_json::json!({"events": path}));
        let (sid, wt) = session(&e, &format!("e8e8000{i}"));
        commit(&wt, &format!("b{i}.txt"), "hello\n", "add a file");
        let (_, v) = submit(&e, &sid, &[]);
        assert_eq!(v["state"], "landed", "{path}: {v}");
        let (_, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
        assert_eq!(v["ok"], true, "{path}: {v}");
    }
}

#[cfg(unix)]
#[test]
fn ctrl_c_leaves_onelane_waiting_for_claude() {
    let e = setup("ctrlc");
    let r = std::thread::scope(|s| {
        let t = s.spawn(|| start(&e, &["--session-id", ID_A], &[("FAKE_CLAUDE_MS", "3000")], None));
        let meta = e.main.join(".git").join("onelane").join("worktrees").join("a1a1a1a1.json");
        let t0 = Instant::now();
        while !e.dir.read_dir().unwrap().flatten().any(|d| d.path().join("args").is_file()) && t0.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let pid = serde_json::from_str::<Value>(&std::fs::read_to_string(meta).unwrap()).unwrap()["pid"].to_string();
        assert!(Command::new("kill").args(["-INT", &pid]).status().unwrap().success());
        t.join().unwrap()
    });
    assert_eq!(r.code, 7, "onelane waited and passed claude's exit code on");
}

#[test]
fn a_spare_takes_new_copies_when_only_they_changed() {
    let e = setup("sparecopies");
    commit(&e.main, ".gitignore", ".venv\nout/\n.env\n", "ignore .env");
    std::fs::write(e.main.join(".env"), "KEY=old\n").unwrap();
    assert!(spare(&e, "fill")["made"].is_string());
    std::fs::write(e.main.join(".env"), "KEY=newer\n").unwrap();
    let path = assert_ready(&e, &spare(&e, "take"));
    assert_eq!(std::fs::read_to_string(path.join(".env")).unwrap(), "KEY=newer\n");
}

// ------------------------------------------------------------------ worktrees Claude Code makes for subagents

/// What Claude Code does for a subagent with `isolation: "worktree"` when no WorktreeCreate hook is set.
fn claude_worktree(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(".claude").join("worktrees").join(name);
    git(parent, &["worktree", "add", "-q", "-b", &format!("worktree-{name}"), &path.to_string_lossy(), "HEAD"]);
    path
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !ready() {
        assert!(t0.elapsed() < Duration::from_secs(60), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_subagent_in_a_worktree_claude_code_made_lands_its_commits() {
    let e = setup("nestedland");
    let (_, parent) = session(&e, "caca0001");
    let ps = parent.to_string_lossy().to_string();
    let ms = e.main.to_string_lossy().to_string();
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str()), ("ONELANE_SESSION_ID", "caca0001")];
    let hook = |at: &Path, which: &str, again: bool| {
        let input = serde_json::json!({"cwd": at.to_string_lossy(), "stop_hook_active": again}).to_string();
        run(&e, at, &["hook", which], &env, Some(&input))
    };

    let child = claude_worktree(&parent, "agent-a1");
    std::fs::write(child.join("sub.txt"), "from the subagent\n").unwrap();
    let (_, out) = hook(&child, "subagent-stop", false);
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("not JSON: {out}"));
    assert_eq!(v["decision"], "block", "it is asked to commit: {v}");
    assert_eq!(hook(&child, "subagent-stop", true).1.trim(), "", "and asked once only");

    git(&child, &["add", "-A"]);
    git(&child, &["commit", "-q", "-m", "subagent work"]);
    assert_eq!(hook(&child, "subagent-stop", true).1.trim(), "");
    wait_for("the land", || e.main.join("sub.txt").is_file());
    // "sa" and the first eight digits of the SHA-1 of "worktree-agent-a1".
    assert!(e.main.join(".git/onelane/entries/saf7620e06/1.json").is_file());

    // A subagent without a worktree works in the session's, where unfinished changes are the session's.
    std::fs::write(parent.join("half.txt"), "half\n").unwrap();
    assert_eq!(hook(&parent, "subagent-stop", false).1.trim(), "");

    // Any other worktree, and the main checkout, are left alone by both hooks.
    let deeper = parent.join(".claude").join("worktrees").join("group").join("deep");
    let in_main = e.main.join(".claude").join("worktrees").join("agent-m1");
    for (i, at) in [e.dir.join("elsewhere"), deeper, in_main].iter().enumerate() {
        git(&e.main, &["worktree", "add", "-q", "-b", &format!("other-{i}"), &at.to_string_lossy(), "main"]);
    }
    for at in [e.dir.join("elsewhere"), parent.join(".claude/worktrees/group/deep"), e.main.join(".claude/worktrees/agent-m1"), e.main.clone(), e.main.join("out")] {
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(at.join("stray.txt"), "stray\n").unwrap();
        for which in ["subagent-stop", "stop"] {
            let (code, out) = hook(&at, which, false);
            assert_eq!((code, out.trim()), (0, ""), "{which} in {}", at.display());
        }
    }
    let queued = std::fs::read_dir(e.main.join(".git/onelane/entries")).unwrap().count();
    assert_eq!(queued, 1, "only the subagent submitted anything");
}

#[test]
fn a_subagents_bounce_reaches_the_session_that_started_it() {
    let e = setup("nestedbounce");
    let (_, parent) = session(&e, "caca0002");
    let ps = parent.to_string_lossy().to_string();
    let ms = e.main.to_string_lossy().to_string();
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str()), ("ONELANE_SESSION_ID", "caca0002")];
    let hook = |at: &Path, which: &str| {
        let input = serde_json::json!({"cwd": at.to_string_lossy()}).to_string();
        run(&e, at, &["hook", which], &env, Some(&input)).1.trim().to_string()
    };
    let bounced = |sid: &str| e.main.join(".git/onelane/bounces").join(format!("{sid}.json")).is_file();

    let a = claude_worktree(&parent, "agent-a1");
    let b = claude_worktree(&parent, "agent-b2");
    commit(&a, "a.txt", "one\nSUBAGENT\nthree\n", "edit a");
    commit(&b, "b2.txt", "b\n", "work");
    commit(&e.main, "a.txt", "one\nTRUNK\nthree\n", "trunk edits the same line");
    git(&b, &["merge", "-q", "--no-ff", "-m", "merge main", "main"]);
    commit(&e.main, "later.txt", "x\n", "trunk moves on");
    assert_eq!(hook(&a, "subagent-stop"), "");
    wait_for("the conflict", || bounced("saf7620e06"));

    assert_eq!(hook(&parent, "post-tool"), "", "a tool call of another subagent must not take it in");
    let text = hook(&parent, "prompt");
    for want in ["LANDING BOUNCE for a subagent", "worktree-agent-a1", "conflict", "a.txt", "wt sync --path", "--session saf7620e06 --ref worktree-agent-a1"] {
        assert!(text.contains(want), "{want} is missing: {text}");
    }
    assert_eq!(hook(&parent, "prompt"), "", "it is shown once");

    assert_eq!(hook(&b, "subagent-stop"), "");
    wait_for("the merge commit bounce", || bounced("sab0d850e3"));
    let text = hook(&parent, "prompt");
    assert!(text.contains("merge_commit") && text.contains("reset --soft") && text.contains("worktree-agent-b2"), "{text}");
    assert!(!text.contains("wt sync") && !text.contains("worktree-agent-a1"), "a rebase would drop the merge: {text}");

    // The steps it names work.
    git(&b, &["merge", "-q", "-m", "m", "main"]);
    let base = git(&b, &["merge-base", "HEAD", "main"]);
    git(&b, &["reset", "-q", "--soft", &base]);
    git(&b, &["commit", "-q", "-m", "flat"]);
    let (_, v) = run(&e, &parent, &["lander", "submit", "--session", "sab0d850e3", "--ref", "worktree-agent-b2", "--wait"], &env, None);
    assert!(v.contains("\"state\":\"landed\""), "{v}");
}

// ------------------------------------------------------------------ a lock shared with another program

/// Takes the lock the way a Python program does: one byte with msvcrt on Windows, flock elsewhere.
const PY_LOCK: &str = r#"
import os, sys, time
path, mode, out = sys.argv[1:4]
f = open(path, "a+")
def lock():
    if os.name == "nt":
        import msvcrt
        f.seek(0)
        msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
    else:
        import fcntl
        fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
try:
    lock()
    got = "free"
except OSError:
    got = "held"
open(out, "w").write(got)
if mode == "hold":
    end = time.time() + 30  # a failed test never says go
    while not os.path.exists(out + ".go") and time.time() < end:
        time.sleep(0.05)
"#;

fn python() -> &'static str {
    let works = |p: &str| Command::new(p).args(["-c", "pass"]).status().map_or(false, |s| s.success());
    ["python3", "python"].into_iter().find(|p| works(p)).expect("this test needs Python, to check the lock against another program")
}

#[test]
fn the_extra_lock_keeps_onelane_and_a_python_lander_apart() {
    let e = setup("extralock");
    settings(&e, serde_json::json!({"extra_lock": ".git/other/lander.lock"}));
    let lock = e.main.join(".git/other/lander.lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let script = e.dir.join("lock.py");
    std::fs::write(&script, PY_LOCK).unwrap();
    let py = |mode: &str, out: &Path| {
        let mut c = Command::new(python());
        c.arg(&script).arg(&lock).arg(mode).arg(out);
        c
    };
    let (sid, path) = session(&e, "cece0001");
    commit(&path, "b.txt", "hello\n", "add b");

    // Python holds it: nothing lands, and no try is used up.
    let held = e.dir.join("held");
    let mut other = py("hold", &held).spawn().unwrap();
    wait_for("python to take the lock", || std::fs::read_to_string(&held).map_or(false, |t| !t.is_empty()));
    assert_eq!(std::fs::read_to_string(&held).unwrap(), "free");
    let before = git(&e.main, &["rev-parse", "main"]);
    let (_, v) = onelane(&e, &["lander", "submit", "--session", &sid, "--ref", &format!("s/{sid}")]);
    assert_eq!((&v["state"], &v["reason"]), (&Value::from("queued"), &Value::from("waiting_for_lock")), "{v}");
    assert_eq!(git(&e.main, &["rev-parse", "main"]), before);
    assert!(!e.main.join("b.txt").exists());

    // onelane holds it: the gate command runs in the middle of a land, and Python is refused there.
    std::fs::write(e.dir.join("held.go"), "").unwrap();
    other.wait().unwrap();
    let during = e.dir.join("during");
    let gate = format!("{} \"{}\" \"{}\" try \"{}\"", python(), script.display(), lock.display(), during.display());
    let (_, v) = submit(&e, &sid, &["--gate-cmd", &gate]);
    assert_eq!((&v["state"], &v["tries"], &v["reason"]), (&Value::from("landed"), &Value::from(0), &Value::Null), "{v}");
    assert_eq!(std::fs::read_to_string(&during).unwrap(), "held");

    let after = e.dir.join("after");
    assert!(py("try", &after).status().unwrap().success());
    assert_eq!(std::fs::read_to_string(&after).unwrap(), "free", "and it is free again after the land");
}

// ------------------------------------------------------------------ faults the queue model found (2026-12-20)

#[test]
fn broken_settings_stop_every_land_and_the_person_is_told() {
    let e = setup("badsettings");
    settings(&e, serde_json::json!({"gate_cmds": []}));
    let file = e.main.join(".onelane.json");
    let (sid, path) = session(&e, "fa000001");
    commit(&path, "a.txt", "ONE\ntwo\nthree\n", "edit a");

    // This submission waits for a clean main checkout, so its lander runs while the file breaks.
    std::fs::write(e.main.join("a.txt"), "someone is editing\n").unwrap();
    let branch = format!("s/{sid}");
    let mut waiting = Command::new(env!("CARGO_BIN_EXE_onelane"))
        .args(["lander", "submit", "--session", &sid, "--ref", &branch, "--wait", "--timeout", "60", "--retry-base", "0.2", "--max-tries", "50"])
        .current_dir(&e.main)
        .env("ONELANE_ROOT", &e.root)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let entry = e.main.join(format!(".git/onelane/entries/{sid}/1.json"));
    let has = |text: &str| std::fs::read_to_string(&entry).map_or(false, |t| t.contains(text));
    wait_for("the first try", || has("main_dirty_overlap"));
    std::fs::write(&file, "{\"gate_cmds\": [\"exit 1\"]").unwrap();
    git(&e.main, &["checkout", "--", "a.txt"]);
    wait_for("the hold", || has("settings_broken"));
    std::thread::sleep(Duration::from_secs(2));
    assert!(has("\"queued\""), "the entry stays queued");
    assert!(std::fs::read_to_string(e.main.join("a.txt")).unwrap().starts_with("one"), "nothing landed");

    for bad in ["{\"gate_cmds\": [\"exit 1\"]", "{\"gate_cmds\": \"exit 1\"}", "{\"gate_cmds\": [1]}", "{\"secret_scan\": \"yes\"}", "[]", ""] {
        std::fs::write(&file, bad).unwrap();
        let (code, v) = onelane(&e, &["lander", "run", "--once"]);
        assert_eq!(code, 1, "{bad}: {v}");
        assert!(v["reason"].as_str().unwrap().contains(".onelane.json"), "{bad}: {v}");
    }
    let (ps, ms) = hook_env(&e, &path);
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
    let input = serde_json::json!({"cwd": ps, "name": "agent-x"}).to_string();
    for hook in ["stop", "prompt"] {
        let (code, out) = run(&e, &path, &["hook", hook], &env, Some(&input));
        let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("{hook}: {out}"));
        assert!(code == 0 && v["systemMessage"].as_str().unwrap().contains(".onelane.json"), "{hook}: {v}");
    }
    assert_eq!(run(&e, &path, &["hook", "worktree-create"], &env, Some(&input)).0, 1);

    // A byte order mark, as Windows editors write, is fine.
    std::fs::write(&file, "\u{feff}{\"gate_cmds\": []}").unwrap();
    assert!(waiting.wait().unwrap().success());
    assert!(std::fs::read_to_string(e.main.join("a.txt")).unwrap().starts_with("ONE"), "it lands once the file is fixed");
}

fn text(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file)).unwrap()
}

/// A session changes a.txt, trunk moves first, and the change lands by replay.
fn land_by_replay(e: &Env, id: &str) -> (String, PathBuf) {
    let (sid, path) = session(e, id);
    commit(&path, "a.txt", "one\nSESSION\nthree\n", "session edit");
    commit(&e.main, "other.txt", "x\n", "trunk moves");
    assert_eq!(submit(e, &sid, &[]).1["state"], "landed");
    (sid, path)
}

#[test]
fn a_later_land_does_not_undo_a_revert() {
    let e = setup("revert");
    let (sid, path) = land_by_replay(&e, "fa000002");
    git(&e.main, &["revert", "--no-edit", "HEAD"]);
    commit(&path, "more.txt", "more\n", "unrelated");
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    assert_eq!(text(&e.main, "more.txt"), "more\n");
    assert_eq!(text(&e.main, "a.txt"), "one\ntwo\nthree\n", "the revert stands");
}

#[test]
fn a_session_does_not_conflict_with_its_own_landed_commits() {
    let e = setup("ownwork");
    let (sid, path) = session(&e, "fa000003");
    commit(&path, "a.txt", "one\nv1\nthree\n", "v1");
    commit(&path, "a.txt", "one\nv2\nthree\n", "v2");
    commit(&e.main, "other.txt", "x\n", "trunk moves");
    assert_eq!(submit(&e, &sid, &[]).1["state"], "landed");
    commit(&path, "a.txt", "one\nv3\nthree\n", "v3");
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    assert_eq!(text(&e.main, "a.txt"), "one\nv3\nthree\n");
}

#[test]
fn a_land_never_written_down_is_not_made_again_after_a_revert() {
    let e = setup("crashrevert");
    let (sid, _) = land_by_replay(&e, "fa000004");
    // The lander died between moving trunk and writing the entry.
    let entry = e.main.join(format!(".git/onelane/entries/{sid}/1.json"));
    let was = std::fs::read_to_string(&entry).unwrap().replace("\"landed\"", "\"queued\"");
    std::fs::write(&entry, was).unwrap();
    git(&e.main, &["revert", "--no-edit", "HEAD"]);
    onelane_ok(&e, &["lander", "run", "--once"]);
    assert!(std::fs::read_to_string(&entry).unwrap().contains("\"landed\""));
    assert_eq!(text(&e.main, "a.txt"), "one\ntwo\nthree\n", "the revert stands");
}

fn onelane_ok(e: &Env, args: &[&str]) -> String {
    let (code, out) = run(e, &e.main, args, &[], None);
    assert_eq!(code, 0, "{out}");
    out
}

#[test]
fn an_older_submission_does_not_land_after_a_newer_one() {
    for keeps in [false, true] {
        let e = setup("overtaken");
        let (sid, path) = session(&e, "fa000005");
        std::fs::write(path.join("unwanted.txt"), "remove me\n").unwrap();
        commit(&path, "a.txt", "ONE\ntwo\nthree\n", "first version");
        std::fs::write(e.main.join("a.txt"), "dirty\n").unwrap();
        let branch = format!("s/{sid}");
        let (_, v) = onelane(&e, &["lander", "submit", "--session", &sid, "--ref", &branch, "--retry-base", "2"]);
        assert_eq!(v["state"], "queued", "{v}");
        if keeps {
            commit(&path, "b.txt", "b\n", "the first commit stays, and one more follows");
        } else {
            git(&path, &["rm", "-q", "unwanted.txt"]);
            git(&path, &["commit", "-q", "--amend", "-m", "second version"]);
        }
        git(&e.main, &["checkout", "--", "a.txt"]);
        let (_, v) = submit(&e, &sid, &[]);
        assert_eq!(v["state"], "landed", "{v}");
        std::thread::sleep(Duration::from_millis(2300));
        onelane_ok(&e, &["lander", "run", "--once"]);
        let (_, v) = onelane(&e, &["lander", "status", "--session", &sid]);
        let first = &v[0];
        if keeps {
            assert_eq!(first["state"], "landed", "the newer one carried it: {v}");
        } else {
            assert_eq!(first["reason"], "overtaken", "{v}");
            assert!(!e.main.join("unwanted.txt").exists(), "the file the session took out stays out");
            git(&e.main, &["rev-parse", "--verify", first["ref"].as_str().unwrap()]); // and is still findable
        }
    }
}

#[test]
fn a_worktree_with_a_process_in_it_is_kept() {
    let e = setup("inuse");
    let (_, parent) = session(&e, "fa000006");
    let (ps, ms) = hook_env(&e, &parent);
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
    let input = serde_json::json!({"cwd": ps, "session_id": "claude-9", "name": "bg"}).to_string();
    let (code, out) = run(&e, &parent, &["hook", "worktree-create"], &env, Some(&input));
    assert_eq!(code, 0, "{out}");
    let child = PathBuf::from(hook_out(&out));
    std::fs::create_dir_all(child.join("out")).unwrap();
    std::fs::write(child.join("out").join("log.txt"), "still writing\n").unwrap();
    // This reads commands from its stdin until that closes.
    let mut live = Command::new("git").args(["cat-file", "--batch"]).current_dir(child.join("out")).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();

    let end = serde_json::json!({"cwd": ps, "reason": "other"}).to_string();
    run(&e, &parent, &["hook", "session-end"], &env, Some(&end));
    wait_for("the parent's worktree to go", || !parent.exists());
    assert!(child.join("out").join("log.txt").is_file(), "the session ended, and the one it started still runs");
    let (_, out) = run(&e, &e.main, &["wt", "sweep", "--idle-hours", "0"], &[("ONELANE_ACTIVE_HOURS", "0")], None);
    assert!(out.contains("in use") && child.join("out").join("log.txt").is_file(), "{out}");

    drop(live.stdin.take());
    live.wait().unwrap();
    let (code, v) = onelane(&e, &["wt", "remove", "--path", &child.to_string_lossy()]);
    assert_eq!(code, 0, "{v}");
    assert!(!child.exists());
}

#[test]
fn a_locked_worktree_is_kept() {
    let e = setup("locked");
    let (sid, path) = session(&e, "fa000007");
    git(&e.main, &["worktree", "lock", "--reason", "on purpose", &path.to_string_lossy()]);
    for force in [false, true] {
        let mut args = vec!["wt", "remove", "--session", &sid];
        args.extend(force.then_some("--force"));
        let (code, v) = onelane(&e, &args);
        assert!(code == 1 && v["reason"].as_str().unwrap().starts_with("locked"), "{v}");
    }
    let (_, out) = run(&e, &e.main, &["wt", "sweep", "--idle-hours", "0"], &[("ONELANE_ACTIVE_HOURS", "0")], None);
    assert!(out.contains("locked with"), "{out}");
    assert!(path.join("a.txt").is_file());
    git(&e.main, &["worktree", "unlock", &path.to_string_lossy()]);
    assert_eq!(onelane(&e, &["wt", "remove", "--session", &sid]).0, 0);
}

#[test]
fn only_a_stale_lock_of_our_own_is_cleared() {
    let e = setup("headlock");
    let (sid, path) = session(&e, "fa000008");
    let lock = PathBuf::from(git(&path, &["rev-parse", "--absolute-git-dir"])).join("HEAD.lock");
    let alive = format!("onelane {} 1\n", std::process::id());
    for other in ["", "ref: refs/heads/main\n", alive.as_str()] {
        std::fs::write(&lock, other).unwrap();
        let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
        assert!(code == 1 && v["reason"].as_str().unwrap().contains("HEAD.lock"), "{other:?}: {v}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), other, "not ours to clear");
        assert!(path.join("a.txt").is_file());
    }
    // No system gives out a number this high. That of a process that just ended can be in use again.
    let left = format!("onelane {} 1\n", 0x7fff_fff0);

    // The session it blocked can commit again after its next Stop.
    std::fs::write(&lock, &left).unwrap();
    let (ps, ms) = hook_env(&e, &path);
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
    run(&e, &path, &["hook", "stop"], &env, Some(&serde_json::json!({"cwd": ps}).to_string()));
    assert!(!lock.exists());

    std::fs::write(&lock, &left).unwrap();
    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 0, "{v}");
    assert!(!path.exists());
}

/// A git that first runs `script` whenever onelane calls `git worktree remove`.
#[cfg(unix)]
fn git_that_first(e: &Env, script: &str) -> String {
    git_that(e, &format!("case \"$*\" in *\"worktree remove\"*)\n{script};; esac"))
}

/// A git that runs `script` first. `$*` holds its arguments, and `$REAL` is the real git.
#[cfg(unix)]
fn git_that(e: &Env, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var("PATH").unwrap();
    let real = std::env::split_paths(&path).map(|d| d.join("git")).find(|g| g.is_file()).unwrap();
    let dir = e.dir.join("shim");
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!("#!/bin/sh\nREAL={}\n{script}\nexec $REAL \"$@\"\n", real.display());
    std::fs::write(dir.join("git"), text).unwrap();
    std::fs::set_permissions(dir.join("git"), std::fs::Permissions::from_mode(0o755)).unwrap();
    format!("{}:{path}", dir.display())
}

#[cfg(unix)]
#[test]
fn no_commit_can_be_made_after_the_last_look() {
    for detached in [false, true] {
        let e = setup("lastlook");
        let (sid, path) = session(&e, "fa000009");
        if detached {
            git(&path, &["checkout", "-q", "--detach"]);
        }
        let (p, said) = (path.display(), e.dir.join("said"));
        let env = git_that_first(&e, &format!("$REAL -C {p} commit -q --allow-empty -m late; echo $? > {}", said.display()));
        let (code, out) = run(&e, &e.main, &["wt", "remove", "--session", &sid], &[("PATH", &env)], None);
        assert_eq!(code, 0, "{out}");
        assert_ne!(std::fs::read_to_string(&said).unwrap().trim(), "0", "the commit is refused, so its author knows");
    }
}

// ------------------------------------------------------------------ a landed commit that was rewritten

/// Commit x.txt and unwanted.txt, land both, and then amend the commit so it holds only x.txt.
fn land_then_amend(e: &Env, id: &str, replayed: bool) -> (String, PathBuf, String) {
    let (sid, path) = session(e, id);
    std::fs::write(path.join("unwanted.txt"), "remove me\n").unwrap();
    commit(&path, "x.txt", "x\n", "work");
    if replayed {
        commit(&e.main, "other.txt", "other\n", "trunk moves");
    }
    let landed = git(&path, &["rev-parse", "HEAD"]);
    let (_, v) = submit(e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    assert_eq!(v["sha"] != v["head"], replayed, "{v}");
    git(&path, &["rm", "-q", "unwanted.txt"]);
    git(&path, &["commit", "-q", "--amend", "-m", "work, without the file"]);
    (sid, path, landed)
}

fn assert_rewritten(e: &Env, sid: &str, path: &Path, landed: &str) {
    let head = git(path, &["rev-parse", "HEAD"]);
    let trunk = git(&e.main, &["rev-parse", "main"]);
    let (_, v) = submit(e, sid, &[]);
    assert_eq!(v["reason"], "rewritten", "{v}");
    assert!(v["fix"].as_str().unwrap().contains(&format!("git reset --soft {landed} && git commit")), "{v}");
    assert_eq!(git(&e.main, &["rev-parse", "main"]), trunk, "trunk did not move");
    assert_eq!(git(&e.main, &["rev-parse", v["ref"].as_str().unwrap()]), head, "the wip ref stays");
    assert!(!e.main.join(format!(".git/onelane/landed/{head}")).exists(), "no landed record");
    let (code, r) = onelane(e, &["wt", "remove", "--session", sid]);
    assert_eq!(code, 1, "{r}");
    assert!(r["reason"].as_str().unwrap().starts_with("unlanded"), "{r}");
    run(e, &e.main, &["wt", "sweep", "--submit-unlanded", "--idle-hours", "0"], &[("ONELANE_ACTIVE_HOURS", "0")], None);
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head, "the sweep does not rebase it away");
    assert_eq!(git(&e.main, &["rev-parse", &format!("s/{sid}")]), head);
    let (_, y) = onelane(e, &["wt", "sync", "--path", &path.to_string_lossy()]);
    assert_eq!(y["step"], "rewritten", "{y}");
    assert_eq!(git(path, &["rev-parse", "HEAD"]), head, "nor does a sync");
}

/// The steps the bounce names.
fn restate(path: &Path, landed: &str) {
    git(path, &["reset", "-q", "--soft", landed]);
    git(path, &["commit", "-q", "-m", "the files as they are now"]);
}

#[test]
fn a_file_amended_out_after_landing_is_not_called_landed() {
    for replayed in [false, true] {
        let e = setup("amend");
        let (sid, path, landed) = land_then_amend(&e, "fb000001", replayed);
        commit(&e.main, "later.txt", "later\n", "somebody else's work");
        assert_rewritten(&e, &sid, &path, &landed);

        let (ps, ms) = hook_env(&e, &path);
        let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
        let (_, out) = run(&e, &path, &["hook", "post-tool"], &env, Some(&serde_json::json!({"cwd": ps}).to_string()));
        for want in ["rewritten", "unwanted.txt", "git reset --soft", &landed, "git rebase main"] {
            assert!(out.contains(want), "{want} is missing: {out}");
        }
        assert!(!out.contains("wt sync"), "a sync would drop the amendment: {out}");

        restate(&path, &landed);
        let (_, v) = submit(&e, &sid, &[]);
        assert_eq!(v["state"], "landed", "{v}");
        assert!(!e.main.join("unwanted.txt").exists());
        assert!(e.main.join("x.txt").is_file() && e.main.join("later.txt").is_file());
        let (code, r) = onelane(&e, &["wt", "remove", "--session", &sid]);
        assert_eq!(code, 0, "{r}");
    }
}

#[test]
fn keeping_what_trunk_has_resolves_a_rewritten_commit() {
    let e = setup("amendkeep");
    let (sid, path, landed) = land_then_amend(&e, "fb000002", true);
    assert_rewritten(&e, &sid, &path, &landed);
    git(&path, &["rebase", "-q", "main"]);
    commit(&path, "next.txt", "next\n", "next");
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    assert!(e.main.join("unwanted.txt").is_file() && e.main.join("next.txt").is_file());
}

#[test]
fn an_amendment_is_not_lost_when_the_entry_also_adds_work() {
    let e = setup("amendadd");
    let (sid, path, landed) = land_then_amend(&e, "fb000003", false);
    commit(&path, "y.txt", "y\n", "more work");
    assert_rewritten(&e, &sid, &path, &landed);
    restate(&path, &landed);
    assert_eq!(submit(&e, &sid, &[]).1["state"], "landed");
    assert!(e.main.join("y.txt").is_file() && !e.main.join("unwanted.txt").exists());
}

#[test]
fn a_squash_of_two_landed_commits_lands_only_when_trunk_has_its_files() {
    for drops in [false, true] {
        let e = setup("squash");
        let (sid, path) = session(&e, "fb000004");
        let base = git(&path, &["rev-parse", "HEAD"]);
        commit(&path, "one.txt", "1\n", "one");
        assert_eq!(submit(&e, &sid, &[]).1["state"], "landed");
        commit(&e.main, "other.txt", "other\n", "trunk moves");
        commit(&path, "two.txt", "2\n", "two");
        let landed = git(&path, &["rev-parse", "HEAD"]);
        assert_eq!(submit(&e, &sid, &[]).1["state"], "landed");
        git(&path, &["reset", "-q", "--soft", &base]);
        if drops {
            git(&path, &["rm", "-q", "-f", "one.txt"]);
        }
        git(&path, &["commit", "-q", "-m", "both in one"]);
        if drops {
            assert_rewritten(&e, &sid, &path, &landed);
            continue;
        }
        let trunk = git(&e.main, &["rev-parse", "main"]);
        let (_, v) = submit(&e, &sid, &[]);
        assert_eq!(v["state"], "landed", "trunk has exactly these files: {v}");
        assert_eq!(git(&e.main, &["rev-parse", "main"]), trunk);
        assert_eq!(onelane(&e, &["wt", "remove", "--session", &sid]).0, 0);
    }
}

#[test]
fn a_change_that_is_already_on_trunk_counts_as_landed() {
    // Somebody else landed the same change.
    let e = setup("same");
    let (s1, p1) = session(&e, "fb000005");
    let (s2, p2) = session(&e, "fb000006");
    commit(&p1, "x.txt", "x\n", "mine");
    commit(&p2, "x.txt", "x\n", "the same");
    for s in [&s1, &s2] {
        let (_, v) = submit(&e, s, &[]);
        assert_eq!(v["state"], "landed", "{v}");
    }
    assert_eq!(onelane(&e, &["wt", "remove", "--session", &s2]).0, 0);

    // The session took a file out of its landed commit, and somebody else took it out of trunk.
    let e = setup("sameamend");
    let (sid, _, _) = land_then_amend(&e, "fb000007", true);
    git(&e.main, &["rm", "-q", "unwanted.txt"]);
    git(&e.main, &["commit", "-q", "-m", "take the file out"]);
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");

    // Only the message of a landed commit changed.
    let (sid, path) = session(&e, "fb000008");
    commit(&path, "z.txt", "z\n", "z");
    assert_eq!(submit(&e, &sid, &[]).1["state"], "landed");
    git(&path, &["commit", "-q", "--amend", "-m", "a better message"]);
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
}

#[test]
fn a_rewrite_is_seen_when_the_land_was_never_written_down() {
    let e = setup("crashamend");
    let (sid, path, landed) = land_then_amend(&e, "fb000009", true);
    // The lander died between moving trunk and writing the entry, so the entry is tried again first.
    let entry = e.main.join(format!(".git/onelane/entries/{sid}/1.json"));
    let was = std::fs::read_to_string(&entry).unwrap().replace("\"landed\"", "\"queued\"");
    std::fs::write(&entry, was).unwrap();
    assert_rewritten(&e, &sid, &path, &landed);
    assert!(std::fs::read_to_string(&entry).unwrap().contains("\"landed\""), "the first entry did land");
}

#[test]
fn a_rewrite_is_seen_when_both_versions_wait_in_one_batch() {
    let e = setup("batchamend");
    let (sid, path) = session(&e, "fb00000a");
    let branch = format!("s/{sid}");
    onelane(&e, &["lander", "stop"]);
    std::fs::write(path.join("unwanted.txt"), "remove me\n").unwrap();
    commit(&path, "x.txt", "x\n", "work");
    let queue = || assert_eq!(onelane(&e, &["lander", "submit", "--session", &sid, "--ref", &branch]).1["state"], "queued");
    queue();
    git(&path, &["rm", "-q", "unwanted.txt"]);
    git(&path, &["commit", "-q", "--amend", "-m", "without the file"]);
    queue();
    onelane(&e, &["lander", "resume"]);
    onelane_ok(&e, &["lander", "run", "--once", "--batch", "4"]);
    let (_, v) = onelane(&e, &["lander", "status", "--session", &sid]);
    assert_eq!((&v[0]["state"], &v[1]["reason"]), (&Value::from("landed"), &Value::from("rewritten")), "{v}");
}

#[test]
fn a_rewrite_is_judged_by_branch() {
    let e = setup("branchamend");
    let (_, parent) = session(&e, "fb00000b");
    let child = claude_worktree(&parent, "agent-a1");
    let land = |sid: &str, rf: &str| onelane(&e, &["lander", "submit", "--session", sid, "--ref", rf, "--wait"]).1;
    std::fs::write(child.join("unwanted.txt"), "remove me\n").unwrap();
    commit(&child, "x.txt", "x\n", "subagent work");
    assert_eq!(land("saf7620e06", "worktree-agent-a1")["state"], "landed");
    // Another branch of the same session need not hold the first one.
    let base = git(&e.main, &["rev-parse", "main~1"]);
    let side = e.dir.join("side");
    git(&e.main, &["worktree", "add", "-q", "-b", "side", &side.to_string_lossy(), &base]);
    commit(&side, "side.txt", "side\n", "side work");
    let v = land("saf7620e06", "side");
    assert_eq!(v["state"], "landed", "{v}");
    // The hook that removes a subagent's worktree submits its branch under another session id.
    git(&child, &["rm", "-q", "unwanted.txt"]);
    git(&child, &["commit", "-q", "--amend", "-m", "without the file"]);
    let v = land("agent-a1", "worktree-agent-a1");
    assert_eq!(v["reason"], "rewritten", "{v}");
}

// ------------------------------------------------------------------ kept files, gates, false bounces, a stuck queue

#[test]
fn ignored_files_of_a_nested_worktree_are_kept() {
    let name = "out/report.txt";
    // The session's removal takes the subagent's worktree with it.
    let e = setup("nestedkeep");
    commit(&e.main, ".gitignore", ".venv\nout/\n.claude/\n", "ignore .claude");
    let (sid, path) = session(&e, "fc000001");
    let write = |at: &Path, text: &str| {
        std::fs::create_dir_all(at.join("out")).unwrap();
        std::fs::write(at.join(name), text).unwrap();
    };
    let child = claude_worktree(&path, "agent-a1");
    write(&path, "the session's");
    write(&child, "the subagent's");
    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 0, "{v}");
    assert!(!child.exists());
    assert_eq!(text(&e.kept.join(&sid), name), "the session's");
    assert_eq!(text(&e.kept.join(&sid).join(".claude/worktrees/agent-a1"), name), "the subagent's");

    // Claude Code removes the subagent's worktree first. What was kept must not go with the session's.
    let (sid, path) = session(&e, "fc000002");
    let child = claude_worktree(&path, "agent-a1");
    write(&child, "the subagent's");
    let input = serde_json::json!({"cwd": e.main.to_string_lossy(), "worktree_path": child.to_string_lossy()}).to_string();
    let (code, out) = run(&e, &e.main, &["hook", "worktree-remove"], &[("ONELANE_KEPT", "")], Some(&input));
    assert_eq!(code, 0, "{out}");
    assert!(!child.exists());
    assert_eq!(onelane(&e, &["wt", "remove", "--session", &sid]).0, 0);
    let kept = e.dir.join("_kept").join("wt").join(&sid).join(".claude/worktrees/agent-a1");
    assert_eq!(text(&kept, name), "the subagent's");
}

/// Queue the session's branch without landing it.
fn queue(e: &Env, sid: &str, more: &[&str]) {
    onelane(e, &["lander", "stop"]);
    let branch = format!("s/{sid}");
    let mut args = vec!["lander", "submit", "--session", sid, "--ref", &branch];
    args.extend_from_slice(more);
    let (_, v) = onelane(e, &args);
    assert_eq!(v["state"], "queued", "{v}");
    onelane(e, &["lander", "resume"]);
}

#[test]
fn a_gate_given_with_a_submission_runs_in_any_lander() {
    let e = setup("givengate");
    let (s1, p1) = session(&e, "fc000003");
    let (s2, p2) = session(&e, "fc000004");
    commit(&p1, "b.txt", "b\n", "b");
    commit(&p2, "c.txt", "c\n", "c");
    queue(&e, &s1, &["--gate-cmd", "exit 3"]);
    queue(&e, &s2, &[]);
    // In one batch, where the gate of one must not be forgotten and must not stop the other.
    onelane_ok(&e, &["lander", "run", "--once", "--batch", "2"]);
    let (_, a) = onelane(&e, &["lander", "status", "--session", &s1]);
    assert_eq!(a[0]["reason"], "gate_failed", "{a}");
    assert!(a[0]["detail"].as_str().unwrap().contains("exit 3"), "{a}");
    let (_, b) = onelane(&e, &["lander", "status", "--session", &s2]);
    assert_eq!(b[0]["state"], "landed", "{b}");
    assert!(!e.main.join("b.txt").exists() && e.main.join("c.txt").is_file());
    // A gate that passes lets it land.
    queue(&e, &s1, &["--gate-cmd", "exit 0"]);
    onelane_ok(&e, &["lander", "run", "--once"]);
    assert!(e.main.join("b.txt").is_file());
}

#[test]
fn a_gate_given_with_a_submission_does_not_run_for_others() {
    let e = setup("othersgate");
    let (s1, p1) = session(&e, "fc000012");
    let (s2, p2) = session(&e, "fc000013");
    commit(&p1, "b.txt", "b\n", "b");
    commit(&p2, "c.txt", "c\n", "c");
    queue(&e, &s1, &[]);
    // This process lands both entries, and only the second one asked for the gate.
    let (_, v) = submit(&e, &s2, &["--gate-cmd", "exit 3"]);
    assert_eq!((&v["state"], &v["reason"]), (&Value::from("bounced"), &Value::from("gate_failed")), "{v}");
    let (_, a) = onelane(&e, &["lander", "status", "--session", &s1]);
    assert_eq!(a[0]["state"], "landed", "{a}");
    // The same holds for a gate in the environment of whoever lands.
    commit(&p1, "d.txt", "d\n", "d");
    queue(&e, &s1, &[]);
    run(&e, &e.main, &["lander", "run", "--once"], &[("ONELANE_GATE_CMD", "exit 3")], None);
    assert!(e.main.join("d.txt").is_file());
    // A lander has no submission to store a gate with, so it refuses one.
    commit(&p1, "f.txt", "f\n", "f");
    queue(&e, &s1, &[]);
    let (code, _) = run(&e, &e.main, &["lander", "run", "--once", "--gate-cmd", "exit 0"], &[], None);
    assert!(code != 0 && !e.main.join("f.txt").exists());
    // The gates of the settings file run for every entry.
    settings(&e, serde_json::json!({"gate_cmds": ["exit 4"]}));
    onelane_ok(&e, &["lander", "run", "--once"]);
    let (_, a) = onelane(&e, &["lander", "status", "--session", &s1]);
    assert!(a.as_array().unwrap().iter().any(|x| x["reason"] == "gate_failed" && x["detail"].as_str().unwrap().contains("exit 4")), "{a}");
    assert!(!e.main.join("f.txt").exists());
}

#[test]
fn a_gate_added_to_a_commit_that_waits_still_runs() {
    let e = setup("addedgate");
    let (sid, path) = session(&e, "fc000016");
    commit(&path, "b.txt", "b\n", "b");
    queue(&e, &sid, &[]);
    queue(&e, &sid, &["--gate-cmd", "exit 3"]);
    onelane_ok(&e, &["lander", "run", "--once"]);
    let (_, v) = onelane(&e, &["lander", "status", "--session", &sid]);
    assert_eq!(v.as_array().unwrap().len(), 2, "{v}");
    assert!(v.as_array().unwrap().iter().all(|x| x["reason"] == "gate_failed"), "{v}");
    assert!(!e.main.join("b.txt").exists());
    // Submitted again without the gate, it lands.
    queue(&e, &sid, &[]);
    onelane_ok(&e, &["lander", "run", "--once"]);
    assert!(e.main.join("b.txt").is_file());
}

#[test]
fn a_batch_runs_the_gates_of_every_member_on_what_lands() {
    let e = setup("batchgates");
    let seen = |n: &str| e.main.parent().unwrap().join(format!("{n}.gate-saw"));
    for (id, file) in [("fc000014", "b"), ("fc000015", "c")] {
        let (sid, path) = session(&e, id);
        commit(&path, &format!("{file}.txt"), "x\n", file);
        queue(&e, &sid, &["--gate-cmd", &format!("git rev-parse HEAD >> \"{}\"", seen(file).display())]);
    }
    onelane_ok(&e, &["lander", "run", "--once", "--batch", "2"]);
    assert!(e.main.join("b.txt").is_file() && e.main.join("c.txt").is_file());
    let landed = git(&e.main, &["rev-parse", "HEAD"]);
    for file in ["b", "c"] {
        // One line each, so both landed in one batch.
        assert_eq!(std::fs::read_to_string(seen(file)).unwrap().trim(), landed, "the gate of {file}");
    }
}

/// Say when the lander may try an entry again, in seconds from now.
fn try_again_in(e: &Env, sid: &str, n: u32, seconds: f64) {
    let file = e.main.join(format!(".git/onelane/entries/{sid}/{n}.json"));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    v["next_try_at"] = Value::from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64() + seconds);
    std::fs::write(&file, v.to_string()).unwrap();
}

#[test]
fn an_older_entry_that_a_newer_one_carried_ends_as_landed() {
    let e = setup("carried");
    let (sid, path) = session(&e, "fc00000f");
    commit(&e.main, "other.txt", "x\n", "trunk moves, so the land is a replay");
    commit(&path, "a.txt", "one\nv1\nthree\n", "v1");
    let old = git(&path, &["rev-parse", "HEAD"]);
    std::fs::write(e.main.join("a.txt"), "dirty\n").unwrap();
    let branch = format!("s/{sid}");
    let (_, v) = onelane(&e, &["lander", "submit", "--session", &sid, "--ref", &branch, "--retry-base", "30"]);
    assert_eq!(v["state"], "queued", "{v}");
    try_again_in(&e, &sid, 1, 600.0);
    commit(&path, "a.txt", "one\nv2\nthree\n", "v2");
    let new = git(&path, &["rev-parse", "HEAD"]);
    git(&e.main, &["checkout", "--", "a.txt"]);
    std::thread::sleep(Duration::from_millis(1100)); // two replays of one commit in one second have the same id
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    try_again_in(&e, &sid, 1, 0.0);
    let first = || onelane(&e, &["lander", "status", "--session", &sid]).1[0].clone();
    #[cfg(unix)]
    {
        // While git can't say whether the newer commit holds the older one, the entry waits.
        let env = git_that(&e, &format!("case \"$*\" in *\"--is-ancestor {old} {new}\"*) exit 128;; esac"));
        run(&e, &e.main, &["lander", "run", "--once"], &[("PATH", &env)], None);
        assert_eq!(first()["state"], "queued", "{}", first());
        assert!(first()["detail"].as_str().unwrap().contains("could not say"), "{}", first());
        try_again_in(&e, &sid, 1, 0.0);
    }
    assert_ne!(old, new);
    onelane_ok(&e, &["lander", "run", "--once"]);
    assert_eq!(first()["state"], "landed", "{}", first());
    assert_eq!(text(&e.main, "a.txt"), "one\nv2\nthree\n");
}

#[test]
fn a_land_settles_only_the_notice_it_answers() {
    let e = setup("settles");
    let (sid, path) = session(&e, "fc000010");
    commit(&path, "a.txt", "ONE\ntwo\nthree\n", "first");
    std::fs::write(e.main.join("a.txt"), "dirty\n").unwrap();
    let branch = format!("s/{sid}");
    let (_, v) = onelane(&e, &["lander", "submit", "--session", &sid, "--ref", &branch, "--retry-base", "30"]);
    assert_eq!(v["state"], "queued", "{v}");
    try_again_in(&e, &sid, 1, 600.0);
    commit(&path, "c.txt", "c\n", "second");
    let (_, v) = submit(&e, &sid, &["--gate-cmd", "exit 1"]);
    assert_eq!(v["reason"], "gate_failed", "{v}");
    let settled = || {
        let t = std::fs::read_to_string(e.main.join(format!(".git/onelane/bounces/{sid}.json"))).unwrap();
        serde_json::from_str::<Value>(&t).unwrap()["resolved"].clone()
    };
    // The older entry lands after the newer one bounced, and says nothing about it.
    git(&e.main, &["checkout", "--", "a.txt"]);
    try_again_in(&e, &sid, 1, 0.0);
    onelane_ok(&e, &["lander", "run", "--once"]);
    let (_, v) = onelane(&e, &["lander", "status", "--session", &sid]);
    assert_eq!((&v[0]["state"], &v[1]["state"]), (&Value::from("landed"), &Value::from("bounced")), "{v}");
    assert_eq!(settled(), false);
    let (ps, ms) = hook_env(&e, &path);
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
    let (_, out) = run(&e, &path, &["hook", "prompt"], &env, Some(&serde_json::json!({"cwd": ps}).to_string()));
    assert!(out.contains("LANDING BOUNCE"), "{out}");
    // The session amends the commit that bounced, and that lands.
    std::fs::write(path.join("c.txt"), "better\n").unwrap();
    git(&path, &["commit", "-q", "-a", "--amend", "-m", "second, mended"]);
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    assert_eq!(settled(), true);
}

#[cfg(unix)]
#[test]
fn the_stop_hook_never_overwrites_a_wip_ref() {
    let e = setup("wiplist");
    let (sid, path) = session(&e, "fc000011");
    commit(&path, "b.txt", "b\n", "first try");
    let old = git(&path, &["rev-parse", "HEAD"]);
    assert_eq!(submit(&e, &sid, &["--gate-cmd", "exit 1"]).1["state"], "bounced");
    git(&path, &["commit", "-q", "--amend", "-m", "second try"]);
    let (ps, ms) = hook_env(&e, &path);
    let stop = |path_var: &str| {
        let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str()), ("PATH", path_var)];
        assert_eq!(run(&e, &path, &["hook", "stop"], &env, Some(&serde_json::json!({"cwd": ps}).to_string())).0, 0);
    };
    let wip = |n: u32| git(&e.main, &["for-each-ref", "--format=%(objectname)", &format!("refs/heads/wip/{sid}/{n}")]);
    let list = format!("*\"for-each-ref --format=%(refname) refs/heads/wip/{sid}/\")");

    stop(&git_that(&e, &format!("case \"$*\" in {list} exit 128;; esac")));
    assert!(text(&e.main, ".git/onelane/hook.jsonl").contains("wip-list-failed"));
    assert_eq!((wip(1), wip(2)), (old.clone(), String::new()), "nothing was submitted");

    // Another process takes the next number right after the list was read.
    let other = git(&e.main, &["rev-parse", "HEAD"]);
    let take = format!("$REAL \"$@\"; $REAL -C {} update-ref refs/heads/wip/{sid}/2 {other}; exit 0", e.main.display());
    stop(&git_that(&e, &format!("case \"$*\" in {list} {take};; esac")));
    assert_eq!((wip(1), wip(2)), (old, other), "both refs still hold what they held");

    stop(&std::env::var("PATH").unwrap());
    wait_for("the next Stop to land it", || e.main.join("b.txt").is_file());
}

#[test]
fn a_branch_goes_with_its_settings_unless_a_worktree_is_on_it() {
    let e = setup("branchgone");
    let (sid, path) = session(&e, "fc000012");
    git(&e.main, &["config", &format!("branch.s/{sid}.description"), "mine"]);
    git(&e.main, &["config", "branch.main.description", "stays"]);
    let (_, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!((&v["ok"], &v["branch_deleted"]), (&Value::from(true), &Value::from(true)), "{v}");
    assert!(!path.exists());
    assert_eq!(git(&e.main, &["for-each-ref", "refs/heads/s"]), "");
    let settings = git(&e.main, &["config", "--local", "--list"]);
    assert!(!settings.contains(&format!("branch.s/{sid}.")) && settings.contains("branch.main.description=stays"), "{settings}");

    let (sid, path) = session(&e, "fc000013");
    let branch = format!("s/{sid}");
    git(&path, &["checkout", "-q", "--detach"]);
    let other = e.dir.join("other");
    git(&e.main, &["worktree", "add", "-q", &other.to_string_lossy(), &branch]);
    let (_, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!((&v["ok"], &v["branch_deleted"]), (&Value::from(true), &Value::from(false)), "{v}");
    assert!(v["branch_kept"].as_str().unwrap().contains("checked out"), "{v}");
    git(&other, &["rev-parse", "--verify", "HEAD"]);
}

/// On Windows a git that reads `.git/config` fails while another process puts a new file in its place.
#[test]
fn deleting_a_branch_leaves_the_git_config_alone() {
    let e = setup("configalone");
    let (sid, path) = session(&e, "fc000015");
    let other = e.dir.join("other");
    git(&e.main, &["worktree", "add", "-q", "-b", "worktree-other", &other.to_string_lossy()]);
    let config = e.main.join(".git/config");
    let long_ago = SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&config).unwrap().set_modified(long_ago).unwrap();
    let before = std::fs::metadata(&config).unwrap().modified().unwrap();

    let (_, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!((&v["ok"], &v["branch_deleted"]), (&Value::from(true), &Value::from(true)), "{v}");
    let input = serde_json::json!({"cwd": e.main.to_string_lossy(), "worktree_path": other.to_string_lossy()}).to_string();
    let (code, out) = run(&e, &e.main, &["hook", "worktree-remove"], &[], Some(&input));
    assert_eq!(code, 0, "{out}");
    assert!(!path.exists() && !other.exists());
    assert_eq!(git(&e.main, &["for-each-ref", "--format=%(refname)", "refs/heads"]), "refs/heads/main");
    assert_eq!(std::fs::metadata(&config).unwrap().modified().unwrap(), before, "nothing replaced the file");
}

#[cfg(unix)]
#[test]
fn a_commit_that_reaches_a_branch_during_its_delete_is_kept() {
    let e = setup("branchmoved");
    let (sid, _) = session(&e, "fc000014");
    let late = git(&e.main, &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "late"]);
    let env = git_that(&e, &format!(
        "case \"$*\" in *\"update-ref --no-deref -d refs/heads/s/{sid} \"*) $REAL -C {} update-ref refs/heads/s/{sid} {late};; esac", e.main.display()
    ));
    let (_, out) = run(&e, &e.main, &["wt", "remove", "--session", &sid], &[("PATH", &env)], None);
    assert!(out.contains("\"branch_deleted\":false"), "{out}");
    assert_eq!(git(&e.main, &["rev-parse", &format!("refs/heads/s/{sid}")]), late);
}

#[cfg(unix)]
#[test]
fn a_land_that_git_reports_as_failed_is_not_bounced() {
    let e = setup("lasttry");
    let (sid, path) = session(&e, "fc000005");
    commit(&path, "b.txt", "b\n", "b");
    let env = git_that(&e, "case \"$*\" in *\"merge --ff-only\"*) $REAL \"$@\"; exit 1;; esac");
    let branch = format!("s/{sid}");
    let (code, out) = run(&e, &e.main, &["lander", "submit", "--session", &sid, "--ref", &branch, "--wait", "--max-tries", "1"], &[("PATH", &env)], None);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("\"state\":\"landed\"") && e.main.join("b.txt").is_file(), "{out}");
}

#[cfg(unix)]
#[test]
fn one_failed_git_command_does_not_say_the_commit_is_gone() {
    let e = setup("hiccup");
    let (sid, path) = session(&e, "fc000006");
    commit(&path, "b.txt", "b\n", "b");
    let (head, once) = (git(&path, &["rev-parse", "HEAD"]), e.dir.join("once"));
    let fail = format!("[ -f {0} ] || {{ touch {0}; exit 128; }}", once.display());
    let env = git_that(&e, &format!("case \"$*\" in *\"cat-file -e {head}\"*|*\"--verify -q {head}^\"*) {fail};; esac"));
    let branch = format!("s/{sid}");
    let (code, out) = run(&e, &e.main, &["lander", "submit", "--session", &sid, "--ref", &branch, "--wait", "--retry-base", "0.2"], &[("PATH", &env)], None);
    assert!(once.exists(), "git failed once");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("\"state\":\"landed\""), "{out}");
}

#[cfg(unix)]
#[test]
fn a_landed_entry_that_could_not_be_saved_keeps_its_commit() {
    use std::os::unix::fs::PermissionsExt;
    let e = setup("unsaved");
    let (sid, path) = session(&e, "fc000007");
    commit(&path, "b.txt", "b\n", "b");
    commit(&e.main, "other.txt", "x\n", "trunk moves, so the land is a replay");
    queue(&e, &sid, &[]);
    let dir = e.main.join(format!(".git/onelane/entries/{sid}"));
    let allow = |mode: u32| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    allow(0o555);
    run(&e, &e.main, &["lander", "run", "--once"], &[], None);
    allow(0o755);
    assert!(e.main.join("b.txt").is_file(), "it landed");
    let status = || onelane(&e, &["lander", "status", "--session", &sid]).1[0].clone();
    assert_eq!(status()["state"], "queued", "and that could not be written down");
    git(&e.main, &["rev-parse", "--verify", status()["ref"].as_str().unwrap()]);
    // Even with the commit gone, the landed record says what happened.
    git(&e.main, &["update-ref", "-d", &format!("refs/heads/{}", status()["ref"].as_str().unwrap())]);
    assert_eq!(onelane(&e, &["wt", "remove", "--session", &sid]).0, 0);
    git(&e.main, &["reflog", "expire", "--expire=now", "--all"]);
    git(&e.main, &["gc", "-q", "--prune=now"]);
    onelane_ok(&e, &["lander", "run", "--once"]);
    assert_eq!(status()["state"], "landed", "{}", status());
}

#[test]
fn an_entry_does_not_end_as_bounced_before_its_session_can_be_told() {
    let e = setup("untold");
    let (sid, path) = session(&e, "fc000008");
    commit(&path, "a.txt", "SESSION\ntwo\nthree\n", "mine");
    commit(&e.main, "a.txt", "PERSON\ntwo\nthree\n", "theirs");
    let in_the_way = e.main.join(".git/onelane/bounces");
    std::fs::write(&in_the_way, "not a folder").unwrap();
    let branch = format!("s/{sid}");
    let (_, v) = onelane(&e, &["lander", "submit", "--session", &sid, "--ref", &branch, "--retry-base", "0.1"]);
    assert_eq!((&v["state"], &v["reason"]), (&Value::from("queued"), &Value::from("conflict")), "{v}");
    std::fs::remove_file(&in_the_way).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    onelane_ok(&e, &["lander", "run", "--once"]);
    let (_, v) = onelane(&e, &["lander", "status", "--session", &sid]);
    assert_eq!(v[0]["state"], "bounced", "{v}");
    let (ps, ms) = hook_env(&e, &path);
    let env = [("ONELANE", "1"), ("ONELANE_SESSION_WT", ps.as_str()), ("ONELANE_MAIN", ms.as_str())];
    let (_, out) = run(&e, &path, &["hook", "prompt"], &env, Some(&serde_json::json!({"cwd": ps}).to_string()));
    assert!(out.contains("LANDING BOUNCE"), "{out}");
}

fn sleeper(seconds: u32) -> std::process::Child {
    Command::new(python()).args(["-c", &format!("import time; time.sleep({seconds})")]).spawn().unwrap()
}

#[test]
fn a_dead_daemons_number_does_not_stop_the_queue() {
    let e = setup("reusedpid");
    let mut other = sleeper(60);
    let daemon = serde_json::json!({"pid": other.id(), "started": 0});
    std::fs::write(e.main.join(".git/onelane/daemon.json"), daemon.to_string()).unwrap();
    let (sid, path) = session(&e, "fc000009");
    commit(&path, "b.txt", "b\n", "b");
    let (_, v) = submit(&e, &sid, &[]);
    let _ = other.kill();
    let _ = other.wait();
    assert_eq!(v["state"], "landed", "{v}");
}

#[test]
fn a_process_left_by_a_gate_does_not_hold_the_queue() {
    let e = setup("gateleft");
    let gate = if cfg!(windows) { "start /b ping -n 60 127.0.0.1 & exit 0" } else { "sleep 60 & exit 0" };
    let t0 = Instant::now();
    for (i, id) in ["fc00000a", "fc00000b"].into_iter().enumerate() {
        let (sid, path) = session(&e, id);
        commit(&path, &format!("f{i}.txt"), "x\n", "work");
        let (_, v) = submit(&e, &sid, &["--gate-cmd", gate]);
        assert_eq!(v["state"], "landed", "{v}");
    }
    assert!(t0.elapsed() < Duration::from_secs(45), "two lands took {:?}", t0.elapsed());
}

#[test]
fn a_lander_waits_for_the_merge_a_dead_one_left_running() {
    let e = setup("mergeleft");
    let (sid, path) = session(&e, "fc00000c");
    commit(&path, "b.txt", "b\n", "b");
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
    let mark = e.main.join(".git/onelane/merge.json");
    let mut merge = sleeper(4);
    let t0 = Instant::now();
    std::fs::write(&mark, serde_json::json!({"pid": merge.id(), "started": seconds}).to_string()).unwrap();
    let waiter = std::thread::spawn(move || merge.wait()); // a process that nobody waits for still counts as alive
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    assert!(t0.elapsed() > Duration::from_millis(3500), "it did not wait: {:?}", t0.elapsed());
    waiter.join().unwrap().unwrap();
    assert!(!mark.exists(), "the mark goes with the merge");
}

#[test]
fn a_number_that_another_process_got_does_not_hold_the_queue() {
    let e = setup("mergereused");
    let (sid, path) = session(&e, "fc00000e");
    commit(&path, "b.txt", "b\n", "b");
    let mut other = sleeper(120);
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
    let mark = serde_json::json!({"pid": other.id(), "born": "another time", "started": seconds});
    std::fs::write(e.main.join(".git/onelane/merge.json"), mark.to_string()).unwrap();
    let (_, v) = submit(&e, &sid, &[]);
    let runs = other.try_wait().unwrap().is_none();
    let _ = other.kill();
    let _ = other.wait();
    assert!(runs, "the other process outlived the land");
    assert_eq!(v["state"], "landed", "{v}");
}

#[cfg(unix)]
#[test]
fn a_killed_lander_leaves_word_of_its_merge() {
    // However long ago that merge started.
    for seconds_ago in [0.0, 400.0] {
        wait_for_a_dead_landers_merge(seconds_ago);
    }
}

#[cfg(unix)]
fn wait_for_a_dead_landers_merge(seconds_ago: f64) {
    let e = setup("mergekill");
    let (sid, path) = session(&e, "fc00000d");
    commit(&path, "b.txt", "b\n", "b");
    let (first, log) = (e.dir.join("first"), e.dir.join("log"));
    let env = git_that(&e, &format!(
        "case \"$*\" in *\"merge --ff-only\"*)\n if [ ! -f {0} ]; then touch {0}; sleep 3; $REAL \"$@\"; echo first >> {1}; exit 0; fi\n echo second >> {1};; esac",
        first.display(), log.display()
    ));
    let mut one = Command::new(env!("CARGO_BIN_EXE_onelane"))
        .args(["lander", "submit", "--session", &sid, "--ref", &format!("s/{sid}")])
        .current_dir(&e.main).env("ONELANE_ROOT", &e.root).env("PATH", &env)
        .stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    wait_for("the merge", || first.exists());
    let mark = e.main.join(".git/onelane/merge.json");
    let read = || std::fs::read_to_string(&mark).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
    wait_for("the number of the merge", || read()["born"].is_string());
    one.kill().unwrap();
    one.wait().unwrap();
    let mut m = read();
    m["started"] = Value::from(m["started"].as_f64().unwrap() - seconds_ago);
    std::fs::write(&mark, m.to_string()).unwrap();
    run(&e, &e.main, &["lander", "run", "--once"], &[("PATH", &env)], None);
    let (_, v) = onelane(&e, &["lander", "status", "--session", &sid]);
    assert_eq!(v[0]["state"], "landed", "{v}");
    assert_eq!(std::fs::read_to_string(&log).unwrap().trim(), "first", "the second lander started no merge of its own");
    assert_eq!(git(&e.main, &["status", "--porcelain"]), "");
}

#[test]
fn empty_entry_files_do_not_slow_the_queue() {
    let e = setup("emptyentry");
    let dir = e.main.join(".git/onelane/entries/gone0001");
    std::fs::create_dir_all(&dir).unwrap();
    let time = || {
        let t0 = Instant::now();
        onelane_ok(&e, &["lander", "run", "--once"]);
        t0.elapsed()
    };
    let before = time();
    for n in 1..=8 {
        let f = std::fs::File::create(dir.join(format!("{n}.json"))).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
    }
    let after = time();
    assert!(after < before + Duration::from_secs(4), "reading the queue took {after:?}, and {before:?} before");
}

#[test]
fn a_gate_command_gets_a_long_list_of_files() {
    let e = setup("manyfiles");
    let (sid, path) = session(&e, "e9e90001");
    let long = "n".repeat(120);
    for i in 0..1200 {
        std::fs::write(path.join(format!("{long}{i}.txt")), "x\n").unwrap();
    }
    git(&path, &["add", "-A"]);
    git(&path, &["commit", "-q", "-m", "many files"]);
    // `git grep -c` on the list the gate was given: it passes only when the last name is in there.
    let gate = if cfg!(windows) {
        format!("findstr /c:\"{long}1199.txt\" \"%ONELANE_CHANGED_FILES_PATH%\"")
    } else {
        format!("grep -q {long}1199.txt \"$ONELANE_CHANGED_FILES_PATH\"")
    };
    let (_, v) = submit(&e, &sid, &["--gate-cmd", &gate]);
    assert_eq!(v["state"], "landed", "{}", v["detail"]);
}

#[test]
fn a_submission_never_takes_over_a_wip_ref_that_holds_another_commit() {
    let e = setup("wipref");
    let (sid, path) = session(&e, "eaea0001");
    commit(&path, "b.txt", "first\n", "first");
    let first = git(&path, &["rev-parse", "HEAD"]);
    git(&path, &["update-ref", &format!("refs/heads/wip/{sid}/1"), &first]);
    git(&path, &["reset", "-q", "--hard", "main"]);
    commit(&path, "c.txt", "second\n", "second");
    let (_, v) = submit(&e, &sid, &[]);
    assert_eq!(v["state"], "landed", "{v}");
    assert_eq!(git(&e.main, &["rev-parse", &format!("wip/{sid}/1")]), first, "the first commit keeps its name");
}

#[test]
fn node_modules_skip_names_folders_that_are_not_searched() {
    let e = setup("nmskip");
    commit(&e.main, ".gitignore", "node_modules\nout/\n.venv\n", "ignore node_modules");
    for dir in ["app", "archive"] {
        std::fs::create_dir_all(e.main.join(dir).join("node_modules")).unwrap();
        std::fs::write(e.main.join(dir).join("node_modules").join("x.js"), "x\n").unwrap();
        commit(&e.main, &format!("{dir}/package.json"), "{}\n", "a package");
    }
    settings(&e, serde_json::json!({"node_modules_skip": ["archive"]}));
    let (_, path) = session(&e, "ebeb0001");
    assert!(path.join("app").join("node_modules").join("x.js").is_file());
    assert!(!path.join("archive").join("node_modules").exists());
}

#[test]
fn a_main_checkout_session_resumed_from_inside_a_session_drops_its_environment() {
    let e = setup("envdrop");
    settings(&e, serde_json::json!({"env": {"APP_WT": "{worktree}", "APP_ON": "1"}}));
    transcript(&e, &plain(&e.main), ID_C, "from the main checkout", 5);
    let inside = [("ONELANE", "1"), ("ONELANE_SESSION_WT", "/some/worktree"), ("APP_WT", "/some/worktree"), ("APP_ON", "1"), ("OTHER", "kept")];
    for args in [vec!["-c"], vec!["-r", ID_C]] {
        let r = start(&e, &args, &inside, None);
        assert_eq!(r.args(), ["--resume", ID_C]);
        assert!(!r.env.contains_key("APP_WT") && !r.env.contains_key("APP_ON"), "{args:?}: {:?}", r.env);
        assert_eq!(r.env["OTHER"], "kept");
    }
    // Outside a session the same name is the person's own variable.
    let r = start(&e, &["-c"], &[("APP_ON", "mine")], None);
    assert_eq!(r.env["APP_ON"], "mine");
}

/// The next spare waits this long in the background, and the caller must not wait with it.
#[cfg(windows)]
const FILL_DELAY_S: &str = "45";

#[cfg(windows)]
fn start_with_spare(e: &Env, mut c: Command) -> Command {
    assert!(spare(e, "fill")["made"].is_string());
    let path = std::env::join_paths(std::iter::once(fake_claude(e)).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
    for k in ["ONELANE", "ONELANE_MAIN", "ONELANE_SESSION_WT", "ONELANE_TRUNK"] {
        c.env_remove(k);
    }
    c.current_dir(&e.main).stdin(Stdio::null()).env("PATH", path).env("FAKE_CLAUDE_OUT", &e.dir).env("CLAUDE_CONFIG_DIR", e.dir.join("claude-home"));
    c.env("ONELANE_ROOT", &e.root).env("ONELANE_KEPT", &e.kept).env("ONELANE_SPARE_AFTER_S", FILL_DELAY_S);
    c
}

#[cfg(windows)]
#[test]
fn a_shell_pipeline_does_not_wait_for_the_background_worker() {
    let e = setup("pipeline");
    let libexec = git(&e.main, &["--exec-path"]);
    let bash = Path::new(&libexec).ancestors().map(|d| d.join("bin").join("bash.exe")).find(|b| b.is_file()).expect("Git for Windows has bash");
    let mut c = Command::new(bash);
    c.args(["-c", "\"$ONELANE_EXE\" start --spare -p hi 2>&1 | tail -5"]).env("ONELANE_EXE", env!("CARGO_BIN_EXE_onelane"));
    let mut c = start_with_spare(&e, c);
    let t0 = Instant::now();
    let o = c.output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(text.contains("fake claude ran"), "{text}");
    assert!(t0.elapsed() < Duration::from_secs(30), "the pipeline took {:?}", t0.elapsed());
}

#[cfg(windows)]
#[test]
fn the_background_worker_inherits_no_handle_of_its_caller() {
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;
    type Handle = *mut std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreatePipe(read: *mut Handle, write: *mut Handle, security: *const std::ffi::c_void, size: u32) -> i32;
        fn SetHandleInformation(h: Handle, mask: u32, flags: u32) -> i32;
    }
    let e = setup("handles");
    let mut c = Command::new(env!("CARGO_BIN_EXE_onelane"));
    c.args(["start", "--spare", "hi"]).stdout(Stdio::null()).stderr(Stdio::null());
    let mut c = start_with_spare(&e, c);
    // An inheritable pipe that is none of the child's three standard handles.
    let (mut r, mut w): (Handle, Handle) = (std::ptr::null_mut(), std::ptr::null_mut());
    let (mut pipe, held) = unsafe {
        assert_ne!(CreatePipe(&mut r, &mut w, std::ptr::null(), 0), 0);
        assert_ne!(SetHandleInformation(w, 1, 1), 0);
        (std::fs::File::from_raw_handle(r), std::fs::File::from_raw_handle(w))
    };
    let mut child = c.spawn().unwrap();
    drop(held);
    assert_eq!(child.wait().unwrap().code(), Some(7));
    let t0 = Instant::now();
    let mut rest = Vec::new();
    pipe.read_to_end(&mut rest).unwrap(); // returns when the last process that holds the other end lets go
    assert!(t0.elapsed() < Duration::from_secs(30), "the pipe stayed open for {:?}", t0.elapsed());
}

// ------------------------------------------------------------------ a deletion that was interrupted

/// Sweep with every session counted as closed unless its process runs. Returns what it did with `sid`.
fn sweep_once(e: &Env, sid: &str) -> (&'static str, Value) {
    let (_, out) = run(e, &e.main, &["wt", "sweep", "--idle-hours", "0"], &[("ONELANE_ACTIVE_HOURS", "0")], None);
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("not JSON: {out}"));
    for what in ["removed", "kept"] {
        if let Some(r) = v[what].as_array().unwrap().iter().find(|r| r["sid"] == sid) {
            return (what, r.clone());
        }
    }
    panic!("{sid} is not in {v}");
}

#[test]
fn the_sweep_removes_a_half_deleted_worktree_and_keeps_one_with_work() {
    let e = setup("halfdeleted");
    let data = e.main.join("data");
    std::fs::create_dir_all(&data).unwrap();
    for i in 0..3000 {
        std::fs::write(data.join(format!("f{i}.txt")), format!("text {i}\n")).unwrap();
    }
    std::fs::write(e.main.join("empty.txt"), "").unwrap();
    git(&e.main, &["add", "-A"]);
    git(&e.main, &["commit", "-q", "-m", "many files"]);
    let (sid, path) = session(&e, "dede0001");
    commit(&path, "mine.txt", "mine\n", "the session's work");
    assert_eq!(submit(&e, &sid, &[]).1["state"], "landed");
    std::fs::create_dir_all(path.join("out")).unwrap();
    std::fs::write(path.join("out").join("report.txt"), "made by the session\n").unwrap();

    // The deletion stopped here: no index, most files gone, some cut to nothing.
    git(&path, &["read-tree", "--empty"]);
    for i in 0..2990 {
        std::fs::remove_file(path.join("data").join(format!("f{i}.txt"))).unwrap();
    }
    for i in 2990..2995 {
        std::fs::write(path.join("data").join(format!("f{i}.txt")), "").unwrap();
    }
    let index = PathBuf::from(git(&path, &["rev-parse", "--path-format=absolute", "--git-path", "index"]));
    let before = std::fs::read(&index).unwrap();
    let stays = |why: &str| {
        let was = std::fs::read(&index).unwrap();
        let (what, r) = sweep_once(&e, &sid);
        assert_eq!(what, "kept", "{why}: {r}");
        assert!(path.join("mine.txt").is_file(), "{why}");
        assert!(std::fs::read(&index).unwrap() == was, "{why}: the check wrote to the index");
    };

    let last = path.join("data").join("f2999.txt");
    std::fs::write(&last, "text 2999, edited\n").unwrap();
    stays("one real edit among thousands of missing files");
    std::fs::write(&last, "text 2999\n").unwrap();

    std::fs::write(path.join("notes.txt"), "new\n").unwrap();
    stays("a new file");
    std::fs::remove_file(path.join("notes.txt")).unwrap();

    let ignore = path.join(".gitignore");
    let rules = std::fs::read(&ignore).unwrap();
    std::fs::remove_file(&ignore).unwrap();
    stays("without .gitignore the session's output counts as a new file");
    std::fs::write(&ignore, rules).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = path.join("empty.txt");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        stays("a change to a file that is empty in HEAD");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    git(&path, &["add", "mine.txt"]);
    stays("an index that holds a file");
    git(&path, &["read-tree", "--empty"]);

    git(&e.main, &["worktree", "lock", &path.to_string_lossy()]);
    stays("a locked worktree");
    git(&e.main, &["worktree", "unlock", &path.to_string_lossy()]);

    let head = git(&path, &["rev-parse", "HEAD"]);
    let more = git(&path, &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "not landed"]);
    let branch = format!("refs/heads/s/{sid}");
    git(&path, &["update-ref", &branch, &more]);
    stays("a commit that has not landed");
    git(&path, &["update-ref", &branch, &head]);

    let record = e.main.join(".git").join("onelane").join("worktrees").join(format!("{sid}.json"));
    let was = std::fs::read_to_string(&record).unwrap();
    let mut open: Value = serde_json::from_str(&was).unwrap();
    open["pid"] = serde_json::json!(std::process::id());
    std::fs::write(&record, open.to_string()).unwrap();
    stays("a session that is open");
    std::fs::write(&record, was).unwrap();

    let (code, v) = onelane(&e, &["wt", "remove", "--session", &sid]);
    assert_eq!(code, 1, "only the sweep may do this: {v}");
    assert!(v["reason"].as_str().unwrap().starts_with("dirty"), "{v}");

    // Every reason is gone again, so each one above was what kept it.
    assert!(std::fs::read(&index).unwrap() == before);
    let (what, r) = sweep_once(&e, &sid);
    assert_eq!(what, "removed", "{r}");
    assert_eq!(r["half_deleted"], true, "{r}");
    assert!(!path.exists());
    assert!(e.kept.join(&sid).join("out").join("report.txt").is_file(), "the ignored file was kept: {r}");
    let left = std::fs::read_dir(e.main.join(".git").join("onelane")).unwrap().flatten().filter(|d| d.file_name().to_string_lossy().starts_with("compare.")).count();
    assert_eq!(left, 0, "the temporary indexes are gone");
}
