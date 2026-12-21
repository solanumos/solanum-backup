use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use solanum_backup::progress::{self, Said, size};
use solanum_backup::restic::{self, Restic};
use solanum_backup::work::{self, Ran, STOPPED, Shown};
use solanum_backup::{files, location, put, schedule, settings::Settings, time};
use solanum_common::bus::Bus;
use solanum_common::bus::logind::{Hold, Inhibitor, Logind};
use solanum_common::events::{self, Event, Kind};
use solanum_common::paths;
use solanum_common::words::t;

const EVERY: Duration = Duration::from_millis(250);
const GUIDE: &str = "https://restic.readthedocs.io/en/stable/077_troubleshooting.html";

pub fn result(text: &str, items: &[&str], status: &str) {
    let mut all = items.to_vec();
    all.push(status);
    events::send(&Event::new(Kind::Result, text).with(&all));
}

pub fn refused(why: &str, events: bool) -> ExitCode {
    if events {
        result(why, &[], "FAIL");
    } else {
        eprintln!("{why}");
    }
    ExitCode::FAILURE
}

fn shown(events: bool) -> Shown {
    if events { Shown::Events } else { Shown::Plain }
}

fn listener(events: bool) -> impl FnMut(Said) {
    let mut sent: Option<Instant> = None;
    move |said| {
        if !events {
            return;
        }
        match said {
            Said::Status(status) => {
                if sent.is_some_and(|at| at.elapsed() < EVERY) {
                    return;
                }
                sent = Some(Instant::now());
                let items = status.items();
                let items: Vec<&str> = items.iter().map(String::as_str).collect();
                let event = Event::progress(&status.text(), status.permille(), 1000).with(&items);
                events::send(&event);
            }
            Said::Problem { item, text } => {
                let said = if item.is_empty() {
                    text
                } else {
                    t("%s couldn't be read: %s", &[&item, &text])
                };
                events::send(&Event::new(Kind::Warn, &said).with(&[&item]));
            }
            _ => {}
        }
    }
}

fn code(ran: &Ran, events: bool) -> ExitCode {
    if ran.stopped {
        return ExitCode::from(STOPPED);
    }
    match ran.code {
        Some(0) => ExitCode::SUCCESS,
        Some(restic::UNREADABLE) if events => ExitCode::SUCCESS,
        Some(code @ 1..=255) => ExitCode::from(code as u8),
        _ => ExitCode::FAILURE,
    }
}

fn number(summary: Option<&Map<String, Value>>, key: &str) -> u64 {
    summary
        .map(|summary| progress::number(summary, key))
        .unwrap_or(0)
}

fn awake() -> Option<Inhibitor> {
    let bus = Bus::system().ok()?;
    let why = t("A backup is running", &[]);
    Logind::new(&bus)
        .inhibit(&[Hold::Sleep], "solanum-backup", &why)
        .ok()
}

pub fn backup(restic: &Restic, events: bool) -> Ran {
    let home = location::real_home(&paths::home());
    let mut args: Vec<OsString> = vec![
        "backup".into(),
        home.clone().into_os_string(),
        "--exclude-caches".into(),
    ];
    for file in [files::shipped_excludes(), files::excludes()] {
        if file.is_file() {
            args.push(format!("--exclude-file={}", file.display()).into());
        }
    }
    if let Some(inside) = location::in_home(&restic.location, &home) {
        let mut exclude = OsString::from("--exclude=");
        exclude.push(restic::literal(inside.as_os_str()));
        args.push(exclude);
    }
    if events {
        events::send(&Event::new(
            Kind::Busy,
            &t("Backing up your home folder", &[]),
        ));
    }
    let _awake = awake();
    let began = time::now();
    let ran = work::run(restic, &args, shown(events), &mut listener(events));
    let ran = if ran.ok() && saved_nothing(restic, &ran, &home) {
        Ran::failed(t(
            "Nothing was backed up: restic saved no files from %s",
            &[&paths::home().display()],
        ))
    } else {
        ran
    };
    if ran.ok() {
        schedule::note("last", began);
    }
    ran
}

fn saved_nothing(restic: &Restic, ran: &Ran, home: &Path) -> bool {
    let files = match &ran.summary {
        Some(summary) => summary.get("total_files_processed").and_then(Value::as_u64),
        None => restic.files_saved(home),
    };
    files == Some(0)
}

pub fn run(events: bool) -> ExitCode {
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return refused(&why, events),
    };
    let ran = backup(&restic, events);
    let summary = ran.summary.as_ref();
    let files = number(summary, "total_files_processed");
    let bytes = number(summary, "total_bytes_processed");
    let added = number(summary, "data_added");
    let id = summary
        .and_then(|summary| summary.get("snapshot_id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let seconds = summary
        .and_then(|summary| summary.get("total_duration"))
        .and_then(Value::as_f64)
        .map(|seconds| format!("{seconds:.0}"))
        .unwrap_or_default();
    let (text, status) = if ran.stopped {
        (t("The backup was stopped", &[]), "SKIP")
    } else if !ran.ok() {
        (ran.why(&restic.location), "FAIL")
    } else if ran.code == Some(restic::UNREADABLE) {
        let text = if events {
            t(
                "Backed up, but %d files couldn't be read",
                &[&ran.problems.max(1)],
            )
        } else {
            t("Backed up, but some files couldn't be read", &[])
        };
        (text, "WARN")
    } else {
        (
            t(
                "Backed up %d files, %s, %s of it new",
                &[&files, &size(bytes), &size(added)],
            ),
            "PASS",
        )
    };
    if events {
        let (files, bytes, added) = (files.to_string(), bytes.to_string(), added.to_string());
        result(&text, &[id, &files, &bytes, &added, &seconds], status);
    } else if status != "PASS" {
        eprintln!("{text}");
    }
    code(&ran, events)
}

fn target(folder: &str) -> PathBuf {
    let path = Path::new(folder);
    if path.is_absolute() {
        return location::clean(path);
    }
    let here = env::current_dir().unwrap_or_else(|_| paths::home());
    location::clean(&here.join(path))
}

fn live(folder: &Path) -> bool {
    match (fs::metadata(folder), fs::metadata("/")) {
        (Ok(folder), Ok(root)) => (folder.dev(), folder.ino()) == (root.dev(), root.ino()),
        _ => false,
    }
}

fn unrestored(ran: &Ran, location: &str, folder: &Path) -> String {
    if restic::full(&ran.errors) {
        return t(
            "There's no room left in %s: free some room there, then try again",
            &[&folder.display()],
        );
    }
    ran.why(location)
}

fn restored(ran: &Ran) -> (u64, u64) {
    let summary = ran.summary.as_ref();
    (
        number(summary, "files_restored"),
        number(summary, "bytes_restored"),
    )
}

pub fn restore(id: &str, folder: &str, events: bool) -> ExitCode {
    if !restic::snapshot(id) {
        return refused(&t("%s isn't the ID of a backup", &[&id]), events);
    }
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return refused(&why, events),
    };
    let folder = target(folder);
    if live(&folder) {
        return refused(
            &t(
                "Restoring into %s would write over the files the backup was made from: solanum-backup restore-path ID PATH puts a file or folder back and keeps what's there beside it",
                &[&folder.display()],
            ),
            events,
        );
    }
    if events {
        let busy = t("Putting backup %s into %s", &[&id, &folder.display()]);
        events::send(&Event::new(Kind::Busy, &busy));
    }
    let home = location::clean(&paths::home());
    let real = restic.backed(id, &home);
    let (mut what, mut into) = (OsString::from(id), folder.clone());
    if real != home {
        what.push(":");
        what.push(&real);
        into.push(home.strip_prefix("/").unwrap_or(&home));
    }
    let args: Vec<OsString> = vec![
        "restore".into(),
        what,
        format!("--target={}", into.display()).into(),
    ];
    let ran = work::run(&restic, &args, shown(events), &mut listener(events));
    let (count, bytes) = restored(&ran);
    let (text, status) = if ran.stopped {
        (t("Putting the backup back was stopped", &[]), "SKIP")
    } else if !ran.ok() {
        (unrestored(&ran, &restic.location, &folder), "FAIL")
    } else if ran.problems > 0 {
        (
            t(
                "Put back, but %d files couldn't be written",
                &[&ran.problems],
            ),
            "WARN",
        )
    } else {
        (
            t(
                "Put back %d files, %s, into %s",
                &[&count, &size(bytes), &folder.display()],
            ),
            "PASS",
        )
    };
    if events {
        let (count, bytes) = (count.to_string(), bytes.to_string());
        result(&text, &[&count, &bytes], status);
    } else if status != "PASS" {
        eprintln!("{text}");
    }
    code(&ran, events)
}

pub fn put_back(id: &str, asked: &Path, copy: bool, events: bool) -> ExitCode {
    let home = paths::home();
    let typed = asked.strip_prefix("~").map(|rest| home.join(rest));
    let asked = typed.as_deref().unwrap_or(asked);
    if !restic::snapshot(id) {
        return refused(&t("%s isn't the ID of a backup", &[&id]), events);
    }
    if !asked.is_absolute() || !location::inside(asked, &home) {
        return refused(
            &t(
                "%s isn't a file or folder in your home folder",
                &[&asked.display()],
            ),
            events,
        );
    }
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return refused(&why, events),
    };
    let path = location::clean(asked);
    if events {
        let busy = t("Putting back %s", &[&path.display()]);
        events::send(&Event::new(Kind::Busy, &busy));
    }
    let work = match put::workspace(&home) {
        Ok(work) => work,
        Err(error) => {
            return refused(
                &t(
                    "A folder to put it back through couldn't be made: %s",
                    &[&error],
                ),
                events,
            );
        }
    };
    let backed = restic.backed(id, &path);
    let mut include = OsString::from("--include=");
    include.push(restic::literal(backed.as_os_str()));
    let args: Vec<OsString> = vec![
        "restore".into(),
        id.into(),
        format!("--target={}", work.display()).into(),
        include,
    ];
    let quiet = if events { Shown::Events } else { Shown::Errors };
    let ran = work::run(&restic, &args, quiet, &mut listener(events));
    if !ran.ok() || ran.problems > 0 {
        put::clear(&work);
        let (text, status) = if ran.stopped {
            (t("Putting it back was stopped", &[]), "SKIP")
        } else if ran.ok() {
            (
                t(
                    "%s couldn't be put back whole, so nothing changed",
                    &[&path.display()],
                ),
                "FAIL",
            )
        } else {
            (unrestored(&ran, &restic.location, &home), "FAIL")
        };
        if events {
            result(&text, &["", ""], status);
        } else {
            eprintln!("{text}");
        }
        if ran.ok() {
            return ExitCode::FAILURE;
        }
        return code(&ran, events);
    }
    let source = work.join(backed.strip_prefix("/").unwrap_or(&backed));
    let when = restic.when(id);
    let placed = put::place(&source, &path, &when, copy);
    put::clear(&work);
    let placed = match placed {
        Ok(placed) => placed,
        Err(why) => return refused(&why, events),
    };
    let aside = placed
        .aside
        .as_ref()
        .map(|aside| aside.display().to_string())
        .unwrap_or_default();
    let text = if copy {
        t(
            "%s from %s is back beside it, as %s",
            &[&path.display(), &when, &placed.path.display()],
        )
    } else if aside.is_empty() {
        t("%s is back as it was on %s", &[&path.display(), &when])
    } else {
        t(
            "%s is back as it was on %s, and what was there is now %s",
            &[&path.display(), &when, &aside],
        )
    };
    if events {
        result(&text, &[&placed.path.display().to_string(), &aside], "PASS");
    } else {
        println!("{text}");
    }
    ExitCode::SUCCESS
}

pub fn plain(args: &[&str]) -> ExitCode {
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return refused(&why, false),
    };
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let ran = work::run(&restic, &args, Shown::Plain, &mut |_| {});
    if !ran.ok() {
        eprintln!("{}", ran.why(&restic.location));
    }
    code(&ran, false)
}

fn watched(
    args: &[&str],
    busy: &str,
    through: Option<i32>,
    heard: &mut dyn FnMut(Said),
) -> Result<(Ran, String), ExitCode> {
    let restic = Restic::open().map_err(|why| refused(&why, true))?;
    events::send(&Event::new(Kind::Busy, busy));
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let ran = work::run(&restic, &args, Shown::Events, heard);
    if ran.stopped {
        result(&t("It was stopped", &[]), &[], "SKIP");
        return Err(ExitCode::from(STOPPED));
    }
    let errors = number(ran.summary.as_ref(), "num_errors");
    let let_through = through.is_some() && ran.code == through;
    if !ran.ok() && errors == 0 && !let_through {
        return Err(refused(&ran.why(&restic.location), true));
    }
    Ok((ran, restic.location))
}

fn log(text: &str) {
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        events::send(&Event::new(Kind::Log, line));
    }
}

pub fn check(events: bool) -> ExitCode {
    if !events {
        return plain(&["check"]);
    }
    let busy = t("Reading the backups through, to find damage", &[]);
    let ran = watched(&["check"], &busy, Some(1), &mut |said| {
        if let Said::Problem { text, .. } = said {
            log(&text);
        }
    });
    match ran {
        Err(code) => code,
        Ok((ran, _)) if ran.ok() => {
            result(&t("The backups are whole", &[]), &[], "PASS");
            ExitCode::SUCCESS
        }
        Ok(_) => refused(
            &t(
                "The backups are damaged. Start new ones in another place, so you have good ones, then repair these with restic's guide: %s",
                &[&GUIDE],
            ),
            true,
        ),
    }
}

fn forgotten(line: &str) -> Option<usize> {
    let groups: Vec<Value> = serde_json::from_str(line).ok()?;
    let gone = groups.iter().filter_map(|group| group["remove"].as_array());
    Some(gone.map(Vec::len).sum())
}

pub fn prune(events: bool) -> ExitCode {
    let [daily, weekly, monthly] = Settings::read().kept().map(|count| count.to_string());
    let args = [
        "forget",
        "--keep-daily",
        &daily,
        "--keep-weekly",
        &weekly,
        "--keep-monthly",
        &monthly,
        "--prune",
    ];
    if !events {
        return plain(&args);
    }
    let mut gone = 0;
    let busy = t("Deleting the backups past what's kept", &[]);
    let ran = watched(&args, &busy, None, &mut |said| {
        if let Said::Other(line) = said {
            match forgotten(&line) {
                Some(count) => gone += count,
                None => log(&line),
            }
        }
    });
    let (ran, location) = match ran {
        Ok(both) => both,
        Err(code) => return code,
    };
    if !ran.ok() {
        return refused(&ran.why(&location), true);
    }
    let text = match gone {
        0 => t("Nothing was past what's kept", &[]),
        1 => t("1 backup is gone, and the room only it took is free", &[]),
        _ => t(
            "%d backups are gone, and the room only they took is free",
            &[&gone],
        ),
    };
    result(&text, &[&gone.to_string()], "PASS");
    ExitCode::SUCCESS
}

pub fn mount(folder: &str) -> ExitCode {
    let folder = target(folder);
    plain(&["mount", &folder.to_string_lossy()])
}
