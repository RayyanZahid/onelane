//! One JSON line per thing that happened, appended to the file the `events` setting names.
//!
//! The verbs are git.submit, git.land, git.bounce, git.worktree_open and git.worktree_remove.
//! A report on landing speed or bounce reasons reads this file. Nothing in onelane reads it back,
//! so a write that fails is dropped: an event must never hold up a land or a removal.

use crate::config::Cfg;
use crate::util::*;
use serde_json::{json, Value};

pub struct Event<'a> {
    pub verb: &'a str,
    pub ok: bool,
    pub elapsed_s: f64,
    pub session: &'a str,
    /// What was acted on: the submitted commit, the landed commit or the branch.
    pub subject: &'a str,
    /// How many files a land or a bounce touched.
    pub files: Option<usize>,
    /// The bounce reason.
    pub error_kind: Option<&'a str>,
    pub extra: Value,
}

pub fn emit(c: &Cfg, e: Event) {
    let path = match &c.events {
        Some(p) => p,
        None => return,
    };
    // Opening a named pipe waits for a reader, so only an ordinary file is written.
    if std::fs::metadata(path).map(|m| !m.is_file()).unwrap_or(false) {
        return;
    }
    let mut row = c.event_fields.clone();
    let mut set = |k: &str, v: Value| {
        row.insert(k.to_string(), v);
    };
    set("ts", json!(iso_utc(now())));
    set("verb", json!(e.verb));
    set("ok", json!(e.ok));
    set("elapsed_s", json!((e.elapsed_s * 1000.0).round() / 1000.0));
    set("error_kind", json!(e.error_kind));
    set("session_id", json!(e.session));
    set("subject", json!(e.subject));
    if let Some(n) = e.files {
        set("magnitude", json!(n));
    }
    if !e.ok {
        // A bounce is the lander's answer. It is no fault in onelane.
        set("outcome", json!("expected"));
    }
    set("extra", e.extra);
    append_line(path, &Value::Object(row).to_string());
}
