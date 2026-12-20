//! One worktree kept ready, so a new session starts without waiting for a checkout.
//!
//!   onelane wt spare fill [--after S]   make the spare when there is none
//!   onelane wt spare take               hand it out, brought to trunk
//!
//! The spare is an ordinary session worktree, named after a session id that no session has used
//! yet. `start` opens that id, and from then on the hooks, the sweep and the resume list treat the
//! worktree like any other. Any doubt about it means no spare, and `start` makes a worktree as usual.

use crate::config::Cfg;
use crate::keep;
use crate::rules::{self, Answer};
use crate::util::*;
use crate::wt;
use serde_json::{json, Value};
use std::path::Path;

/// A take that takes longer than this has died.
const CLAIM_S: f64 = 600.0;

/// Held only while the record is read and moved away, or written. `spare.lock` is held for as long
/// as a spare takes to make, so a start can't wait for that one.
fn record_lock(c: &Cfg) -> String {
    pj(&c.state_dir(), "spare-take.lock")
}

fn gone(path: &str) -> bool {
    matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

fn record_path(c: &Cfg) -> String {
    pj(&c.state_dir(), "spare.json")
}

/// The spare, and any spare a `start` is taking right now, as `ckey` paths. The sweep skips them.
pub fn protected(c: &Cfg) -> Vec<String> {
    let mut out = Vec::new();
    for nm in list_dir_names(&c.state_dir()) {
        let full = pj(&c.state_dir(), &nm);
        if let Some(rest) = nm.strip_prefix("spare.json.take.") {
            let at = rest.split('.').next().and_then(|n| n.parse::<f64>().ok()).unwrap_or(0.0) / 1e9;
            if now() - at > CLAIM_S {
                let _ = std::fs::remove_file(&full);
                continue;
            }
        } else if nm != "spare.json" {
            continue;
        }
        if let Some(p) = read_json(&full).as_ref().and_then(|s| s["path"].as_str()) {
            out.push(ckey(p));
        }
    }
    out
}

/// Size and time of each file onelane copied in, so a later edit by hand shows.
fn stamps(path: &str, copied: &Value) -> Value {
    let mut m = serde_json::Map::new();
    for rel in copied.as_array().into_iter().flatten().filter_map(|r| r.as_str()) {
        let at = std::fs::metadata(pj(path, rel)).ok().and_then(|f| {
            let t = f.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
            Some(format!("{} {}", f.len(), t.as_nanos()))
        });
        m.insert(rel.to_string(), json!(at));
    }
    Value::Object(m)
}

/// May this spare be reset to trunk and given away?
fn sound(c: &Cfg, s: &Value) -> Res<bool> {
    let (path, branch) = (s["path"].as_str().unwrap_or(""), s["branch"].as_str().unwrap_or(""));
    let sid = s["sid"].as_str().unwrap_or("");
    let reg = wt::registered(&c.main)?;
    let info = match reg.get(&ckey(path)) {
        Some(i) if !sid.is_empty() && !branch.is_empty() => i,
        _ => return Ok(false),
    };
    let meta = read_json(&pj(&wt::meta_dir(c), &format!("{sid}.json"))).unwrap_or(Value::Null);
    let transcripts = list_dir_names(&keep::transcript_dir(path)).iter().any(|n| n.ends_with(".jsonl"));
    let unused = meta.is_object() && meta["last_open"].is_null() && !transcripts && stamps(path, &meta["copied"]) == s["stamps"];
    let f = wt::facts(c, path, info.head.as_deref(), branch, info.locked);
    Ok(rules::may_refresh_spare(info.branch.as_deref() == Some(branch), unused, f))
}

fn none(why: &str) -> Value {
    json!({"ok": true, "session": null, "why": why})
}

pub fn take(c: &Cfg) -> Res<Value> {
    let rec = record_path(c);
    if gone(&rec) {
        return Ok(none("there is no spare"));
    }
    // The lock decides between sessions that start at once. A rename can't, because on Windows two
    // processes can both rename the same file and both be told that it worked.
    let lock = match Lock::wait_open(&record_lock(c), 2.0)? {
        Some(l) => l,
        None => return Ok(none("other sessions are taking a spare")),
    };
    let s = match read_json(&rec) {
        None => return Ok(none("there is no spare")),
        Some(s) if s["blocked"].is_string() => return Ok(json!({"ok": true, "session": null, "why": s["blocked"], "blocked": true})),
        Some(s) => s,
    };
    let mine = format!("{rec}.take.{}.{}", now_ns(), std::process::id());
    if std::fs::rename(&rec, &mine).is_err() {
        return Ok(none("the record of the spare could not be moved"));
    }
    // An older onelane takes without the lock, so check that the record really moved to us.
    let moved = gone(&rec) && read_json(&mine).as_ref() == Some(&s);
    drop(lock);
    let r = if moved { hand_out(c, &s) } else { Ok(none("another session took it")) };
    let _ = std::fs::remove_file(&mine);
    r
}

fn hand_out(c: &Cfg, s: &Value) -> Res<Value> {
    if !sound(c, s)? {
        return Ok(none("the spare was used, changed or removed, so it stays as it is"));
    }
    let (path, sid) = (s["path"].as_str().unwrap_or(""), s["sid"].as_str().unwrap_or(""));
    let mpath = pj(&wt::meta_dir(c), &format!("{sid}.json"));
    let mut meta = read_json(&mpath).unwrap_or_else(|| json!({}));
    let trunk = git_must(&c.main, &["rev-parse", "--verify", "-q", &format!("{}^{{commit}}", c.trunk_ref())])?;
    let was = git_must(path, &["rev-parse", "HEAD"])?;

    // Trunk, or a file like .env that was copied in, changed since the spare was made.
    let stale = was != trunk || stamps(&c.main, &meta["copied"]) != s["sources"];
    if stale {
        // `sound` saw that nobody edited these copies.
        for rel in meta["copied"].as_array().into_iter().flatten().filter_map(|r| r.as_str()) {
            let _ = std::fs::remove_file(pj(path, rel));
        }
        git_must(path, &["reset", "-q", "--hard", &trunk])?;
    }
    wt::set_identity(c, path, sid)?;
    wt::link_shared(c, path, meta["sparse"].as_bool() == Some(true))?;
    let copied = wt::copy_in(c, path);
    if stale {
        meta["copied"] = json!(copied);
    }
    meta["last_open"] = json!(now());
    write_json_atomic(&mpath, &meta)?;
    let setup = if stale {
        json!(wt::run_setup(c, path, sid, meta["port"].as_u64().map(|p| p as u32))) // what it built is out of date
    } else {
        s["setup"].clone()
    };

    let st = git_in(path, &["status", "--porcelain", "--ignore-submodules"]);
    let clean = match (st.ok(), st.text().is_empty()) {
        (false, _) => Answer::Unknown,
        (true, true) => Answer::Yes,
        (true, false) => Answer::No,
    };
    let head = git_in(path, &["rev-parse", "HEAD"]);
    let at_trunk = match (head.ok(), head.text() == trunk) {
        (false, _) => Answer::Unknown,
        (true, true) => Answer::Yes,
        (true, false) => Answer::No,
    };
    if !rules::may_hand_out(clean, at_trunk) {
        return Ok(none("the spare is not clean and at trunk"));
    }
    Ok(json!({"ok": true, "session": s["session"], "sid": sid, "path": path, "setup": setup}))
}

pub fn fill(c: &Cfg) -> Res<Value> {
    let _lock = match Lock::acquire(&pj(&c.state_dir(), "spare.lock")) {
        Some(l) => l,
        None => return Ok(json!({"ok": true, "why": "another fill is running"})),
    };
    if let Some(s) = read_json(&record_path(c)) {
        if let Some(why) = s["blocked"].as_str() {
            if Path::new(s["path"].as_str().unwrap_or("")).is_dir() {
                return Ok(json!({"ok": false, "sid": s["sid"], "reason": why}));
            }
        } else if sound(c, &s)? {
            return Ok(json!({"ok": true, "why": "there is one", "sid": s["sid"]}));
        }
    }
    let session = uuid4();
    let made = wt::create(c, &session, None, false, None, None, true)?;
    let path = made["path"].as_str().unwrap_or("");
    let mut s = json!({"session": session, "sid": made["sid"], "path": path, "branch": made["branch"], "made": now(),
                       "stamps": stamps(path, &made["copied"]), "sources": stamps(&c.main, &made["copied"]), "setup": made["setup"]});
    let usable = sound(c, &s)?;
    if !usable {
        // Every next one would come out the same, so keep this one and say so, and make no more.
        let st = git_in(path, &["status", "--porcelain"]);
        s["blocked"] = json!(format!(
            "a new worktree is not clean, so it can't be a spare. Add these to .gitignore, then run `onelane wt remove --force --session {}`: {}",
            made["sid"].as_str().unwrap_or(""),
            head_chars(&st.text().lines().map(|l| l.trim()).collect::<Vec<_>>().join(", "), 300)
        ));
    }
    let lock = Lock::wait_open(&record_lock(c), 60.0)?.ok_or("the record of the spare stayed locked")?;
    write_json_atomic(&record_path(c), &s)?;
    drop(lock);
    if !usable {
        return Ok(json!({"ok": false, "sid": s["sid"], "reason": s["blocked"]}));
    }
    Ok(json!({"ok": true, "made": s["sid"], "path": path}))
}
