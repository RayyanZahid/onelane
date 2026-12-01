//! `onelane start`: open a Claude Code session in its own worktree.
//!
//!   onelane start [--full] [--session <uuid>] [--repo <main>] [claude args...]
//!
//! Creates or reuses `<root>/<sid8>`, sets ONELANE=1, ONELANE_SESSION_WT, ONELANE_MAIN,
//! ONELANE_SESSION_ID and ONELANE_CLAUDE_SESSION_ID, and starts `claude --session-id <uuid>`
//! in the worktree. When the arguments already carry --session-id or --resume <uuid>,
//! that uuid names the worktree and nothing is added.
//!
//! Rollback: ONELANE=0 starts claude in the main checkout, exactly as without onelane.

use crate::config::{Cfg, Over};
use crate::util::*;
use crate::wt;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::process::Command;

fn uuid4() -> String {
    // RandomState is seeded from the operating system for each instance.
    let mut bytes = [0u8; 16];
    for chunk in bytes.chunks_mut(8) {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(now_ns());
        h.write_u32(std::process::id());
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// The claude executable. On Windows it is often claude.cmd, which needs its full name.
fn claude_program() -> String {
    if !cfg!(windows) {
        return "claude".to_string();
    }
    let path = std::env::var("PATH").unwrap_or_default();
    for dir in path.split(';').filter(|d| !d.is_empty()) {
        for ext in ["exe", "cmd", "bat"] {
            let cand = pj(dir, &format!("claude.{ext}"));
            if std::path::Path::new(&cand).is_file() {
                return cand;
            }
        }
    }
    "claude".to_string()
}

fn run_claude(cwd: &str, args: &[String], env: &[(&str, String)]) -> i32 {
    let mut c = Command::new(claude_program());
    c.args(args).current_dir(cwd);
    for (k, v) in env {
        c.env(k, v);
    }
    match c.status() {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("onelane: could not start claude: {e}");
            127
        }
    }
}

pub fn start(argv: &[String]) -> i32 {
    let mut full = false;
    let mut session: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--full" {
            full = true;
        } else if a == "--session" && i + 1 < argv.len() {
            session = Some(argv[i + 1].clone());
            i += 1;
        } else if a == "--repo" && i + 1 < argv.len() {
            repo = Some(argv[i + 1].clone());
            i += 1;
        } else {
            rest.push(argv[i].clone());
        }
        i += 1;
    }
    let c = match Cfg::load(&Over { repo, root: None, trunk: None }) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("onelane: {e}");
            return 1;
        }
    };
    if std::env::var("ONELANE").ok().as_deref() == Some("0") {
        return run_claude(&c.main, &rest, &[]);
    }

    let mut add_session_id = true;
    for j in 0..rest.len().saturating_sub(1) {
        if ["--session-id", "--resume", "-r"].contains(&rest[j].as_str()) && !rest[j + 1].starts_with('-') {
            if session.is_none() {
                session = Some(rest[j + 1].clone());
            }
            add_session_id = false;
        }
    }
    let session = session.unwrap_or_else(uuid4);

    let pinned = std::path::Path::new(&pj(&c.state_dir(), "trunk")).is_file();
    if !wt::ext_on(&c.main) || !pinned {
        if let Err(e) = wt::init(&c) {
            eprintln!("onelane: {e}");
            return 1;
        }
    }
    let res = match wt::create(&c, &session, None, full, Some(std::process::id()), Some(&session), true) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("onelane: could not create the worktree: {e}");
            return 1;
        }
    };
    let path = res["path"].as_str().unwrap_or("").to_string();
    let sid = res["sid"].as_str().unwrap_or("").to_string();
    let mut args = rest;
    if add_session_id {
        args.insert(0, session.clone());
        args.insert(0, "--session-id".to_string());
    }
    let mut env = vec![
        ("ONELANE", "1".to_string()),
        ("ONELANE_SESSION_WT", path.clone()),
        ("ONELANE_MAIN", c.main.clone()),
        ("ONELANE_SESSION_ID", sid),
        ("ONELANE_CLAUDE_SESSION_ID", session),
    ];
    // The first of this session's ten ports. Dev servers started in the session use it, so two
    // sessions never fight over one port.
    if let Some(p) = res["port"].as_u64() {
        env.push(("ONELANE_PORT", p.to_string()));
    }
    for s in res["setup"].as_array().into_iter().flatten() {
        if s["exit"].as_i64() != Some(0) {
            eprintln!("onelane: setup command `{}` exited {}:\n{}", s["cmd"].as_str().unwrap_or(""), s["exit"], s["output"].as_str().unwrap_or(""));
        }
    }
    run_claude(&path, &args, &env)
}
