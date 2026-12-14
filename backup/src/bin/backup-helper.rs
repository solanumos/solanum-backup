use std::error::Error;
use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use solanum_common::events::{self, Event, Kind};
use solanum_common::privilege::{Call, Helper};
use solanum_common::words::{self, t};

type Done = Result<(), Box<dyn Error>>;

const PLACE: [&str; 4] = [".config", "solanum", "backup", "password"];
const MOST: u64 = 4096;

fn failed(text: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

fn account(uid: u32) -> io::Result<(u32, PathBuf)> {
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    let code = unsafe {
        libc::getpwuid_r(
            uid,
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        )
    };
    if code != 0 || found.is_null() || entry.pw_dir.is_null() {
        return Err(failed(t("There's no account with uid %d", &[&uid])));
    }
    let home = unsafe { CStr::from_ptr(entry.pw_dir) }.to_bytes();
    Ok((entry.pw_gid, PathBuf::from(OsStr::from_bytes(home))))
}

fn drop_to(uid: u32, gid: u32) -> io::Result<()> {
    let checked = |code: libc::c_int| {
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    };
    checked(unsafe { libc::setgroups(0, std::ptr::null()) })?;
    checked(unsafe { libc::setresgid(gid, gid, gid) })?;
    checked(unsafe { libc::setresuid(uid, uid, uid) })?;
    if unsafe { libc::geteuid() } != uid || unsafe { libc::getegid() } != gid {
        return Err(failed(t("The helper couldn't become uid %d", &[&uid])));
    }
    Ok(())
}

fn opened(at: libc::c_int, name: &str, flags: libc::c_int) -> io::Result<OwnedFd> {
    let name = CString::new(name)?;
    let fd = unsafe {
        libc::openat(
            at,
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn read(uid: u32, home: &Path) -> io::Result<String> {
    let home = CString::new(home.as_os_str().as_bytes())?;
    let fd = unsafe {
        libc::open(
            home.as_ptr(),
            libc::O_DIRECTORY | libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut folder = unsafe { OwnedFd::from_raw_fd(fd) };
    let (last, folders) = PLACE.split_last().unwrap_or((&"password", &[]));
    for name in folders {
        folder = opened(folder.as_raw_fd(), name, libc::O_DIRECTORY | libc::O_RDONLY)?;
    }
    let file = File::from(opened(
        folder.as_raw_fd(),
        last,
        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY,
    )?);
    let info = file.metadata()?;
    if !info.file_type().is_file() || info.uid() != uid {
        return Err(failed(t(
            "The backup password isn't a plain file of yours",
            &[],
        )));
    }
    if info.len() > MOST {
        return Err(failed(t("The backup password file is too big", &[])));
    }
    let mut text = String::new();
    file.take(MOST).read_to_string(&mut text)?;
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(failed(t("The backup password file is empty", &[])));
    }
    Ok(text)
}

fn show(call: &Call) -> Done {
    let uid = call.caller.uid;
    let (gid, home) = account(uid)?;
    drop_to(uid, gid)?;
    let secret = read(uid, &home).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => failed(t(
            "There's no backup password yet: solanum-backup init LOCATION makes one",
            &[],
        )),
        _ => error,
    })?;
    events::send(&Event::new(
        Kind::Ok,
        &t("The backup password: %s", &[&secret]),
    ));
    events::send(&Event::new(
        Kind::Note,
        &t(
            "Keep a copy somewhere safe: without it the backups can't be read",
            &[],
        ),
    ));
    Ok(())
}

fn main() -> ExitCode {
    words::start("solanum-backup");
    Helper::new("backup")
        .verb("password", "", show)
        .describe(
            &t("Show the backup password", &[]),
            &t(
                "An administrator's password is needed to show the backup password",
                &[],
            ),
        )
        .kept()
        .serve()
}
