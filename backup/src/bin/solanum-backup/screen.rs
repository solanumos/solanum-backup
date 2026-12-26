use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use solanum_backup::restic::{Backup, Entry, Restic};
use solanum_backup::settings::{Every, Settings};
use solanum_backup::status::Status as Seen;
use solanum_backup::{location, progress, schedule, units};
use solanum_common::events::Events;
use solanum_common::status::Status;
use solanum_common::tui::{self, Page, Row, Screen};
use solanum_common::words::t;
use solanum_common::{paths, print, privilege};

const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);
const TICK: Duration = Duration::from_millis(400);
const SHORT: usize = 32;

#[derive(Default)]
struct Found {
    looks: u64,
    looking: bool,
    away: bool,
    backups: Option<Result<Vec<Backup>, String>>,
    seen: Option<Arc<Seen>>,
}

#[derive(Clone, Default)]
struct Kept(Arc<Mutex<Found>>);

impl Kept {
    fn found(&self) -> MutexGuard<'_, Found> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn seen(&self) -> Arc<Seen> {
        let mut found = self.found();
        let seen = found.seen.get_or_insert_with(|| Arc::new(Seen::read()));
        Arc::clone(seen)
    }

    fn changed(&self) {
        self.found().seen = None;
    }

    fn forget(&self) {
        let mut found = self.found();
        *found = Found {
            looks: found.looks + 1,
            ..Found::default()
        };
    }

    fn backups(&self, restic: &Restic) -> Option<Result<Vec<Backup>, String>> {
        let mut found = self.found();
        if found.away && location::reachable(&restic.location) {
            found.away = false;
            found.looking = false;
            found.backups = None;
        }
        if !found.looking {
            found.looking = true;
            let (kept, restic, at) = (self.clone(), restic.clone(), found.looks);
            thread::spawn(move || {
                let read = restic.backups();
                let mut found = kept.found();
                if found.looks == at {
                    found.away = read.is_err() && !location::reachable(&restic.location);
                    found.backups = Some(read);
                }
            });
        }
        found.backups.clone()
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
    let title = t("Where backups go", &[]);
    follow(screen, &title, &["init", "--events", "--", &location]);
    kept.forget();
}

fn said(screen: &mut Screen, done: Result<String, String>) {
    match done {
        Ok(text) => screen.told(Status::Pass, &text),
        Err(text) => screen.told(Status::Fail, &text),
    }
}

fn last(seen: &Seen) -> Row {
    let (when, status) = match (seen.last, seen.stale) {
        (Some(last), true) => (
            t("%s, more than a week ago", &[&print::when(last)]),
            Some(Status::Warn),
        ),
        (Some(last), false) => (print::when(last), Some(Status::Pass)),
        (None, _) => (t("None yet", &[]), None),
    };
    Row::note(&t("Last backup", &[]), &when).status(status)
}

fn from_home(path: &Path) -> String {
    match path.strip_prefix(paths::home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn short(text: &str) -> String {
    let long = text.chars().count();
    if long <= SHORT {
        return text.to_string();
    }
    let end: String = text.chars().skip(long - SHORT + 1).collect();
    let at = end.find('/').unwrap_or(0);
    format!("…{}", &end[at..])
}

fn walk(screen: &mut Screen, restic: &Restic, backup: &Backup, folder: &Path) {
    let found: Arc<OnceLock<Result<Vec<Entry>, String>>> = Arc::default();
    let (restic, backup, folder) = (restic.clone(), backup.clone(), folder.to_path_buf());
    let read = {
        let (found, restic) = (Arc::clone(&found), restic.clone());
        let (id, path) = (backup.id.clone(), backup.path(&folder));
        move || {
            let _ = found.set(restic.entries(&id, &path));
        }
    };
    thread::spawn(read);
    let title = match folder == paths::home() {
        true => t("Your home folder", &[]),
        false => short(&from_home(&folder)),
    };
    let from = t("Backup of %s", &[&print::when(backup.at)]);
    let page = Page::new(&title)
        .state(move || from.clone())
        .fill(move || match found.get() {
            None => vec![Row::note(&t("Looking", &[]), "")],
            Some(Err(why)) => vec![Row::note(why, "").status(Some(Status::Fail))],
            Some(Ok(found)) => entry_rows(&restic, &backup, &folder, found),
        })
        .every(TICK);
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
    let title = t("Putting back %s", &[&short(&from_home(path))]);
    follow(screen, &title, &args);
}

fn picked(screen: &mut Screen, restic: &Restic, backup: &Backup, entry: &Entry, path: &Path) {
    let (open, back, copy) = (
        t("Open", &[]),
        t("Put it back", &[]),
        t("Put it back as a copy", &[]),
    );
    let mut items = Vec::new();
    if entry.kind == "dir" {
        items.push(open.as_str());
    }
    items.extend([back.as_str(), copy.as_str()]);
    let from = print::when(backup.at);
    let what = match entry.kind {
        "dir" => t("A folder, from the backup of %s", &[&from]),
        "link" => t("A link, from the backup of %s", &[&from]),
        _ => t(
            "%s, changed %s, from the backup of %s",
            &[&progress::size(entry.size), &print::when(entry.at), &from],
        ),
    };
    let lines = [
        what.as_str(),
        "",
        &t(
            "Put back, it takes its old place, and what's there now stays beside it. A copy goes beside what's there now.",
            &[],
        ),
    ];
    let Ok(Some(choice)) = screen.choose(&from_home(path), &lines, &items) else {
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

fn entry_rows(restic: &Restic, backup: &Backup, folder: &Path, found: &[Entry]) -> Vec<Row> {
    if found.is_empty() {
        return vec![Row::note(&t("This folder held nothing", &[]), "")];
    }
    found
        .iter()
        .map(|entry| {
            let path: PathBuf = folder.join(&entry.name);
            let (label, size) = match entry.kind {
                "dir" => (format!("{}/", entry.name), String::new()),
                _ => (entry.name.clone(), progress::size(entry.size)),
            };
            let detail = format!("{size:>10}  {}", print::when(entry.at));
            let (restic, backup, entry) = (restic.clone(), backup.clone(), entry.clone());
            Row::opens(&label)
                .detail(&detail)
                .on_change(move |_, screen| picked(screen, &restic, &backup, &entry, &path))
        })
        .collect()
}

fn place(location: &str, kept: &Kept) -> Row {
    let held = kept.clone();
    let help = "A folder, a USB drive, or a place online that starts with s3:, b2: or rclone:";
    Row::text(&t("Where backups go", &[]), location)
        .help(&t(help, &[]))
        .on_change(move |value, screen| located(value, screen, &held))
}

fn by_itself(kept: &Kept, settings: &Settings, seen: &Seen, location: &str) -> Vec<Row> {
    let choices = [
        ("off", t("Off", &[])),
        ("daily", t("Once a day", &[])),
        ("hourly", t("Every hour", &[])),
    ];
    let choices: Vec<(&str, &str)> = choices
        .iter()
        .map(|(value, label)| (*value, label.as_str()))
        .collect();
    let set = |change: fn(&str) -> Result<String, String>| {
        let held = kept.clone();
        move |value: &str, screen: &mut Screen| {
            said(screen, change(value));
            held.changed();
        }
    };
    let every = seen.schedule.map_or("off", Every::word);
    let mut rows = vec![
        Row::choice(&t("Back up by itself", &[]), &choices, every)
            .help(&t(
                "While the computer is on, and on the charger unless On battery too is on. It also tells you when there's been none for a week",
                &[],
            ))
            .on_change(set(|value| match Every::named(value) {
                Some(every) => schedule::set(every),
                None => schedule::off(),
            })),
    ];
    if seen.schedule.is_some() {
        rows.push(
            Row::toggle(&t("On battery too", &[]), settings.battery())
                .help(&t(
                    "A backup works the disk, so it uses up the battery sooner",
                    &[],
                ))
                .on_change(set(|value| schedule::battery(value == "yes"))),
        );
    }
    if location::drive(location).is_some() {
        rows.push(
            Row::toggle(&t("When the drive is plugged in", &[]), seen.usb)
                .on_change(set(|value| schedule::usb(value == "yes"))),
        );
    }
    rows
}

fn password() -> Row {
    Row::button(&t("Backup password", &[]), &t("Show", &[]))
        .help(&t(
            "Keep a copy somewhere safe: without it nobody can read the backups",
            &[],
        ))
        .on_change(|_, screen| {
            let root = privilege::root("backup").verb("password", &[]);
            if let Err(error) = screen.follow_root(&t("The backup password", &[]), root) {
                screen.told(Status::Fail, &t("Can't start backup-helper: %s", &[&error]));
            }
        })
}

fn rows(kept: &Kept) -> Vec<Row> {
    let settings = Settings::read();
    let Some(location) = settings.location() else {
        let none = t("There are no backups yet: say where they go first", &[]);
        return vec![Row::note(&none, ""), place("", kept)];
    };
    let seen = kept.seen();
    let held = kept.clone();
    let mut rows = vec![
        last(&seen),
        Row::button(&t("Back up now", &[]), &t("Start", &[])).on_change(move |_, screen| {
            follow(
                screen,
                &t("Backing up your home folder", &[]),
                &["run", "--events"],
            );
            held.forget();
        }),
        Row::heading(&t("By itself", &[])),
    ];
    rows.extend(by_itself(kept, &settings, &seen, &location));
    rows.push(Row::heading(&t("Where they go", &[])));
    rows.extend([place(&location, kept), password()]);
    rows.push(Row::heading(&t("Put something back from", &[])));
    let restic = Restic::at(&location);
    match kept.backups(&restic) {
        None => rows.push(Row::note(&t("Looking", &[]), "")),
        Some(Err(why)) => rows.push(Row::note(&why, "").status(Some(Status::Fail))),
        Some(Ok(found)) if found.is_empty() => {
            rows.push(Row::note(&t("There are no backups yet", &[]), ""))
        }
        Some(Ok(found)) => {
            for backup in found {
                let restic = restic.clone();
                rows.push(
                    Row::opens(&print::when(backup.at))
                        .on_change(move |_, screen| walk(screen, &restic, &backup, &paths::home())),
                );
            }
        }
    }
    rows
}

pub fn open() -> ExitCode {
    let kept = Kept::default();
    let page = Page::new(&t("Backups", &[]))
        .about(&t(
            "Your home folder, kept somewhere else and encrypted",
            &[],
        ))
        .fill(move || rows(&kept))
        .every(TICK);
    match tui::run(page) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", t("The screen didn't work: %s", &[&error]));
            ExitCode::FAILURE
        }
    }
}
