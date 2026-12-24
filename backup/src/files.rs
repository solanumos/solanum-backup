use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;

use solanum_common::{fs as safe, paths};

pub const NAME: &str = "backup";
const SECRET: usize = 32;
const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn folder() -> PathBuf {
    paths::yours(NAME)
}

pub fn password() -> PathBuf {
    folder().join("password")
}

pub fn typed_password() -> PathBuf {
    folder().join("password.typed")
}

fn passwords() -> PathBuf {
    folder().join("passwords")
}

pub fn earlier_passwords() -> Vec<PathBuf> {
    let found = fs::read_dir(passwords()).into_iter().flatten().flatten();
    found.map(|entry| entry.path()).collect()
}

pub fn keep_password() -> io::Result<()> {
    let now = fs::read(password())?;
    let earlier = earlier_passwords();
    if earlier
        .iter()
        .any(|path| fs::read(path).is_ok_and(|kept| kept == now))
    {
        return Ok(());
    }
    fs::create_dir_all(passwords())?;
    let mut number = earlier.len() + 1;
    while passwords().join(number.to_string()).exists() {
        number += 1;
    }
    safe::install(&passwords().join(number.to_string()), &now, 0o600)
}

pub fn keys() -> PathBuf {
    folder().join("keys")
}

pub fn excludes() -> PathBuf {
    folder().join("excludes")
}

pub fn shipped_excludes() -> PathBuf {
    paths::package(NAME).join("excludes")
}

pub fn state() -> PathBuf {
    paths::state().join(NAME)
}

pub fn prepare() -> io::Result<()> {
    let folder = folder();
    if let Some(parent) = folder.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Err(error) = DirBuilder::new().mode(0o700).create(&folder) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    fs::set_permissions(&folder, Permissions::from_mode(0o700))
}

pub fn has_password() -> bool {
    fs::metadata(password()).is_ok_and(|info| info.is_file() && info.len() > 0)
}

fn encoded(data: &[u8]) -> String {
    let mut text = String::new();
    for chunk in data.chunks(3) {
        let byte = |at: usize| u32::from(chunk.get(at).copied().unwrap_or(0));
        let value = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        for at in 0..4 {
            if at <= chunk.len() {
                text.push(char::from(
                    LETTERS[((value >> (18 - 6 * at)) & 63) as usize],
                ));
            } else {
                text.push('=');
            }
        }
    }
    text
}

pub fn random(data: &mut [u8]) -> io::Result<()> {
    let mut filled = 0;
    while filled < data.len() {
        let rest = &mut data[filled..];
        let got = unsafe { libc::getrandom(rest.as_mut_ptr().cast(), rest.len(), 0) };
        if got < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        filled += got as usize;
    }
    Ok(())
}

pub fn make_password() -> io::Result<bool> {
    prepare()?;
    if has_password() {
        return Ok(false);
    }
    let mut secret = [0u8; SECRET];
    random(&mut secret)?;
    let mut text = encoded(&secret);
    text.push('\n');
    safe::install(&password(), text.as_bytes(), 0o600)?;
    Ok(true)
}
