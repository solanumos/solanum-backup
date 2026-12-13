use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;

use solanum_common::fs as safe;
use solanum_common::paths;
use solanum_common::words::t;

use crate::files;
use crate::location::{self, Prompt};
use crate::restic::{self, Restic};
use crate::schedule;
use crate::settings::Settings;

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

pub fn ask_keys(location: &str, ask: &mut Ask) -> Result<bool, String> {
    let prompts = location::prompts(location);
    if prompts.is_empty() {
        return Ok(false);
    }
    let mut typed = String::new();
    for prompt in prompts {
        match ask(prompt) {
            Some(value) if !value.is_empty() && !value.contains(['\n', '\r', '\0']) => {
                typed.push_str(&format!("{}={value}\n", prompt.name));
            }
            _ => return Err(t("The keys weren't changed", &[])),
        }
    }
    files::prepare().map_err(|error| error.to_string())?;
    safe::install(&files::keys(), typed.as_bytes(), 0o600).map_err(|error| error.to_string())?;
    Ok(true)
}

fn ready(location: &str, ask: &mut Ask) -> Result<(), String> {
    if location.starts_with("rclone:") && !installed("rclone") {
        return Err(t(
            "rclone isn't installed: install it with sudo apt install rclone, then set it up with rclone config",
            &[],
        ));
    }
    if !location::has_keys(&restic::saved_keys(), location) {
        ask_keys(location, ask)?;
    }
    Ok(())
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
        let mut command = restic.command(&["init".to_string()]);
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

pub fn set_up(location: &str, ask: &mut Ask, plain: bool) -> Result<Made, String> {
    fits(location)?;
    if holds_home(location) {
        return Err(t(
            "Backups can't go in %s: it's your home folder, or holds it, and that's what they back up",
            &[&location],
        ));
    }
    let mut settings = Settings::read();
    let before = settings.location();
    let keys_before = fs::read(files::keys()).ok();
    let password = files::make_password()
        .map_err(|error| t("The password couldn't be made: %s", &[&error]))?;
    let set = (|| {
        ready(location, ask)?;
        settings
            .set("location", location)
            .map_err(|error| error.to_string())?;
        let restic = Restic::at(location);
        if restic.exists()? {
            return Ok(false);
        }
        create(&restic, plain).map(|()| true)
    })();
    match set {
        Ok(created) => {
            if before.as_deref() != Some(location) && schedule::usb_on() {
                schedule::usb(false)?;
                if location::drive(location).is_some() {
                    schedule::usb(true)?;
                }
            }
            Ok(Made { password, created })
        }
        Err(why) => {
            let _ = settings.set("location", before.as_deref().unwrap_or(""));
            put_back(&files::keys(), keys_before);
            match before {
                Some(before) => Err(t("%s; backups still go to %s", &[&why, &before])),
                None => Err(why),
            }
        }
    }
}
