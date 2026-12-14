use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use solanum_common::run::Limit;
use solanum_common::words::t;
use solanum_common::{fs as safe, paths};

pub const SERVICE: &str = "solanum-backup.service";
pub const TIMER: &str = "solanum-backup.timer";
pub const USB: &str = "solanum-backup-usb.service";
const PROGRAM: &str = "/usr/bin/solanum-backup";
const LIMIT: u64 = 60;

pub fn folder() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|folder| folder.is_absolute())
        .unwrap_or_else(|| paths::home().join(".config"))
        .join("systemd/user")
}

pub fn path(name: &str) -> PathBuf {
    folder().join(name)
}

pub fn program() -> PathBuf {
    env::current_exe()
        .and_then(fs::canonicalize)
        .unwrap_or_else(|_| PathBuf::from(PROGRAM))
}

fn quoted(program: &Path) -> String {
    let named = program
        .to_str()
        .filter(|text| {
            !text
                .contains(|letter: char| letter.is_control() || matches!(letter, '"' | '\'' | '\\'))
        })
        .unwrap_or(PROGRAM);
    format!("\"{}\"", named.replace('%', "%%"))
}

fn described(text: &str) -> String {
    text.replace('%', "%%")
}

pub fn service(program: &Path) -> String {
    format!(
        "[Unit]\nDescription={}\n\n[Service]\nType=oneshot\nNice=10\nIOSchedulingClass=idle\nExecStart={} scheduled\n",
        described(&t("Back up your home folder when a backup is due", &[])),
        quoted(program)
    )
}

pub fn timer() -> String {
    format!(
        "[Unit]\nDescription={}\n\n[Timer]\nOnCalendar=hourly\nPersistent=true\nRandomizedDelaySec=10min\n\n[Install]\nWantedBy=timers.target\n",
        described(&t("Look every hour whether a backup is due", &[]))
    )
}

pub fn usb(mount: &str, program: &Path) -> String {
    format!(
        "[Unit]\nDescription={}\nRequires={mount}\nAfter={mount}\n\n[Service]\nType=oneshot\nNice=10\nIOSchedulingClass=idle\nExecStart={} usb run\n\n[Install]\nWantedBy={mount}\n",
        described(&t("Back up to the drive when it's plugged in", &[])),
        quoted(program)
    )
}

pub fn write(name: &str, text: &str) -> io::Result<()> {
    fs::create_dir_all(folder())?;
    safe::write(&path(name), text.as_bytes())
}

pub fn remove(name: &str) -> io::Result<()> {
    match fs::remove_file(path(name)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

pub fn systemctl(args: &[&str]) -> Result<(), String> {
    let mut all = vec!["--user"];
    all.extend_from_slice(args);
    let said = args.join(" ");
    match Limit::secs(LIMIT).english().capture("systemctl", &all) {
        Ok(output) if output.ok() => Ok(()),
        Ok(output) => Err(t(
            "systemctl --user %s didn't work: %s",
            &[&said, &output.errors().trim()],
        )),
        Err(error) => Err(t("systemctl --user %s didn't work: %s", &[&said, &error])),
    }
}

pub fn enabled(unit: &str) -> bool {
    systemctl(&["is-enabled", "--quiet", unit]).is_ok()
}

pub fn mount_unit(mount: &Path) -> Result<String, String> {
    let shown = mount.to_string_lossy();
    let output = Limit::secs(LIMIT)
        .capture("systemd-escape", &["-p", "--suffix=mount", "--", &shown])
        .map_err(|error| t("systemd-escape didn't work: %s", &[&error]))?;
    let unit = output.text().trim().to_string();
    if !output.ok() || unit.is_empty() || unit.contains(char::is_whitespace) {
        return Err(t("systemd-escape didn't name the unit of %s", &[&shown]));
    }
    Ok(unit)
}
