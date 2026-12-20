//! Find a Claude Code session to resume, in the main checkout and in every session worktree.
//!
//! Claude Code files a transcript under a folder named after the directory the session started in,
//! so a fresh worktree's own resume list is empty. `onelane start -c` and `-r` look through all of
//! those folders, and then reopen the session in the directory its transcript belongs to.
//!
//! That directory is read from the transcript. It can't be worked out from the session id: after
//! /branch, after a compaction that carries a session over, or with a second session in one
//! worktree, the folder has another session's name. The session may also have started in a
//! subfolder of the worktree, and Claude Code finds it again only from that same subfolder.

use crate::config::Cfg;
use crate::keep::{claude_home, project_name};
use crate::util::*;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom, Write};

const SHOWN: usize = 20;
const HEAD_BYTES: u64 = 256 * 1024;
const TAIL_BYTES: u64 = 64 * 1024;

pub struct Found {
    pub id: String,
    /// The directory the session started in.
    pub cwd: String,
    /// The folder name of its session worktree. None for a session of the main checkout.
    pub worktree: Option<String>,
    pub mtime: f64,
    pub title: String,
}

struct Transcript {
    id: String,
    file: String,
    dir: String,
    mtime: f64,
}

fn fold(s: &str) -> String {
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

pub fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// Every transcript that may belong to this repository, newest first.
fn transcripts(c: &Cfg) -> Vec<Transcript> {
    let projects = pj(&claude_home(), "projects");
    let main = fold(&project_name(&c.main));
    let under_root = format!("{}-", fold(&project_name(&canon(&c.root))));
    let mut out = Vec::new();
    for dir in list_dir_names(&projects) {
        let d = fold(&dir);
        if d != main && !d.starts_with(&under_root) {
            continue;
        }
        let full = pj(&projects, &dir);
        for nm in list_dir_names(&full) {
            let id = match nm.strip_suffix(".jsonl") {
                Some(x) if is_uuid(x) => x.to_string(),
                _ => continue,
            };
            let file = pj(&full, &nm);
            if let Some(t) = mtime(&file) {
                out.push(Transcript { id, file, dir: dir.clone(), mtime: t });
            }
        }
    }
    out.sort_by(|a, b| b.mtime.partial_cmp(&a.mtime).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// The rows at the start and the end of a transcript. A transcript can be hundreds of megabytes.
fn ends(file: &str) -> (Vec<Value>, Vec<Value>) {
    let rows = |b: &[u8]| -> Vec<Value> { b.split(|x| *x == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect() };
    let mut f = match std::fs::File::open(file) {
        Ok(f) => f,
        Err(_) => return (Vec::new(), Vec::new()),
    };
    let mut head = Vec::new();
    let _ = (&f).take(HEAD_BYTES).read_to_end(&mut head);
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut tail = Vec::new();
    if len > HEAD_BYTES && f.seek(SeekFrom::Start(HEAD_BYTES.max(len.saturating_sub(TAIL_BYTES)))).is_ok() {
        let _ = f.take(TAIL_BYTES).read_to_end(&mut tail);
    }
    (rows(&head), rows(&tail))
}

/// The name the person gave the session, else the one Claude Code gave it, else the first prompt.
fn title(head: &[Value], tail: &[Value]) -> String {
    let last = |kind: &str, key: &str| -> Option<String> {
        head.iter().chain(tail).rev().filter(|r| r["type"] == kind).find_map(|r| r[key].as_str().filter(|t| !t.is_empty()).map(|t| t.to_string()))
    };
    let prompt = || {
        head.iter().filter(|r| r["type"] == "user" && r["isMeta"] != true).find_map(|r| {
            let m = &r["message"]["content"];
            let text = match m.as_array() {
                Some(a) => a.iter().filter_map(|x| x["text"].as_str()).collect::<Vec<_>>().join(" "),
                None => m.as_str().unwrap_or("").to_string(),
            };
            let t = text.trim();
            (!t.is_empty() && !t.starts_with('<')).then(|| t.to_string())
        })
    };
    let t = last("custom-title", "customTitle")
        .or_else(|| last("ai-title", "aiTitle"))
        .or_else(|| last("summary", "summary"))
        .or_else(prompt)
        .unwrap_or_else(|| "(no prompt)".to_string());
    // A title is shown in a terminal, so nothing in it may move the cursor.
    let plain: String = t.chars().map(|ch| if ch.is_control() { ' ' } else { ch }).collect();
    head_chars(&plain.split_whitespace().collect::<Vec<_>>().join(" "), 90)
}

/// None when the transcript belongs to some other folder whose name only looks like ours.
fn open(c: &Cfg, t: &Transcript) -> Option<Found> {
    let (head, tail) = ends(&t.file);
    let root = canon(&c.root);
    let is_main = fold(&t.dir) == fold(&project_name(&c.main));
    let started = head.iter().filter_map(|r| r["cwd"].as_str()).map(norm).find(|p| fold(&project_name(p)) == fold(&t.dir));
    let mut f = Found { id: t.id.clone(), cwd: c.main.clone(), worktree: None, mtime: t.mtime, title: title(&head, &tail) };
    if is_main {
        return Some(f);
    }
    // Without a directory in the transcript, only a folder that is there counts. The name alone can't
    // tell `<root>/x` from `<root>-x`.
    f.cwd = started.or_else(|| Some(pj(&root, &t.dir[project_name(&root).len() + 1..])).filter(|p| std::path::Path::new(p).is_dir()))?;
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let inside = f.cwd.get(..root.len()).filter(|p| fold(p) == fold(&root)).and_then(|_| f.cwd[root.len()..].strip_prefix(sep))?;
    f.worktree = Some(inside.split(sep).next()?.to_string());
    Some(f)
}

/// The most recent session.
pub fn latest(c: &Cfg) -> Res<Found> {
    transcripts(c).iter().find_map(|t| open(c, t)).ok_or_else(|| "there is no session to continue in this repository".to_string())
}

/// The session `want` names: its id, the start of its id, or words from its title.
pub fn locate(c: &Cfg, want: &str) -> Res<Found> {
    let all = transcripts(c);
    if is_uuid(want) {
        return all
            .iter()
            .filter(|t| t.id.eq_ignore_ascii_case(want))
            .find_map(|t| open(c, t))
            .ok_or_else(|| format!("no session {want} in the main checkout or in any session worktree"));
    }
    let w = want.to_lowercase();
    let mut hits: Vec<Found> =
        all.iter().filter_map(|t| open(c, t)).filter(|f| f.id.starts_with(&w) || f.title.to_lowercase().contains(&w)).collect();
    match hits.len() {
        0 => Err(format!("no session matches {want:?}")),
        1 => Ok(hits.remove(0)),
        _ => choose(hits),
    }
}

/// Show the newest sessions and ask for one.
pub fn pick(c: &Cfg) -> Res<Found> {
    let shown: Vec<Found> = transcripts(c).iter().filter_map(|t| open(c, t)).take(SHOWN).collect();
    if shown.is_empty() {
        return Err("there is no session to resume in this repository".to_string());
    }
    choose(shown)
}

fn ago(t: f64) -> String {
    let s = (now() - t).max(0.0);
    if s < 3600.0 {
        format!("{}m ago", (s / 60.0) as u64)
    } else if s < 86400.0 {
        format!("{}h ago", (s / 3600.0) as u64)
    } else {
        format!("{}d ago", (s / 86400.0) as u64)
    }
}

/// The list and the question go to stderr, so stdout stays clean for `claude -p`.
fn choose(mut found: Vec<Found>) -> Res<Found> {
    found.truncate(SHOWN);
    for (i, f) in found.iter().enumerate() {
        eprintln!("{:>2}. {:>8}  {:<8}  {}", i + 1, ago(f.mtime), f.worktree.as_deref().unwrap_or("main"), f.title);
    }
    eprint!("Resume which? (number, Enter to cancel): ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    match line.trim().parse::<usize>() {
        Ok(n) if n >= 1 && n <= found.len() => Ok(found.swap_remove(n - 1)),
        _ => Err("cancelled".to_string()),
    }
}
