//! Settings for one repository: where the main checkout is, which branch is trunk,
//! where session worktrees live, what to link into them and which gates to run.
//! Order of precedence: command-line flag, environment variable, `.onelane.json`, default.

use crate::rules::{self, Answer, Settings};
use crate::util::*;
use serde_json::Value;

pub struct Over {
    pub repo: Option<String>,
    pub root: Option<String>,
    pub trunk: Option<String>,
}

pub struct Cfg {
    pub main: String,
    pub common: String,
    pub trunk: String,
    pub root: String,
    pub sparse_exclude: Vec<String>,
    pub dir_links: Vec<String>,
    pub file_links: Vec<String>,
    pub copy_files: Vec<String>,
    pub setup: Vec<String>,
    pub ports: bool,
    pub port_base: u32,
    pub sequence_dirs: Vec<String>,
    pub link_node_modules: bool,
    /// The gates of the settings file, which every entry runs.
    pub gate_cmds: Vec<String>,
    /// The gates this call was given, by flag or environment. They are stored with what it submits and run for nothing else.
    pub given_gates: Vec<String>,
    pub gate_on_candidate: bool,
    pub secret_scan: bool,
    pub max_tries: u32,
    pub retry_base_s: f64,
    pub retry_cap_s: f64,
    pub batch: usize,
    pub user: String,
    pub domain: String,
    pub user_name: String,
    /// Templates for a session's git identity. `{sid}` is the session's short id.
    pub session_email: Option<String>,
    pub session_name: Option<String>,
    pub lander_email: Option<String>,
    pub lander_name: String,
    /// Extra environment variables for `start`.
    pub env: Vec<(String, String)>,
    /// The file events are appended to, and constant fields for every row.
    pub events: Option<String>,
    pub event_fields: serde_json::Map<String, Value>,
    pub spare: bool,
    pub node_modules_skip: Vec<String>,
    /// A lock file another program holds while it moves trunk. The lander takes it for each land.
    pub extra_lock: Option<String>,
}

fn strs(file: &Option<Value>, k: &str) -> Option<Vec<String>> {
    let arr = file.as_ref()?.get(k)?.as_array()?;
    Some(arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
}

fn fstr(file: &Option<Value>, k: &str) -> Option<String> {
    file.as_ref()?.get(k)?.as_str().filter(|s| !s.is_empty()).map(|s| s.to_string())
}

fn fbool(file: &Option<Value>, k: &str) -> Option<bool> {
    file.as_ref()?.get(k)?.as_bool()
}

/// A JSON object of text values. Numbers and booleans are written out as text.
fn fmap(file: &Option<Value>, k: &str) -> Vec<(String, String)> {
    let obj = file.as_ref().and_then(|f| f.get(k)).and_then(|v| v.as_object());
    let text = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(_) | Value::Bool(_) => Some(v.to_string()),
        _ => None,
    };
    obj.into_iter().flatten().filter(|(k, _)| !k.is_empty() && !k.contains(['=', '\0'])).filter_map(|(k, v)| Some((k.clone(), text(v)?))).collect()
}

/// What is wrong with the settings that decide what may land, or None.
fn wrong_type(v: &Value) -> Option<String> {
    if !v.is_object() {
        return Some("it is not a JSON object".to_string());
    }
    for k in ["gate_cmds", "sequence_dirs"] {
        let ok = v.get(k).map_or(true, |x| x.as_array().map_or(false, |a| a.iter().all(|s| s.is_string())));
        if !ok {
            return Some(format!("{k} must be a list of texts"));
        }
    }
    for k in ["secret_scan", "gate_on_candidate"] {
        if v.get(k).map_or(false, |x| !x.is_boolean()) {
            return Some(format!("{k} must be true or false"));
        }
    }
    for k in ["trunk", "extra_lock"] {
        if v.get(k).map_or(false, |x| !x.is_string() && !x.is_null()) {
            return Some(format!("{k} must be a text"));
        }
    }
    None
}

/// Whether one settings file exists, and what it holds or why it can't be used.
fn read_settings(path: &str) -> (Answer, Res<Value>) {
    let mut last = (Answer::Unknown, Err(String::new()));
    for _ in 0..5 {
        last = match std::fs::read_to_string(path) {
            Ok(t) => match serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')) {
                Ok(v) => return (Answer::Yes, wrong_type(&v).map_or(Ok(v), Err)),
                Err(e) => (Answer::Yes, Err(format!("it is not valid JSON: {e}"))),
            },
            // A link to a missing file is a settings file that can't be read.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && std::fs::symlink_metadata(path).is_err() => {
                return (Answer::No, Err(String::new()));
            }
            Err(e) => (Answer::Unknown, Err(format!("it can't be read: {e}"))),
        };
        sleep(0.05); // an editor may be in the middle of saving it
    }
    last
}

/// The settings file of the main checkout, or None when there is none. One that can't be used is an
/// error: going on without it would land work with no gates.
pub fn settings(main: &str) -> Res<Option<Value>> {
    for name in [".onelane.json", ".berth.json"] {
        let path = pj(main, name);
        let (exists, read) = read_settings(&path);
        match (rules::settings(exists, read.is_ok()), read) {
            (Settings::Absent, _) => {}
            (Settings::Good, Ok(v)) => return Ok(Some(v)),
            (_, r) => {
                return Err(format!("{path} can't be used: {}. Nothing lands until it is fixed.", r.err().unwrap_or_default()));
            }
        }
    }
    Ok(None)
}

/// The main checkout: the flag, else $ONELANE_MAIN, else the parent of the common git dir.
pub fn main_checkout(explicit: Option<&str>) -> Res<String> {
    if let Some(p) = explicit {
        return Ok(canon(p));
    }
    if let Some(p) = envs("ONELANE_MAIN") {
        return Ok(canon(&p));
    }
    let gd = canon(&git_must(".", &["rev-parse", "--path-format=absolute", "--git-common-dir"])?);
    if basename(&gd) != ".git" {
        return Err(format!("cannot find the main checkout from the bare git dir {gd}; pass --repo"));
    }
    Ok(parent(&gd))
}

/// onelane was called berth until 0.3.0, and kept its state in `.git/berth`. Move that folder
/// to `.git/onelane` the first time 0.3.0 runs in a repository, so queued entries, bounces,
/// the trunk pin and the record of what each session made carry over.
fn migrate_old_state(common: &str) {
    let old = pj(common, "berth");
    let new = pj(common, "onelane");
    if std::path::Path::new(&old).is_dir() && !std::path::Path::new(&new).exists() {
        let _ = std::fs::rename(&old, &new);
    }
}

impl Cfg {
    pub fn load(o: &Over) -> Res<Cfg> {
        let main = main_checkout(o.repo.as_deref())?;
        let common = canon(&git_must(&main, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?);
        migrate_old_state(&common);
        let file = settings(&main)?;

        let trunk = o
            .trunk
            .clone()
            .or_else(|| envs("ONELANE_TRUNK"))
            .or_else(|| fstr(&file, "trunk"))
            .or_else(|| {
                // Pinned by `onelane init`. Without the pin, checking out another branch in the main
                // checkout would silently make that branch trunk.
                let t = std::fs::read_to_string(pj(&pj(&common, "onelane"), "trunk")).ok()?;
                let t = t.trim().to_string();
                if t.is_empty() {
                    None
                } else {
                    Some(t)
                }
            })
            .or_else(|| {
                // Not initialised yet: the lander advances the main checkout, so use its branch.
                let r = git_in(&main, &["symbolic-ref", "-q", "--short", "HEAD"]);
                if r.ok() && !r.text().is_empty() {
                    Some(r.text())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| "main".to_string());

        let name = basename(&main);
        let root = o.root.clone().or_else(|| envs("ONELANE_ROOT")).or_else(|| fstr(&file, "root")).unwrap_or_else(|| {
            if cfg!(windows) {
                // Short on purpose: long paths break checkouts on Windows.
                format!("{}\\wt\\{}", envs("SystemDrive").unwrap_or_else(|| "C:".to_string()), name)
            } else {
                format!("{}/wt/{}", home(), name)
            }
        });

        let email = git_in(&main, &["config", "user.email"]).text();
        let (user, domain) = match email.split_once('@') {
            Some((u, d)) if !u.is_empty() && !d.is_empty() => (u.to_string(), d.to_string()),
            _ => ("onelane".to_string(), "localhost".to_string()),
        };
        let mut user_name = git_in(&main, &["config", "user.name"]).text();
        if user_name.is_empty() {
            user_name = "onelane".to_string();
        }

        let gate_cmds = strs(&file, "gate_cmds").unwrap_or_default();
        let given_gates: Vec<String> = envs("ONELANE_GATE_CMD").into_iter().collect();

        // A relative path is inside the main checkout, so every session writes the same file.
        let events = envs("ONELANE_EVENTS").or_else(|| fstr(&file, "events")).filter(|p| p != "0").map(|p| norm(&pj(&main, &p)));

        let extra_lock = fstr(&file, "extra_lock").map(|p| norm(&pj(&main, &p)));

        Ok(Cfg {
            main,
            common,
            trunk,
            root,
            sparse_exclude: strs(&file, "sparse_exclude").unwrap_or_default(),
            dir_links: strs(&file, "dir_links").unwrap_or_else(|| vec![".venv".to_string()]),
            // Until 0.4, .env was hard-linked, so one session's edit changed it in main and in every
            // other session. It is copied now. List a file under file_links to share it on purpose.
            file_links: strs(&file, "file_links").unwrap_or_default(),
            copy_files: strs(&file, "copy_files").unwrap_or_else(|| vec![".env".to_string()]),
            setup: strs(&file, "setup").unwrap_or_default(),
            ports: envs("ONELANE_PORTS").map(|v| v != "0").or_else(|| fbool(&file, "ports")).unwrap_or(true),
            port_base: envs("ONELANE_PORT_BASE")
                .and_then(|v| v.parse().ok())
                .or_else(|| file.as_ref().and_then(|f| f.get("port_base")).and_then(|v| v.as_u64()).map(|v| v as u32))
                .unwrap_or(20000),
            sequence_dirs: strs(&file, "sequence_dirs").unwrap_or_default(),
            link_node_modules: fbool(&file, "link_node_modules").unwrap_or(true),
            gate_cmds,
            given_gates,
            // Off only for gate commands written for 0.3, which check the candidate out themselves.
            gate_on_candidate: envs("ONELANE_GATE_ON_CANDIDATE")
                .map(|v| v != "0")
                .or_else(|| fbool(&file, "gate_on_candidate"))
                .unwrap_or(true),
            secret_scan: fbool(&file, "secret_scan").unwrap_or(true),
            max_tries: envs("ONELANE_MAX_TRIES").and_then(|v| v.parse().ok()).unwrap_or(6),
            retry_base_s: envs("ONELANE_RETRY_BASE_S").and_then(|v| v.parse().ok()).unwrap_or(2.0),
            retry_cap_s: 300.0,
            batch: envs("ONELANE_BATCH").and_then(|v| v.parse().ok()).unwrap_or(1),
            user,
            domain,
            user_name,
            session_email: fstr(&file, "session_email"),
            session_name: fstr(&file, "session_name"),
            lander_email: fstr(&file, "lander_email"),
            lander_name: fstr(&file, "lander_name").unwrap_or_else(|| "onelane-lander".to_string()),
            env: fmap(&file, "env"),
            events,
            event_fields: file.as_ref().and_then(|f| f.get("event_fields")).and_then(|v| v.as_object()).cloned().unwrap_or_default(),
            spare: fbool(&file, "spare").unwrap_or(false),
            node_modules_skip: strs(&file, "node_modules_skip").unwrap_or_default(),
            extra_lock,
        })
    }

    /// Each session commits under its own address, so `git log --author` finds its work.
    pub fn email(&self, sid: &str) -> String {
        match &self.session_email {
            Some(t) => t.replace("{sid}", sid),
            None => format!("{}+{}@{}", self.user, sid, self.domain),
        }
    }

    pub fn name(&self, sid: &str) -> String {
        match &self.session_name {
            Some(t) => t.replace("{sid}", sid),
            None => format!("{} (claude {})", self.user_name, sid),
        }
    }

    pub fn lander_email(&self) -> String {
        self.lander_email.clone().unwrap_or_else(|| self.email("lander"))
    }

    /// One address for every session would make each session's commits look like everyone's.
    pub fn check_identity(&self) -> Res<()> {
        match &self.session_email {
            Some(t) if !t.contains("{sid}") => Err(format!("session_email in .onelane.json must contain {{sid}}: {t:?}")),
            _ => Ok(()),
        }
    }

    pub fn state_dir(&self) -> String {
        pj(&self.common, "onelane")
    }

    pub fn trunk_ref(&self) -> String {
        format!("refs/heads/{}", self.trunk)
    }
}
