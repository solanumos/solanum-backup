use std::env;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use solanum_common::fs as safe;
use solanum_common::paths;
use solanum_common::words::t;

use crate::files;
use crate::location::{self, Prompt};
use crate::restic::{self, Restic};
use crate::schedule;
use crate::settings::Settings;

const PASSWORD: Prompt = Prompt {
    name: "",
    label: "There are backups there. Type their password",
};

pub struct Made {
    pub password: bool,
    pub created: bool,
}

pub type Ask<'a> = dyn FnMut(&Prompt) -> Option<String> + 'a;

pub fn installed(program: &str) -> bool {
    env::var_os("PATH").is_some_and(|folders| {
        env::split_paths(&folders).any(|folder| {
            fs::metadata(folder.join(program))
                .is_ok_and(|info| info.is_file() && info.permissions().mode() & 0o111 != 0)
        })
    })
}

pub fn fits(location: &str) -> Result<(), String> {
    let bad = location.is_empty()
        || location.trim() != location
        || location.starts_with('-')
        || location.chars().any(char::is_control);
    if bad {
        return Err(t("%s isn't a backup location", &[&location]));
    }
    Ok(())
}

fn holds_home(location: &str) -> bool {
    let Some(path) = location::path(location).map(Path::new) else {
        return false;
    };
    let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| location::clean(path));
    path.is_absolute() && real(&paths::home()).starts_with(real(path))
}

fn alone() -> Result<Option<File>, String> {
    let folder = paths::runtime();
    let opened = fs::create_dir_all(&folder).and_then(|()| {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        options.open(folder.join("backup-setup.lock"))
    });
    let Ok(file) = opened else {
        return Ok(None);
    };
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
        && io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock
    {
        return Err(t(
            "The backups are already being set up: try again once that's done",
            &[],
        ));
    }
    Ok(Some(file))
}

fn save(path: &Path, text: &str) -> Result<(), String> {
    files::prepare()
        .and_then(|()| safe::install(path, text.as_bytes(), 0o600))
        .map_err(|error| error.to_string())
}

fn plain(text: &str) -> bool {
    !text.is_empty() && !text.contains(['\n', '\r', '\0'])
}

fn typed_keys(location: &str, ask: &mut Ask) -> Result<String, String> {
    let mut typed = String::new();
    for prompt in location::prompts(location) {
        match ask(prompt) {
            Some(value) if plain(&value) => {
                typed.push_str(&format!("{}={value}\n", prompt.name));
            }
            _ => return Err(t("The keys weren't changed", &[])),
        }
    }
    Ok(typed)
}

pub fn ask_keys(location: &str, ask: &mut Ask) -> Result<bool, String> {
    if location::prompts(location).is_empty() {
        return Ok(false);
    }
    save(&files::keys(), &typed_keys(location, ask)?)?;
    Ok(true)
}

fn ready(location: &str, ask: &mut Ask) -> Result<Option<String>, String> {
    if location.starts_with("rclone:") && !installed("rclone") {
        return Err(t(
            "rclone isn't installed: install it with sudo apt install rclone, then set it up with rclone config",
            &[],
        ));
    }
    if location::has_keys(&restic::saved_keys(), location) {
        return Ok(None);
    }
    typed_keys(location, ask).map(Some)
}

fn opening(restic: &Restic, ask: &mut Ask, why: String) -> Result<PathBuf, String> {
    let opens = |path: &PathBuf| restic.with_password(path).exists() == Ok(true);
    if let Some(earlier) = files::earlier_passwords().into_iter().find(opens) {
        return Ok(earlier);
    }
    let Some(text) = ask(&PASSWORD).filter(|text| plain(text)) else {
        return Err(why);
    };
    let typed = files::typed_password();
    save(&typed, &format!("{text}\n"))?;
    if opens(&typed) {
        return Ok(typed);
    }
    let _ = fs::remove_file(&typed);
    Err(t(
        "That password doesn't open the backups at %s",
        &[&restic.location],
    ))
}

fn writable(location: &str) -> Result<(), String> {
    let Some(path) = location::path(location).map(Path::new) else {
        return Ok(());
    };
    let Some(there) = path.ancestors().find(|folder| folder.exists()) else {
        return Ok(());
    };
    let Ok(name) = CString::new(there.as_os_str().as_bytes()) else {
        return Ok(());
    };
    if unsafe { libc::access(name.as_ptr(), libc::W_OK | libc::X_OK) } == 0 {
        return Ok(());
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::EROFS) => Err(restic::only_read(&there.to_string_lossy())),
        Some(libc::EACCES) => Err(t(
            "You can't write to %s: make a folder on it that belongs to you, then choose that one",
            &[&there.display()],
        )),
        _ => Ok(()),
    }
}

fn put_back(path: &Path, before: Option<Vec<u8>>) {
    let done = match before {
        Some(data) => safe::install(path, &data, 0o600),
        None => match fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            done => done,
        },
    };
    let _ = done;
}

fn create(restic: &Restic, plain: bool) -> Result<(), String> {
    if plain {
        let mut command = restic.command(&["init".into()]);
        let status = command
            .stdin(Stdio::null())
            .status()
            .map_err(|error| t("restic couldn't start: %s", &[&error]))?;
        if status.success() {
            return Ok(());
        }
        return Err(restic::why(status.code(), "", &restic.location));
    }
    let output = restic
        .capture(restic::SLOW, &["init"])
        .map_err(|error| t("restic couldn't start: %s", &[&error]))?;
    if output.ok() {
        return Ok(());
    }
    Err(restic::failed(&output, &restic.location))
}

fn switch(
    settings: &mut Settings,
    location: &str,
    keys: Option<String>,
    password: Option<PathBuf>,
    made: bool,
) -> Result<(), String> {
    let before = [files::keys(), files::password()].map(|path| (fs::read(&path).ok(), path));
    let done = (|| {
        if let Some(keys) = keys {
            safe::install(&files::keys(), keys.as_bytes(), 0o600)?;
        }
        if let Some(password) = password {
            if !made {
                files::keep_password()?;
            }
            safe::install(&files::password(), &fs::read(password)?, 0o600)?;
        }
        settings.set("mounted", &location::mount_of(location))?;
        settings.set("location", location)
    })();
    let _ = fs::remove_file(files::typed_password());
    done.map_err(|error: io::Error| {
        for (data, path) in before {
            put_back(&path, data);
        }
        error.to_string()
    })
}

pub fn set_up(location: &str, ask: &mut Ask, plain: bool) -> Result<Made, String> {
    fits(location)?;
    if holds_home(location) {
        return Err(t(
            "Backups can't go in %s: it's your home folder, or holds it, and that's what they back up",
            &[&location],
        ));
    }
    let _alone = alone()?;
    let mut settings = Settings::read();
    if location::unmounted(location, &settings.mounted()) {
        return Err(restic::away(location));
    }
    let before = settings.location();
    let set = (|| {
        let keys = ready(location, ask)?;
        let made = files::make_password()
            .map_err(|error| t("The password couldn't be made: %s", &[&error]))?;
        let mut restic = Restic::at(location);
        if let Some(keys) = &keys {
            restic = restic.with_keys(keys);
        }
        let (exists, password) = match restic.exists() {
            Ok(exists) => (exists, None),
            Err(why) => (true, Some(opening(&restic, ask, why)?)),
        };
        if !exists {
            writable(location)?;
            create(&restic, plain)?;
        }
        let new = password.is_none() && (made || before.is_none());
        switch(&mut settings, location, keys, password, made)?;
        Ok(Made {
            password: new,
            created: !exists,
        })
    })();
    match (set, before) {
        (Ok(made), before) => {
            if before.as_deref() != Some(location) {
                schedule::moved(before.is_some());
                if schedule::usb_on() {
                    schedule::usb(false)?;
                    if location::drive(location).is_some() {
                        schedule::usb(true)?;
                    }
                }
            }
            Ok(made)
        }
        (Err(why), Some(before)) => Err(t("%s; backups still go to %s", &[&why, &before])),
        (Err(why), None) => Err(why),
    }
}
