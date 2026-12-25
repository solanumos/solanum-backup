use std::fs::{self, File};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use solanum_common::bus::Bus;
use solanum_common::bus::dunst::{Dunst, Notice, Urgency};
use solanum_common::bus::network::{NetworkManager, State};
use solanum_common::bus::upower::Upower;
use solanum_common::log;
use solanum_common::words::t;

use crate::files;
use crate::location;
use crate::restic::Restic;
use crate::settings::{Every, Settings};
use crate::time;
use crate::units::{self, SERVICE, TIMER, USB};

pub const APP: &str = "Backup";
const DAY: i64 = 20 * 3600;
const HOUR: i64 = 50 * 60;
const WEEK: i64 = 7 * 24 * 3600;
const AHEAD: i64 = 3600;

pub fn stamp(name: &str) -> PathBuf {
    files::state().join(name)
}

pub fn last() -> Option<i64> {
    time::modified(&stamp("last"))
}

pub fn note(name: &str, at: i64) {
    let path = stamp(name);
    let written = fs::create_dir_all(files::state()).and_then(|()| {
        let file = File::create(&path)?;
        let when = UNIX_EPOCH + Duration::from_secs(u64::try_from(at).unwrap_or(0));
        file.set_modified(when)
    });
    if let Err(error) = written {
        log::warn(format_args!("{} wasn't written: {error}", path.display()));
    }
}

pub fn noted_today(name: &str, now: i64) -> bool {
    time::modified(&stamp(name)).is_some_and(|at| time::same_day(at, now))
}

pub fn since() -> Option<i64> {
    let set = time::modified(&units::path(TIMER))?;
    Some(time::modified(&stamp("moved")).map_or(set, |moved| moved.max(set)))
}

pub fn moved(from_another: bool) {
    let _ = fs::remove_file(stamp("last"));
    if from_another {
        note("moved", time::now());
    }
}

pub fn offline(location: &str) -> bool {
    location::remote(location)
        && Bus::system()
            .and_then(|bus| NetworkManager::new(&bus).state())
            .is_ok_and(|state| match state {
                State::Unknown | State::Site | State::Online => false,
                State::Local => !nearby(location),
                _ => true,
            })
}

fn nearby(location: &str) -> bool {
    location.starts_with("sftp:") || location.starts_with("rest:")
}

pub fn due(last: Option<i64>, now: i64, every: Every) -> bool {
    let after = match every {
        Every::Daily => DAY,
        Every::Hourly => HOUR,
    };
    past(last, now).is_none_or(|last| now - last >= after)
}

fn past(at: Option<i64>, now: i64) -> Option<i64> {
    at.filter(|at| at - now <= AHEAD)
}

pub fn stale(last: Option<i64>, since: Option<i64>, now: i64) -> bool {
    past(last, now)
        .or(past(since, now))
        .is_some_and(|from| now - from >= WEEK)
}

pub fn schedule() -> Option<Every> {
    units::enabled(TIMER).then(|| Settings::read().every())
}

pub fn usb_on() -> bool {
    units::enabled(USB)
}

pub fn charger() -> bool {
    match Bus::system().and_then(|bus| Upower::new(&bus).on_battery()) {
        Ok(on_battery) => !on_battery,
        Err(_) => true,
    }
}

pub fn notify(summary: &str, body: &str, urgent: bool) {
    let urgency = if urgent {
        Urgency::Critical
    } else {
        Urgency::Normal
    };
    let notice = Notice::new(APP, summary, body).urgency(urgency);
    if let Err(error) = Bus::session().and_then(|bus| Dunst::new(&bus).notify(&notice)) {
        log::warn(format_args!("the notice {summary:?} wasn't shown: {error}"));
    }
}

pub fn told(settings: &Settings, every: Every) -> String {
    match (every, settings.battery()) {
        (Every::Hourly, true) => t(
            "Backups run every hour, when the backup location can be reached",
            &[],
        ),
        (Every::Hourly, false) => t(
            "Backups run every hour, while the computer is on the charger and the backup location can be reached",
            &[],
        ),
        (Every::Daily, true) => t(
            "Backups run once a day, when the backup location can be reached",
            &[],
        ),
        (Every::Daily, false) => t(
            "Backups run once a day, while the computer is on the charger and the backup location can be reached",
            &[],
        ),
    }
}

pub fn set(every: Every) -> Result<String, String> {
    Restic::open()?;
    let mut settings = Settings::read();
    settings
        .set("every", every.word())
        .map_err(|error| error.to_string())?;
    let program = units::program();
    units::write(SERVICE, &units::service(&program)).map_err(|error| error.to_string())?;
    units::write(TIMER, &units::timer()).map_err(|error| error.to_string())?;
    units::systemctl(&["daemon-reload"])?;
    units::systemctl(&["enable", "--now", TIMER])?;
    Ok(told(&settings, every))
}

pub fn off() -> Result<String, String> {
    if units::path(TIMER).exists() || units::enabled(TIMER) {
        units::systemctl(&["disable", "--now", TIMER]).map_err(|why| {
            t(
                "Backups still run by themselves: systemd didn't turn the timer off: %s",
                &[&why],
            )
        })?;
    }
    for name in [TIMER, SERVICE] {
        units::remove(name).map_err(|error| t("Backups still run by themselves: %s", &[&error]))?;
    }
    units::systemctl(&["daemon-reload"])?;
    Ok(t("Backups no longer run by themselves", &[]))
}

pub fn battery(on: bool) -> Result<String, String> {
    let mut settings = Settings::read();
    settings
        .set("battery", if on { "yes" } else { "no" })
        .map_err(|error| error.to_string())?;
    Ok(if on {
        t("Backups by themselves run on battery too", &[])
    } else {
        t("Backups by themselves wait for the charger", &[])
    })
}

pub fn usb(on: bool) -> Result<String, String> {
    if !on {
        let _ = units::systemctl(&["disable", USB]);
        units::remove(USB).map_err(|error| {
            t(
                "Backups still start when the drive is plugged in: %s",
                &[&error],
            )
        })?;
        units::systemctl(&["daemon-reload"])?;
        return Ok(t(
            "Backups no longer start when the drive is plugged in",
            &[],
        ));
    }
    let restic = Restic::open()?;
    let Some(mount) = location::drive(&restic.location) else {
        return Err(t(
            "The backup location isn't on a USB drive, under /media or /run/media",
            &[],
        ));
    };
    let unit = units::mount_unit(&mount)?;
    let _ = units::systemctl(&["disable", USB]);
    units::write(USB, &units::usb(&unit, &units::program())).map_err(|error| error.to_string())?;
    units::systemctl(&["daemon-reload"])?;
    units::systemctl(&["enable", USB])?;
    Ok(t(
        "Backups now start by themselves when %s is plugged in",
        &[&mount.display()],
    ))
}
