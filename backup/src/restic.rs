use std::cmp::Reverse;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use solanum_common::run::{Limit, Output};
use solanum_common::words::t;
use solanum_common::{fs as safe, paths};

use crate::settings::Settings;
use crate::{files, location, time};

pub const UNREADABLE: i32 = 3;
pub const NO_REPOSITORY: i32 = 10;
pub const LOCKED: i32 = 11;
pub const WRONG_PASSWORD: i32 = 12;
pub const SLOW: u64 = 30 * 60;
const MOST: usize = 64 << 20;
const KEYS: u64 = 64 << 10;
const PROBE: u64 = 120;
const FULL: &str = "no space left on device";
const ONLY_READ: &str = "read-only file system";
const ALREADY_LOCKED: &str = "repository is already locked";
const WAITING: &str = "repo already locked, waiting up to";

#[derive(Clone, Debug)]
pub struct Restic {
    pub location: String,
    keys: Vec<(String, String)>,
    password: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub id: String,
    pub at: i64,
    pub paths: Vec<String>,
    pub yours: bool,
}

impl Backup {
    pub fn path(&self, path: &Path) -> PathBuf {
        location::backed(path, &paths::home(), &self.paths, self.yours)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: &'static str,
    pub size: u64,
    pub at: i64,
}

pub fn saved_keys() -> String {
    safe::read_text(&files::keys(), KEYS).unwrap_or_default()
}

pub fn snapshot(id: &str) -> bool {
    id == "latest"
        || ((1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
}

pub fn literal(path: &OsStr) -> OsString {
    let mut text = Vec::new();
    for &letter in path.as_bytes() {
        if matches!(letter, b'\\' | b'*' | b'?' | b'[') {
            text.push(b'\\');
        }
        text.push(letter);
    }
    OsString::from_vec(text)
}

fn told(errors: &str) -> Option<String> {
    errors.lines().rev().find_map(|line| {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let text = match serde_json::from_str::<Value>(line) {
            Ok(Value::Object(object)) => {
                if object.get("message_type").and_then(Value::as_str) != Some("exit_error") {
                    return None;
                }
                object.get("message")?.as_str()?.to_string()
            }
            Ok(_) => return None,
            Err(_) => line.to_string(),
        };
        let text = text
            .strip_prefix("Fatal: ")
            .unwrap_or(&text)
            .trim()
            .to_string();
        (!text.is_empty()).then_some(text)
    })
}

pub fn lock_error(line: &str) -> bool {
    line.contains(ALREADY_LOCKED)
}

pub fn waiting(line: &str) -> bool {
    line.starts_with(WAITING)
}

pub fn away(location: &str) -> String {
    t(
        "The backups at %s can't be reached: plug in the drive they're on",
        &[&location],
    )
}

pub fn only_read(place: &str) -> String {
    t(
        "%s can only be read, not written to: take the drive out, plug it in again and try once more",
        &[&place],
    )
}

fn unwritable(errors: &str, location: &str) -> bool {
    let place = location::path(location).unwrap_or_default();
    told(errors)
        .is_some_and(|text| !place.is_empty() && text.contains(place) && text.ends_with(ONLY_READ))
}

pub fn full(errors: &str) -> bool {
    errors.contains(FULL)
}

pub fn why(code: Option<i32>, errors: &str, location: &str) -> String {
    if full(errors) {
        return t(
            "The backup location is full: free some room there, or delete older backups",
            &[],
        );
    }
    if unwritable(errors, location) {
        return only_read(location);
    }
    match code {
        Some(NO_REPOSITORY) if !location::reachable(location) => away(location),
        Some(NO_REPOSITORY) => t(
            "There are no backups at %s yet: solanum-backup init %s sets them up",
            &[&location, &location],
        ),
        Some(LOCKED) => t(
            "Another restic is using the backups at %s: try again once it's done",
            &[&location],
        ),
        Some(WRONG_PASSWORD) => t(
            "The password in %s doesn't open the backups at %s",
            &[&files::password().display(), &location],
        ),
        _ => match (told(errors), code) {
            (Some(text), _) => text,
            (None, Some(code)) => t("restic ended with code %d", &[&code]),
            (None, None) => t("restic was stopped", &[]),
        },
    }
}

pub fn failed(output: &Output, location: &str) -> String {
    if output.timed_out {
        return t("restic took longer than its time limit", &[]);
    }
    why(output.code, &output.errors(), location)
}

impl Restic {
    pub fn open() -> Result<Restic, String> {
        match Settings::read().location() {
            Some(location) => Ok(Restic::at(&location)),
            None => Err(t(
                "There's no backup location yet: solanum-backup init LOCATION sets one",
                &[],
            )),
        }
    }

    pub fn at(location: &str) -> Restic {
        Restic {
            location: location.to_string(),
            keys: location::keys(&saved_keys()),
            password: files::password(),
        }
    }

    pub fn with_keys(mut self, keys: &str) -> Restic {
        self.keys = location::keys(keys);
        self
    }

    pub fn with_password(&self, password: &Path) -> Restic {
        Restic {
            password: password.to_path_buf(),
            ..self.clone()
        }
    }

    pub fn env(&self) -> Vec<(OsString, OsString)> {
        let mut env: Vec<(OsString, OsString)> = vec![
            ("RESTIC_REPOSITORY".into(), self.location.clone().into()),
            ("RESTIC_PASSWORD_FILE".into(), self.password.clone().into()),
            ("RESTIC_REPOSITORY_FILE".into(), OsString::new()),
            ("RESTIC_PASSWORD_COMMAND".into(), OsString::new()),
            ("RESTIC_PASSWORD".into(), OsString::new()),
            ("HOME".into(), location::real_home(&paths::home()).into()),
        ];
        for (name, value) in &self.keys {
            env.push((name.into(), value.into()));
        }
        env
    }

    pub fn command(&self, args: &[OsString]) -> Command {
        let mut command = Command::new("restic");
        command.args(args).envs(self.env());
        command
    }

    pub fn capture(&self, seconds: u64, args: &[&str]) -> io::Result<Output> {
        let mut limit = Limit::secs(seconds).most(MOST);
        for (key, value) in self.env() {
            limit = limit.env(key, value);
        }
        limit.capture("restic", args)
    }

    pub fn exists(&self) -> Result<bool, String> {
        match self.capture(PROBE, &["cat", "config", "--no-lock"]) {
            Ok(output) if output.code == Some(WRONG_PASSWORD) => {
                Err(failed(&output, &self.location))
            }
            Ok(output) => Ok(output.ok()),
            Err(_) => Ok(false),
        }
    }

    pub fn unlock(&self) -> bool {
        !self.held_by_another_program()
            && self
                .capture(PROBE, &["unlock"])
                .is_ok_and(|output| output.ok())
    }

    fn held_by_another_program(&self) -> bool {
        let listed = match self.capture(PROBE, &["list", "locks", "--no-lock"]) {
            Ok(output) if output.ok() => output.stdout,
            _ => return true,
        };
        let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let ids = String::from_utf8_lossy(&listed);
        ids.split_whitespace()
            .any(|id| self.names_another_program(id, host.trim()))
    }

    fn names_another_program(&self, id: &str, host: &str) -> bool {
        let Ok(output) = self.capture(PROBE, &["cat", "lock", id, "--no-lock"]) else {
            return false;
        };
        let Ok(lock) = serde_json::from_slice::<Value>(&output.stdout) else {
            return false;
        };
        let pid = lock.get("pid").and_then(Value::as_u64);
        let young = lock
            .get("time")
            .and_then(Value::as_str)
            .and_then(time::precise)
            .is_some_and(|(at, _)| time::now() - at <= SLOW as i64);
        lock.get("hostname").and_then(Value::as_str) == Some(host)
            && young
            && pid.is_some_and(|pid| yours(pid) && not_restic(pid))
    }

    fn read(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let output = self
            .capture(SLOW, args)
            .map_err(|error| t("restic couldn't start: %s", &[&error]))?;
        if !output.ok() {
            return Err(failed(&output, &self.location));
        }
        Ok(output.stdout)
    }

    pub fn backups(&self) -> Result<Vec<Backup>, String> {
        let data = self.read(&["snapshots", "--json", "--no-lock"])?;
        backups(&data)
    }

    pub fn entries(&self, id: &str, folder: &Path) -> Result<Vec<Entry>, String> {
        let folder = location::clean(folder);
        let shown = folder.to_string_lossy();
        let data = self.read(&["ls", "--json", "--no-lock", id, &shown])?;
        Ok(entries(&String::from_utf8_lossy(&data), &folder))
    }

    pub fn last(&self, path: &Path) -> Option<(String, u64)> {
        let path = path.to_str()?;
        let args = ["snapshots", "--json", "--no-lock", "--path", path, "latest"];
        let found = serde_json::from_slice::<Value>(&self.read(&args).ok()?).ok()?;
        let last = found.get(0)?;
        let files = last.get("summary")?.get("total_files_processed")?;
        Some((last.get("id")?.as_str()?.to_string(), files.as_u64()?))
    }

    pub fn forget(&self, id: &str) -> bool {
        snapshot(id)
            && self
                .capture(PROBE, &["forget", id])
                .is_ok_and(|output| output.ok())
    }

    pub fn backup(&self, id: &str) -> Option<Backup> {
        let data = self.read(&["snapshots", "--json", "--no-lock", id]).ok()?;
        backups(&data).ok()?.into_iter().next()
    }

    pub fn backed(&self, id: &str, path: &Path) -> PathBuf {
        match self.backup(id) {
            Some(backup) => backup.path(path),
            None => location::clean(path),
        }
    }
}

fn yours(pid: u64) -> bool {
    libc::pid_t::try_from(pid).is_ok_and(|pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0)
}

fn not_restic(pid: u64) -> bool {
    fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|name| name.trim_end() != "restic")
}

pub fn backups(data: &[u8]) -> Result<Vec<Backup>, String> {
    let Ok(Value::Array(found)) = serde_json::from_slice::<Value>(data) else {
        return Err(t("restic's list of backups can't be read", &[]));
    };
    let mut backups: Vec<(u32, Backup)> = found
        .iter()
        .filter_map(|each| {
            let id = each
                .get("short_id")
                .or_else(|| each.get("id"))?
                .as_str()?
                .to_string();
            let (at, nanos) = time::precise(each.get("time")?.as_str()?)?;
            let paths = match each.get("paths") {
                Some(Value::Array(paths)) => paths
                    .iter()
                    .filter_map(|path| path.as_str().map(str::to_string))
                    .collect(),
                _ => Vec::new(),
            };
            let uid = each.get("uid").and_then(Value::as_u64).unwrap_or(0);
            let yours = uid == u64::from(unsafe { libc::getuid() });
            let backup = Backup {
                id,
                at,
                paths,
                yours,
            };
            Some((nanos, backup))
        })
        .collect();
    backups.sort_by_key(|(nanos, backup)| Reverse((backup.at, *nanos)));
    Ok(backups.into_iter().map(|(_, backup)| backup).collect())
}

pub fn entries(output: &str, folder: &Path) -> Vec<Entry> {
    let mut found: Vec<Entry> = output
        .lines()
        .filter_map(|line| {
            let Ok(Value::Object(node)) = serde_json::from_str::<Value>(line) else {
                return None;
            };
            let kind_of = |key: &str| node.get(key).and_then(Value::as_str);
            if kind_of("struct_type") != Some("node") && kind_of("message_type") != Some("node") {
                return None;
            }
            let path = Path::new(kind_of("path")?);
            if path == folder || path.parent() != Some(folder) {
                return None;
            }
            let kind = match kind_of("type") {
                Some("dir") => "dir",
                Some("symlink") => "link",
                _ => "file",
            };
            Some(Entry {
                name: kind_of("name")?.to_string(),
                kind,
                size: node.get("size").and_then(Value::as_u64).unwrap_or(0),
                at: kind_of("mtime").and_then(time::parse).unwrap_or(0),
            })
        })
        .collect();
    found.sort_by(|first, second| {
        (first.kind != "dir")
            .cmp(&(second.kind != "dir"))
            .then_with(|| first.name.to_lowercase().cmp(&second.name.to_lowercase()))
    });
    found
}
