use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use solanum_backup::location::Prompt;
use solanum_backup::restic::{Backup, Entry, Restic};
use solanum_backup::settings::{Every, Settings};
use solanum_backup::status::Status as Seen;
use solanum_backup::{location, progress, schedule, setup, time, units};
use solanum_common::events::Events;
use solanum_common::paths;
use solanum_common::privilege;
use solanum_common::status::Status;
use solanum_common::tui::{self, Page, Row, Screen};
use solanum_common::words::t;

const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Default)]
struct Kept {
    backups: RefCell<Option<Result<Vec<Backup>, String>>>,
}

impl Kept {
    fn forget(&self) {
        self.backups.replace(None);
    }

    fn backups(&self, restic: &Restic) -> Result<Vec<Backup>, String> {
        if let Some(found) = self.backups.borrow().as_ref() {
            return found.clone();
        }
        let found = restic.backups();
        self.backups.replace(Some(found.clone()));
        found
    }
}

fn program() -> String {
    units::program().to_string_lossy().into_owned()
}

fn follow(screen: &mut Screen, title: &str, args: &[&str]) {
    match Events::spawn(&program(), args, LONGEST) {
        Ok(events) => {
            let _ = screen.follow(title, events);
        }
        Err(error) => screen.told(
            Status::Fail,
            &t("solanum-backup couldn't start: %s", &[&error]),
        ),
    }
}

fn located(value: &str, screen: &mut Screen, kept: &Kept) {
    let home = paths::home();
    let location = location::absolute(value.trim(), &home, &home);
    let made = {
        let mut ask = |prompt: &Prompt| screen.password(&t(prompt.label, &[])).ok().flatten();
        setup::set_up(&location, &mut ask, false)
    };
    kept.forget();
    match made {
        Ok(made) if made.password => screen.told(
            Status::Pass,
            &t(
                "Backups go to %s. Keep a copy of the backup password somewhere safe: without it, nobody can open them.",
                &[&location],
            ),
        ),
        Ok(_) => screen.told(Status::Pass, &t("Backups go to %s", &[&location])),
        Err(why) => screen.told(Status::Fail, &why),
    }
}

fn said(screen: &mut Screen, done: Result<String, String>) {
    match done {
        Ok(text) => screen.told(Status::Pass, &text),
        Err(text) => screen.told(Status::Fail, &text),
    }
}

fn last_words(seen: &Seen) -> String {
    match seen.last {
        Some(last) => time::when(last),
        None => t("None yet", &[]),
    }
}

fn walk(screen: &mut Screen, restic: &Restic, backup: &Backup, folder: &Path) {
    let backed = location::backed(folder, &paths::home(), &backup.paths);
    let found = match restic.entries(&backup.id, &backed) {
        Ok(found) => found,
        Err(why) => {
            screen.told(Status::Fail, &why);
            return;
        }
    };
    let when = time::when(backup.at);
    let title = t("%s in the backup of %s", &[&folder.display(), &when]);
    let (restic, backup, folder) = (restic.clone(), backup.clone(), folder.to_path_buf());
    let found = Rc::new(found);
    let page = Page::new(&title).fill(move || entry_rows(&restic, &backup, &folder, &found));
    if let Err(error) = screen.open(page) {
        screen.told(Status::Fail, &t("The page can't be shown: %s", &[&error]));
    }
}

fn put(screen: &mut Screen, backup: &Backup, path: &Path, copy: bool) {
    let shown = path.to_string_lossy();
    if shown.contains('\u{fffd}') {
        screen.told(
            Status::Fail,
            &t(
                "restic can't show this name as it is, so it can't be put back from here: put back the folder it's in",
                &[],
            ),
        );
        return;
    }
    let mut args = vec!["restore-path", &backup.id, &shown];
    if copy {
        args.push("--copy");
    }
    args.push("--events");
    follow(screen, &t("Putting back %s", &[&shown]), &args);
}

fn picked(screen: &mut Screen, restic: &Restic, backup: &Backup, entry: &Entry, path: &Path) {
    let (open, back, copy) = (
        t("Open", &[]),
        t("Put back", &[]),
        t("Put back as a copy", &[]),
    );
    let mut items = Vec::new();
    if entry.kind == "dir" {
        items.push(open.as_str());
    }
    items.extend([back.as_str(), copy.as_str()]);
    let what = match entry.kind {
        "dir" => t("A folder", &[]),
        "link" => t("A link", &[]),
        _ => t(
            "%s, changed %s",
            &[&progress::size(entry.size), &time::when(entry.at)],
        ),
    };
    let lines = [
        what.as_str(),
        &t(
            "Put back keeps what's there now beside it; a copy goes beside what's there now",
            &[],
        ),
    ];
    let Ok(Some(choice)) = screen.choose(&path.display().to_string(), &lines, &items) else {
        return;
    };
    if choice == open {
        walk(screen, restic, backup, path);
    } else if choice == back {
        put(screen, backup, path, false);
    } else if choice == copy {
        put(screen, backup, path, true);
    }
}

fn entry_rows(restic: &Restic, backup: &Backup, folder: &Path, found: &Rc<Vec<Entry>>) -> Vec<Row> {
    if found.is_empty() {
        return vec![Row::note(
            &t("Empty", &[]),
            &t("This folder held nothing", &[]),
        )];
    }
    found
        .iter()
        .map(|entry| {
            let path: PathBuf = folder.join(&entry.name);
            let (label, press) = match entry.kind {
                "dir" => (format!("{}/", entry.name), t("Open", &[])),
                _ => (entry.name.clone(), t("Put back", &[])),
            };
            let (restic, backup, entry) = (restic.clone(), backup.clone(), entry.clone());
            Row::button(&label, &press)
                .on_change(move |_, screen| picked(screen, &restic, &backup, &entry, &path))
        })
        .collect()
}

fn rows(kept: &Rc<Kept>) -> Vec<Row> {
    let settings = Settings::read();
    let location = settings.location();
    let mut rows = Vec::new();
    let held = Rc::clone(kept);
    rows.push(
        Row::text(
            &t("Where backups go", &[]),
            location.as_deref().unwrap_or(""),
        )
        .help(&t("A folder, a USB drive, s3:, b2: or rclone:", &[]))
        .on_change(move |value, screen| located(value, screen, &held)),
    );
    let Some(location) = location else {
        rows.push(Row::note(
            &t("Backups", &[]),
            &t("None yet. Say where they go first", &[]),
        ));
        return rows;
    };
    let seen = Seen::read();
    let status = seen.stale.then_some(Status::Warn);
    rows.push(Row::note(&t("Last backup", &[]), &last_words(&seen)).status(status));
    let held = Rc::clone(kept);
    rows.push(
        Row::button(&t("Back up now", &[]), &t("Start", &[])).on_change(move |_, screen| {
            follow(
                screen,
                &t("Backing up your home folder", &[]),
                &["run", "--events"],
            );
            held.forget();
        }),
    );
    let choices = [
        ("off", t("Off", &[])),
        ("daily", t("Once a day", &[])),
        ("hourly", t("Every hour", &[])),
    ];
    let choices: Vec<(&str, &str)> = choices
        .iter()
        .map(|(value, label)| (*value, label.as_str()))
        .collect();
    let every = seen.schedule.map_or("off", Every::word);
    rows.push(
        Row::choice(&t("Back up by itself", &[]), &choices, every).on_change(|value, screen| {
            let done = match Every::named(value) {
                Some(every) => schedule::set(every),
                None => schedule::off(),
            };
            said(screen, done);
        }),
    );
    rows.push(
        Row::toggle(&t("On battery too", &[]), settings.battery())
            .help(&t(
                "Back up by itself when the computer isn't on the charger",
                &[],
            ))
            .on_change(|value, screen| said(screen, schedule::battery(value == "yes"))),
    );
    if location::drive(&location).is_some() {
        rows.push(
            Row::toggle(&t("When the drive is plugged in", &[]), seen.usb)
                .on_change(|value, screen| said(screen, schedule::usb(value == "yes"))),
        );
    }
    rows.push(
        Row::button(&t("Backup password", &[]), &t("Show", &[])).on_change(|_, screen| {
            let root = privilege::root("backup").verb("password", &[]);
            if let Err(error) = screen.follow_root(&t("The backup password", &[]), root) {
                screen.told(Status::Fail, &t("Can't start backup-helper: %s", &[&error]));
            }
        }),
    );
    let restic = Restic::at(&location);
    let heading = t("Backups", &[]);
    match kept.backups(&restic) {
        Err(why) => rows.push(Row::note(&heading, &why)),
        Ok(found) if found.is_empty() => {
            rows.push(Row::note(&heading, &t("There are no backups yet", &[])))
        }
        Ok(found) => {
            for backup in found {
                let restic = restic.clone();
                let label = time::when(backup.at);
                rows.push(
                    Row::button(&label, &t("Open", &[]))
                        .on_change(move |_, screen| walk(screen, &restic, &backup, &paths::home())),
                );
            }
        }
    }
    rows
}

pub fn open() -> ExitCode {
    let kept = Rc::new(Kept::default());
    let page = Page::new(&t("Backups", &[])).fill(move || rows(&kept));
    match tui::run(page) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", t("The screen didn't work: %s", &[&error]));
            ExitCode::FAILURE
        }
    }
}
