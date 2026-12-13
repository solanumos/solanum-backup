use std::env;
use std::io::{self, BufRead, Write};
use std::process::ExitCode;

use solanum_backup::location::{self, Prompt};
use solanum_backup::restic::Restic;
use solanum_backup::{files, setup};
use solanum_common::paths;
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

pub fn init(asked: &str) -> ExitCode {
    if let Err(why) = setup::fits(asked) {
        return jobs::refused(&why, false);
    }
    let home = paths::home();
    let here = env::current_dir().unwrap_or_else(|_| home.clone());
    let location = location::absolute(asked, &home, &here);
    match setup::set_up(&location, &mut secret, true) {
        Ok(made) => {
            if made.password {
                println!(
                    "{}",
                    t(
                        "A new password is in %s. Keep a copy somewhere safe: without it the backups can't be read.",
                        &[&files::password().display()]
                    )
                );
            }
            println!("{}", t("Backups go to %s", &[&location]));
            ExitCode::SUCCESS
        }
        Err(why) => jobs::refused(&why, false),
    }
}

pub fn keys() -> ExitCode {
    let restic = match Restic::open() {
        Ok(restic) => restic,
        Err(why) => return jobs::refused(&why, false),
    };
    match setup::ask_keys(&restic.location, &mut secret) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            println!("{}", t("This location needs no keys", &[]));
            ExitCode::SUCCESS
        }
        Err(why) => jobs::refused(&why, false),
    }
}
