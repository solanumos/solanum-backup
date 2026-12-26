use std::env;
use std::io::{self, BufRead, Write};
use std::process::ExitCode;

use solanum_backup::location::{self, Prompt};
use solanum_backup::restic::Restic;
use solanum_backup::{files, schedule, setup};
use solanum_common::events::{self, Answer, Ending, Event, Kind};
use solanum_common::paths;
use solanum_common::print::Told;
use solanum_common::privilege::{self, DISMISSED, NOT_ALLOWED};
use solanum_common::words::t;

use crate::jobs;

fn secret(prompt: &Prompt) -> Option<String> {
    eprint!("{}: ", t(prompt.label, &[]));
    let _ = io::stderr().flush();
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    let terminal = unsafe { libc::tcgetattr(0, &mut saved) } == 0;
    if terminal {
        let mut quiet = saved;
        quiet.c_lflag &= !libc::ECHO;
        quiet.c_lflag |= libc::ECHONL;
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &quiet) };
    }
    let mut line = String::new();
    let read = io::stdin().lock().read_line(&mut line);
    if terminal {
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &saved) };
    } else {
        eprintln!();
    }
    let value = line.trim_end_matches(['\n', '\r']).to_string();
    (read.is_ok_and(|count| count > 0) && !value.is_empty()).then_some(value)
}

fn answered(prompt: &Prompt) -> Option<String> {
    match events::ask(&Event::new(Kind::Password, &t(prompt.label, &[]))) {
        Answer::Given(text) => Some(text),
        Answer::Stopped => None,
    }
}

fn asking(events: bool) -> fn(&Prompt) -> Option<String> {
    if events { answered } else { secret }
}

fn told(text: &str, events: bool) -> ExitCode {
    let voice = jobs::Voice::new(events);
    match voice.speaks() {
        true => voice.result(text, &[], "PASS"),
        false => println!("{text}"),
    }
    ExitCode::SUCCESS
}

pub fn init(asked: &str, events: bool) -> ExitCode {
    if let Err(why) = setup::fits(asked) {
        return jobs::refused(&why, events);
    }
    let home = paths::home();
    let here = env::current_dir().unwrap_or_else(|_| home.clone());
    let location = location::absolute(asked, &home, &here);
    let voice = jobs::Voice::new(events);
    if events || location::prompts(&location).is_empty() {
        let busy = t("Setting up the backups in %s", &[&location]);
        voice.say(&Event::new(Kind::Busy, &busy));
    }
    match setup::set_up(&location, &mut asking(events), !voice.speaks()) {
        Ok(made) => {
            let goes = t("Backups go to %s", &[&location]);
            let asked = schedule::schedule().is_none() && !schedule::usb_on();
            let goes = match asked && events {
                true => t(
                    "%s. They're made only when you ask. Back up by itself makes one every day",
                    &[&goes],
                ),
                false => goes,
            };
            let words = t(
                "The password of the backups is in %s. Keep a copy somewhere safe: without it the backups can't be read.",
                &[&files::password().display()],
            );
            let note = Event::new(Kind::Note, &words);
            match (made.password, voice.speaks()) {
                (true, true) if events => voice.say(&note),
                (true, false) => println!("{words}"),
                _ => {}
            }
            match voice.speaks() {
                true => voice.result(&goes, &[], "PASS"),
                false => println!("{goes}"),
            }
            if made.password && voice.speaks() && !events {
                voice.say(&note);
            }
            if asked && !events {
                let words = t(
                    "They're made only when you ask. solanum-backup schedule daily makes one every day",
                    &[],
                );
                match voice.speaks() {
                    true => voice.say(&Event::new(Kind::Note, &words)),
                    false => println!("{words}"),
                }
            }
            ExitCode::SUCCESS
        }
        Err(why) => voice.refused(&why),
    }
}

pub fn keys(events: bool) -> ExitCode {
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return jobs::refused(&why, events),
    };
    match setup::ask_keys(&restic.location, &mut asking(events)) {
        Ok(true) if events => told(&t("The keys are saved", &[]), events),
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => told(&t("This location needs no keys", &[]), events),
        Err(why) => jobs::refused(&why, events),
    }
}

pub fn why(ending: &Ending) -> String {
    match ending.code {
        Some(DISMISSED | NOT_ALLOWED) => t("No password was given, so nothing changed", &[]),
        _ if !ending.errors.trim().is_empty() => ending.errors.trim().to_string(),
        _ => ending.to_string(),
    }
}

fn code(ending: &Ending) -> ExitCode {
    let code = ending
        .code
        .and_then(|code| u8::try_from(code).ok())
        .filter(|code| *code != 0)
        .unwrap_or(1);
    ExitCode::from(code)
}

pub fn password(relayed: bool) -> ExitCode {
    let mut events = match privilege::root("backup").verb("password", &[]).run() {
        Ok(events) => events,
        Err(error) => {
            return jobs::refused(&t("Can't start backup-helper: %s", &[&error]), relayed);
        }
    };
    if relayed {
        return match events::relay(events) {
            Ok(()) => ExitCode::SUCCESS,
            Err(ending) => code(&ending),
        };
    }
    let mut told = false;
    let mut out = Told::new();
    for event in events.by_ref() {
        told |= event.kind == Kind::Fail;
        if out.heard(&event) {
            continue;
        }
        match event.kind {
            Kind::Ok | Kind::Note | Kind::Text => println!("{}", event.text),
            Kind::Fail | Kind::Warn => eprintln!("{}", event.text),
            _ => {}
        }
    }
    let ending = events.end();
    if ending.ok() {
        return ExitCode::SUCCESS;
    }
    if !told {
        eprintln!("{}", why(&ending));
    }
    code(&ending)
}
