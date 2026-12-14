use crate::schedule;
use crate::settings::{Every, Settings};
use crate::time;

pub struct Status {
    pub location: Option<String>,
    pub schedule: Option<Every>,
    pub usb: bool,
    pub battery: bool,
    pub last: Option<i64>,
    pub stale: bool,
}

impl Status {
    pub fn read() -> Status {
        let settings = Settings::read();
        let location = settings.location();
        let last = schedule::last();
        let stale = location.is_some() && schedule::stale(last, schedule::since(), time::now());
        Status {
            schedule: schedule::schedule(),
            usb: schedule::usb_on(),
            battery: settings.battery(),
            location,
            last,
            stale,
        }
    }
}
