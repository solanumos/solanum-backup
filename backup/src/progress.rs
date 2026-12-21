use serde_json::{Map, Value};
use solanum_common::words::t;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub percent: f64,
    pub files: (u64, u64),
    pub bytes: (u64, u64),
    pub left: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Said {
    Status(Status),
    Summary(Map<String, Value>),
    Problem { item: String, text: String },
    Ended(String),
    Other(String),
}

pub fn number(object: &Map<String, Value>, key: &str) -> u64 {
    object.get(key).and_then(Value::as_u64).unwrap_or(0)
}

pub fn said(line: &str) -> Said {
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
        return Said::Other(line.to_string());
    };
    let text = |value: Option<&Value>| value.and_then(Value::as_str).unwrap_or("").to_string();
    match object.get("message_type").and_then(Value::as_str) {
        Some("status") => Said::Status(Status {
            percent: object
                .get("percent_done")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0),
            files: (
                number(&object, "files_done").max(number(&object, "files_restored")),
                number(&object, "total_files"),
            ),
            bytes: (
                number(&object, "bytes_done").max(number(&object, "bytes_restored")),
                number(&object, "total_bytes"),
            ),
            left: object.get("seconds_remaining").and_then(Value::as_u64),
        }),
        Some("summary") => Said::Summary(object),
        Some("error") => Said::Problem {
            item: text(object.get("item")),
            text: text(match object.get("error") {
                Some(error) => error.get("message"),
                None => object.get("message"),
            }),
        },
        Some("exit_error") => Said::Ended(text(object.get("message"))),
        _ => Said::Other(line.to_string()),
    }
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["kB", "MB", "GB", "TB", "PB"];
    if bytes < 1000 {
        return t("%d bytes", &[&bytes]);
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 999.95 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

pub fn span(seconds: u64) -> String {
    match seconds {
        0..90 => t("about a minute", &[]),
        90..5400 => t("about %d minutes", &[&seconds.div_ceil(60)]),
        _ => t("about %d hours", &[&((seconds + 1800) / 3600)]),
    }
}

impl Status {
    pub fn text(&self) -> String {
        let (done, total) = (size(self.bytes.0), size(self.bytes.1));
        let (files, all) = self.files;
        match self.left {
            Some(left) => t(
                "%s of %s, %d of %d files, %s left",
                &[&done, &total, &files, &all, &span(left)],
            ),
            None => t("%s of %s, %d of %d files", &[&done, &total, &files, &all]),
        }
    }

    pub fn items(&self) -> Vec<String> {
        let left = self.left.map(|left| left.to_string()).unwrap_or_default();
        vec![
            format!("{:.0}", self.percent * 100.0),
            self.files.0.to_string(),
            self.files.1.to_string(),
            self.bytes.0.to_string(),
            self.bytes.1.to_string(),
            left,
        ]
    }

    pub fn permille(&self) -> u64 {
        (self.percent * 1000.0).round() as u64
    }
}
