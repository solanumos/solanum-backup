use std::ffi::{CString, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use solanum_common::words::t;

pub struct Placed {
    pub path: PathBuf,
    pub aside: Option<PathBuf>,
}

pub fn beside(path: &Path, words: &str, folder: bool) -> PathBuf {
    let name = path.file_name().map(OsStrExt::as_bytes).unwrap_or_default();
    let dot = name.iter().rposition(|byte| *byte == b'.');
    let (stem, extension) = match dot {
        Some(at) if !folder && at > 0 => name.split_at(at),
        _ => (name, &[][..]),
    };
    let mut count = 1;
    loop {
        let mark = if count == 1 {
            words.to_string()
        } else {
            format!("{words} {count}")
        };
        let mut named = stem.to_vec();
        named.extend_from_slice(format!(" ({mark})").as_bytes());
        named.extend_from_slice(extension);
        let candidate = path.with_file_name(OsString::from_vec(named));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
        count += 1;
    }
}

fn text(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

pub fn moved(from: &Path, to: &Path) -> io::Result<()> {
    let (source, target) = (text(from)?, text(to)?);
    let done = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if done == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::EINVAL) {
        return Err(error);
    }
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    fs::rename(from, to)
}

fn gone(path: &Path) {
    let removed = match fs::symlink_metadata(path) {
        Ok(info) if info.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(_) => Ok(()),
    };
    let _ = removed;
}

fn bring(source: &Path, target: &Path) -> io::Result<()> {
    match moved(source, target) {
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {}
        done => return done,
    }
    let folder = workspace(target.parent().unwrap_or_else(|| Path::new("/")))?;
    let copy = folder.join("copy");
    let copied = Command::new("cp")
        .args(["-a", "--reflink=auto", "-T", "--"])
        .arg(source)
        .arg(&copy)
        .stdin(Stdio::null())
        .status();
    let done = match copied {
        Ok(status) if status.success() => moved(&copy, target),
        Ok(_) => Err(io::Error::other(t("cp couldn't copy it across", &[]))),
        Err(error) => Err(error),
    };
    gone(&folder);
    done
}

pub fn place(source: &Path, path: &Path, when: &str, copy: bool) -> Result<Placed, String> {
    let shown = path.display();
    let info = fs::symlink_metadata(source).map_err(|_| t("%s isn't in that backup", &[&shown]))?;
    let folder = info.is_dir();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| t("%s couldn't be put back: %s", &[&shown, &error]))?;
    }
    if copy {
        let named = beside(path, &t("from %s", &[&when]), folder);
        bring(source, &named)
            .map_err(|error| t("%s couldn't be put back: %s", &[&shown, &error]))?;
        return Ok(Placed {
            path: named,
            aside: None,
        });
    }
    let aside = match fs::symlink_metadata(path) {
        Ok(present) => {
            let aside = beside(path, &t("before the restore", &[]), present.is_dir());
            moved(path, &aside)
                .map_err(|error| t("%s couldn't be put back: %s", &[&shown, &error]))?;
            Some(aside)
        }
        Err(_) => None,
    };
    if let Err(error) = bring(source, path) {
        if let Some(aside) = &aside {
            if moved(aside, path).is_err() {
                return Err(t(
                    "%s couldn't be put back: %s, and what was there is still in %s",
                    &[&shown, &error, &aside.display()],
                ));
            }
        }
        return Err(t("%s couldn't be put back: %s", &[&shown, &error]));
    }
    Ok(Placed {
        path: path.to_path_buf(),
        aside,
    })
}

pub fn workspace(home: &Path) -> io::Result<PathBuf> {
    let mut template = home
        .join(".solanum-backup-XXXXXX")
        .into_os_string()
        .into_vec();
    template.push(0);
    let made = unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) };
    if made.is_null() {
        return Err(io::Error::last_os_error());
    }
    template.pop();
    Ok(PathBuf::from(OsString::from_vec(template)))
}

pub fn clear(folder: &Path) {
    gone(folder);
}
