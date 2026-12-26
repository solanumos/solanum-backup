use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::settings::Settings;

const REMOTE: [&str; 9] = [
    "sftp:", "rest:", "s3:", "b2:", "azure:", "gs:", "swift:", "rclone:", "opendal:",
];
const ALLOWED: [&str; 4] = [
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "B2_ACCOUNT_ID",
    "B2_ACCOUNT_KEY",
];
const S3: [Prompt; 2] = [
    Prompt {
        name: "AWS_ACCESS_KEY_ID",
        label: "Access key ID",
    },
    Prompt {
        name: "AWS_SECRET_ACCESS_KEY",
        label: "Secret access key",
    },
];
const B2: [Prompt; 2] = [
    Prompt {
        name: "B2_ACCOUNT_ID",
        label: "Account ID",
    },
    Prompt {
        name: "B2_ACCOUNT_KEY",
        label: "Application key",
    },
];

pub struct Prompt {
    pub name: &'static str,
    pub label: &'static str,
}

pub fn remote(location: &str) -> bool {
    REMOTE.iter().any(|kind| location.starts_with(kind))
}

pub fn path(location: &str) -> Option<&str> {
    if remote(location) {
        return None;
    }
    Some(location.strip_prefix("local:").unwrap_or(location))
}

pub fn clean(path: &Path) -> PathBuf {
    let mut kept = PathBuf::new();
    for part in path.components() {
        match part {
            Component::RootDir => kept.push("/"),
            Component::ParentDir => {
                kept.pop();
            }
            Component::Normal(name) => kept.push(name),
            Component::CurDir | Component::Prefix(_) => {}
        }
    }
    kept
}

pub fn absolute(location: &str, home: &Path, folder: &Path) -> String {
    let Some(path) = path(location) else {
        return location.to_string();
    };
    if path.is_empty() {
        return location.to_string();
    }
    let prefix = if location.starts_with("local:") {
        "local:"
    } else {
        ""
    };
    let full = if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        folder.join(path)
    };
    format!("{prefix}{}", clean(&full).display())
}

pub fn inside(path: &Path, home: &Path) -> bool {
    let (path, home) = (clean(path), clean(home));
    path.is_absolute() && path != home && path.starts_with(&home)
}

pub fn in_home(location: &str, home: &Path) -> Option<PathBuf> {
    let path = Path::new(path(location)?);
    if !path.is_absolute() {
        return None;
    }
    let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| clean(path));
    let inside = real(path);
    let rest = inside.strip_prefix(real(home)).ok()?;
    Some(clean(&home.join(rest)))
}

pub fn linked(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|info| info.file_type().is_symlink())
}

pub fn real_home(home: &Path) -> PathBuf {
    let home = clean(home);
    if linked(&home) {
        fs::canonicalize(&home).unwrap_or(home)
    } else {
        home
    }
}

fn apart(one: &Path, other: &Path) -> bool {
    !one.starts_with(other) && !other.starts_with(one)
}

pub fn backed(path: &Path, home: &Path, saved: &[String], yours: bool) -> PathBuf {
    let (path, home) = (clean(path), clean(home));
    let Ok(rest) = path.strip_prefix(&home) else {
        return path;
    };
    let real = real_home(&home);
    let roots: Vec<PathBuf> = saved.iter().map(|root| clean(Path::new(root))).collect();
    match roots.as_slice() {
        roots if roots.contains(&real) => clean(&real.join(rest)),
        [root] if yours && apart(root, &home) && apart(root, &real) => clean(&root.join(rest)),
        _ => path,
    }
}

pub fn shown(path: &Path, home: &Path) -> PathBuf {
    let (path, home) = (clean(path), clean(home));
    let real = real_home(&home);
    match path.strip_prefix(&real) {
        Ok(rest) if real != home => clean(&home.join(rest)),
        _ => path,
    }
}

fn real(path: &str) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| clean(Path::new(path)))
}

fn mounts() -> Vec<PathBuf> {
    let table = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    table
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|point| {
            let point = point.replace("\\040", " ").replace("\\011", "\t");
            PathBuf::from(point.replace("\\134", "\\"))
        })
        .collect()
}

pub fn mount_of(location: &str) -> String {
    let Some(real) = path(location).map(real) else {
        return String::new();
    };
    mounts()
        .into_iter()
        .filter(|point| real.starts_with(point))
        .max_by_key(|point| point.as_os_str().len())
        .map(|point| point.display().to_string())
        .unwrap_or_default()
}

pub fn unmounted(location: &str, kept: &str) -> bool {
    let Some(real) = path(location).map(real) else {
        return false;
    };
    let (kept, points) = (Path::new(kept), mounts());
    kept.parent().is_some()
        && real.starts_with(kept)
        && !points.is_empty()
        && !points.iter().any(|point| point == kept)
        && !real.join("config").is_file()
}

pub fn reachable(location: &str) -> bool {
    path(location).is_none_or(|path| Path::new(path).is_dir())
        && !unmounted(location, &Settings::read().mounted())
}

pub fn drive(location: &str) -> Option<PathBuf> {
    let path = path(location)?;
    let rest = path.strip_prefix("/run").unwrap_or(path);
    let rest = rest.strip_prefix("/media/")?;
    let mut parts = rest.split('/');
    let person = parts.next().filter(|part| !part.is_empty())?;
    let name = parts.next().filter(|part| !part.is_empty())?;
    let base = &path[..path.len() - rest.len()];
    Some(PathBuf::from(format!("{base}{person}/{name}")))
}

pub fn prompts(location: &str) -> &'static [Prompt] {
    if location.starts_with("s3:") {
        &S3
    } else if location.starts_with("b2:") {
        &B2
    } else {
        &[]
    }
}

pub fn keys(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (name, value) = line.split_once('=')?;
            ALLOWED
                .contains(&name)
                .then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

pub fn has_keys(text: &str, location: &str) -> bool {
    let saved = keys(text);
    prompts(location).iter().all(|prompt| {
        saved
            .iter()
            .any(|(name, value)| name == prompt.name && !value.is_empty())
    })
}
