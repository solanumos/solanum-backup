use std::path::Path;
use std::process::ExitCode;

use serde_json::{Value, json};
use solanum_backup::restic::{self, Backup, Restic};
use solanum_backup::settings::{self, Every, Settings};
use solanum_backup::status::Status;
use solanum_backup::{location, schedule, time};
use solanum_common::words::t;
use solanum_common::{paths, print};

use crate::jobs;

fn opened() -> Result<Restic, ExitCode> {
    Restic::open().map_err(|why| jobs::refused(&why, false))
}

pub fn list(json: bool) -> ExitCode {
    if json && Settings::read().location().is_none() {
        println!("[]");
        return ExitCode::SUCCESS;
    }
    let restic = match opened() {
        Ok(restic) => restic,
        Err(code) => return code,
    };
    let found = match restic.backups() {
        Ok(found) => found,
        Err(why) => return jobs::refused(&why, false),
    };
    let home = paths::home();
    let named = |backup: &Backup| -> Vec<String> {
        backup
            .paths
            .iter()
            .map(|path| {
                location::shown(Path::new(path), &home)
                    .display()
                    .to_string()
            })
            .collect()
    };
    if json {
        let all: Vec<Value> = found
            .iter()
            .map(|backup| {
                json!({"id": backup.id, "time": time::stamp(backup.at),
                    "when": print::when(backup.at), "paths": named(backup)})
            })
            .collect();
        println!("{}", Value::Array(all));
    } else if found.is_empty() {
        println!("{}", t("There are no backups yet", &[]));
    } else {
        let rows = found.iter().map(|backup| {
            let when = match print::lit() {
                true => print::when(backup.at),
                false => time::stamp(backup.at),
            };
            vec![backup.id.clone(), when, named(backup).join(", ")]
        });
        print::columns(0, &rows.collect::<Vec<_>>());
    }
    ExitCode::SUCCESS
}

pub fn files(id: &str, folder: &str) -> ExitCode {
    if !restic::snapshot(id) {
        return jobs::refused(&t("%s isn't the ID of a backup", &[&id]), false);
    }
    let folder = Path::new(folder);
    if !folder.is_absolute() {
        return jobs::refused(&t("%s isn't a folder from /", &[&folder.display()]), false);
    }
    let restic = match opened() {
        Ok(restic) => restic,
        Err(code) => return code,
    };
    let listed = restic.entries(id, folder).and_then(|found| {
        if !found.is_empty() {
            return Ok(found);
        }
        let backed = restic.backed(id, folder);
        if backed == location::clean(folder) {
            return Ok(found);
        }
        restic.entries(id, &backed)
    });
    match listed {
        Ok(found) => {
            let all: Vec<Value> = found
                .iter()
                .map(|entry| {
                    json!({"name": entry.name, "kind": entry.kind, "size": entry.size, "time": time::stamp(entry.at)})
                })
                .collect();
            println!("{}", Value::Array(all));
            ExitCode::SUCCESS
        }
        Err(why) => jobs::refused(&why, false),
    }
}

fn state(seen: &Status) -> Value {
    let Some(location) = &seen.location else {
        return json!({"id": "last", "mark": "not-run", "label": t("There are no backups yet", &[]),
            "detail": t("Choose where they go, then back up", &[])});
    };
    let label = match seen.last {
        Some(last) => t("The last backup: %s", &[&print::when(last)]),
        None => t("Nothing is backed up yet", &[]),
    };
    let detail = match seen.stale {
        true => t(
            "It goes to %s. That's more than a week without one",
            &[location],
        ),
        false => t("It goes to %s", &[location]),
    };
    let mark = match (seen.last, seen.stale) {
        (_, true) => "warn",
        (Some(_), _) => "pass",
        (None, _) => "not-run",
    };
    json!({"id": "last", "mark": mark, "label": label, "detail": detail})
}

pub fn status() -> ExitCode {
    let seen = Status::read();
    let shown = json!({
        "state": [state(&seen)],
        "location": seen.location.unwrap_or_default(),
        "schedule": seen.schedule.map_or("off", Every::word),
        "usb": seen.usb,
        "battery": seen.battery,
        "last": seen.last.map(time::stamp).unwrap_or_default(),
        "stale": seen.stale,
        "charger": schedule::charger(),
    });
    println!("{shown}");
    ExitCode::SUCCESS
}

pub fn kept() -> ExitCode {
    let [daily, weekly, monthly] = Settings::read().kept();
    println!(
        "{}",
        t(
            "%d daily, %d weekly and %d monthly backups are kept",
            &[&daily, &weekly, &monthly]
        )
    );
    ExitCode::SUCCESS
}

pub fn keep(words: &[&str]) -> ExitCode {
    let Some(counts) = settings::counts(words) else {
        eprintln!(
            "{}",
            t(
                "keep takes three numbers from 0 to %d, not all 0: how many daily, weekly and monthly backups stay, such as 7 4 6",
                &[&settings::MOST_KEPT]
            )
        );
        return ExitCode::from(2);
    };
    if let Err(error) = Settings::read().keep(counts) {
        return jobs::refused(&error.to_string(), false);
    }
    let [daily, weekly, monthly] = counts;
    println!(
        "{}",
        t(
            "solanum-backup prune now keeps %d daily, %d weekly and %d monthly backups",
            &[&daily, &weekly, &monthly]
        )
    );
    ExitCode::SUCCESS
}
