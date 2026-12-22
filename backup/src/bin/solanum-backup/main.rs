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
use solanum_common::{log, print, run, tui};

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
const PROGRAM: &str = "solanum-backup";
const HELP: &str = "\
solanum-backup: your home folder, kept somewhere else and encrypted

Usage: solanum-backup [COMMAND]

  (no command)            open the Backups page in Settings, or in the terminal
  --tui                   open it in this terminal

Back up
  init LOCATION           say where they go: a folder, a USB drive, or a place
                          online that starts with s3:, b2: or rclone:
  run                     back up now
  schedule daily | hourly | off
                          back up by itself, while on the charger
  battery on | off        by itself on battery too
  usb on | off            by itself when the backup drive is plugged in

Put back
  list                    the backups, newest first
  restore-path ID PATH    put a file or folder back as it was. What's there now
                          stays beside it
    --copy                put it back as a copy instead
  restore ID FOLDER       put a whole backup into a folder
  mount FOLDER            browse them all as files, until Ctrl+C

Look after them
  check                   read them through, to find damage
  keep [DAILY WEEKLY MONTHLY]
                          how many of each stay
  prune                   delete the ones past that
  password                show the backup password, to an administrator
  keys                    type the keys of an s3: or b2: place again

For other programs
  status --json           where backups go, the last one, and when they run
  list --json             the backups
  files ID FOLDER --json  what a folder held in one
  --events                what a command does as it goes, a line of JSON each

Your settings are in ~/.config/solanum/backup: backup.conf, the password,
which only you can read, the keys of a place online, and excludes, your own
patterns to leave out. Keep a copy of the password somewhere safe: without it
nobody can read the backups.";

pub fn misused(words: &[&str]) -> ExitCode {
    print::misused(PROGRAM, &t(HELP, &[]), words);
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
    misused(&[])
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
                return misused(&[&Path::new(&arg).display().to_string()]);
            };
            options.push(option.to_string());
        } else {
            words.push(arg);
        }
    }
    let has = |name: &str| options.iter().any(|option| option == name);
    if has("--help") {
        print::help(&t(HELP, &[]));
        return ExitCode::SUCCESS;
    }
    if has("--tui") {
        return match (words.is_empty(), options.len()) {
            (true, 1) => screen::open(),
            _ => misused(&["--tui"]),
        };
    }
    let first = words.first().and_then(|word| word.to_str()).unwrap_or("");
    let given: Vec<&str> = words.iter().filter_map(|word| word.to_str()).collect();
    let (json, events, copy) = (has("--json"), has("--events"), has("--copy"));
    let wrong = (json && !matches!(first, "list" | "status" | "files"))
        || (events && !SPEAKING.contains(&first))
        || (copy && first != "restore-path");
    if wrong {
        return misused(&given);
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
        _ => misused(&words),
    }
}
