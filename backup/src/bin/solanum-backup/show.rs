use std::path::Path;
use std::process::ExitCode;

use serde_json::{Value, json};
use solanum_backup::restic::{self, Restic};
use solanum_backup::settings::{self, Every, Settings};
use solanum_backup::status::Status;
use solanum_backup::{location, schedule, time};
use solanum_common::words::t;

use crate::jobs;

fn opened() -> Result<Restic, ExitCode> {
    Restic::open().map_err(|why| jobs::refused(&why, false))
}

pub fn list(json: bool) -> ExitCode {
    if !json {
        return jobs::plain(&["snapshots"]);
    }
    let restic = match opened() {
        Ok(restic) => restic,
        Err(code) => return code,
    };
    match restic.backups() {
        Ok(found) => {
            let all: Vec<Value> = found
                .iter()
                .map(|backup| json!({"id": backup.id, "time": time::stamp(backup.at), "paths": backup.paths}))
                .collect();
            println!("{}", Value::Array(all));
            ExitCode::SUCCESS
        }
        Err(why) => jobs::refused(&why, false),
    }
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
    match restic.entries(id, &location::clean(folder)) {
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

pub fn status() -> ExitCode {
    let seen = Status::read();
    let shown = json!({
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
