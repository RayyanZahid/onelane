//! One git worktree per Claude Code session.
//!
//! Hazards this encodes, each one measured on a busy repository:
//!   * `worktree add -b` from a remote-tracking base writes branch.<b>.remote/merge into
//!     the shared .git/config, and parallel creates tear it. We always pass --no-track.
//!   * identity and fsmonitor are set per worktree (`git config --worktree`), never in the
//!     shared config. We refuse when extensions.worktreeConfig is off.
//!   * `git worktree remove` follows directory junctions and empties the real target
//!     (node_modules, .venv). remove unlinks every junction and symlink first.
//!   * parallel fetches race on the shared remote-tracking ref. sync uses
//!     `fetch --refmap=` and FETCH_HEAD, which is per worktree.

use crate::config::Cfg;
use crate::events::{emit, Event};
use crate::keep;
use crate::lander::Lander;
use crate::rules::{self, Answer, Diff, Facts, Keep, Sweep};
use crate::util::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

const WALK_SKIP: [&str; 9] =
    [".git", ".venv", "venv", "node_modules", "__pycache__", ".pytest_cache", ".mypy_cache", "target", ".claude"];
const ACTIVE_HOURS: f64 = 6.0;
const REPORT_EVERY_S: f64 = 7.0 * 24.0 * 3600.0;

// ------------------------------------------------------------------ links

/// True for a symlink or a junction (any reparse point).
pub fn is_link(path: &str) -> bool {
    let m = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };
    if m.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return true; // FILE_ATTRIBUTE_REPARSE_POINT
        }
    }
    false
}

/// Every directory junction or symlink under `top`, without ever descending into one.
pub fn find_dir_links(top: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let mut stack = vec![top.to_string()];
    while let Some(dir) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(x) => x,
            Err(_) => continue,
        };
        for ent in rd.flatten() {
            let full = ent.path().to_string_lossy().into_owned();
            if is_link(&full) {
                if Path::new(&full).is_dir() || cfg!(windows) {
                    hits.push(full);
                }
                continue;
            }
            let is_dir = ent.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir && ent.file_name().to_string_lossy() != ".git" {
                stack.push(full);
            }
        }
    }
    hits
}

/// Remove the link itself, never its target's contents.
pub fn unlink_dir_link(path: &str) -> Res<()> {
    let r = if cfg!(windows) && Path::new(path).is_dir() { std::fs::remove_dir(path) } else { std::fs::remove_file(path) };
    if std::fs::symlink_metadata(path).is_ok() {
        // A dangling junction is not a directory to is_dir; try the other call before giving up.
        let _ = std::fs::remove_dir(path);
        let _ = std::fs::remove_file(path);
    }
    if std::fs::symlink_metadata(path).is_ok() {
        return Err(format!("could not unlink {path}: {:?}", r.err()));
    }
    Ok(())
}

#[cfg(windows)]
fn link_dir(src: &str, dst: &str) -> Res<()> {
    let dst_n = norm(dst);
    let src_n = norm(src);
    let o = std::process::Command::new("cmd").args(["/c", "mklink", "/J", dst_n.as_str(), src_n.as_str()]).output().map_err(es)?;
    if !o.status.success() {
        return Err(format!("mklink /J {dst}: {}", String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(())
}

#[cfg(not(windows))]
fn link_dir(src: &str, dst: &str) -> Res<()> {
    std::os::unix::fs::symlink(src, dst).map_err(es)
}

pub fn make_dir_link(src: &str, dst: &str) -> Res<()> {
    std::fs::create_dir_all(parent(dst)).map_err(es)?;
    link_dir(src, dst)
}

/// On Windows a delete follows a junction into its target, so look again for one made since the links
/// were listed. Elsewhere a delete never follows a link.
fn no_new_links(path: &str) -> Res<()> {
    if cfg!(windows) && !find_dir_links(path).is_empty() {
        return Err("a link appeared under the worktree; not deleting".to_string());
    }
    Ok(())
}

fn walk_node_modules(c: &Cfg, dir: &str, rel: &str, depth: usize, sparse: bool, out: &mut Vec<String>) {
    let rd = match std::fs::read_dir(dir) {
        Ok(x) => x,
        Err(_) => return,
    };
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        let full = ent.path().to_string_lossy().into_owned();
        if !ent.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let child_rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if name == "node_modules" {
            out.push(child_rel);
            continue;
        }
        // A folder that is linked whole brings its own node_modules along.
        if c.node_modules_skip.contains(&name) || c.dir_links.contains(&child_rel) {
            continue;
        }
        if WALK_SKIP.contains(&name.as_str()) || depth >= 6 || is_link(&full) {
            continue;
        }
        if sparse && rel.is_empty() && c.sparse_exclude.iter().any(|x| x == &name) {
            continue;
        }
        walk_node_modules(c, &full, &child_rel, depth + 1, sparse, out);
    }
}

/// Relative paths of the node_modules directories in the main checkout.
pub fn find_node_modules(c: &Cfg, sparse: bool) -> Vec<String> {
    let mut out = Vec::new();
    walk_node_modules(c, &c.main, "", 0, sparse, &mut out);
    out
}

// ------------------------------------------------------------------ metadata

pub struct Reg {
    pub path: String,
    pub branch: Option<String>,
    /// The commit the worktree is on, on a branch or not.
    pub head: Option<String>,
    /// By `git worktree lock`.
    pub locked: bool,
}

pub fn meta_dir(c: &Cfg) -> String {
    pj(&c.state_dir(), "worktrees")
}

/// Held around `git worktree add`, `remove` and `prune`. Git reads every worktree's admin
/// folder while it adds one, and a half-written folder from a parallel add makes it fail with
/// "failed to read .git/worktrees/<name>/commondir".
pub fn admin_lock(c: &Cfg) -> Res<Lock> {
    Lock::wait(&pj(&c.state_dir(), "worktree.lock"), 120.0)
        .ok_or_else(|| "another onelane process held the worktree lock for 2 minutes".to_string())
}

/// A worktree's own folder under `.git/worktrees`. None for the main checkout.
fn admin_dir(path: &str) -> Option<String> {
    let text = std::fs::read_to_string(pj(path, ".git")).ok()?;
    let dir = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim().to_string();
    Some(if Path::new(&dir).is_absolute() { dir } else { pj(path, &dir) })
}

/// The worktree's HEAD.lock, which git takes to move HEAD. While onelane holds it, a commit or a
/// checkout there fails with an error instead of being deleted a moment later.
struct HeadLock {
    path: String,
    text: String,
}

impl HeadLock {
    /// None when git holds it. The caller has the admin lock, so two removals never clear at once.
    fn take(dir: &str) -> Option<HeadLock> {
        let path = pj(dir, "HEAD.lock");
        let text = format!("onelane {} {}\n", std::process::id(), now_ns());
        // Linked into place with its text in it, so a lock left by a crash always says whose it is.
        let tmp = pj(dir, &format!("onelane-head.{}", std::process::id()));
        std::fs::write(&tmp, &text).ok()?;
        if stale(&path) {
            let _ = std::fs::remove_file(&path);
        }
        let taken = std::fs::hard_link(&tmp, &path).is_ok();
        let _ = std::fs::remove_file(&tmp);
        Some(HeadLock { path, text }).filter(|_| taken)
    }
}

impl Drop for HeadLock {
    fn drop(&mut self) {
        if std::fs::read_to_string(&self.path).map_or(false, |t| t == self.text) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Was this HEAD.lock left by an onelane that is gone?
fn stale(path: &str) -> bool {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let owner = text.strip_prefix("onelane ").and_then(|r| r.split_whitespace().next()).and_then(|p| p.parse::<u32>().ok());
    rules::may_clear_lock(owner.is_some(), owner.map_or(true, pid_alive))
}

/// A removal that was killed leaves its HEAD.lock, and then nobody can commit in the worktree.
pub fn clear_stale_lock(c: &Cfg, path: &str) {
    let lock = match admin_dir(path) {
        Some(d) => pj(&d, "HEAD.lock"),
        None => return,
    };
    if stale(&lock) {
        let admin = admin_lock(c);
        if admin.is_ok() && stale(&lock) {
            let _ = std::fs::remove_file(&lock);
        }
    }
}

/// A temporary index file, gone again when this is dropped.
struct TempIndex(String);

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{}.lock", self.0));
    }
}

/// Is this worktree what an interrupted deletion left: an empty index, and no file that differs from
/// commit `head` except by being missing or cut to zero bytes? Its real index is only read.
fn half_deleted(c: &Cfg, path: &str, head: &str) -> bool {
    let listed = git_in(path, &["ls-files", "--stage", "-z"]);
    let index_empty = match (listed.ok(), listed.stdout.is_empty()) {
        (true, true) => Answer::Yes,
        (true, false) => Answer::No,
        _ => Answer::Unknown,
    };
    if index_empty != Answer::Yes {
        return rules::half_deleted(index_empty, false, &Vec::new());
    }
    let diffs = differences(c, path, head);
    rules::half_deleted(index_empty, diffs.is_some(), &diffs.unwrap_or_default())
}

/// Every difference between commit `head` and the files on disk, found through an index of its own.
/// None when git could not compare them all.
fn differences(c: &Cfg, path: &str, head: &str) -> Option<Vec<Diff>> {
    let tmp = TempIndex(pj(&c.state_dir(), &format!("compare.{}.{}", std::process::id(), now_ns())));
    let run = |args: &[&str]| {
        // Sparse settings would hide files, and the others would share or cache index data.
        let mut all = vec!["--no-optional-locks"];
        for off in ["core.sparseCheckout=false", "core.splitIndex=false", "core.untrackedCache=false", "core.fsmonitor=false"] {
            all.extend(["-c", off]);
        }
        all.extend_from_slice(args);
        git(&all, &G { cwd: Some(path), env: vec![("GIT_INDEX_FILE", tmp.0.clone())], ..Default::default() })
    };
    // Git only warns about a folder it can't read, and then its answer is not the whole one.
    let sure = |o: Out| Some(o).filter(|o| o.ok() && o.stderr.is_empty());
    sure(run(&["read-tree", head]))?;
    let staged = sure(run(&["ls-files", "--stage", "-z"]))?;
    let no_text = git(&["hash-object", "--stdin"], &G { cwd: Some(path), input: Some(b""), ..Default::default() });
    let no_text = Some(no_text).filter(|o| o.ok())?.text();
    // Each line is "<mode> <id> <stage>\t<path>".
    let staged = staged.raw();
    let empty: std::collections::HashSet<&str> = staged
        .split('\0')
        .filter_map(|l| l.split_once('\t'))
        .filter(|(info, _)| info.split(' ').nth(1) == Some(no_text.as_str()))
        .map(|(_, p)| p)
        .collect();
    let status = sure(run(&["status", "--porcelain=v1", "-z", "--untracked-files=all", "--ignore-submodules=none", "--no-renames"]))?.raw();
    let diffs = status.split('\0').filter(|l| !l.is_empty()).map(|l| {
        let (what, rel) = (l.get(..3).unwrap_or(""), l.get(3..).unwrap_or(""));
        let found = std::fs::symlink_metadata(pj(path, rel));
        match (what, found) {
            (" D ", Err(e)) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Diff::Missing,
            (" M ", Ok(m)) => Diff::Changed { size: Some(m.len()).filter(|_| m.is_file()), empty_in_head: empty.contains(rel) },
            _ => Diff::Other,
        }
    });
    Some(diffs.collect())
}

/// Registered worktrees, keyed by `ckey(path)`, from `git worktree list --porcelain`.
pub fn registered(repo: &str) -> Res<HashMap<String, Reg>> {
    let text = git_must(repo, &["worktree", "list", "--porcelain"])?;
    let mut out: HashMap<String, Reg> = HashMap::new();
    let mut cur: Option<String> = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            let k = ckey(p);
            out.insert(k.clone(), Reg { path: norm(p), branch: None, head: None, locked: false });
            cur = Some(k);
        } else if let Some(h) = line.strip_prefix("HEAD ") {
            if let Some(r) = cur.as_ref().and_then(|k| out.get_mut(k)) {
                // An unborn branch shows as zeros: there is no commit to lose.
                r.head = Some(h.trim().to_string()).filter(|x| x.bytes().any(|b| b != b'0'));
            }
        } else if line == "locked" || line.starts_with("locked ") {
            if let Some(r) = cur.as_ref().and_then(|k| out.get_mut(k)) {
                r.locked = true;
            }
        } else if let Some(b) = line.strip_prefix("branch ") {
            if let Some(r) = cur.as_ref().and_then(|k| out.get_mut(k)) {
                r.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            }
        }
    }
    Ok(out)
}

pub fn ext_on(repo: &str) -> bool {
    git_in(repo, &["config", "--get", "extensions.worktreeConfig"]).text().to_lowercase() == "true"
}

fn ensure_ext(c: &Cfg) -> Res<()> {
    if ext_on(&c.main) {
        return Ok(());
    }
    Err("extensions.worktreeConfig is off: run `onelane init` once in this repository. \
         onelane refuses to write a session identity into the shared git config."
        .to_string())
}

/// Turn on per-worktree config. Run once per repository.
pub fn init(c: &Cfg) -> Res<Value> {
    c.check_identity()?;
    if !ext_on(&c.main) {
        git_must(&c.main, &["config", "extensions.worktreeConfig", "true"])?;
    }
    std::fs::create_dir_all(c.state_dir()).map_err(es)?;
    // Pin trunk. c.trunk is already the pinned value unless a flag, ONELANE_TRUNK or
    // .onelane.json says otherwise, so running init again changes nothing by accident.
    if !git_in(&c.main, &["rev-parse", "--verify", "-q", &c.trunk_ref()]).ok() {
        return Err(format!("trunk branch {} does not exist; pass --trunk <branch>", c.trunk));
    }
    std::fs::write(pj(&c.state_dir(), "trunk"), format!("{}\n", c.trunk)).map_err(es)?;
    Ok(json!({"ok": true, "main": c.main, "trunk": c.trunk, "root": c.root, "state": c.state_dir(),
              "identity": c.email("<sid>")}))
}

// ------------------------------------------------------------------ create

/// Who commits in this worktree. Written per worktree, never into the shared config.
pub fn set_identity(c: &Cfg, path: &str, sid: &str) -> Res<()> {
    git_must(path, &["config", "--worktree", "user.email", &c.email(sid)])?;
    git_must(path, &["config", "--worktree", "user.name", &c.name(sid)])?;
    Ok(())
}

/// Note that a session opened the registered worktree at `path`.
fn reuse(c: &Cfg, sid: &str, path: &str, info: &Reg, pid: Option<u32>, claude_sid: Option<&str>, t0: f64) -> Res<Value> {
    clear_stale_lock(c, path);
    let mpath = pj(&meta_dir(c), &format!("{sid}.json"));
    let mut meta = read_json(&mpath).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    let b = info.branch.clone().unwrap_or_else(|| format!("s/{sid}"));
    meta["sid"] = json!(sid);
    meta["path"] = json!(path);
    meta["branch"] = json!(b);
    meta["last_open"] = json!(now());
    if let Some(p) = pid {
        meta["pid"] = json!(p);
    }
    if let Some(x) = claude_sid {
        meta["claude_session_id"] = json!(x);
    }
    write_json_atomic(&mpath, &meta)?;
    opened(c, sid, &b, t0, json!({"reused": true}));
    Ok(json!({"ok": true, "reused": true, "sid": sid, "path": path, "branch": b, "sparse": meta["sparse"], "port": meta["port"]}))
}

fn opened(c: &Cfg, sid: &str, branch: &str, t0: f64, extra: Value) {
    emit(c, Event { verb: "git.worktree_open", ok: true, elapsed_s: now() - t0, session: sid, subject: branch, files: None, error_kind: None, extra });
}

/// Open the worktree folder `name` under the root for a session that goes on there. Its name need
/// not match the session's id. A worktree that was removed is made again under the same name.
pub fn reopen(c: &Cfg, name: &str, pid: Option<u32>, claude_sid: &str) -> Res<Value> {
    ensure_ext(c)?;
    let path = pj(&canon(&c.root), name);
    if let Some(info) = registered(&c.main)?.get(&ckey(&path)) {
        return reuse(c, name, &path, info, pid, Some(claude_sid), now());
    }
    if sid8(name)? != name {
        return Err(format!("{path}, where this session started, is gone"));
    }
    create(c, name, None, false, pid, Some(claude_sid), true)
}

pub fn create(c: &Cfg, session: &str, base: Option<&str>, full: bool, pid: Option<u32>, claude_sid: Option<&str>, links: bool) -> Res<Value> {
    let t0 = now();
    ensure_ext(c)?;
    c.check_identity()?;
    let sid = sid8(session)?;
    std::fs::create_dir_all(&c.root).map_err(|e| format!("cannot create the worktree root {}: {e}", c.root))?;
    let root = canon(&c.root);
    let path = pj(&root, &sid);
    let branch = format!("s/{sid}");
    let mpath = pj(&meta_dir(c), &format!("{sid}.json"));
    let reg = registered(&c.main)?;

    if let Some(info) = reg.get(&ckey(&path)) {
        return reuse(c, &sid, &path, info, pid, claude_sid, t0);
    }

    let occupied = std::fs::read_dir(&path).map(|mut d| d.next().is_some()).unwrap_or(false);
    if occupied {
        return Err(format!("{path} exists and is not a registered worktree"));
    }
    let base = base.unwrap_or(&c.trunk);
    let admin = admin_lock(c)?;
    if git_in(&c.main, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")]).ok() {
        git_must(&c.main, &["worktree", "add", "-q", "--no-checkout", &path, &branch])?;
    } else {
        // --no-track: never write branch.<b>.remote/merge into the shared .git/config.
        git_must(&c.main, &["worktree", "add", "-q", "--no-checkout", "--no-track", "-b", &branch, &path, base])?;
    }
    // Per-worktree config before anything reads the tree, so no fsmonitor daemon starts here.
    set_identity(c, &path, &sid)?;
    git_must(&path, &["config", "--worktree", "core.fsmonitor", "false"])?;
    git_must(&path, &["config", "--worktree", "core.longpaths", "true"])?;
    let port = if c.ports { alloc_port(c, &sid) } else { None };
    drop(admin);

    let sparse = !full && !c.sparse_exclude.is_empty();
    if sparse {
        let listed = git_must(&path, &["ls-tree", "-d", "--name-only", "HEAD"])?;
        let tops: Vec<&str> = listed.lines().filter(|d| !d.is_empty() && !c.sparse_exclude.iter().any(|x| x == d)).collect();
        git_must(&path, &["sparse-checkout", "init", "--cone"])?;
        if !tops.is_empty() {
            let mut a = vec!["sparse-checkout", "set", "--cone", "--"];
            a.extend(tops.iter().copied());
            git_must(&path, &a)?;
        }
    }
    git_must(&path, &["reset", "-q", "--hard", "HEAD"])?; // fill the index and the tree

    let made = if links { link_shared(c, &path, sparse)? } else { Vec::new() };
    let copied = if links { copy_in(c, &path) } else { Vec::new() };
    let meta = json!({"sid": sid, "path": path, "branch": branch, "base": base, "sparse": sparse, "pid": pid,
                      "claude_session_id": claude_sid, "created": now(), "links": made, "copied": copied, "port": port});
    write_json_atomic(&mpath, &meta)?;
    let setup = run_setup(c, &path, &sid, port);
    opened(c, &sid, &branch, t0, json!({"sparse": sparse, "links": made.len(), "reused": false}));
    let mut res = json!({"ok": true, "reused": false, "sid": sid, "path": path, "branch": branch, "sparse": sparse,
                         "links": made, "copied": copied, "port": port});
    if !setup.is_empty() {
        res["setup"] = json!(setup);
    }
    Ok(res)
}

/// Copy each file in `copy_files`, and each untracked file the main checkout's `.worktreeinclude`
/// matches, into the new worktree. A copy belongs to the session, so its edits stay there.
/// Returns the relative paths copied. A file already in the worktree is left alone.
pub fn copy_in(c: &Cfg, path: &str) -> Vec<String> {
    let mut rels: Vec<String> = c.copy_files.clone();
    let include = pj(&c.main, ".worktreeinclude");
    if Path::new(&include).is_file() {
        let from = format!("--exclude-from={include}");
        let o = git_in(&c.main, &["-c", "core.quotepath=false", "ls-files", "--others", "--ignored", &from, "-z"]);
        if o.ok() {
            rels.extend(o.raw().split('\0').filter(|r| !r.is_empty()).map(|r| r.to_string()));
        }
    }
    let mut done: Vec<String> = Vec::new();
    for rel in rels {
        if rel.split(['/', '\\']).any(|part| part == ".." || part == ".git") || Path::new(&rel).is_absolute() {
            continue;
        }
        let src = pj(&c.main, &rel);
        let dst = pj(path, &rel);
        if !Path::new(&src).is_file() || std::fs::symlink_metadata(&dst).is_ok() || done.contains(&rel) {
            continue;
        }
        // Never write through a link into the main checkout's .venv or node_modules.
        let mut cur = parent(&dst);
        let mut through_link = false;
        while cur.len() > path.len() {
            if is_link(&cur) {
                through_link = true;
                break;
            }
            cur = parent(&cur);
        }
        if through_link {
            continue;
        }
        if std::fs::create_dir_all(parent(&dst)).is_ok() && std::fs::copy(&src, &dst).is_ok() {
            done.push(rel);
        }
    }
    done
}

/// Run each `setup` command in the new worktree. A failure is reported, never fatal: the
/// worktree is already usable, and the session can rerun the step itself.
pub fn run_setup(c: &Cfg, path: &str, sid: &str, port: Option<u32>) -> Vec<Value> {
    let mut out = Vec::new();
    for cmd in &c.setup {
        let env = [
            ("ONELANE_SESSION_WT", path.to_string()),
            ("ONELANE_SESSION_ID", sid.to_string()),
            ("ONELANE_MAIN", c.main.clone()),
            ("ONELANE_PORT", port.map(|p| p.to_string()).unwrap_or_default()),
        ];
        let (code, text) = shell(cmd, &env, path, 600.0);
        out.push(json!({"cmd": cmd, "exit": code, "output": tail_chars(&text, 1000)}));
        if code != 0 {
            break;
        }
    }
    out
}

const PORTS_PER_SESSION: u32 = 10;

/// Give the session its own block of ten ports, starting at the returned one. Call with the
/// admin lock held. A block whose session no longer has a worktree is reused.
fn alloc_port(c: &Cfg, sid: &str) -> Option<u32> {
    let reg_path = pj(&c.state_dir(), "ports.json");
    let mut reg = read_json(&reg_path).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    let md = meta_dir(c);
    let map = reg.as_object_mut()?;
    map.retain(|k, _| k.as_str() == sid || Path::new(&pj(&md, &format!("{k}.json"))).is_file() || Path::new(&pj(&canon(&c.root), k)).is_dir());
    if let Some(p) = map.get(sid).and_then(|v| v.as_u64()) {
        return Some(p as u32);
    }
    let used: Vec<u64> = map.values().filter_map(|v| v.as_u64()).collect();
    let mut port = c.port_base;
    while used.contains(&(port as u64)) {
        port += PORTS_PER_SESSION;
    }
    map.insert(sid.to_string(), json!(port));
    write_json_atomic(&reg_path, &reg).ok()?;
    Some(port)
}

fn free_port(c: &Cfg, sid: &str) {
    let reg_path = pj(&c.state_dir(), "ports.json");
    if let Some(mut reg) = read_json(&reg_path) {
        if let Some(map) = reg.as_object_mut() {
            if map.remove(sid).is_some() {
                let _ = write_json_atomic(&reg_path, &reg);
            }
        }
    }
}

/// Link the main checkout's dependency folders and shared files into a new worktree at `path`.
/// Returns the relative paths it linked. Remove the worktree with `find_dir_links` and
/// `unlink_dir_link` first, because a recursive delete follows a junction into its target.
pub fn link_shared(c: &Cfg, path: &str, sparse: bool) -> Res<Vec<String>> {
    let mut made: Vec<String> = Vec::new();
    let mut rels: Vec<String> = c.dir_links.clone();
    if c.link_node_modules {
        rels.extend(find_node_modules(c, sparse));
    }
    for rel in rels {
        let src = pj(&c.main, &rel);
        let dst = pj(path, &rel);
        let dst_parent_ok = Path::new(&parent(&dst)).is_dir();
        if !Path::new(&src).is_dir() || std::fs::symlink_metadata(&dst).is_ok() || !dst_parent_ok {
            continue;
        }
        make_dir_link(&src, &dst)?;
        made.push(rel);
    }
    for rel in &c.file_links {
        let src = pj(&c.main, rel);
        let dst = pj(path, rel);
        // A hard link fails across volumes. The session then reads the file from $ONELANE_MAIN.
        if Path::new(&src).is_file() && std::fs::symlink_metadata(&dst).is_err() && std::fs::hard_link(&src, &dst).is_ok() {
            made.push(rel.clone());
        }
    }
    Ok(made)
}

// ------------------------------------------------------------------ status

/// Where the lander writes which trunk commits carry `commit`, one per line.
pub fn landed_record(c: &Cfg, commit: &str) -> String {
    pj(&pj(&c.state_dir(), "landed"), commit)
}

fn on_trunk(c: &Cfg, commit: &str) -> Answer {
    held_by(&c.main, commit, &c.trunk_ref())
}

/// Does the history of `of` hold `commit`?
pub fn held_by(main: &str, commit: &str, of: &str) -> Answer {
    match git_in(main, &["merge-base", "--is-ancestor", commit, of]).code {
        0 => Answer::Yes,
        1 => Answer::No,
        _ => Answer::Unknown,
    }
}

/// Is everything `commit` holds on trunk? Either trunk holds the commit itself, or the lander
/// replayed it and trunk holds the commit the lander wrote down. rules::landed decides.
pub fn landed_commit(c: &Cfg, commit: &str) -> Answer {
    let id = git_in(&c.main, &["rev-parse", "--verify", "-q", &format!("{commit}^{{commit}}")]);
    if !id.ok() {
        return Answer::Unknown;
    }
    let id = id.text();
    rules::landed(on_trunk(c, &id), recorded(c, &id))
}

/// Does trunk hold a commit that the lander wrote down for `id`, a full commit id?
pub fn recorded(c: &Cfg, id: &str) -> Answer {
    let text = match std::fs::read_to_string(landed_record(c, id)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Answer::No,
        Err(_) => return Answer::Unknown,
    };
    let mut answer = Answer::No;
    // The lander writes a line before it moves trunk, so a line alone proves nothing.
    for l in text.lines().map(|l| l.trim()).filter(|l| !l.is_empty()) {
        match on_trunk(c, l) {
            Answer::Yes => return Answer::Yes,
            // git drops a candidate that never landed, and then exits 1 here. Trunk can't hold it.
            Answer::Unknown if git_in(&c.main, &["cat-file", "-e", l]).code != 1 => answer = Answer::Unknown,
            _ => {}
        }
    }
    answer
}

fn branch_exists(c: &Cfg, branch: &str) -> bool {
    // Only exit 1 says the ref is absent. Any other failure is treated as present and then unknown.
    git_in(&c.main, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")]).code != 1
}

/// Delete a branch whose commits have landed, or that a person gave up. Err says why it stays.
fn delete_branch(c: &Cfg, branch: &str, forced: bool) -> Res<()> {
    delete_branch_if(&c.main, branch, forced, |at| landed_commit(c, at), &c.trunk)
}

/// Delete a branch when `safe` says yes to the commit it points at: `trunk` holds it. git is given
/// that commit, so one that reaches the branch after the check keeps it.
///
/// `git branch -D` is not used. It names no commit, and it replaces `.git/config` every time. On
/// Windows any other git that reads the file at that moment fails with "Permission denied".
pub fn delete_branch_if(main: &str, branch: &str, forced: bool, safe: impl Fn(&str) -> Answer, trunk: &str) -> Res<()> {
    let name = format!("refs/heads/{branch}");
    let at = git_must(main, &["rev-parse", "--verify", "-q", &name])?;
    // `git branch -D` looks for this itself, and `git update-ref` does not.
    let used = registered(main)?.values().any(|r| r.branch.as_deref() == Some(branch));
    if !rules::may_delete_branch(safe(&at), used, forced) {
        return Err(if used {
            format!("{branch} is checked out in another worktree")
        } else {
            format!("{branch} is not contained in {trunk} (unlanded work kept)")
        });
    }
    git_must(main, &["update-ref", "--no-deref", "-d", &name, &at])?;
    // The branch's settings go too. Removing them replaces the file, so only when there are any.
    let mine = format!("branch.{branch}.");
    if git_in(main, &["config", "--local", "--name-only", "--list"]).raw().lines().any(|l| l.starts_with(&mine)) {
        let _ = git_in(main, &["config", "--local", "--remove-section", &format!("branch.{branch}")]);
    }
    Ok(())
}

/// Everything the rules need to know about one worktree.
pub fn facts(c: &Cfg, path: &str, head: Option<&str>, branch: &str, locked: bool) -> Facts {
    let exists = Path::new(path).is_dir();
    let head_landed = head.map_or(Answer::Unknown, |h| landed_commit(c, h));
    let branch = if branch_exists(c, branch) { Some(landed_commit(c, &format!("refs/heads/{branch}"))) } else { None };
    // Last, because an edit made after this is not seen.
    let mut clean = Answer::Unknown;
    if exists {
        let p = git_in(path, &["--no-optional-locks", "status", "--porcelain", "--ignore-submodules"]);
        if p.ok() {
            clean = if p.text().is_empty() { Answer::Yes } else { Answer::No };
        }
    }
    Facts {
        locked,
        exists,
        clean,
        head_known: head.is_some(),
        head: head_landed,
        branch,
    }
}

/// `facts`, as the sweep sees them. Only the sweep may call a half-deleted worktree clean, because it
/// has made sure that the session is closed.
fn facts_for(c: &Cfg, path: &str, head: Option<&str>, branch: &str, locked: bool, by_sweep: bool) -> Facts {
    let f = facts(c, path, head, branch, locked);
    if by_sweep { settle(c, path, head, f) } else { f }
}

fn settle(c: &Cfg, path: &str, head: Option<&str>, f: Facts) -> Facts {
    // The comparison reads every file, so it runs only when nothing else keeps the worktree.
    let only_dirty = rules::keep_reason(f) == Some(Keep::Dirty) && rules::keep_reason(rules::sweep_facts(f, true)).is_none();
    let half = only_dirty && head.map_or(false, |h| half_deleted(c, path, h));
    rules::sweep_facts(f, half)
}

fn keep_text(c: &Cfg, k: Keep, branch: &str, head: Option<&str>) -> String {
    let at = head_chars(head.unwrap_or("unknown"), 8);
    match k {
        Keep::Locked => "locked: `git worktree lock` asks for this worktree to be kept (`git worktree unlock` it first)".to_string(),
        Keep::InUse => "in use: a process is running in the worktree (end it, or --force)".to_string(),
        Keep::UseUnknown => "in use: could not tell whether a process is running in the worktree (--force removes it)".to_string(),
        Keep::HeadHeld => "busy: git holds HEAD.lock in this worktree (try again, or delete that file if no git command is running)".to_string(),
        Keep::Dirty => "dirty: uncommitted changes in the worktree (commit and submit, or --force)".to_string(),
        Keep::StatusUnreadable => "status unreadable: git status failed, so the worktree may hold uncommitted work (fix it, or --force)".to_string(),
        Keep::BranchUnlanded => format!("unlanded: {branch} is not contained in {} (submit it, or --force)", c.trunk),
        Keep::BranchUnknown => format!("unlanded: git could not say whether {branch} is contained in {} (fix it, or --force)", c.trunk),
        Keep::HeadUnlanded => format!("unlanded: the worktree is on commit {at}, which is not contained in {} (submit it, or --force)", c.trunk),
        Keep::HeadUnknown => format!("unlanded: git could not say whether commit {at} is contained in {} (fix it, or --force)", c.trunk),
    }
}

/// Registered worktrees whose folder is inside `path`, deepest first: (path, commit, branch, locked).
fn nested(reg: &HashMap<String, Reg>, path: &str) -> Vec<(String, Option<String>, Option<String>, bool)> {
    let sep = if cfg!(windows) { "\\" } else { "/" };
    let under = format!("{}{sep}", ckey(path));
    let mut v: Vec<_> = reg.iter().filter(|(k, _)| k.starts_with(&under)).map(|(_, r)| (r.path.clone(), r.head.clone(), r.branch.clone(), r.locked)).collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.0.len()));
    v
}

// ------------------------------------------------------------------ remove

/// Stop commits in the worktree, then look at it one last time. The caller holds the admin lock, and
/// deletes at once when there is no reason to keep it. Commits stay blocked while the result lives.
fn last_look(c: &Cfg, path: &str, branch: &str, in_use: Answer, force: bool, by_sweep: bool) -> Res<(Option<HeadLock>, Option<String>, String, Option<Keep>)> {
    let lock = admin_dir(path).and_then(|d| HeadLock::take(&d));
    let info = registered(&c.main)?.remove(&ckey(path));
    let locked = info.as_ref().map_or(false, |i| i.locked);
    let head = info.as_ref().and_then(|i| i.head.clone());
    let branch = info.and_then(|i| i.branch).unwrap_or(branch.to_string());
    let f = facts_for(c, path, head.as_deref(), &branch, locked, by_sweep);
    let held = lock.is_some() || !f.exists; // nobody commits in a folder that is gone
    Ok((lock, head, branch, rules::last_word(f, in_use, held, force)))
}

pub fn remove(c: &Cfg, session: Option<&str>, path: Option<&str>, force: bool, force_branch: bool) -> Res<Value> {
    remove_as(c, session, path, force, force_branch, false)
}

fn remove_as(c: &Cfg, session: Option<&str>, path: Option<&str>, force: bool, force_branch: bool, by_sweep: bool) -> Res<Value> {
    let t0 = now();
    let sid = match (session, path) {
        (Some(x), _) => sid8(x)?,
        (None, Some(p)) => basename(&norm(p)),
        _ => return Err("remove needs --session or --path".to_string()),
    };
    let mpath = pj(&meta_dir(c), &format!("{sid}.json"));
    let meta = read_json(&mpath).unwrap_or_else(|| json!({}));
    let path = norm(
        &path
            .map(|p| p.to_string())
            .or_else(|| meta["path"].as_str().map(|p| p.to_string()))
            .unwrap_or_else(|| pj(&canon(&c.root), &sid)),
    );
    if ckey(&path) == ckey(&c.main) {
        return Err("refusing to remove the main checkout".to_string());
    }
    let reg = registered(&c.main)?;
    let info = reg.get(&ckey(&path));
    let branch = info
        .and_then(|i| i.branch.clone())
        .or_else(|| meta["branch"].as_str().map(|b| b.to_string()))
        .unwrap_or_else(|| format!("s/{sid}"));
    let head = info.and_then(|i| i.head.clone());
    let locked = info.map_or(false, |i| i.locked);
    let used = || if force { Answer::No } else { in_use(&path) };
    if let Some(k) = rules::removal(facts_for(c, &path, head.as_deref(), &branch, locked, by_sweep), used(), force) {
        return Ok(json!({"ok": false, "sid": sid, "path": path, "reason": keep_text(c, k, &branch, head.as_deref())}));
    }

    // Claude Code can put a subagent's worktree inside this one, at .claude/worktrees/<name>. Deleting
    // the folder deletes it too, so each one must pass the same test, and goes first.
    let inner = nested(&reg, &path);
    for (ipath, ihead, ibranch, ilocked) in &inner {
        let f = facts(c, ipath, ihead.as_deref(), ibranch.as_deref().unwrap_or(""), *ilocked);
        if let Some(k) = rules::removal(f, Answer::No, force) { // `used` looked in here too
            let why = keep_text(c, k, ibranch.as_deref().unwrap_or("its branch"), ihead.as_deref());
            return Ok(json!({"ok": false, "sid": sid, "path": path, "reason": format!("nested worktree {ipath}: {why}")}));
        }
    }
    // Keep what the session and its subagents made before anything is deleted.
    let is_dir = Path::new(&path).is_dir();
    let (kept_name, wt_root) = keep::place(c, &path, &sid);
    let mut kept: Option<Value> = None;
    let keeps = is_dir && envs("ONELANE_NO_KEEP").as_deref() != Some("1");
    if keeps {
        let inside: Vec<&str> = inner.iter().map(|x| x.0.as_str()).collect();
        match keep::keep_ignored(&path, &inside, &sid, &kept_name, &wt_root) {
            Ok(k) => kept = Some(k),
            Err(e) => {
                return Ok(json!({"ok": false, "sid": sid, "path": path, "reason": format!("keep failed, nothing deleted: {e}")}));
            }
        }
    }
    let mut nested_removed: Vec<String> = Vec::new();
    for (ipath, _, ibranch, _) in &inner {
        let links = find_dir_links(ipath);
        let admin = admin_lock(c)?;
        let (_held, ihead, b, keep) = last_look(c, ipath, ibranch.as_deref().unwrap_or(""), Answer::No, force, false)?;
        if let Some(k) = keep {
            let why = keep_text(c, k, &b, ihead.as_deref());
            return Ok(json!({"ok": false, "sid": sid, "path": path, "reason": format!("nested worktree {ipath}: {why}")}));
        }
        if let Some(h) = &ihead {
            if rules::needs_rescue(true, landed_commit(c, h)) {
                git_must(&c.main, &["update-ref", &format!("refs/rescue/{sid}-{}", head_chars(h, 8)), h])?;
            }
        }
        for link in links {
            unlink_dir_link(&link)?;
        }
        no_new_links(ipath)?;
        git_must(&c.main, &["worktree", "remove", "--force", ipath])?;
        drop(admin);
        if let Some(b) = ibranch {
            let _ = delete_branch(c, b, false);
        }
        nested_removed.push(ipath.clone());
    }

    let mut recorded = false;
    if keeps {
        // The record is a finding aid. Never block a removal on it.
        recorded = keep::record(c, &sid, &path, Some(&branch), kept.as_ref(), meta["claude_session_id"].as_str()).is_ok();
        let _ = keep::prune_kept(&wt_root, 30.0);
    }

    // The copy and the record can take a while. Look again, so an edit or a commit made meanwhile is seen.
    // Everything slow comes before that look, so an edit has little time to slip in after it.
    let links = if is_dir { find_dir_links(&path) } else { Vec::new() };
    let mut rescued: Option<String> = None;
    let busy = used();
    let admin = admin_lock(c)?;
    let (held, head, branch, keep) = last_look(c, &path, &branch, busy, force, by_sweep)?;
    if let Some(k) = keep {
        return Ok(json!({"ok": false, "sid": sid, "path": path, "reason": keep_text(c, k, &branch, head.as_deref())}));
    }
    if let Some(h) = &head {
        if rules::needs_rescue(true, landed_commit(c, h)) {
            let r = format!("refs/rescue/{sid}-{}", head_chars(h, 8));
            git_must(&c.main, &["update-ref", &r, h])?;
            rescued = Some(r);
        }
    }

    let mut unlinked: Vec<String> = Vec::new();
    for link in links {
        unlink_dir_link(&link)?;
        let rel = Path::new(&link).strip_prefix(&path).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or(link.clone());
        unlinked.push(rel);
    }
    no_new_links(&path)?;
    if info.is_some() {
        let p = git_in(&c.main, &["worktree", "remove", "--force", &path]);
        if !p.ok() && Path::new(&path).is_dir() {
            // Windows can leave a directory behind when a file is held open. Every link is gone, so this is safe.
            if !find_dir_links(&path).is_empty() {
                return Err("a link reappeared under the worktree; not deleting".to_string());
            }
            let _ = std::fs::remove_dir_all(&path);
        }
    } else if is_dir && find_dir_links(&path).is_empty() {
        let _ = std::fs::remove_dir_all(&path);
    }
    let _ = git_in(&c.main, &["worktree", "prune"]);
    free_port(c, &sid);
    drop(held);
    drop(admin);

    let mut branch_deleted = false;
    let mut branch_kept: Option<String> = None;
    if branch_exists(c, &branch) {
        match delete_branch(c, &branch, force_branch) {
            Ok(()) => branch_deleted = true,
            Err(why) => branch_kept = Some(why),
        }
    }
    let _ = std::fs::remove_file(&mpath);

    emit(c, Event {
        verb: "git.worktree_remove", ok: true, elapsed_s: now() - t0, session: &sid, subject: &branch, files: None, error_kind: None,
        extra: json!({"unlinked": unlinked.len(), "branch_deleted": branch_deleted, "forced": force}),
    });
    let mut res = json!({"ok": true, "sid": sid, "path": path, "branch": branch, "unlinked": unlinked, "branch_deleted": branch_deleted});
    if let Some(k) = &kept {
        if k["kept"].as_u64().unwrap_or(0) > 0 {
            res["kept"] = json!({"dir": k["dir"], "files": k["kept"], "bytes": k["bytes"]});
        }
    }
    if recorded {
        res["recorded"] = json!(true);
    }
    if !nested_removed.is_empty() {
        res["nested_removed"] = json!(nested_removed);
    }
    if let Some(r) = rescued {
        res["rescued"] = json!(r);
    }
    if let Some(b) = branch_kept {
        res["branch_kept"] = json!(b);
    }
    Ok(res)
}

// ------------------------------------------------------------------ list

/// The newest write a live session leaves behind: its transcript, or a commit in its HEAD log.
///
/// The launcher pid is not enough. A session that switches to another session's worktree with
/// /resume keeps working there while that worktree's recorded launcher is long dead. The index
/// is never used: our own `git status` rewrites it, so it always looks fresh.
fn last_activity(path: &str) -> Option<f64> {
    let mut stamps: Vec<f64> = Vec::new();
    let tdir = keep::transcript_dir(path);
    for n in list_dir_names(&tdir) {
        if n.ends_with(".jsonl") {
            if let Some(t) = mtime(&pj(&tdir, &n)) {
                stamps.push(t);
            }
        }
    }
    let gd = git_in(path, &["rev-parse", "--path-format=absolute", "--git-dir"]);
    if gd.ok() {
        if let Some(t) = mtime(&pj(&pj(&gd.text(), "logs"), "HEAD")) {
            stamps.push(t);
        }
    }
    stamps.into_iter().fold(None, |a: Option<f64>, b| Some(a.map_or(b, |x| x.max(b))))
}

fn row(c: &Cfg, path: &str, info: Option<&Reg>, meta: Option<&Value>) -> (Value, Facts) {
    let empty = json!({});
    let meta = meta.unwrap_or(&empty);
    let path = norm(path);
    let sid = meta["sid"].as_str().map(|x| x.to_string()).unwrap_or_else(|| basename(&path));
    let own = meta["branch"].as_str().map(|b| b.to_string()).unwrap_or_else(|| format!("s/{sid}"));
    let branch = info.map_or(meta["branch"].as_str(), |i| i.branch.as_deref());
    let head = info.and_then(|i| i.head.as_deref());
    let f = facts(c, &path, head, branch.unwrap_or(&own), info.map_or(false, |i| i.locked));
    let yes_no = |a: Answer| match a {
        Answer::Yes => json!(true),
        Answer::No => json!(false),
        Answer::Unknown => Value::Null,
    };
    // Landed means both the commit the worktree is on and its branch.
    let both = match (f.branch, f.head_known, f.head) {
        (Some(Answer::No), _, _) | (_, true, Answer::No) => Answer::No,
        (Some(Answer::Unknown), _, _) | (_, true, Answer::Unknown) | (None, false, _) => Answer::Unknown,
        _ => Answer::Yes,
    };
    let dirty = match f.clean {
        Answer::Yes => json!(false),
        Answer::No => json!(true),
        Answer::Unknown => Value::Null,
    };
    let pid = meta["pid"].as_u64();
    let mut alive: Option<bool> = pid.map(|p| pid_alive(p as u32));
    let last = if f.exists { last_activity(&path) } else { None };
    let window_h = envs("ONELANE_ACTIVE_HOURS").and_then(|v| v.parse::<f64>().ok()).unwrap_or(ACTIVE_HOURS);
    if alive != Some(true) {
        if let Some(l) = last {
            if now() - l < window_h * 3600.0 {
                alive = Some(true); // active within the window: live, whatever the launcher pid says
            }
        }
    }
    let v = json!({
        "sid": sid, "path": path, "branch": branch, "pid": pid, "alive": alive, "last_activity": last,
        "created": meta["created"], "last_open": meta["last_open"], "registered": info.is_some(),
        "locked": f.locked, "exists": f.exists, "dirty": dirty, "landed": yes_no(both), "head": head,
    });
    (v, f)
}

pub fn list_wt(c: &Cfg) -> Res<Vec<Value>> {
    Ok(rows(c)?.into_iter().map(|r| r.0).collect())
}

fn rows(c: &Cfg) -> Res<Vec<(Value, Facts)>> {
    let md = meta_dir(c);
    let mut metas: HashMap<String, Value> = HashMap::new();
    for nm in list_dir_names(&md) {
        if nm.ends_with(".json") {
            if let Some(m) = read_json(&pj(&md, &nm)) {
                if let Some(p) = m["path"].as_str() {
                    metas.insert(ckey(p), m.clone());
                }
            }
        }
    }
    let sep = if cfg!(windows) { "\\" } else { "/" };
    let root_k = format!("{}{}", ckey(&c.root), sep);
    let main_k = ckey(&c.main);
    let mut rows = Vec::new();
    let reg = registered(&c.main)?;
    let mut keys: Vec<&String> = reg.keys().collect();
    keys.sort();
    for k in keys {
        if *k == main_k {
            continue;
        }
        let info = &reg[k];
        let m = metas.remove(k);
        if m.is_none() && !k.starts_with(&root_k) {
            continue; // not a session worktree (a subagent's isolated checkout, say): leave it alone
        }
        rows.push(row(c, &info.path, Some(info), m.as_ref()));
    }
    let mut left: Vec<(String, Value)> = metas.into_iter().collect();
    left.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, m) in left {
        // metadata with no registered worktree: a crashed create, or a manual delete
        let p = m["path"].as_str().unwrap_or("").to_string();
        rows.push(row(c, &p, None, Some(&m)));
    }
    Ok(rows)
}

// ------------------------------------------------------------------ sync and sweep

/// Rebase the session worktree onto current trunk without touching shared refs.
pub fn sync(c: &Cfg, path: &str) -> Value {
    let fetch = git_in(path, &["fetch", "-q", "--refmap=", &c.common, &c.trunk]);
    if !fetch.ok() {
        return json!({"ok": false, "step": "fetch", "detail": fetch.err()});
    }
    // A rebase leaves an amended commit out when trunk holds the landed one, and the amendment is lost.
    match Lander::new(c).rewritten_in(path) {
        Ok(None) => {}
        Ok(Some(landed)) => {
            return json!({"ok": false, "step": "rewritten",
                          "detail": format!("the landed commit {landed} was amended, dropped or squashed here, and {} still differs from these files", c.trunk),
                          "hint": format!("to land the files as they are: {}   (to keep what {} has: git rebase {})",
                                          crate::lander::RESTATE.replace("{landed}", &landed), c.trunk, c.trunk)});
        }
        Err(e) => return json!({"ok": false, "step": "rewritten", "detail": e}),
    }
    // A plain rebase drops merge commits, and any work only they hold goes with them.
    let m = git_in(path, &["rev-list", "--merges", "--max-count=1", "FETCH_HEAD..HEAD"]);
    if !m.ok() || !m.text().is_empty() {
        return json!({"ok": false, "step": "merge_commit",
                      "detail": "this branch holds a merge commit, and a rebase would drop its content",
                      "hint": crate::lander::FLATTEN.replace("{trunk}", &c.trunk)});
    }
    // A plain rebase skips a commit whose patch looks the same as one on trunk, and that comparison
    // ignores whitespace. So skip only what the lander recorded as landed, and replay the rest.
    let mine = git_in(path, &["rev-list", "FETCH_HEAD..HEAD"]);
    let done = mine.raw().lines().map(|x| x.to_string()).find(|x| landed_commit(c, x) == Answer::Yes);
    let mut args = vec!["rebase", "-q", "--reapply-cherry-picks"];
    match &done {
        Some(d) => args.extend(["--onto", "FETCH_HEAD", d.as_str()]),
        None => args.push("FETCH_HEAD"),
    }
    let r = git_in(path, &args);
    if !r.ok() {
        return json!({"ok": false, "step": "rebase", "detail": r.both().trim(),
                      "hint": "resolve, then `git rebase --continue` (or `git rebase --abort`)"});
    }
    json!({"ok": true, "head": git_in(path, &["rev-parse", "HEAD"]).text()})
}

/// Land a dead session's committed branch, the way its next Stop would have.
///
/// A bounce at this head is not resubmitted as it is. Trunk usually moved since, so the branch
/// is rebased first. Only a rebase that truly conflicts is left for a person.
fn submit_orphan(c: &Cfg, sid: &str, path: &str, branch: Option<&str>) -> Value {
    let own = format!("s/{sid}");
    if let Some(b) = branch {
        if b != own {
            // A worktree on some other branch has no session branch to land. Only a person
            // can say where that work belongs.
            return json!({"state": "foreign_branch", "needs_human": true,
                          "reason": format!("worktree is on {b}, not {own}; nothing to land automatically")});
        }
    }
    let l = Lander::new(c);
    let head = git_in(&c.main, &["rev-parse", &format!("refs/heads/{own}")]).text();
    let bounce_reason = l
        .entries(Some(sid))
        .iter()
        .rev()
        .find(|e| crate::lander::s(e, "head") == head && crate::lander::s(e, "state") == "bounced")
        .map(|e| crate::lander::s(e, "reason"));
    // These bounces came from the main checkout or the lander, never from the commit itself.
    // Once main is clean the same commit can land as it is, so resubmit without a rebase.
    let transient = ["main_dirty_overlap", "main_busy", "main_not_on_trunk", "trunk_kept_moving", "internal"];
    let needs_rebase = bounce_reason.as_deref().map_or(false, |r| !transient.contains(&r));
    if needs_rebase {
        if !Path::new(path).is_dir() {
            return json!({"state": "bounced", "needs_human": true, "reason": "no worktree to rebase in"});
        }
        let sres = sync(c, path);
        if sres["ok"].as_bool() != Some(true) {
            let _ = git_in(path, &["rebase", "--abort"]);
            if sres["step"].as_str() == Some("rewritten") {
                return json!({"state": "bounced", "needs_human": true, "reason": sres["detail"], "hint": sres["hint"]});
            }
            return json!({"state": "bounced", "needs_human": true,
                          "reason": format!("rebase onto trunk conflicts ({})", sres["step"].as_str().unwrap_or("?"))});
        }
        if sres["head"].as_str() == Some(head.as_str()) {
            return json!({"state": "bounced", "needs_human": true, "reason": "still bounces with trunk unchanged"});
        }
    }
    let res = l.submit(sid, Some(&own), None, false, 300.0, 3.0);
    let mut out = json!({"ok": res["ok"], "state": res["state"], "entry_id": res["entry_id"], "reason": res["reason"]});
    if res["state"].as_str() == Some("bounced") {
        // A dirty main checkout clears on its own. Everything else needs a person.
        out["needs_human"] = json!(res["reason"].as_str() != Some("main_dirty_overlap"));
    }
    out
}

/// The stuck sessions a person has not been told about: never reported, or last reported
/// more than a week ago. A session that stops being stuck is forgotten.
fn report_due(root: &str, stuck: &[String], t: f64, write: bool) -> Vec<String> {
    let path = pj(root, ".sweep_reported.json");
    let seen = read_json(&path).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    let due: Vec<String> = stuck.iter().filter(|x| t - seen[x.as_str()].as_f64().unwrap_or(0.0) > REPORT_EVERY_S).cloned().collect();
    if write {
        let mut keepm = serde_json::Map::new();
        for x in stuck {
            if due.contains(x) {
                keepm.insert(x.clone(), json!(t));
            } else if let Some(v) = seen.get(x.as_str()) {
                keepm.insert(x.clone(), v.clone());
            }
        }
        if !keepm.is_empty() || Path::new(&path).exists() {
            let _ = write_json_atomic(&path, &Value::Object(keepm));
        }
    }
    due
}

/// Remove worktrees whose session is gone and whose branch has landed. Report the rest.
pub fn sweep(c: &Cfg, dry_run: bool, idle_hours: f64, submit_unlanded: bool) -> Res<Value> {
    let mut removed: Vec<Value> = Vec::new();
    let mut kept: Vec<Value> = Vec::new();
    let t = now();
    // Read on both sides of the listing, so a spare that changes hands in between is still seen.
    let mut spares = crate::spare::protected(c);
    let all = rows(c)?;
    spares.extend(crate::spare::protected(c));
    for (mut r, f) in all {
        let sid = r["sid"].as_str().unwrap_or("").to_string();
        let path = r["path"].as_str().unwrap_or("").to_string();
        // With no pid recorded, how long it sat idle decides.
        let mut ts = [r["created"].as_f64(), r["last_open"].as_f64()].iter().flatten().cloned().reduce(f64::max);
        if ts.is_none() && f.exists {
            ts = mtime(&path);
        }
        let recent = ts.map_or(false, |x| t - x < idle_hours * 3600.0);
        let spare = spares.contains(&ckey(&path));
        let mut what = rules::sweep(spare, r["alive"].as_bool(), recent, f);
        if what == Sweep::Dirty {
            what = rules::sweep(spare, r["alive"].as_bool(), recent, settle(c, &path, r["head"].as_str(), f));
            if what == Sweep::Remove {
                r["half_deleted"] = json!(true);
            }
        }
        let why = match what {
            Sweep::Remove => None,
            Sweep::Spare => Some("the spare worktree, kept ready for the next session".to_string()),
            Sweep::Live => Some("session alive".to_string()),
            Sweep::Recent => Some(format!("no pid; idle < {idle_hours}h")),
            Sweep::Locked => Some("locked with `git worktree lock`".to_string()),
            Sweep::Dirty => {
                // Uncommitted edits are never discarded, and they are not left unseen either.
                if r["last_activity"].as_f64().map_or(true, |l| t - l > 24.0 * 3600.0) {
                    r["needs_human"] = json!(true);
                }
                Some("session gone but worktree dirty".to_string())
            }
            Sweep::Unreadable => {
                r["needs_human"] = json!(true);
                Some("session gone but git status unreadable".to_string())
            }
            Sweep::OffBranch => {
                r["needs_human"] = json!(true);
                Some("session gone and its commits are not on the session branch".to_string())
            }
            Sweep::Unlanded => {
                // A session that died between its commit and the next Stop never submitted.
                if submit_unlanded && !dry_run {
                    r["submitted"] = submit_orphan(c, &sid, &path, r["branch"].as_str());
                }
                Some("session gone but branch unlanded".to_string())
            }
        };
        if let Some(w) = why {
            r["why"] = json!(w);
            kept.push(r);
            continue;
        }
        if dry_run {
            r["dry_run"] = json!(true);
            removed.push(r);
            continue;
        }
        let res = remove_as(c, Some(&sid), Some(&path), false, false, true).unwrap_or_else(|e| json!({"ok": false, "reason": e}));
        let ok = res["ok"].as_bool() == Some(true);
        if let (Some(ro), Some(xo)) = (r.as_object_mut(), res.as_object()) {
            for (k, v) in xo {
                ro.insert(k.clone(), v.clone());
            }
        }
        if ok {
            removed.push(r);
        } else {
            kept.push(r);
        }
    }
    let stuck: Vec<String> = kept
        .iter()
        .filter(|r| r["needs_human"].as_bool() == Some(true) || r["submitted"]["needs_human"].as_bool() == Some(true))
        .filter_map(|r| r["sid"].as_str().map(|x| x.to_string()))
        .collect();
    let due = report_due(&canon(&c.root), &stuck, t, !dry_run);
    // ok=false makes the command exit 1, so a scheduler can raise it to a person. Only for a
    // worktree not yet reported: failing every hour on the same worktrees trains people to ignore it.
    let mut out = json!({"ok": due.is_empty(), "removed": removed, "kept": kept});
    if !stuck.is_empty() {
        out["needs_human"] = json!(stuck);
    }
    if !due.is_empty() {
        out["needs_human_new"] = json!(due);
    }
    Ok(out)
}
