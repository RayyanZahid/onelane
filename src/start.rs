//! `onelane start`: open a Claude Code session in its own worktree.
//!
//!   onelane start [--full] [--spare | --no-spare] [--session <uuid>] [--repo <main>] [claude args...]
//!
//! Creates or reuses `<root>/<sid8>`, sets ONELANE=1, ONELANE_SESSION_WT, ONELANE_MAIN,
//! ONELANE_SESSION_ID and ONELANE_CLAUDE_SESSION_ID plus the `env` setting, and starts
//! `claude --session-id <uuid>` in the worktree.
//!
//! -c, -r and --resume search the main checkout and every session worktree, and reopen the session
//! in the directory it started in. See sessions.rs.
//!
//! Every other argument reaches claude unchanged. After a `--` onelane reads nothing, so a prompt
//! that looks like one of these flags is safe there.
//!
//! Rollback: ONELANE=0 starts claude in the main checkout, exactly as without onelane.

use crate::config::{Cfg, Over};
use crate::sessions::{self, Found};
use crate::spare;
use crate::util::*;
use crate::wt;
use serde_json::Value;
use std::process::Command;

/// The program to run, and the arguments that go before the session's own.
type Program = (String, Vec<String>);

/// What an npm launcher script such as claude.cmd starts. cmd.exe can't pass an argument that
/// holds a newline, so onelane starts the real program itself.
fn behind_shim(dir: &str, text: &str) -> Option<Program> {
    for quoted in text.split('"').skip(1).step_by(2) {
        let rel = match quoted.strip_prefix("%dp0%").or_else(|| quoted.strip_prefix("%~dp0")) {
            Some(r) => r.trim_start_matches('\\'),
            None => continue,
        };
        let target = pj(dir, rel);
        let low = rel.to_lowercase();
        if low.ends_with("node.exe") || !std::path::Path::new(&target).is_file() {
            continue;
        }
        if low.ends_with(".exe") {
            return Some((target, Vec::new()));
        }
        if [".js", ".cjs", ".mjs"].iter().any(|x| low.ends_with(x)) {
            let near = pj(dir, "node.exe");
            let node = if std::path::Path::new(&near).is_file() { near } else { "node".to_string() };
            return Some((node, vec![target]));
        }
    }
    None
}

fn claude_program() -> Program {
    let plain = ("claude".to_string(), Vec::new());
    if !cfg!(windows) {
        return plain;
    }
    let path = std::env::var("PATH").unwrap_or_default();
    for dir in path.split(';').filter(|d| !d.is_empty()) {
        for ext in ["exe", "cmd", "bat"] {
            let cand = pj(dir, &format!("claude.{ext}"));
            if !std::path::Path::new(&cand).is_file() {
                continue;
            }
            let shim = if ext == "exe" { None } else { std::fs::read_to_string(&cand).ok().and_then(|t| behind_shim(dir, &t)) };
            return shim.unwrap_or((cand, Vec::new()));
        }
    }
    plain
}

/// The variables that tie a process to one session. A session opened from inside another one must
/// not inherit them.
const SESSION_VARS: [&str; 5] = ["ONELANE", "ONELANE_SESSION_WT", "ONELANE_SESSION_ID", "ONELANE_CLAUDE_SESSION_ID", "ONELANE_PORT"];

fn run_claude(cwd: &str, args: &[String], clear: &[&str], env: &[(String, String)]) -> i32 {
    let (program, first) = claude_program();
    let mut c = Command::new(program);
    c.args(first).args(args).current_dir(cwd);
    for k in clear {
        c.env_remove(k);
    }
    for (k, v) in env {
        c.env(k, v);
    }
    outlive_ctrl_c();
    match c.status() {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("onelane: could not start claude: {e}");
            127
        }
    }
}

/// How the arguments ask for an earlier session.
enum Resume {
    Latest,
    Pick,
    Named(String),
}

/// Take the resume flags out of `args`. Returns what they ask for and where the first one stood.
fn take_resume(args: &mut Vec<String>) -> Option<(Resume, usize)> {
    let mut found: Option<(Resume, usize)> = None;
    let mut i = 0;
    while i < args.len() && args[i] != "--" {
        let a = args[i].clone();
        let asked = if a == "-c" || a == "--continue" {
            Resume::Latest
        } else if let Some(v) = a.strip_prefix("--resume=") {
            if v.is_empty() { Resume::Pick } else { Resume::Named(v.to_string()) }
        } else if a == "-r" || a == "--resume" {
            match args.get(i + 1).filter(|n| !n.starts_with('-')).cloned() {
                Some(n) => {
                    args.remove(i + 1);
                    if n.is_empty() { Resume::Pick } else { Resume::Named(n) }
                }
                None => Resume::Pick,
            }
        } else {
            i += 1;
            continue;
        };
        args.remove(i);
        let at = found.as_ref().map_or(i, |f| f.1);
        found = Some((asked, at));
    }
    found
}

/// The value of `flag`, written `--flag value` or `--flag=value`, before any `--`.
fn value_of(args: &[String], flag: &str) -> Option<String> {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let eq = format!("{flag}=");
    (0..end).find_map(|i| {
        args[i].strip_prefix(&eq).map(|v| v.to_string()).or_else(|| {
            if args[i] == flag { args[..end].get(i + 1).filter(|v| !v.starts_with('-')).cloned() } else { None }
        })
    })
}

/// Fill {main}, {worktree}, {sid} and {session_id} in. One pass, so a value is never read again.
fn fill_in(template: &str, vals: &[(&str, &str)]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match vals.iter().find(|(k, _)| rest.starts_with(k)) {
            Some((k, v)) => {
                out.push_str(v);
                rest = &rest[k.len()..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

pub fn start(argv: &[String]) -> i32 {
    match open(argv) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("onelane: {e}");
            1
        }
    }
}

fn open(argv: &[String]) -> Res<i32> {
    let mut full = false;
    let mut want_spare: Option<bool> = None;
    let mut session: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--" => {
                rest.extend_from_slice(&argv[i..]);
                break;
            }
            "--full" => full = true,
            "--spare" => want_spare = Some(true),
            "--no-spare" => want_spare = Some(false),
            "--session" if i + 1 < argv.len() => {
                i += 1;
                session = Some(argv[i].clone());
            }
            "--repo" if i + 1 < argv.len() => {
                i += 1;
                repo = Some(argv[i].clone());
            }
            _ => rest.push(argv[i].clone()),
        }
        i += 1;
    }
    let c = Cfg::load(&Over { repo, root: None, trunk: None })?;
    if std::env::var("ONELANE").ok().as_deref() == Some("0") {
        return Ok(run_claude(&c.main, &rest, &[], &[]));
    }

    // With --session the caller has named the worktree, so a resume flag goes to claude as it is.
    let resume = if session.is_none() { take_resume(&mut rest) } else { None };
    let found: Option<Found> = match resume {
        None => None,
        Some((how, at)) => {
            let f = match how {
                Resume::Latest => sessions::latest(&c)?,
                Resume::Pick => sessions::pick(&c)?,
                Resume::Named(n) => sessions::locate(&c, &n)?,
            };
            eprintln!("onelane: resuming {} [{}] {}", f.id, f.worktree.as_deref().unwrap_or("main"), f.title);
            rest.splice(at..at, ["--resume".to_string(), f.id.clone()]);
            Some(f)
        }
    };
    if let Some(f) = found.as_ref().filter(|f| f.worktree.is_none()) {
        // It started in the main checkout, without onelane. It goes on there the same way.
        // Started from inside a session, it would inherit what the `env` setting gave that one.
        // Outside a session, a variable with the same name is the person's own.
        let mut clear = SESSION_VARS.to_vec();
        if envs("ONELANE_SESSION_WT").is_some() {
            clear.extend(c.env.iter().map(|(k, _)| k.as_str()));
        }
        return Ok(run_claude(&f.cwd, &rest, &clear, &[]));
    }

    let pinned = std::path::Path::new(&pj(&c.state_dir(), "trunk")).is_file();
    if !wt::ext_on(&c.main) || !pinned {
        wt::init(&c)?;
    }
    let pid = Some(std::process::id());
    let own_id = value_of(&rest, "--session-id");
    let resumed = found.as_ref().map(|f| f.id.clone()).or_else(|| value_of(&rest, "--resume")).or_else(|| value_of(&rest, "-r"));
    let add_session_id = own_id.is_none() && resumed.is_none();
    // With --fork-session, claude gives the copy the id in --session-id.
    let claude_sid = own_id.or(resumed);

    let use_spare = want_spare.unwrap_or(c.spare) && session.is_none() && claude_sid.is_none() && !full;
    let mut setup = Value::Null;
    if use_spare {
        match spare::take(&c) {
            Ok(s) => {
                session = s["session"].as_str().map(|x| x.to_string());
                setup = s["setup"].clone();
                if s["blocked"] == true {
                    eprintln!("onelane: {}", s["why"].as_str().unwrap_or(""));
                }
            }
            Err(e) => eprintln!("onelane: the spare worktree is not usable: {e}"),
        }
    }
    let session = session.or_else(|| claude_sid.clone()).unwrap_or_else(uuid4);
    let claude_sid = claude_sid.unwrap_or_else(|| session.clone());

    let failed = |e: String| format!("could not open the worktree: {e}");
    let res = match found.as_ref().and_then(|f| f.worktree.clone()) {
        Some(folder) => wt::reopen(&c, &folder, pid, &claude_sid).map_err(failed)?,
        None => wt::create(&c, &session, None, full, pid, Some(&claude_sid), true).map_err(failed)?,
    };
    if found.is_some() && res["reused"].as_bool() != Some(true) {
        eprintln!("onelane: its worktree had been removed, so this is a new one from {}", c.trunk);
    }
    let path = res["path"].as_str().unwrap_or("").to_string();
    let sid = res["sid"].as_str().unwrap_or("").to_string();
    // Claude Code finds a session only from the folder it started in, which may be a subfolder.
    let cwd = match found {
        Some(f) if ckey(&f.cwd) != ckey(&path) => {
            std::fs::create_dir_all(&f.cwd).map_err(|e| format!("cannot open {}: {e}", f.cwd))?;
            f.cwd
        }
        _ => path.clone(),
    };
    if add_session_id {
        rest.splice(0..0, ["--session-id".to_string(), claude_sid.clone()]);
    }

    let vals = [("{main}", c.main.as_str()), ("{worktree}", path.as_str()), ("{sid}", sid.as_str()), ("{session_id}", claude_sid.as_str())];
    let mut env: Vec<(String, String)> = c.env.iter().map(|(k, v)| (k.clone(), fill_in(v, &vals))).collect();
    let mut own = |k: &str, v: &str| env.push((k.to_string(), v.to_string()));
    own("ONELANE", "1");
    own("ONELANE_SESSION_WT", &path);
    own("ONELANE_MAIN", &c.main);
    own("ONELANE_SESSION_ID", &sid);
    own("ONELANE_CLAUDE_SESSION_ID", &claude_sid);
    // The first of this session's ten ports. Dev servers started in the session use it, so two
    // sessions never fight over one port.
    if let Some(p) = res["port"].as_u64() {
        own("ONELANE_PORT", &p.to_string());
    }
    for s in res["setup"].as_array().or(setup.as_array()).into_iter().flatten() {
        if s["exit"].as_i64() != Some(0) {
            eprintln!("onelane: setup command `{}` exited {}:\n{}", s["cmd"].as_str().unwrap_or(""), s["exit"], s["output"].as_str().unwrap_or(""));
        }
    }
    if use_spare {
        // The next spare, a little later, so its checkout does not slow this session's start.
        let after = envs("ONELANE_SPARE_AFTER_S").unwrap_or_else(|| "120".to_string());
        let args = ["wt", "spare", "fill", "--after", &after, "--repo", &c.main].map(|x| x.to_string());
        let _ = spawn_detached(&args, &c.main);
    }
    Ok(run_claude(&cwd, &rest, &SESSION_VARS, &env))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_filled_once() {
        let vals = [("{main}", "/m/{sid}"), ("{sid}", "abc")];
        assert_eq!(fill_in("{main}|{sid}|{other}|{", &vals), "/m/{sid}|abc|{other}|{");
        assert_eq!(fill_in("", &vals), "");
    }

    #[test]
    fn resume_flags_are_found_before_a_double_dash_only() {
        let args = |s: &str| s.split(' ').map(|x| x.to_string()).collect::<Vec<_>>();
        let mut a = args("--model opus -r abc fix");
        assert!(matches!(take_resume(&mut a), Some((Resume::Named(n), 2)) if n == "abc"));
        assert_eq!(a, args("--model opus fix"));
        let mut a = args("--resume --model opus");
        assert!(matches!(take_resume(&mut a), Some((Resume::Pick, 0))));
        let mut a = args("-p -- -c");
        assert!(take_resume(&mut a).is_none());
        assert_eq!(a, args("-p -- -c"));
    }

    #[test]
    fn an_npm_launcher_is_read_for_its_target() {
        let dir = std::env::temp_dir().join(format!("onelane-shim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_string_lossy().to_string();
        std::fs::write(dir.join("cli.js"), "").unwrap();
        std::fs::write(dir.join("real.exe"), "").unwrap();
        let js = "SET \"_prog=%dp0%\\node.exe\"\r\n\"%_prog%\"  \"%dp0%\\cli.js\" %*";
        let (program, first) = behind_shim(&d, js).unwrap();
        assert_eq!((program.as_str(), first), ("node", vec![pj(&d, "cli.js")]));
        assert_eq!(behind_shim(&d, "\"%~dp0\\real.exe\"   %*"), Some((pj(&d, "real.exe"), Vec::new())));
        assert_eq!(behind_shim(&d, "\"%dp0%\\gone.exe\" %*"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
