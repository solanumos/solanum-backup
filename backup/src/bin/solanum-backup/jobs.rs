use std::cell::RefCell;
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
use solanum_common::events::{self, Answer, Event, Kind};
use solanum_common::print::{self, Told};
use solanum_common::words::t;
use solanum_common::{log, paths};

const EVERY: Duration = Duration::from_millis(250);
const GUIDE: &str = "https://restic.readthedocs.io/en/stable/077_troubleshooting.html";

pub struct Voice {
    events: bool,
    told: RefCell<Told>,
}

impl Voice {
    pub fn new(events: bool) -> Voice {
        Voice {
            events,
            told: RefCell::default(),
        }
    }

    pub fn speaks(&self) -> bool {
        self.events || print::lit()
    }

    fn shown(&self) -> Shown {
        match (self.events, print::lit()) {
            (true, _) => Shown::Events,
            (false, true) => Shown::Told,
            (false, false) => Shown::Plain,
        }
    }

    pub fn say(&self, event: &Event) {
        match self.events {
            true => events::send(event),
            false => {
                self.told.borrow_mut().heard(event);
            }
        }
    }

    fn busy(&self, text: &str) {
        self.say(&Event::new(Kind::Busy, text));
    }

    pub fn result(&self, text: &str, items: &[&str], status: &str) {
        let mut all = items.to_vec();
        all.push(status);
        self.say(&Event::new(Kind::Result, text).with(&all));
    }

    pub fn refused(&self, why: &str) -> ExitCode {
        match self.speaks() {
            true => self.result(why, &[], "FAIL"),
            false => eprintln!("{why}"),
        }
        ExitCode::FAILURE
    }

    fn listener(&self) -> impl FnMut(Said) + '_ {
        let mut sent: Option<Instant> = None;
        move |said| {
            if !self.speaks() {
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
                    let event = Event::progress(&status.text(), status.permille(), 1000);
                    self.say(&event.with(&items));
                }
                Said::Problem { item, text } => {
                    let said = if item.is_empty() {
                        text
                    } else {
                        t("%s couldn't be read: %s", &[&item, &text])
                    };
                    self.say(&Event::new(Kind::Warn, &said).with(&[&item]));
                }
                _ => {}
            }
        }
    }
}

pub fn refused(why: &str, events: bool) -> ExitCode {
    Voice::new(events).refused(why)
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

fn awake(why: &str) -> Option<Inhibitor> {
    let bus = Bus::system().ok()?;
    Logind::new(&bus)
        .inhibit(&[Hold::Sleep], "solanum-backup", why)
        .ok()
}

pub fn backup(restic: &Restic, voice: &Voice) -> Ran {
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
    voice.busy(&t("Backing up your home folder", &[]));
    let _awake = awake(&t("A backup is running", &[]));
    let began = time::now();
    let ran = work::run(restic, &args, voice.shown(), &mut voice.listener());
    let ran = match empty(restic, &ran, &home) {
        Some(id) => {
            restic.forget(&id);
            Ran::failed(t(
                "Nothing was backed up: restic saved no files from %s",
                &[&paths::home().display()],
            ))
        }
        None => ran,
    };
    let goes = Settings::read().location();
    if ran.ok() && goes.as_deref() == Some(restic.location.as_str()) {
        schedule::note("last", began);
        keep_mount(&restic.location);
    }
    ran
}

fn keep_mount(location: &str) {
    let mounted = location::mount_of(location);
    let mut settings = Settings::read();
    if Path::new(&mounted).parent().is_some() && settings.mounted() != mounted {
        if let Err(error) = settings.set("mounted", &mounted) {
            log::warn(format_args!(
                "the disk of the backups wasn't noted: {error}"
            ));
        }
    }
}

fn empty(restic: &Restic, ran: &Ran, home: &Path) -> Option<String> {
    if !ran.ok() {
        return None;
    }
    let (id, files) = match &ran.summary {
        Some(summary) => {
            let id = summary.get("snapshot_id").and_then(Value::as_str);
            let files = summary.get("total_files_processed")?.as_u64()?;
            (id.unwrap_or_default().to_string(), files)
        }
        None => restic.last(home)?,
    };
    (files == 0).then_some(id)
}

pub fn run(events: bool) -> ExitCode {
    let voice = Voice::new(events);
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return voice.refused(&why),
    };
    let ran = backup(&restic, &voice);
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
        let text = match ran.problems {
            _ if !voice.speaks() => t("Backed up, but some files couldn't be read", &[]),
            0 | 1 => t("Backed up, but 1 file couldn't be read", &[]),
            many => t("Backed up, but %d files couldn't be read", &[&many]),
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
    if voice.speaks() {
        let (files, bytes, added) = (files.to_string(), bytes.to_string(), added.to_string());
        voice.result(&text, &[id, &files, &bytes, &added, &seconds], status);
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
    let voice = Voice::new(events);
    if !restic::snapshot(id) {
        return voice.refused(&t("%s isn't the ID of a backup", &[&id]));
    }
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return voice.refused(&why),
    };
    let folder = target(folder);
    if live(&folder) {
        return voice.refused(&t(
            "Restoring into %s would write over the files the backup was made from: solanum-backup restore-path ID PATH puts a file or folder back and keeps what's there beside it",
            &[&folder.display()],
        ));
    }
    voice.busy(&t("Putting backup %s into %s", &[&id, &folder.display()]));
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
    let ran = work::run(&restic, &args, voice.shown(), &mut voice.listener());
    let (count, bytes) = restored(&ran);
    let (text, status) = if ran.stopped {
        (t("Putting the backup back was stopped", &[]), "SKIP")
    } else if !ran.ok() {
        (unrestored(&ran, &restic.location, &folder), "FAIL")
    } else if ran.problems == 1 {
        (t("Put back, but 1 file couldn't be written", &[]), "WARN")
    } else if ran.problems > 1 {
        (
            t(
                "Put back, but %d files couldn't be written",
                &[&ran.problems],
            ),
            "WARN",
        )
    } else if count == 1 {
        (
            t(
                "Put back 1 file, %s, into %s",
                &[&size(bytes), &folder.display()],
            ),
            "PASS",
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
    if voice.speaks() {
        let (count, bytes) = (count.to_string(), bytes.to_string());
        voice.result(&text, &[&count, &bytes], status);
    } else if status != "PASS" {
        eprintln!("{text}");
    }
    code(&ran, events)
}

pub fn put_back(id: &str, asked: &Path, copy: bool, events: bool) -> ExitCode {
    let voice = Voice::new(events);
    let home = paths::home();
    let typed = asked.strip_prefix("~").map(|rest| home.join(rest));
    let asked = typed.as_deref().unwrap_or(asked);
    if !restic::snapshot(id) {
        return voice.refused(&t("%s isn't the ID of a backup", &[&id]));
    }
    if !asked.is_absolute() || !location::inside(asked, &home) {
        return voice.refused(&t(
            "%s isn't a file or folder in your home folder",
            &[&asked.display()],
        ));
    }
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return voice.refused(&why),
    };
    let path = location::clean(asked);
    voice.busy(&t("Putting back %s", &[&path.display()]));
    put::tidy(&home);
    let work = match put::workspace(&home) {
        Ok(work) => work,
        Err(error) => {
            return voice.refused(&t(
                "A folder to put it back through couldn't be made: %s",
                &[&error],
            ));
        }
    };
    let backup = restic.backup(id);
    let backed = match &backup {
        Some(backup) => backup.path(&path),
        None => path.clone(),
    };
    let mut include = OsString::from("--include=");
    include.push(restic::literal(backed.as_os_str()));
    let args: Vec<OsString> = vec![
        "restore".into(),
        id.into(),
        format!("--target={}", work.path.display()).into(),
        include,
    ];
    let quiet = match voice.shown() {
        Shown::Plain => Shown::Errors,
        shown => shown,
    };
    let ran = work::run(&restic, &args, quiet, &mut voice.listener());
    if !ran.ok() || ran.problems > 0 {
        work.clear();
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
        match voice.speaks() {
            true => voice.result(&text, &["", ""], status),
            false => eprintln!("{text}"),
        }
        if ran.ok() {
            return ExitCode::FAILURE;
        }
        return code(&ran, events);
    }
    let source = work.path.join(backed.strip_prefix("/").unwrap_or(&backed));
    let when = match &backup {
        Some(backup) => time::when(backup.at),
        None => t("backup %s", &[&id]),
    };
    let placed = put::place(&source, &path, &when, copy);
    work.clear();
    let placed = match placed {
        Ok(placed) => placed,
        Err(why) => return voice.refused(&why),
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
    match voice.speaks() {
        true => voice.result(&text, &[&placed.path.display().to_string(), &aside], "PASS"),
        false => println!("{text}"),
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

fn log(voice: &Voice, text: &str) {
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        voice.say(&Event::new(Kind::Log, line));
    }
}

fn step(
    voice: &Voice,
    restic: &Restic,
    args: &[&str],
    busy: &str,
    heard: &mut dyn FnMut(Said),
) -> Ran {
    if voice.speaks() {
        voice.busy(busy);
    }
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    work::run(restic, &args, voice.shown(), heard)
}

fn ended(voice: &Voice, ran: &Ran, why: &str) -> ExitCode {
    if !voice.speaks() {
        eprintln!("{why}");
        return code(ran, false);
    }
    if ran.stopped {
        voice.result(why, &[], "SKIP");
        return ExitCode::from(STOPPED);
    }
    voice.refused(why)
}

pub fn check(events: bool) -> ExitCode {
    let voice = Voice::new(events);
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return voice.refused(&why),
    };
    let online = location::remote(&restic.location);
    let (args, busy) = match online {
        true => (
            &["check"][..],
            t("Looking whether anything is missing from the backups", &[]),
        ),
        false => (
            &["check", "--read-data"][..],
            t(
                "Reading the backups through, to find damage. With big ones that takes hours",
                &[],
            ),
        ),
    };
    let _awake = awake(&t("The backups are being checked", &[]));
    let ran = step(&voice, &restic, args, &busy, &mut |said| {
        if let Said::Problem { text, .. } = said {
            log(&voice, &text);
        }
    });
    if ran.ok() {
        let text = match online {
            true => t(
                "Nothing is missing. What's inside the files wasn't read: that would download all of them",
                &[],
            ),
            false => t("The backups are whole", &[]),
        };
        if voice.speaks() {
            voice.result(&text, &[], "PASS");
        }
        return code(&ran, events);
    }
    if ran.stopped || !voice.speaks() || ran.code != Some(1) || ran.problems == 0 {
        return ended(&voice, &ran, &ran.why(&restic.location));
    }
    if restic.exists() != Ok(true) {
        return voice.refused(&t(
            "The check lost touch with the backups at %s. Check again once they can be reached",
            &[&restic.location],
        ));
    }
    voice.refused(&t(
        "The backups are damaged. Start new ones in another place, so you have good ones, then repair these with restic's guide: %s",
        &[&GUIDE],
    ))
}

fn forgotten(line: &str) -> Option<usize> {
    let groups: Vec<Value> = serde_json::from_str(line).ok()?;
    let gone = groups.iter().filter_map(|group| group["remove"].as_array());
    Some(gone.map(Vec::len).sum())
}

fn agreed() -> bool {
    let go = t("Delete", &[]);
    let question = t(
        "Delete the backups past the numbers above? It can't be undone",
        &[],
    );
    let asked = Event::new(Kind::Choose, &question).with(&[&go]);
    events::ask(&asked) == Answer::Given(go)
}

pub fn prune(events: bool) -> ExitCode {
    let voice = Voice::new(events);
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return voice.refused(&why),
    };
    if events && !agreed() {
        return ExitCode::SUCCESS;
    }
    let [daily, weekly, monthly] = Settings::read().kept().map(|count| count.to_string());
    let forget = [
        "forget",
        "--keep-daily",
        &daily,
        "--keep-weekly",
        &weekly,
        "--keep-monthly",
        &monthly,
    ];
    let mut gone = 0;
    let mut heard = |said| {
        if let Said::Other(line) = said {
            match forgotten(&line) {
                Some(count) => gone += count,
                None => log(&voice, &line),
            }
        }
    };
    let mut part = false;
    let busy = t("Deleting the backups past what's kept", &[]);
    let mut ran = step(&voice, &restic, &forget, &busy, &mut heard);
    if ran.ok() {
        let busy = t("Freeing the room only they took", &[]);
        ran = step(&voice, &restic, &["prune"], &busy, &mut heard);
        if !ran.ok() && !ran.stopped && restic::full(&ran.errors) {
            let args = ["prune", "--max-repack-size", "0"];
            ran = step(&voice, &restic, &args, &busy, &mut heard);
            if ran.ok() {
                let again = step(&voice, &restic, &["prune"], &busy, &mut heard);
                part = !again.stopped && restic::full(&again.errors);
                if !part {
                    ran = again;
                }
            }
        }
    }
    if !ran.ok() {
        let why = match !ran.stopped && restic::full(&ran.errors) {
            true => t(
                "The backup location is full, and deleting old backups needs a little room too: free some there, or start new backups in another place",
                &[],
            ),
            false => ran.why(&restic.location),
        };
        return ended(&voice, &ran, &why);
    }
    if part {
        let text = t(
            "The older backups are gone, but the place is too full to free all of their room. Free a little there, then delete the older ones again",
            &[],
        );
        match voice.speaks() {
            true => voice.result(&text, &[&gone.to_string()], "WARN"),
            false => eprintln!("{text}"),
        }
        return ExitCode::SUCCESS;
    }
    if !voice.speaks() {
        return code(&ran, events);
    }
    let text = match gone {
        0 => t("Nothing was past what's kept", &[]),
        1 => t("1 backup is gone, and the room only it took is free", &[]),
        _ => t(
            "%d backups are gone, and the room only they took is free",
            &[&gone],
        ),
    };
    voice.result(&text, &[&gone.to_string()], "PASS");
    ExitCode::SUCCESS
}

pub fn mount(folder: &str) -> ExitCode {
    let folder = target(folder);
    plain(&["mount", &folder.to_string_lossy()])
}
