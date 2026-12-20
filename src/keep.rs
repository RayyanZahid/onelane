//! Nothing a session made is lost when its worktree is removed.
//!
//! `git status` calls a tree clean even when it holds gitignored files, so a clean,
//! landed worktree can still carry output the session wrote. Right before removal:
//!
//!   1. `keep_ignored` copies every ignored file that cannot be rebuilt into
//!      `<kept root>/<sid>/` with a manifest. Rebuildable trees and anything that looks
//!      like a credential are skipped. A failed copy stops the removal.
//!   2. `record` appends one line per session to `<git common dir>/onelane/made.jsonl`:
//!      the session's first ask, every file it committed and where its kept files went.

use crate::config::Cfg;
use crate::util::*;
use serde_json::{json, Value};
use std::path::Path;

const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

// Trees anyone can rebuild, or that hold credentials. Matched against every path segment.
const SKIP_DIRS: [&str; 17] = [
    ".git", ".venv", "venv", "node_modules", "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache",
    "dist", "target", ".next", ".turbo", ".cache", "sessions", "tokens", "worktrees", ".playwright-mcp",
];

/// A folder never worth keeping. Browser profiles hold cookies and logins, so a
/// `_pw_userdata*` profile is skipped whatever its suffix.
fn skip_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name) || name.starts_with("_pw_userdata")
}

fn skip_file(name: &str) -> bool {
    let n = name.to_lowercase();
    n == ".env"
        || n.starts_with(".env.")
        || (n.starts_with("client_secret_") && n.ends_with(".json"))
        || n.ends_with(".pyc")
        || n.ends_with(".tsbuildinfo")
        || n.contains("secret")
}

fn skipped(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    let (last, dirs) = match parts.split_last() {
        Some(x) => x,
        None => return true,
    };
    if dirs.iter().any(|p| skip_dir(p)) {
        return true;
    }
    skip_file(last)
}

fn is_link(path: &str) -> bool {
    crate::wt::is_link(path)
}

pub fn kept_root(wt_root: &str) -> String {
    if let Some(e) = envs("ONELANE_KEPT") {
        return norm(&e);
    }
    let r = norm(wt_root);
    pj(&pj(&parent(&r), "_kept"), &basename(&r))
}

fn walk_files(top: &str, base: &str, out: &mut Vec<String>) {
    let rd = match std::fs::read_dir(top) {
        Ok(x) => x,
        Err(_) => return,
    };
    for ent in rd.flatten() {
        let full = ent.path().to_string_lossy().into_owned();
        let name = ent.file_name().to_string_lossy().into_owned();
        if is_link(&full) {
            continue; // links point at shared state in the main checkout
        }
        let is_dir = ent.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            if !skip_dir(&name) {
                walk_files(&full, base, out);
            }
        } else if let Ok(rel) = Path::new(&full).strip_prefix(base) {
            let r = rel.to_string_lossy().replace('\\', "/");
            if !skipped(&r) {
                out.push(r);
            }
        }
    }
}

/// Every ignored file under the worktree that is worth keeping, as repo-relative '/' paths.
pub fn ignored_files(path: &str) -> Res<Vec<String>> {
    let p = git_in(path, &["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"]);
    if !p.ok() {
        return Err(format!("git ls-files failed: {}", p.err()));
    }
    let mut out: Vec<String> = Vec::new();
    for ent in p.raw().split('\0').filter(|x| !x.is_empty()) {
        let rel = ent.trim_end_matches('/');
        let full = pj(path, rel);
        if is_link(&full) {
            continue;
        }
        if ent.ends_with('/') {
            if skipped(&format!("{rel}/x")) {
                continue;
            }
            walk_files(&full, path, &mut out);
        } else if Path::new(&full).is_file() && !skipped(rel) {
            out.push(rel.to_string());
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// Where the kept files of a worktree go: the folder under `kept_root`, and the worktree root it belongs
/// to. A worktree inside a session's goes under the session's name. A folder beside it would be inside
/// the session's worktree, and be deleted with that.
pub fn place(c: &Cfg, path: &str, sid: &str) -> (String, String) {
    let root = canon(&c.root);
    let rel = Path::new(&canon(path)).strip_prefix(&root).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
    if rel.contains(['/', '\\']) { (rel, root) } else { (sid.to_string(), parent(path)) }
}

/// Copy the keepable ignored files of the worktree, and of the worktrees `inner` inside it, to
/// `<kept root>/<name>/`. Errors on a copy failure, so the caller can refuse to delete.
pub fn keep_ignored(path: &str, inner: &[&str], sid: &str, name: &str, wt_root: &str) -> Res<Value> {
    let mut files = ignored_files(path)?;
    for p in inner.iter().filter(|p| Path::new(p).is_dir()) {
        // Counted, because git can spell the same parent folder another way.
        let below: Vec<String> = Path::new(p).components().skip(Path::new(path).components().count())
            .map(|x| x.as_os_str().to_string_lossy().into_owned()).collect();
        let at = below.join("/");
        files.extend(ignored_files(p)?.into_iter().map(|f| format!("{at}/{f}")));
    }
    if files.is_empty() {
        return Ok(json!({"kept": 0, "dir": null, "bytes": 0, "files": [], "skipped_large": []}));
    }
    let dest = pj(&kept_root(wt_root), name);
    let mut total: u64 = 0;
    let mut kept: Vec<Value> = Vec::new();
    let mut large: Vec<Value> = Vec::new();
    for rel in &files {
        let src = pj(path, rel);
        let size = match std::fs::metadata(&src) {
            Ok(m) => m.len(),
            Err(_) => continue,
        };
        if size > MAX_FILE_BYTES || total + size > MAX_TOTAL_BYTES {
            large.push(json!({"path": rel, "bytes": size}));
            continue;
        }
        let dst = pj(&dest, rel);
        std::fs::create_dir_all(parent(&dst)).map_err(|e| format!("mkdir for {rel}: {e}"))?;
        std::fs::copy(&src, &dst).map_err(|e| format!("copy {rel}: {e}"))?;
        total += size;
        kept.push(json!({"path": rel, "bytes": size}));
    }
    if !kept.is_empty() || !large.is_empty() {
        std::fs::create_dir_all(&dest).map_err(es)?;
        let man = json!({"sid": sid, "from": path, "kept_at": now(), "files": kept, "too_large": large});
        write_json_atomic(&pj(&dest, "_manifest.json"), &man)?;
    }
    let dir = if kept.is_empty() { Value::Null } else { json!(dest) };
    Ok(json!({"kept": kept.len(), "dir": dir, "bytes": total, "files": kept, "skipped_large": large}))
}

/// Delete kept folders older than `days`.
pub fn prune_kept(wt_root: &str, days: f64) -> Vec<String> {
    let root = kept_root(wt_root);
    let cutoff = now() - days * 86400.0;
    let mut gone = Vec::new();
    for nm in list_dir_names(&root) {
        let d = pj(&root, &nm);
        if !Path::new(&d).is_dir() || is_link(&d) {
            continue;
        }
        let ts = read_json(&pj(&d, "_manifest.json"))
            .and_then(|m| m.get("kept_at").and_then(|v| v.as_f64()))
            .or_else(|| mtime(&d))
            .unwrap_or_else(now);
        if ts < cutoff {
            let _ = std::fs::remove_dir_all(&d);
            gone.push(nm);
        }
    }
    gone
}

// ------------------------------------------------------------------ the record

pub fn ledger_path(c: &Cfg) -> String {
    pj(&c.state_dir(), "made.jsonl")
}

/// Claude Code's own folder: $CLAUDE_CONFIG_DIR when set, else ~/.claude.
pub fn claude_home() -> String {
    envs("CLAUDE_CONFIG_DIR").unwrap_or_else(|| pj(&home(), ".claude"))
}

/// Where Claude Code files the transcripts of a session started in `path`.
pub fn transcript_dir(path: &str) -> String {
    pj(&pj(&claude_home(), "projects"), &project_name(&norm(path)))
}

/// Claude Code turns every character that is not a letter or a digit into '-'.
/// "C:\Docs\Sandbox VR" is filed as "C--Docs-Sandbox-VR".
pub fn project_name(path: &str) -> String {
    path.chars().map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' }).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn project_names_match_claude_code() {
        assert_eq!(super::project_name(r"C:\Users\me\Documents\Sandbox VR"), "C--Users-me-Documents-Sandbox-VR");
        assert_eq!(super::project_name(r"C:\onelane-test\wt\70cfa541"), "C--onelane-test-wt-70cfa541");
        assert_eq!(super::project_name("/home/me/wt/my.app_v2/abcd1234"), "-home-me-wt-my-app-v2-abcd1234");
    }
}

/// The session's first real prompt, read from its Claude Code transcript (best effort).
pub fn first_ask(path: &str) -> Option<String> {
    let tdir = transcript_dir(path);
    let mut files: Vec<(f64, String)> = list_dir_names(&tdir)
        .into_iter()
        .filter(|n| n.ends_with(".jsonl"))
        .map(|n| pj(&tdir, &n))
        .map(|p| (mtime(&p).unwrap_or(0.0), p))
        .collect();
    files.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    for (_, fp) in files {
        let text = match std::fs::read_to_string(&fp) {
            Ok(t) => t,
            Err(_) => continue,
        };
        for line in text.lines() {
            let d: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let m = &d["message"];
            if m["role"].as_str() == Some("user") {
                if let Some(content) = m["content"].as_str() {
                    let t = content.trim();
                    if !t.is_empty() && !t.starts_with('<') && !t.starts_with("Stop hook") {
                        return Some(head_chars(t, 400));
                    }
                }
            }
        }
    }
    None
}

/// Files touched by this session's commits, found by its per-worktree author address.
pub fn committed_files(c: &Cfg, sid: &str) -> Vec<String> {
    let author = format!("--author=<{}>", c.email(sid));
    let p = git_in(&c.main, &["-c", "core.quotepath=false", "log", &c.trunk, "--fixed-strings", &author, "--name-only", "--format="]);
    if !p.ok() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for ln in p.raw().lines() {
        let ln = ln.trim();
        if !ln.is_empty() && !out.iter().any(|x| x == ln) {
            out.push(ln.to_string());
            if out.len() >= 500 {
                break;
            }
        }
    }
    out
}

pub fn record(c: &Cfg, sid: &str, path: &str, branch: Option<&str>, kept: Option<&Value>, claude_sid: Option<&str>) -> Res<Value> {
    let kept_paths: Vec<Value> = kept
        .and_then(|k| k.get("files"))
        .and_then(|f| f.as_array())
        .map(|a| a.iter().filter_map(|x| x.get("path").cloned()).collect())
        .unwrap_or_default();
    let row = json!({
        "sid": sid, "ts": now(), "path": path, "branch": branch, "claude_session_id": claude_sid,
        "first_ask": first_ask(path), "files": committed_files(c, sid),
        "kept_dir": kept.and_then(|k| k.get("dir")).cloned().unwrap_or(Value::Null), "kept": kept_paths,
    });
    append_line(&ledger_path(c), &row.to_string());
    Ok(row)
}

fn spaced(s: &str) -> String {
    s.chars().map(|ch| if ch == '-' || ch == '_' || ch == '/' || ch == '.' { ' ' } else { ch }).collect()
}

/// Sessions whose first ask, committed files or kept files contain every word of the query.
/// Each hit lists live paths: the file in the main checkout, else its kept copy.
pub fn find(c: &Cfg, query: &str, limit: usize) -> Vec<Value> {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
    let text = std::fs::read_to_string(ledger_path(c)).unwrap_or_default();
    let rows: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let list = |row: &Value, k: &str| -> Vec<String> {
        row[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default()
    };
    let mut hits = Vec::new();
    for row in rows.iter().rev() {
        let files = list(row, "files");
        let kept = list(row, "kept");
        let ask = row["first_ask"].as_str().unwrap_or("").to_string();
        let hay = format!("{} {} {}", ask, files.join(" "), kept.join(" ")).to_lowercase();
        let hay_norm = spaced(&hay);
        if !words.iter().all(|w| hay.contains(w) || hay_norm.contains(w)) {
            continue;
        }
        let matches = |file: &str| -> bool {
            let low = file.to_lowercase();
            let sp = spaced(&low);
            words.iter().any(|w| low.contains(w) || sp.contains(w))
        };
        let mut live = Vec::new();
        for file in files.iter().filter(|x| matches(x)) {
            let fp = norm(&pj(&c.main, file));
            let place = if Path::new(&fp).exists() { fp } else { format!("git show {}:{}", c.trunk, file) };
            live.push(json!({"file": file, "where": place}));
        }
        if let Some(kd) = row["kept_dir"].as_str() {
            for file in kept.iter().filter(|x| matches(x)) {
                live.push(json!({"file": file, "where": norm(&pj(kd, file))}));
            }
        }
        live.truncate(20);
        hits.push(json!({
            "sid": row["sid"], "ts": row["ts"], "first_ask": head_chars(&ask, 160), "matches": live, "kept_dir": row["kept_dir"],
        }));
        if hits.len() >= limit {
            break;
        }
    }
    hits
}
