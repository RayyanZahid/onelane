//! onelane: one git worktree per Claude Code session, and one lander that moves trunk.
//! Every command prints one JSON document.

#![allow(dead_code)]

mod config;
mod events;
mod hook;
mod keep;
mod lander;
mod rules;
mod secrets;
mod sessions;
mod spare;
mod start;
mod util;
mod wt;

use config::{Cfg, Over};
use lander::Lander;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use util::*;

const HELP: &str = "onelane: one git worktree per Claude Code session, and one lander that moves trunk

  onelane init                                   turn on per-worktree git config (once per repository)
  onelane start [--full] [--spare | --no-spare] [claude args...]
                                                 open a Claude Code session in its own worktree
  onelane start -c | -r [<id or words>]          go on with an earlier session, wherever it started

  onelane wt create --session <id> [--base <ref>] [--full] [--pid N] [--no-links]
  onelane wt remove (--session <id> | --path <dir>) [--force] [--force-branch]
  onelane wt list
  onelane wt sweep [--dry-run] [--idle-hours 24] [--submit-unlanded]
  onelane wt sync [--path <dir>]                 rebase a session worktree onto trunk
  onelane wt spare fill [--after <seconds>]      keep one worktree ready for the next session
  onelane wt spare take                          hand the ready worktree out
  onelane wt find \"<words>\" [--limit 20]         which session made a file, and where it is now

  onelane lander submit --session <id> [--ref <ref>] [--wait] [--timeout 300]
  onelane lander status --session <id>
  onelane lander run [--once]
  onelane lander stop | resume

  onelane hook stop | subagent-stop | prompt | post-tool | session-end | worktree-create | worktree-remove
                                                 Claude Code hooks (read JSON on stdin)

Common flags: --repo <main checkout> --root <worktree root> --trunk <branch>
              --gate-cmd <shell command> (repeatable) --max-tries N --retry-base S --batch N
";

const COMMON_VALS: [&str; 7] = ["--repo", "--root", "--trunk", "--gate-cmd", "--max-tries", "--retry-base", "--batch"];

struct Args {
    vals: HashMap<String, Vec<String>>,
    flags: HashSet<String>,
    pos: Vec<String>,
}

impl Args {
    fn parse(argv: &[String], val_flags: &[&str], bool_flags: &[&str]) -> Res<Args> {
        let mut a = Args { vals: HashMap::new(), flags: HashSet::new(), pos: Vec::new() };
        let mut i = 0;
        while i < argv.len() {
            let raw = argv[i].as_str();
            let (name, inline) = match raw.split_once('=') {
                Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
                _ => (raw, None),
            };
            if val_flags.contains(&name) || COMMON_VALS.contains(&name) {
                let v = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        argv.get(i).cloned().ok_or_else(|| format!("{name} needs a value"))?
                    }
                };
                a.vals.entry(name.to_string()).or_default().push(v);
            } else if bool_flags.contains(&raw) {
                a.flags.insert(raw.to_string());
            } else if raw.starts_with("--") {
                return Err(format!("unknown flag {raw}"));
            } else {
                a.pos.push(raw.to_string());
            }
            i += 1;
        }
        Ok(a)
    }

    fn v(&self, k: &str) -> Option<String> {
        self.vals.get(k).and_then(|x| x.last().cloned())
    }

    fn all(&self, k: &str) -> Vec<String> {
        self.vals.get(k).cloned().unwrap_or_default()
    }

    fn b(&self, k: &str) -> bool {
        self.flags.contains(k)
    }

    fn num<T: std::str::FromStr>(&self, k: &str) -> Res<Option<T>> {
        match self.v(k) {
            None => Ok(None),
            Some(v) => v.parse::<T>().map(Some).map_err(|_| format!("{k}: {v:?} is not a number")),
        }
    }

    fn need(&self, k: &str) -> Res<String> {
        self.v(k).ok_or_else(|| format!("{k} is required"))
    }
}

fn cfg_from(a: &Args) -> Res<Cfg> {
    let mut c = Cfg::load(&Over { repo: a.v("--repo"), root: a.v("--root"), trunk: a.v("--trunk") })?;
    c.given_gates.extend(a.all("--gate-cmd"));
    if let Some(n) = a.num::<u32>("--max-tries")? {
        c.max_tries = n;
    }
    if let Some(n) = a.num::<f64>("--retry-base")? {
        c.retry_base_s = n;
    }
    if let Some(n) = a.num::<usize>("--batch")? {
        c.batch = n;
    }
    Ok(c)
}

/// Print one JSON document. Exit 1 when it is an object with ok=false.
fn out(v: &Value) -> i32 {
    println!("{v}");
    if v.get("ok").and_then(|x| x.as_bool()) == Some(false) {
        1
    } else {
        0
    }
}

fn cmd_wt(argv: &[String]) -> Res<i32> {
    let sub = argv.first().map(|x| x.as_str()).unwrap_or("");
    let rest = if argv.is_empty() { argv } else { &argv[1..] };
    match sub {
        "create" => {
            let a = Args::parse(rest, &["--session", "--base", "--pid", "--claude-session-id"], &["--full", "--no-links"])?;
            let c = cfg_from(&a)?;
            let res = wt::create(
                &c,
                &a.need("--session")?,
                a.v("--base").as_deref(),
                a.b("--full"),
                a.num::<u32>("--pid")?,
                a.v("--claude-session-id").as_deref(),
                !a.b("--no-links"),
            )?;
            Ok(out(&res))
        }
        "remove" => {
            let a = Args::parse(rest, &["--session", "--path"], &["--force", "--force-branch"])?;
            let c = cfg_from(&a)?;
            let res = wt::remove(&c, a.v("--session").as_deref(), a.v("--path").as_deref(), a.b("--force"), a.b("--force-branch"))?;
            Ok(out(&res))
        }
        "list" => {
            let a = Args::parse(rest, &[], &[])?;
            let c = cfg_from(&a)?;
            Ok(out(&Value::Array(wt::list_wt(&c)?)))
        }
        "sweep" => {
            let a = Args::parse(rest, &["--idle-hours"], &["--dry-run", "--submit-unlanded"])?;
            let c = cfg_from(&a)?;
            let res = wt::sweep(&c, a.b("--dry-run"), a.num::<f64>("--idle-hours")?.unwrap_or(24.0), a.b("--submit-unlanded"))?;
            Ok(out(&res))
        }
        "sync" => {
            let a = Args::parse(rest, &["--path"], &[])?;
            let c = cfg_from(&a)?;
            let path = a.v("--path").unwrap_or_else(|| ".".to_string());
            Ok(out(&wt::sync(&c, &path)))
        }
        "find" => {
            let a = Args::parse(rest, &["--limit"], &[])?;
            let c = cfg_from(&a)?;
            let q = a.pos.join(" ");
            Ok(out(&Value::Array(keep::find(&c, &q, a.num::<usize>("--limit")?.unwrap_or(20)))))
        }
        "spare" => {
            let a = Args::parse(rest, &["--after"], &[])?;
            let after = a.num::<f64>("--after")?.unwrap_or(0.0);
            let c = cfg_from(&a)?;
            match a.pos.first().map(|x| x.as_str()) {
                Some("take") => Ok(out(&spare::take(&c)?)),
                Some("fill") => {
                    sleep(after.min(86400.0));
                    Ok(out(&spare::fill(&c)?))
                }
                _ => Err("usage: onelane wt spare take|fill [--after <seconds>]".to_string()),
            }
        }
        _ => Err("usage: onelane wt create|remove|list|sweep|sync|spare|find".to_string()),
    }
}

fn cmd_lander(argv: &[String]) -> Res<i32> {
    let sub = argv.first().map(|x| x.as_str()).unwrap_or("");
    let rest = if argv.is_empty() { argv } else { &argv[1..] };
    let a = Args::parse(rest, &["--session", "--ref", "--timeout"], &["--wait", "--once"])?;
    let c = cfg_from(&a)?;
    let l = Lander::new(&c);
    match sub {
        "submit" => {
            let res = l.submit(&a.need("--session")?, a.v("--ref").as_deref(), None, a.b("--wait"), a.num::<f64>("--timeout")?.unwrap_or(300.0), 3.0);
            println!("{res}");
            Ok(if res["state"].as_str() == Some("bounced") { 1 } else { 0 })
        }
        "status" => {
            let sid = sanitize_sid(&a.need("--session")?)?;
            let rows: Vec<Value> = l
                .entries(Some(&sid))
                .iter()
                .map(|e| {
                    let mut p = Lander::public(e);
                    p["t_submit"] = e.get("t_submit").cloned().unwrap_or(Value::Null);
                    p["t_end"] = e.get("t_end").cloned().unwrap_or(Value::Null);
                    p
                })
                .collect();
            Ok(out(&Value::Array(rows)))
        }
        // A given gate belongs to a submission. Ignoring one here would land work its caller meant to check.
        "run" if !a.all("--gate-cmd").is_empty() => {
            Err("lander run takes no --gate-cmd: give it with the submission, or put it in gate_cmds in .onelane.json".to_string())
        }
        "run" => Ok(l.run(a.b("--once"))),
        "stop" => {
            l.set_stopped(true);
            Ok(out(&json!({"ok": true, "stopped": true})))
        }
        "resume" => {
            l.set_stopped(false);
            Ok(out(&json!({"ok": true, "stopped": false})))
        }
        _ => Err("usage: onelane lander submit|status|run|stop|resume".to_string()),
    }
}

fn cmd_hook(argv: &[String]) -> i32 {
    let sub = argv.first().map(|x| x.as_str()).unwrap_or("");
    let arg = argv.get(1).map(|x| x.as_str()).unwrap_or("");
    match sub {
        "stop" => hook::stop(),
        "subagent-stop" => hook::subagent_stop(),
        "prompt" => hook::prompt(),
        "post-tool" => hook::post_tool(),
        "session-end" => hook::session_end(),
        // These two replace Claude Code's own worktree handling, so a failure must say so.
        "worktree-create" => hook::worktree_create(),
        "worktree-remove" => hook::worktree_remove(),
        "worker-submit" => hook::worker_submit(arg),
        "worker-remove" => hook::worker_remove(arg),
        _ => 0, // a hook never fails a session
    }
}

fn run(argv: &[String]) -> Res<i32> {
    let cmd = argv.first().map(|x| x.as_str()).unwrap_or("help");
    let rest = if argv.is_empty() { argv } else { &argv[1..] };
    match cmd {
        "version" | "--version" | "-V" => {
            println!("onelane {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "init" => {
            let a = Args::parse(rest, &[], &[])?;
            Ok(out(&wt::init(&cfg_from(&a)?)?))
        }
        "start" => Ok(start::start(rest)),
        "wt" => cmd_wt(rest),
        "lander" => cmd_lander(rest),
        "hook" => Ok(cmd_hook(rest)),
        _ => {
            print!("{HELP}");
            Ok(if cmd == "help" || cmd == "--help" || cmd == "-h" { 0 } else { 2 })
        }
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = match run(&argv) {
        Ok(c) => c,
        Err(e) => {
            println!("{}", json!({"ok": false, "reason": e}));
            1
        }
    };
    std::process::exit(code);
}
