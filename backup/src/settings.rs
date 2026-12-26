use std::io;

use solanum_common::config::Conf;

use crate::files::{self, NAME};

pub const FILE: &str = "backup.conf";
pub const KEPT: [u64; 3] = [7, 4, 6];
pub const MOST_KEPT: u64 = 999;
const COUNTS: [&str; 3] = ["daily", "weekly", "monthly"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Every {
    Daily,
    Hourly,
}

impl Every {
    pub fn word(self) -> &'static str {
        match self {
            Every::Daily => "daily",
            Every::Hourly => "hourly",
        }
    }

    pub fn named(word: &str) -> Option<Every> {
        match word {
            "daily" => Some(Every::Daily),
            "hourly" => Some(Every::Hourly),
            _ => None,
        }
    }
}

pub struct Settings {
    conf: Conf,
}

impl Settings {
    pub fn read() -> Settings {
        Settings {
            conf: Conf::load(NAME, FILE),
        }
    }

    pub fn location(&self) -> Option<String> {
        self.conf
            .text("location")
            .filter(|location| !location.is_empty())
            .map(str::to_string)
    }

    pub fn mounted(&self) -> String {
        self.conf.text("mounted").unwrap_or_default().to_string()
    }

    pub fn every(&self) -> Every {
        self.conf
            .word("every", &["daily", "hourly"])
            .and_then(|word| Every::named(&word))
            .unwrap_or(Every::Daily)
    }

    pub fn battery(&self) -> bool {
        self.conf.yes("battery").unwrap_or(false)
    }

    pub fn kept(&self) -> [u64; 3] {
        let mut counts = KEPT;
        for (count, key) in counts.iter_mut().zip(COUNTS) {
            if let Some(number) = self.conf.number(key, 0..=MOST_KEPT) {
                *count = number;
            }
        }
        if counts.iter().sum::<u64>() == 0 {
            return KEPT;
        }
        counts
    }

    pub fn set(&mut self, key: &str, value: &str) -> io::Result<()> {
        files::prepare()?;
        self.conf.set(key, value)
    }

    pub fn keep(&mut self, counts: [u64; 3]) -> io::Result<()> {
        for (key, count) in COUNTS.into_iter().zip(counts) {
            self.set(key, &count.to_string())?;
        }
        Ok(())
    }
}

pub fn counts(words: &[&str]) -> Option<[u64; 3]> {
    let numbers: Vec<u64> = words
        .iter()
        .map(|word| {
            let digits = !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit());
            digits
                .then(|| word.parse().ok())
                .flatten()
                .filter(|count| *count <= MOST_KEPT)
        })
        .collect::<Option<Vec<u64>>>()?;
    let counts: [u64; 3] = numbers.try_into().ok()?;
    (counts.iter().sum::<u64>() > 0).then_some(counts)
}
