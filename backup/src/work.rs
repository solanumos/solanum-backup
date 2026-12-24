use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use solanum_common::events;
use solanum_common::words::t;

use crate::progress::{self, Said};
use crate::restic::{self, Restic};

const TICK: Duration = Duration::from_millis(100);
const GRACE: Duration = Duration::from_secs(30);
const KEPT: usize = 16 * 1024;
pub const STOPPED: u8 = 130;

static ASKED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    Plain,
    Errors,
    Told,
    Events,
}

pub struct Ran {
    pub code: Option<i32>,
    pub stopped: bool,
    pub errors: String,
    pub summary: Option<Map<String, Value>>,
    pub problems: u64,
}

enum Line {
    Out(String),
    Err(String),
}

impl Line {
    fn print(&self) {
        let _ = match self {
            Line::Out(line) => writeln!(io::stdout(), "{line}"),
            Line::Err(line) => writeln!(io::stderr(), "{line}"),
        };
    }
}

impl Ran {
    pub fn failed(why: String) -> Ran {
        Ran {
            code: None,
            stopped: false,
            errors: why,
            summary: None,
            problems: 0,
        }
    }

    pub fn ok(&self) -> bool {
        !self.stopped && matches!(self.code, Some(0 | restic::UNREADABLE))
    }

    pub fn why(&self, location: &str) -> String {
        if self.stopped {
            return t("It was stopped", &[]);
        }
        restic::why(self.code, &self.errors, location)
    }
}

extern "C" fn asked(_: libc::c_int) {
    ASKED.store(true, Ordering::SeqCst);
}

pub fn catch() {
    let handler = asked as extern "C" fn(libc::c_int) as libc::sighandler_t;
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        unsafe { libc::signal(signal, handler) };
    }
}

fn read(pipe: impl Read + Send + 'static, out: bool, sender: Sender<Line>) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&line).trim_end().to_string();
                    let sent = if out {
                        Line::Out(text)
                    } else {
                        Line::Err(text)
                    };
                    if sender.send(sent).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

fn keep(errors: &mut String, line: &str) {
    errors.push_str(line);
    errors.push('\n');
    if errors.len() > KEPT {
        let mut cut = errors.len() - KEPT;
        while !errors.is_char_boundary(cut) {
            cut += 1;
        }
        errors.drain(..cut);
    }
}

fn signal(pid: u32, group: bool, signal: libc::c_int) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    let target = if group { -pid } else { pid };
    unsafe { libc::kill(target, signal) };
}

pub fn run(restic: &Restic, args: &[OsString], shown: Shown, heard: &mut dyn FnMut(Said)) -> Ran {
    let mut held = Vec::new();
    let ran = once(restic, args, shown, heard, Some(&mut held));
    if ran.stopped || ran.code != Some(restic::LOCKED) || !restic.unlock() {
        held.iter().for_each(Line::print);
        return ran;
    }
    once(restic, args, shown, heard, None)
}

fn once(
    restic: &Restic,
    args: &[OsString],
    shown: Shown,
    heard: &mut dyn FnMut(Said),
    mut held: Option<&mut Vec<Line>>,
) -> Ran {
    catch();
    let events = matches!(shown, Shown::Events | Shown::Told);
    let mut all = Vec::new();
    if events {
        all.push("--json".into());
    }
    all.extend(args.iter().cloned());
    let mut command = restic.command(&all);
    command.stdin(Stdio::null()).stderr(Stdio::piped());
    match shown {
        Shown::Plain if io::stdout().is_terminal() => {}
        Shown::Plain => {
            command.stdout(Stdio::piped());
        }
        Shown::Errors => {
            command.stdout(Stdio::null());
        }
        Shown::Events | Shown::Told => {
            command.stdout(Stdio::piped()).process_group(0);
        }
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Ran::failed(t("restic couldn't start: %s", &[&error])),
    };
    let (sender, lines) = mpsc::channel();
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(read(out, true, sender.clone()));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(read(err, false, sender));
    }
    let mut ran = Ran {
        code: None,
        stopped: false,
        errors: String::new(),
        summary: None,
        problems: 0,
    };
    let mut stopping: Option<Instant> = None;
    let (mut closed, mut locked) = (false, false);
    let status = loop {
        match lines.recv_timeout(TICK) {
            Ok(line @ Line::Out(_)) if !events => match (held.as_deref_mut(), &line) {
                (Some(held), Line::Out(text)) if restic::waiting(text) => held.push(line),
                _ => line.print(),
            },
            Ok(Line::Out(line)) => match progress::said(&line) {
                Said::Summary(summary) => ran.summary = Some(summary),
                said => heard(said),
            },
            Ok(Line::Err(line)) => {
                if !events {
                    match held.as_deref_mut() {
                        Some(held) if locked || restic::lock_error(&line) => {
                            locked = true;
                            held.push(Line::Err(line.clone()));
                        }
                        _ => eprintln!("{line}"),
                    }
                }
                let said = progress::said(&line);
                if matches!(said, Said::Problem { .. }) {
                    ran.problems += 1;
                }
                heard(said);
                keep(&mut ran.errors, &line);
            }
            Err(RecvTimeoutError::Disconnected) => closed = true,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let wanted = ASKED.load(Ordering::SeqCst) || (shown == Shown::Events && events::stopped());
        if wanted && stopping.is_none() {
            ran.stopped = true;
            signal(child.id(), events, libc::SIGINT);
            stopping = Some(Instant::now());
        }
        if stopping.is_some_and(|since| since.elapsed() > GRACE) {
            signal(child.id(), events, libc::SIGKILL);
        }
        if closed {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => thread::sleep(TICK),
                Err(_) => break None,
            }
        }
    };
    for reader in readers {
        let _ = reader.join();
    }
    ran.code = status.and_then(|status| status.code());
    ran
}
