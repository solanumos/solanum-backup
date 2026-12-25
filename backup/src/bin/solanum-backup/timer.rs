use std::process::ExitCode;

use solanum_backup::restic::{self, Restic};
use solanum_backup::settings::{Every, Settings};
use solanum_backup::{location, schedule, time};
use solanum_common::words::t;

use crate::jobs;

fn said(done: Result<String, String>) -> ExitCode {
    match done {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(why) => jobs::refused(&why, false),
    }
}

pub fn every(word: &str) -> ExitCode {
    match (word, Every::named(word)) {
        ("off", _) => said(schedule::off()),
        (_, Some(every)) => said(schedule::set(every)),
        _ => crate::misused(&["schedule", word]),
    }
}

pub fn battery(word: &str) -> ExitCode {
    match word {
        "on" => said(schedule::battery(true)),
        "off" => said(schedule::battery(false)),
        _ => crate::misused(&["battery", word]),
    }
}

pub fn usb(word: &str) -> ExitCode {
    match word {
        "on" => said(schedule::usb(true)),
        "off" => said(schedule::usb(false)),
        "run" => usb_run(),
        _ => crate::misused(&["usb", word]),
    }
}

fn usb_run() -> ExitCode {
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return jobs::refused(&why, false),
    };
    schedule::notify(
        &t("Backup started", &[]),
        &t("Leave the drive plugged in", &[]),
        false,
    );
    let ran = jobs::backup(&restic, &jobs::Voice::new(false));
    let finished = time::when(time::now());
    if ran.stopped {
        schedule::notify(&t("Backup stopped", &[]), &t("It didn't finish", &[]), true);
        return ExitCode::FAILURE;
    }
    match ran.code {
        Some(0) => {
            schedule::notify(
                &t("Backup done", &[]),
                &t(
                    "%s: your home folder is on the drive. Eject the drive before you take it out",
                    &[&finished],
                ),
                false,
            );
            ExitCode::SUCCESS
        }
        Some(restic::UNREADABLE) => {
            schedule::notify(
                &t("Backup done with a warning", &[]),
                &t(
                    "%s: some files couldn't be read. solanum-backup run in a terminal says which",
                    &[&finished],
                ),
                false,
            );
            ExitCode::SUCCESS
        }
        _ => {
            schedule::notify(&t("Backup failed", &[]), &ran.why(&restic.location), true);
            ExitCode::FAILURE
        }
    }
}

fn remind(settings: &Settings, last: Option<i64>, now: i64) {
    if !schedule::stale(last, schedule::since(), now) || schedule::noted_today("told", now) {
        return;
    }
    let how = schedule::told(settings, settings.every());
    let body = match last {
        Some(last) => t("The last one was on %s. %s.", &[&time::date(last), &how]),
        None => t("There's no backup yet. %s.", &[&how]),
    };
    schedule::notify(&t("No backup for a week", &[]), &body, false);
    schedule::note("told", now);
}

fn failed_today(now: i64, why: &str) {
    if schedule::noted_today("failed", now) {
        return;
    }
    let body = t("%s. It tries again later on its own.", &[&why]);
    schedule::notify(&t("Today's backup failed", &[]), &body, true);
    schedule::note("failed", now);
}

pub fn scheduled() -> ExitCode {
    let settings = Settings::read();
    let now = time::now();
    let last = schedule::last();
    if !schedule::due(last, now, settings.every()) {
        return ExitCode::SUCCESS;
    }
    let mut code = ExitCode::SUCCESS;
    if let Some(where_to) = settings.location() {
        let power = settings.battery() || schedule::charger();
        if power && location::reachable(&where_to) && !schedule::offline(&where_to) {
            let restic = Restic::at(&where_to);
            let ran = jobs::backup(&restic, &jobs::Voice::new(false));
            if ran.ok() {
                return ExitCode::SUCCESS;
            }
            if !ran.stopped && ran.code != Some(restic::LOCKED) {
                failed_today(now, &ran.why(&where_to));
            }
            code = ExitCode::FAILURE;
        }
    }
    remind(&settings, last, now);
    code
}
