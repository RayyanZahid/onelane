//! Settings for one repository: where the main checkout is, which branch is trunk,
//! where session worktrees live, what to link into them and which gates to run.
//! Order of precedence: command-line flag, environment variable, `.berth.json`, default.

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
    pub link_node_modules: bool,
    pub gate_cmds: Vec<String>,
    pub secret_scan: bool,
    pub max_tries: u32,
    pub retry_base_s: f64,
    pub retry_cap_s: f64,
    pub batch: usize,
    pub user: String,
    pub domain: String,
    pub user_name: String,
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

/// The main checkout: the flag, else $BERTH_MAIN, else the parent of the common git dir.
pub fn main_checkout(explicit: Option<&str>) -> Res<String> {
    if let Some(p) = explicit {
        return Ok(canon(p));
    }
    if let Some(p) = envs("BERTH_MAIN") {
        return Ok(canon(&p));
    }
    let gd = canon(&git_must(".", &["rev-parse", "--path-format=absolute", "--git-common-dir"])?);
    if basename(&gd) != ".git" {
        return Err(format!("cannot find the main checkout from the bare git dir {gd}; pass --repo"));
    }
    Ok(parent(&gd))
}

impl Cfg {
    pub fn load(o: &Over) -> Res<Cfg> {
        let main = main_checkout(o.repo.as_deref())?;
        let common = canon(&git_must(&main, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?);
        let file = read_json(&pj(&main, ".berth.json"));

        let trunk = o
            .trunk
            .clone()
            .or_else(|| envs("BERTH_TRUNK"))
            .or_else(|| fstr(&file, "trunk"))
            .or_else(|| {
                // Pinned by `berth init`. Without the pin, checking out another branch in the main
                // checkout would silently make that branch trunk.
                let t = std::fs::read_to_string(pj(&pj(&common, "berth"), "trunk")).ok()?;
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
        let root = o.root.clone().or_else(|| envs("BERTH_ROOT")).or_else(|| fstr(&file, "root")).unwrap_or_else(|| {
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
            _ => ("berth".to_string(), "localhost".to_string()),
        };
        let mut user_name = git_in(&main, &["config", "user.name"]).text();
        if user_name.is_empty() {
            user_name = "berth".to_string();
        }

        let mut gate_cmds = strs(&file, "gate_cmds").unwrap_or_default();
        if let Some(c) = envs("BERTH_GATE_CMD") {
            gate_cmds.push(c);
        }

        Ok(Cfg {
            main,
            common,
            trunk,
            root,
            sparse_exclude: strs(&file, "sparse_exclude").unwrap_or_default(),
            dir_links: strs(&file, "dir_links").unwrap_or_else(|| vec![".venv".to_string()]),
            file_links: strs(&file, "file_links").unwrap_or_else(|| vec![".env".to_string()]),
            link_node_modules: fbool(&file, "link_node_modules").unwrap_or(true),
            gate_cmds,
            secret_scan: fbool(&file, "secret_scan").unwrap_or(true),
            max_tries: envs("BERTH_MAX_TRIES").and_then(|v| v.parse().ok()).unwrap_or(6),
            retry_base_s: envs("BERTH_RETRY_BASE_S").and_then(|v| v.parse().ok()).unwrap_or(2.0),
            retry_cap_s: 300.0,
            batch: envs("BERTH_BATCH").and_then(|v| v.parse().ok()).unwrap_or(1),
            user,
            domain,
            user_name,
        })
    }

    /// Each session commits under its own address, so `git log --author` finds its work.
    pub fn email(&self, sid: &str) -> String {
        format!("{}+{}@{}", self.user, sid, self.domain)
    }

    pub fn name(&self, sid: &str) -> String {
        format!("{} (claude {})", self.user_name, sid)
    }

    pub fn state_dir(&self) -> String {
        pj(&self.common, "berth")
    }

    pub fn trunk_ref(&self) -> String {
        format!("refs/heads/{}", self.trunk)
    }
}
