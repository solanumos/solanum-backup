mod jobs;
mod screen;
mod setup;
mod show;
mod timer;

use std::env;
use std::io;
use std::process::ExitCode;

use solanum_common::words::{self, t};
use solanum_common::{log, run, tui};

const OPTIONS: [&str; 5] = ["--json", "--events", "--copy", "--tui", "--help"];
const USAGE: &str = "usage: solanum-backup [--tui]
       solanum-backup init LOCATION        set up where backups go: a folder, a USB drive, s3:, b2: or rclone:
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
       solanum-backup check                read the backups through, to find damage
       solanum-backup prune                keep the backups keep names, drop the rest
       solanum-backup keep [DAILY WEEKLY MONTHLY]
                                           show or set how many daily, weekly and monthly backups prune keeps
       solanum-backup schedule daily|hourly|off
                                           back up by itself, while on the charger unless battery is on
       solanum-backup battery on|off       back up by itself on battery too
       solanum-backup usb on|off           back up by itself when the backup drive is plugged in
       solanum-backup status --json        where backups go, the last one and when they run
       solanum-backup keys                 type the keys for an s3: or b2: location again
       solanum-backup password             show the backup password, after an administrator's password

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

fn main() -> ExitCode {
    log::start("solanum-backup");
    words::start("solanum-backup");
    let (mut words, mut options, mut ended) = (Vec::new(), Vec::new(), false);
    for arg in env::args().skip(1) {
        if ended {
            words.push(arg);
        } else if arg == "--" {
            ended = true;
        } else if arg == "-h" {
            options.push("--help".to_string());
        } else if arg.starts_with('-') && arg.len() > 1 {
            if !OPTIONS.contains(&arg.as_str()) {
                eprintln!("{}", t("solanum-backup has no option %s", &[&arg]));
                return usage();
            }
            options.push(arg);
        } else {
            words.push(arg);
        }
    }
    let has = |name: &str| options.iter().any(|option| option == name);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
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
    let first = words.first().copied().unwrap_or("");
    let (json, events, copy) = (has("--json"), has("--events"), has("--copy"));
    let wrong = (json && !matches!(first, "list" | "status" | "files"))
        || (events && !matches!(first, "run" | "restore" | "restore-path"))
        || (copy && first != "restore-path");
    if wrong {
        return usage();
    }
    match words[..] {
        [] if options.is_empty() => none(),
        ["init", location] => setup::init(location),
        ["run"] => jobs::run(events),
        ["list"] => show::list(json),
        ["files", id, folder] if json => show::files(id, folder),
        ["status"] if json => show::status(),
        ["restore", id, folder] => jobs::restore(id, folder, events),
        ["restore-path", id, path] => jobs::put_back(id, path, copy, events),
        ["mount", folder] => jobs::mount(folder),
        ["check"] => jobs::plain(&["check"]),
        ["prune"] => jobs::prune(),
        ["keep"] => show::kept(),
        ["keep", ref counts @ ..] => show::keep(counts),
        ["schedule", every] => timer::every(every),
        ["battery", word] => timer::battery(word),
        ["usb", word] => timer::usb(word),
        ["scheduled"] => timer::scheduled(),
        ["keys"] => setup::keys(),
        ["password"] => setup::password(),
        _ => usage(),
    }
}
