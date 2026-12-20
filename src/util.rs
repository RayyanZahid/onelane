//! Shared helpers: git calls, JSON files, paths, process checks, the single-instance lock.

use crate::rules::Answer;
use serde_json::Value;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type Res<T> = Result<T, String>;

pub fn es<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn now_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
}

/// A time as UTC text, such as 2026-12-20T06:50:07.515+00:00.
pub fn iso_utc(t: f64) -> String {
    let ms = (t * 1000.0).round().max(0.0) as i64;
    let (days, ms) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    // Days since 1970 to a calendar date, counting years from March so a leap day comes last.
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    let s = ms / 1000;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}+00:00", s / 3600, s / 60 % 60, s % 60, ms % 1000)
}

pub fn uuid4() -> String {
    use std::hash::{BuildHasher, Hasher};
    // RandomState is seeded from the operating system for each instance.
    let mut bytes = [0u8; 16];
    for chunk in bytes.chunks_mut(8) {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(now_ns());
        h.write_u32(std::process::id());
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

pub fn sleep(s: f64) {
    std::thread::sleep(Duration::from_secs_f64(if s > 0.0 { s } else { 0.0 }));
}

pub fn envs(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

pub fn home() -> String {
    envs(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_else(|| ".".to_string())
}

// ------------------------------------------------------------------ paths

pub fn pj(a: &str, b: &str) -> String {
    Path::new(a).join(b).to_string_lossy().into_owned()
}

/// Native separators, no trailing separator. Does not touch the disk.
pub fn norm(p: &str) -> String {
    let mut s = if cfg!(windows) { p.replace('/', "\\") } else { p.to_string() };
    while s.len() > 1 && (s.ends_with('/') || s.ends_with('\\')) && !s.ends_with(":\\") {
        s.pop();
    }
    s
}

/// The real path when it exists (symlinks and Windows short names resolved), else `norm`.
pub fn canon(p: &str) -> String {
    match std::fs::canonicalize(p) {
        Ok(c) => {
            let s = c.to_string_lossy().into_owned();
            norm(s.strip_prefix(r"\\?\").unwrap_or(&s))
        }
        Err(_) => norm(p),
    }
}

/// A key for comparing two paths that may be spelled differently.
pub fn ckey(p: &str) -> String {
    let n = canon(p);
    if cfg!(windows) {
        n.to_lowercase()
    } else {
        n
    }
}

pub fn parent(p: &str) -> String {
    Path::new(p).parent().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn basename(p: &str) -> String {
    Path::new(p).file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn list_dir_names(d: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(d) {
        for e in rd.flatten() {
            out.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    out.sort();
    out
}

pub fn mtime(p: &str) -> Option<f64> {
    let m = std::fs::metadata(p).ok()?.modified().ok()?;
    m.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs_f64())
}

pub fn head_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub fn tail_chars(s: &str, n: usize) -> String {
    let total = s.chars().count();
    s.chars().skip(total.saturating_sub(n)).collect()
}

// ------------------------------------------------------------------ git

pub struct Out {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Out {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
    pub fn raw(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    pub fn text(&self) -> String {
        self.raw().trim().to_string()
    }
    pub fn err(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_string()
    }
    pub fn both(&self) -> String {
        format!("{}{}", self.raw(), String::from_utf8_lossy(&self.stderr))
    }
}

#[derive(Default)]
pub struct G<'a> {
    pub cwd: Option<&'a str>,
    pub git_dir: Option<&'a str>,
    pub env: Vec<(&'a str, String)>,
    pub input: Option<&'a [u8]>,
    /// Called with the process id as soon as git runs.
    pub started: Option<&'a dyn Fn(u32)>,
}

/// Run git with every inherited GIT_* variable removed. onelane runs from hooks, where
/// GIT_DIR or GIT_INDEX_FILE may point at a session worktree and would make
/// `git -C <main>` act on the wrong repository.
///
/// On Windows git cannot open `.git/config` for a moment while another git puts a new file in its
/// place, as `git branch -D` and `git push -u` do. A command that only reads is then tried again, for
/// a third of a second at most.
pub fn git(args: &[&str], g: &G) -> Out {
    let mut o = git_once(args, g);
    for pause in [0.02, 0.04, 0.08, 0.16] {
        if !(cfg!(windows) && config_was_held(&o.err()) && only_reads(args)) {
            break;
        }
        sleep(pause);
        o = git_once(args, g);
    }
    o
}

/// Did git say that it was refused its config file? It can go on without the settings and exit 0.
fn config_was_held(err: &str) -> bool {
    err.lines().any(|l| l.contains("/config': Permission denied"))
}

/// Is this a git command that changes nothing, so that running it twice is the same as once?
fn only_reads(args: &[&str]) -> bool {
    let mut rest = args;
    loop {
        match rest {
            ["-c", _, more @ ..] | ["--no-optional-locks", more @ ..] => rest = more,
            _ => break,
        }
    }
    match rest {
        ["cat-file" | "diff" | "for-each-ref" | "ls-files" | "ls-tree" | "merge-base" | "rev-list" | "rev-parse" | "show" | "show-ref" | "status", ..] => true,
        ["worktree", "list", ..] | ["symbolic-ref", "-q", _] | ["symbolic-ref", "--short", "-q", _] => true,
        ["config", more @ ..] => more.len() == 1 || more.iter().any(|x| *x == "--get" || *x == "--list"),
        _ => false,
    }
}

fn git_once(args: &[&str], g: &G) -> Out {
    let mut c = Command::new("git");
    for (k, _) in std::env::vars_os() {
        let ks = k.to_string_lossy().into_owned();
        if ks.starts_with("GIT_") && ks != "GIT_EXEC_PATH" {
            c.env_remove(&k);
        }
    }
    if let Some(d) = g.git_dir {
        c.arg("--git-dir").arg(d);
    }
    if let Some(d) = g.cwd {
        c.arg("-C").arg(d);
    }
    c.args(args);
    for (k, v) in &g.env {
        c.env(k, v);
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    c.stdin(if g.input.is_some() { Stdio::piped() } else { Stdio::null() });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return Out { code: 127, stdout: Vec::new(), stderr: format!("git: {e}").into_bytes() },
    };
    if let Some(started) = g.started {
        started(child.id());
    }
    if let Some(inp) = g.input {
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(inp);
        }
    }
    match child.wait_with_output() {
        Ok(o) => Out { code: o.status.code().unwrap_or(-1), stdout: o.stdout, stderr: o.stderr },
        Err(e) => Out { code: 127, stdout: Vec::new(), stderr: format!("git: {e}").into_bytes() },
    }
}

pub fn git_in(cwd: &str, args: &[&str]) -> Out {
    git(args, &G { cwd: Some(cwd), ..Default::default() })
}

pub fn git_must(cwd: &str, args: &[&str]) -> Res<String> {
    let o = git_in(cwd, args);
    if o.ok() {
        Ok(o.text())
    } else {
        Err(format!("git {} -> {}: {}", args.join(" "), o.code, o.err()))
    }
}

// ------------------------------------------------------------------ JSON files

pub fn read_json(path: &str) -> Option<Value> {
    for i in 0..10 {
        match std::fs::read_to_string(path) {
            Ok(s) => {
                if let Ok(v) = serde_json::from_str::<Value>(&s) {
                    return Some(v);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => {}
        }
        sleep(0.02 * (i + 1) as f64);
    }
    None
}

pub fn write_json_atomic(path: &str, v: &Value) -> Res<()> {
    let dir = parent(path);
    if !dir.is_empty() {
        std::fs::create_dir_all(&dir).map_err(es)?;
    }
    let tmp = format!("{}.{}.{}.tmp", path, std::process::id(), now_ns());
    let mut text = serde_json::to_string_pretty(v).map_err(es)?;
    text.push('\n');
    std::fs::write(&tmp, text).map_err(es)?;
    for i in 0..20 {
        if std::fs::rename(&tmp, path).is_ok() {
            return Ok(());
        }
        sleep(0.02 * (i + 1) as f64); // Windows: a reader holds the target open
    }
    std::fs::rename(&tmp, path).map_err(es)
}

/// Replace a file's text and wait until it is on disk, so a crash cannot leave it half written.
pub fn write_text_synced(path: &str, text: &str) -> Res<()> {
    let tmp = format!("{}.{}.{}.tmp", path, std::process::id(), now_ns());
    let mut f = std::fs::File::create(&tmp).map_err(es)?;
    f.write_all(text.as_bytes()).and_then(|_| f.sync_all()).map_err(es)?;
    drop(f);
    for i in 0..20 {
        if std::fs::rename(&tmp, path).is_ok() {
            return Ok(());
        }
        sleep(0.02 * (i + 1) as f64); // Windows: a reader holds the target open
    }
    std::fs::rename(&tmp, path).map_err(es)
}

pub fn append_line(path: &str, line: &str) {
    let dir = parent(path);
    if !dir.is_empty() {
        let _ = std::fs::create_dir_all(&dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
}

// ------------------------------------------------------------------ session ids

pub fn sanitize_sid(sid: &str) -> Res<String> {
    let mapped: String = sid
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '-' })
        .collect();
    let mut s = mapped.trim_matches(|c| c == '.' || c == '-').to_string();
    if s.ends_with(".lock") {
        s.truncate(s.len() - 5);
    }
    s = s.replace("..", ".");
    if s.is_empty() {
        return Err("empty session id".to_string());
    }
    Ok(s)
}

pub fn sid8(sid: &str) -> Res<String> {
    let s = sanitize_sid(sid)?;
    let short: String = s.chars().take(8).collect();
    let t = short.trim_matches(|c| c == '.' || c == '-').to_string();
    Ok(if t.is_empty() { s } else { t })
}

// ------------------------------------------------------------------ processes

#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
        fn GetExitCodeProcess(h: *mut std::ffi::c_void, code: *mut u32) -> i32;
        fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
    }
    unsafe {
        let h = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if h.is_null() {
            return std::io::Error::last_os_error().raw_os_error() == Some(5); // access denied: it exists
        }
        let mut code: u32 = 0;
        let got = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        got == 0 || code == 259 // STILL_ACTIVE
    }
}

#[cfg(not(windows))]
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let r = unsafe { kill(pid as i32, 0) };
    if r == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(1) // EPERM: it exists
}

/// What `process_born` says of a process that has ended and is only waiting to be collected.
const ENDED: &str = "ended";

/// When a process started, in words that no later process with the same number shares. None when the
/// system does not say.
#[cfg(target_os = "linux")]
pub fn process_born(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The program's name comes first, in brackets, and can hold anything.
    let rest: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    if matches!(*rest.first()?, "Z" | "X") {
        return Some(ENDED.to_string());
    }
    // Counted from the start of the machine, so the id of that start belongs to it.
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{} {}", boot.trim(), rest.get(19)?))
}

#[cfg(all(unix, not(target_os = "linux")))]
pub fn process_born(pid: u32) -> Option<String> {
    let o = Command::new("ps")
        .args(["-o", "stat=", "-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C").env("TZ", "UTC").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let (state, born) = text.trim().split_once(char::is_whitespace)?;
    Some(if state.starts_with('Z') { ENDED.to_string() } else { born.split_whitespace().collect::<Vec<_>>().join(" ") })
}

#[cfg(windows)]
pub fn process_born(pid: u32) -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
        fn GetProcessTimes(h: *mut std::ffi::c_void, born: *mut [u32; 2], ended: *mut [u32; 2], kernel: *mut [u32; 2], user: *mut [u32; 2]) -> i32;
        fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
    }
    unsafe {
        let h = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if h.is_null() {
            return None;
        }
        let (mut born, mut ended, mut kernel, mut user) = ([0u32; 2], [0u32; 2], [0u32; 2], [0u32; 2]);
        let got = GetProcessTimes(h, &mut born, &mut ended, &mut kernel, &mut user);
        CloseHandle(h);
        if got == 0 { None } else { Some(format!("{} {}", born[1], born[0])) }
    }
}

/// Does the process that had this number and was born at `born` still run? `born` is empty when that
/// was not written down.
pub fn same_process(pid: u32, born: &str) -> Answer {
    if pid == 0 {
        return Answer::Unknown;
    }
    if !pid_alive(pid) {
        return Answer::No;
    }
    match process_born(pid) {
        Some(b) if b == ENDED => Answer::No,
        Some(b) if !born.is_empty() => if b == born { Answer::Yes } else { Answer::No },
        _ => Answer::Unknown,
    }
}

/// This process and every process above it. Whoever asks for a removal may stand in the folder.
#[cfg(unix)]
fn own_line(parent_of: impl Fn(u32) -> Option<u32>) -> Vec<u32> {
    let mut line = vec![std::process::id()];
    while let Some(p) = parent_of(line[line.len() - 1]).filter(|p| *p > 1 && !line.contains(p)) {
        line.push(p);
    }
    line
}

/// Does another process have its working folder in `dir`? Processes of other users can't be seen.
#[cfg(target_os = "linux")]
pub fn in_use(dir: &str) -> Answer {
    let own = own_line(|p| {
        let stat = std::fs::read_to_string(format!("/proc/{p}/stat")).ok()?;
        stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
    });
    let procs = match std::fs::read_dir("/proc") {
        Ok(d) => d,
        Err(_) => return Answer::Unknown,
    };
    let dir = canon(dir);
    let pids = procs.flatten().filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok());
    let mut cwds = pids.filter(|p| !own.contains(p)).filter_map(|p| std::fs::read_link(format!("/proc/{p}/cwd")).ok());
    if cwds.any(|c| c.starts_with(&dir)) {
        Answer::Yes
    } else {
        Answer::No
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
pub fn in_use(dir: &str) -> Answer {
    let list = |program: &str, args: &[&str]| {
        let o = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        Some(String::from_utf8_lossy(&o.stdout).into_owned()).filter(|t| !t.is_empty())
    };
    // lsof exits 1 when it could not look at every process, so its output decides.
    let (parents, cwds) = match (list("ps", &["-axo", "pid=,ppid="]), list("lsof", &["-w", "-n", "-P", "-d", "cwd", "-F", "pn"])) {
        (Some(a), Some(b)) => (a, b),
        _ => return Answer::Unknown,
    };
    let own = own_line(|p| {
        parents.lines().find_map(|l| {
            let mut w = l.split_whitespace().filter_map(|x| x.parse::<u32>().ok());
            if w.next() == Some(p) { w.next() } else { None }
        })
    });
    let dir = canon(dir);
    let mut pid = 0;
    for l in cwds.lines() {
        if let Some(p) = l.strip_prefix('p') {
            pid = p.parse().unwrap_or(0);
        } else if l.strip_prefix('n').map_or(false, |c| Path::new(c).starts_with(&dir)) && !own.contains(&pid) {
            return Answer::Yes;
        }
    }
    Answer::No
}

/// Windows doesn't say which process it is. It refuses to open a process's working folder for
/// deleting, so this asks for that on each folder and deletes nothing.
#[cfg(windows)]
pub fn in_use(dir: &str) -> Answer {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    const SHARE_ALL: u32 = 7;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000; // needed to open a folder
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let mut answer = Answer::No;
    let mut stack = vec![std::path::PathBuf::from(dir)];
    while let Some(d) = stack.pop() {
        let open = std::fs::OpenOptions::new().access_mode(DELETE).share_mode(SHARE_ALL).custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT).open(&d);
        match open {
            Ok(_) => {}
            Err(e) if e.raw_os_error() == Some(32) => return Answer::Yes, // ERROR_SHARING_VIOLATION
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => answer = Answer::Unknown,
        }
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir && !crate::wt::is_link(&e.path().to_string_lossy()) {
                stack.push(e.path());
            }
        }
    }
    answer
}

/// Collect what `from` says in the background. The thread ends when it closes.
fn collect(from: Option<impl Read + Send + 'static>) -> (Arc<Mutex<Vec<u8>>>, std::thread::JoinHandle<()>) {
    let said = Arc::new(Mutex::new(Vec::new()));
    let to = said.clone();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let mut from = match from {
            Some(f) => f,
            None => return,
        };
        loop {
            match from.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => {
                    if let Ok(mut t) = to.lock() {
                        t.extend_from_slice(&buf[..n]);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    });
    (said, reader)
}

/// Run a shell command with a time limit. Returns (exit code, stdout + stderr). A process it leaves
/// behind may hold its output open, and is not waited for.
pub fn shell(cmd: &str, env: &[(&str, String)], cwd: &str, timeout_s: f64) -> (i32, String) {
    #[cfg(windows)]
    let mut c = {
        use std::os::windows::process::CommandExt;
        // Else a process the command leaves behind keeps the pipe open that onelane's caller reads.
        stop_inheriting_std_handles();
        let mut c = Command::new("cmd");
        c.arg("/C").raw_arg(cmd);
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(cmd);
        c
    };
    c.current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // An inherited GIT_DIR or GIT_INDEX_FILE would point git in the command at another checkout.
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            c.env_remove(&k);
        }
    }
    for (k, v) in env {
        c.env(k, v);
    }
    let mut child = match c.spawn() {
        Ok(x) => x,
        Err(e) => return (127, e.to_string()),
    };
    let readers = [collect(child.stdout.take()), collect(child.stderr.take())];
    let t0 = now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(-1),
            Ok(None) => {
                if now() - t0 > timeout_s {
                    let _ = child.kill();
                    let _ = child.wait();
                    break 124;
                }
                sleep(0.05);
            }
            Err(_) => break -1,
        }
    };
    let end = now() + 2.0; // what the command itself wrote is in the pipe already
    while now() < end && readers.iter().any(|(_, r)| !r.is_finished()) {
        sleep(0.02);
    }
    let out: Vec<u8> = readers.iter().flat_map(|(said, _)| said.lock().map(|t| t.clone()).unwrap_or_default()).collect();
    (code, String::from_utf8_lossy(&out).into_owned())
}

/// Ctrl+C in a terminal reaches onelane and the claude it started. claude decides what it means, so
/// onelane stays until claude ends. Otherwise the shell prompt would come back under a live session.
#[cfg(windows)]
pub fn outlive_ctrl_c() {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(h: extern "system" fn(u32) -> i32, add: i32) -> i32;
    }
    extern "system" fn handled(event: u32) -> i32 {
        i32::from(event <= 1) // CTRL_C_EVENT and CTRL_BREAK_EVENT
    }
    // A child does not inherit a handler function, so claude still sees the key.
    unsafe {
        SetConsoleCtrlHandler(handled, 1);
    }
}

#[cfg(unix)]
pub fn outlive_ctrl_c() {
    extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    extern "C" fn nothing(_: i32) {}
    // exec resets a handled signal to its default, so claude still sees the key. An ignored one
    // would stay ignored.
    unsafe {
        signal(2, nothing); // SIGINT
        signal(3, nothing); // SIGQUIT
    }
}

/// SHA-1 in hex. It only turns a name into a short stable id, and nothing here relies on it for safety.
pub fn sha1_hex(text: &str) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = text.as_bytes().to_vec();
    let bits = (msg.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..80 {
            w[i] = if i < 16 {
                u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]])
            } else {
                (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1)
            };
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, x) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => ((b & c) | (!b & d), 0x5A827999),
                1 => (b ^ c ^ d, 0x6ED9EBA1),
                2 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*x);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

/// Start this program again in the background, with nothing of the caller's kept open.
#[cfg(not(windows))]
pub fn spawn_detached(args: &[String], cwd: &str) -> Option<u32> {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(std::env::current_exe().ok()?);
    c.args(args).current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    c.spawn().ok().map(|ch| ch.id())
}

/// Start this program again in the background, with nothing of the caller's kept open.
///
/// Windows passes every inheritable handle to a child, whatever its own stdio is set to, and the
/// standard library can't limit that yet. A shell can hand onelane more than its three standard
/// handles. A worker that inherits one end of a pipe keeps the pipe open, so `onelane start | tail`
/// or the program that ran a hook would wait for the worker. The list below names the one handle
/// the child gets, which is NUL.
#[cfg(windows)]
pub fn spawn_detached(args: &[String], cwd: &str) -> Option<u32> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    type Handle = *mut c_void;

    #[repr(C)]
    struct StartupInfoEx {
        size: u32,
        reserved: *mut u16,
        desktop: *mut u16,
        title: *mut u16,
        place: [u32; 7],
        flags: u32,
        show: u16,
        reserved2_len: u16,
        reserved2: *mut u8,
        stdin: Handle,
        stdout: Handle,
        stderr: Handle,
        attributes: *mut c_void,
    }
    #[repr(C)]
    struct ProcessInformation {
        process: Handle,
        thread: Handle,
        pid: u32,
        tid: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn SetHandleInformation(h: Handle, mask: u32, flags: u32) -> i32;
        fn InitializeProcThreadAttributeList(list: *mut c_void, count: u32, flags: u32, size: *mut usize) -> i32;
        fn UpdateProcThreadAttribute(list: *mut c_void, flags: u32, attribute: usize, value: *const c_void, size: usize, previous: *mut c_void, returned: *mut usize) -> i32;
        fn DeleteProcThreadAttributeList(list: *mut c_void);
        fn CreateProcessW(app: *const u16, line: *mut u16, process: *const c_void, thread: *const c_void, inherit: i32, flags: u32, env: *const c_void, cwd: *const u16, startup: *const StartupInfoEx, info: *mut ProcessInformation) -> i32;
        fn CloseHandle(h: Handle) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    const STARTF_USESTDHANDLES: u32 = 0x100;
    const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
    // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | EXTENDED_STARTUPINFO_PRESENT
    const FLAGS: u32 = 0x0000_0008 | 0x0000_0200 | 0x0008_0000;

    let exe = std::env::current_exe().ok()?;
    let app: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut line: Vec<u16> = Vec::new();
    line.push(b'"' as u16); // a path holds no quote
    line.extend(exe.as_os_str().encode_wide());
    line.push(b'"' as u16);
    for a in args {
        line.extend(format!(" {}", quote_arg(a)).encode_utf16());
    }
    line.push(0);
    let dir: Vec<u16> = cwd.encode_utf16().chain([0]).collect();
    let nul = std::fs::OpenOptions::new().read(true).write(true).open("NUL").ok()?;
    let only: [Handle; 1] = [nul.as_raw_handle()];
    unsafe {
        if SetHandleInformation(only[0], HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0 {
            return None;
        }
        let mut size = 0usize;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size); // asks for the size
        let mut space = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let list = space.as_mut_ptr().cast::<c_void>();
        if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
            return None;
        }
        let set = UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, only.as_ptr().cast(), std::mem::size_of_val(&only), std::ptr::null_mut(), std::ptr::null_mut());
        let mut startup: StartupInfoEx = std::mem::zeroed();
        startup.size = std::mem::size_of::<StartupInfoEx>() as u32;
        startup.flags = STARTF_USESTDHANDLES;
        (startup.stdin, startup.stdout, startup.stderr) = (only[0], only[0], only[0]);
        startup.attributes = list;
        let mut info: ProcessInformation = std::mem::zeroed();
        let ok = set != 0
            && CreateProcessW(app.as_ptr(), line.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 1, FLAGS, std::ptr::null(), dir.as_ptr(), &startup, &mut info) != 0;
        DeleteProcThreadAttributeList(list);
        if !ok {
            return None;
        }
        CloseHandle(info.thread);
        CloseHandle(info.process);
        Some(info.pid)
    }
}

/// Keep this process's own three standard handles out of every child it starts from now on. A
/// command can leave a process behind, and one that inherited them would hold up whoever reads
/// onelane's output. `spawn_detached` does not need this, because it names the handles it passes on.
#[cfg(windows)]
fn stop_inheriting_std_handles() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
        fn SetHandleInformation(h: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    // STD_INPUT_HANDLE, STD_OUTPUT_HANDLE and STD_ERROR_HANDLE are -10, -11 and -12 as a DWORD.
    for which in [(-10i32) as u32, (-11i32) as u32, (-12i32) as u32] {
        unsafe {
            let h = GetStdHandle(which);
            if !h.is_null() && h as isize != -1 {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// Quote one argument the way Windows programs split their command line again.
#[cfg(any(windows, test))]
fn quote_arg(a: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in a.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        // Backslashes count double in front of a quote, and the quote needs one of its own.
        out.push_str(&"\\".repeat(if ch == '"' { slashes * 2 + 1 } else { slashes }));
        slashes = 0;
        out.push(ch);
    }
    out + &"\\".repeat(slashes * 2) + "\""
}

// ------------------------------------------------------------------ single-instance lock

/// A non-blocking exclusive file lock, released when dropped or when the process exits.
pub struct Lock {
    f: std::fs::File,
}

impl Lock {
    pub fn acquire(path: &str) -> Option<Lock> {
        Lock::try_open(path).ok().flatten()
    }

    /// None when another process holds the lock, and an error when the file can't be used at all.
    ///
    /// This is flock on Linux and macOS. On Windows it is LockFileEx over the whole range, so it also
    /// excludes a program that locks only the first byte, as Python's msvcrt.locking does.
    pub fn try_open(path: &str) -> Res<Option<Lock>> {
        let dir = parent(path);
        if !dir.is_empty() {
            let _ = std::fs::create_dir_all(&dir);
        }
        let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map_err(|e| format!("lock file {path}: {e}"))?;
        match f.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(e)) => return Err(format!("lock file {path}: {e}")),
        }
        let _ = f.set_len(0);
        let mut w = &f;
        let _ = w.write_all(format!("{}\n", std::process::id()).as_bytes());
        Ok(Some(Lock { f }))
    }

    /// `try_open`, trying again for up to `timeout_s` while another process holds the lock.
    pub fn wait_open(path: &str, timeout_s: f64) -> Res<Option<Lock>> {
        let end = now() + timeout_s;
        loop {
            match Lock::try_open(path) {
                Ok(None) if now() <= end => sleep(0.05),
                r => return r,
            }
        }
    }

    /// Wait up to `timeout_s` for the lock. None when it stays held that long.
    pub fn wait(path: &str, timeout_s: f64) -> Option<Lock> {
        let end = now() + timeout_s;
        loop {
            if let Some(l) = Lock::acquire(path) {
                return Some(l);
            }
            if now() > end {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.f.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::{config_was_held, only_reads, process_born, same_process, Answer};

    #[test]
    fn only_a_read_that_was_refused_the_config_is_run_again() {
        assert!(config_was_held("warning: unable to access '.git/config': Permission denied\nfatal: unknown error occurred while reading the configuration files"));
        assert!(!config_was_held("error: unable to unlink 'out/config.txt': Permission denied"));
        assert!(!config_was_held("fatal: not a git repository"));
        for a in [
            &["worktree", "list", "--porcelain"][..], &["--no-optional-locks", "status", "--porcelain"], &["-c", "core.quotepath=false", "diff", "a", "b"],
            &["symbolic-ref", "-q", "HEAD"], &["config", "user.email"], &["config", "--local", "--name-only", "--list"],
        ] {
            assert!(only_reads(a), "{a:?}");
        }
        for a in [
            &["worktree", "remove", "x"][..], &["update-ref", "-d", "x", "y"], &["symbolic-ref", "HEAD", "refs/heads/x"], &["config", "a.b", "c"],
            &["config", "--worktree", "user.name", "x"], &["config", "--local", "--remove-section", "a.b"], &["merge", "--ff-only", "x"], &["-c", "a=b", "commit"], &[],
        ] {
            assert!(!only_reads(a), "{a:?}");
        }
    }

    #[test]
    fn a_process_is_told_from_a_later_one_with_its_number() {
        let me = std::process::id();
        let born = process_born(me).expect("the system says when this process started");
        assert_eq!(same_process(me, &born), Answer::Yes);
        assert_eq!(same_process(me, "another time"), Answer::No);
        assert_eq!(same_process(me, ""), Answer::Unknown);
        assert_eq!(same_process(0, &born), Answer::Unknown);
    }
    #[test]
    fn sha1_matches_the_standard() {
        assert_eq!(super::sha1_hex(""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(super::sha1_hex("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(super::sha1_hex("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
    }

    #[test]
    fn times_are_written_as_utc() {
        assert_eq!(super::iso_utc(0.0), "1970-01-01T00:00:00.000+00:00");
        assert_eq!(super::iso_utc(951_782_400.5), "2000-02-29T00:00:00.500+00:00");
        assert_eq!(super::iso_utc(1_797_749_407.49), "2026-12-20T06:50:07.490+00:00");
        assert_eq!(super::iso_utc(1_798_761_599.9996), "2027-01-01T00:00:00.000+00:00");
    }

    #[test]
    fn arguments_are_quoted_for_windows() {
        assert_eq!(super::quote_arg("wt"), r#""wt""#);
        assert_eq!(super::quote_arg(""), r#""""#);
        assert_eq!(super::quote_arg(r"C:\a b\"), r#""C:\a b\\""#);
        assert_eq!(super::quote_arg(r#"say \"hi\\" x"#), r#""say \\\"hi\\\\\" x""#);
    }
}
