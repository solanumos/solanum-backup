mod jobs;
mod screen;
mod setup;
mod show;
mod timer;

use std::env;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::ExitCode;

use solanum_common::words::{self, t};
use solanum_common::{log, run, tui};

const SPEAKING: [&str; 8] = [
    "init",
    "run",
    "restore",
    "restore-path",
    "check",
    "prune",
    "keys",
    "password",
];
const OPTIONS: [&str; 5] = ["--json", "--events", "--copy", "--tui", "--help"];
const USAGE: &str = "usage: solanum-backup [--tui]
       solanum-backup init LOCATION [--events]
                                           set up where backups go: a folder, a USB drive, s3:, b2: or rclone:
       solanum-backup run [--events]       back up your home folder now
       solanum-backup list [--json]        the backups, newest first
       solanum-backup files ID FOLDER --json
                                           what a folder held in a backup
       solanum-backup restore ID FOLDER [--events]
                                           put a whole backup into a folder
       solanum-backup restore-path ID PATH [--copy] [--events]
                                           put a file or folder of your home back as it was, keeping
                                           what's there now beside it, or put it back as a copy
       solanum-backup mount FOLDER         browse the backups as files
       solanum-backup check [--events]     read the backups through, to find damage
       solanum-backup prune [--events]     keep the backups keep names, drop the rest
       solanum-backup keep [DAILY WEEKLY MONTHLY]
                                           show or set how many daily, weekly and monthly backups prune keeps
       solanum-backup schedule daily|hourly|off
                                           back up by itself, while on the charger unless battery is on
       solanum-backup battery on|off       back up by itself on battery too
       solanum-backup usb on|off           back up by itself when the backup drive is plugged in
       solanum-backup status --json        where backups go, the last one and when they run
       solanum-backup keys [--events]      type the keys for an s3: or b2: location again
       solanum-backup password [--events]  show the backup password, after an administrator's password

Your settings are in ~/.config/solanum/backup: backup.conf, the password, which only
you can read, the keys of a cloud location and excludes, your own patterns to leave out.
Keep a copy of the password somewhere safe: without it the backups can't be read.";

pub fn usage() -> ExitCode {
    eprintln!("{}", t(USAGE, &[]));
    ExitCode::from(2)
}

fn none() -> ExitCode {
    if env::var_os("WAYLAND_DISPLAY").is_some() {
        match run::detach("solanum-settings", &["open", "backups"]) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
            Err(_) => {}
        }
    }
    if tui::usable() {
        return screen::open();
    }
    usage()
}

fn unreadable(word: &OsStr) -> ExitCode {
    eprintln!(
        "{}",
        t(
            "%s has letters solanum-backup can't read",
            &[&Path::new(word).display()]
        )
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    log::start("solanum-backup");
    words::start("solanum-backup");
    let (mut words, mut options, mut ended) = (Vec::new(), Vec::new(), false);
    for arg in env::args_os().skip(1) {
        if ended {
            words.push(arg);
        } else if arg == "--" {
            ended = true;
        } else if arg == "-h" {
            options.push("--help".to_string());
        } else if arg.as_bytes().starts_with(b"-") && arg.len() > 1 {
            let Some(option) = arg.to_str().filter(|option| OPTIONS.contains(option)) else {
                let shown = Path::new(&arg).display();
                eprintln!("{}", t("solanum-backup has no option %s", &[&shown]));
                return usage();
            };
            options.push(option.to_string());
        } else {
            words.push(arg);
        }
    }
    let has = |name: &str| options.iter().any(|option| option == name);
    if has("--help") {
        println!("{}", t(USAGE, &[]));
        return ExitCode::SUCCESS;
    }
    if has("--tui") {
        return match (words.is_empty(), options.len()) {
            (true, 1) => screen::open(),
            _ => usage(),
        };
    }
    let first = words.first().and_then(|word| word.to_str()).unwrap_or("");
    let (json, events, copy) = (has("--json"), has("--events"), has("--copy"));
    let wrong = (json && !matches!(first, "list" | "status" | "files"))
        || (events && !SPEAKING.contains(&first))
        || (copy && first != "restore-path");
    if wrong {
        return usage();
    }
    if let [command, id, path] = &words[..] {
        if command == "restore-path" {
            return match id.to_str() {
                Some(id) => jobs::put_back(id, Path::new(path), copy, events),
                None => unreadable(id),
            };
        }
    }
    if let Some(word) = words.iter().find(|word| word.to_str().is_none()) {
        return unreadable(word);
    }
    let words: Vec<&str> = words.iter().filter_map(|word| word.to_str()).collect();
    match words[..] {
        [] if options.is_empty() => none(),
        ["init", location] => setup::init(location, events),
        ["run"] => jobs::run(events),
        ["list"] => show::list(json),
        ["files", id, folder] if json => show::files(id, folder),
        ["status"] if json => show::status(),
        ["restore", id, folder] => jobs::restore(id, folder, events),
        ["mount", folder] => jobs::mount(folder),
        ["check"] => jobs::check(events),
        ["prune"] => jobs::prune(events),
        ["keep"] => show::kept(),
        ["keep", ref counts @ ..] => show::keep(counts),
        ["schedule", every] => timer::every(every),
        ["battery", word] => timer::battery(word),
        ["usb", word] => timer::usb(word),
        ["scheduled"] => timer::scheduled(),
        ["keys"] => setup::keys(events),
        ["password"] => setup::password(events),
        _ => usage(),
    }
}
