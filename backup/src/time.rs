use std::fs;
use std::iter;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use solanum_common::words::t;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const LONG_MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

pub fn seconds(at: SystemTime) -> i64 {
    match at.duration_since(UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX),
    }
}

pub fn now() -> i64 {
    seconds(SystemTime::now())
}

pub fn modified(path: &Path) -> Option<i64> {
    fs::metadata(path).ok()?.modified().ok().map(seconds)
}

fn local(at: i64) -> libc::tm {
    let time: libc::time_t = at;
    let mut parts: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&time, &mut parts) };
    parts
}

fn days(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let within = year - era * 400;
    let shifted = (month + 9) % 12;
    let of_year = (153 * shifted + 2) / 5 + day - 1;
    let of_era = within * 365 + within / 4 - within / 100 + of_year;
    era * 146_097 + of_era - 719_468
}

fn digits(text: &str, from: usize, to: usize) -> Option<i64> {
    let part = text.get(from..to)?;
    if !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

pub fn parse(text: &str) -> Option<i64> {
    precise(text).map(|(at, _)| at)
}

pub fn precise(text: &str) -> Option<(i64, u32)> {
    let text = text.trim();
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (
        digits(text, 0, 4)?,
        digits(text, 5, 7)?,
        digits(text, 8, 10)?,
    );
    let (hour, minute, second) = (
        digits(text, 11, 13)?,
        digits(text, 14, 16)?,
        digits(text, 17, 19)?,
    );
    let mut rest = text.get(19..)?;
    let mut nanos = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let count = fraction.bytes().take_while(u8::is_ascii_digit).count();
        nanos = fraction
            .bytes()
            .take(count.min(9))
            .chain(iter::repeat(b'0'))
            .take(9)
            .fold(0, |sum, digit| sum * 10 + u32::from(digit - b'0'));
        rest = &fraction[count..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            if rest.len() != 6 || rest.as_bytes()[3] != b':' {
                return None;
            }
            sign * (digits(rest, 1, 3)? * 3600 + digits(rest, 4, 6)? * 60)
        }
    };
    let fits = (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second <= 60;
    fits.then(|| {
        let at = days(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset;
        (at, nanos)
    })
}

fn month(parts: &libc::tm, names: &[&str; 12]) -> String {
    let at = usize::try_from(parts.tm_mon).unwrap_or(0).min(11);
    t(names[at], &[])
}

fn moment(at: i64, between: char) -> String {
    let parts = local(at);
    format!(
        "{} {} {} {:02}{between}{:02}",
        parts.tm_mday,
        month(&parts, &MONTHS),
        parts.tm_year + 1900,
        parts.tm_hour,
        parts.tm_min
    )
}

pub fn when(at: i64) -> String {
    moment(at, '.')
}

pub fn shown(at: i64) -> String {
    moment(at, ':')
}

pub fn date(at: i64) -> String {
    let parts = local(at);
    let weekday = t(
        DAYS[usize::try_from(parts.tm_wday).unwrap_or(0).min(6)],
        &[],
    );
    format!(
        "{weekday} {} {}",
        parts.tm_mday,
        month(&parts, &LONG_MONTHS)
    )
}

pub fn same_day(first: i64, second: i64) -> bool {
    let (first, second) = (local(first), local(second));
    first.tm_year == second.tm_year && first.tm_yday == second.tm_yday
}

pub fn stamp(at: i64) -> String {
    let parts = local(at);
    let offset = parts.tm_gmtoff / 60;
    let sign = if offset < 0 { '-' } else { '+' };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        parts.tm_year + 1900,
        parts.tm_mon + 1,
        parts.tm_mday,
        parts.tm_hour,
        parts.tm_min,
        parts.tm_sec,
        offset.abs() / 60,
        offset.abs() % 60
    )
}
