//! The clock, injected at the edge: the core only ever sees a [`Timestamp`].

use spine_core::Timestamp;
use std::time::{SystemTime, UNIX_EPOCH};

pub trait Clock: Send + Sync {
    /// Now, as the log records it: `datetime.now(timezone.utc).isoformat(timespec="seconds")`.
    fn now(&self) -> Timestamp;
    /// Wall-clock seconds since the epoch (`time.time()`), compared with file mtimes.
    fn wall_secs(&self) -> f64;
}

/// The real clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        let secs = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs_f64().ceil() as i64),
        };
        timestamp_at(secs)
    }

    fn wall_secs(&self) -> f64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs_f64(),
            Err(e) => -e.duration().as_secs_f64(),
        }
    }
}

/// A fixed clock, for tests and simulations.
#[derive(Clone, Debug)]
pub struct FixedClock {
    pub epoch: i64,
}

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        timestamp_at(self.epoch)
    }

    fn wall_secs(&self) -> f64 {
        self.epoch as f64
    }
}

/// `(year, month, day)` of a day count since 1970-01-01 (Howard Hinnant's `civil_from_days`).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The UTC timestamp of a Unix second, in the reference's format (`2026-01-01T00:00:00+00:00`).
pub fn timestamp_at(epoch: i64) -> Timestamp {
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let iso = format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    );
    Timestamp { iso, epoch }
}

/// An RFC 7231 date for the HTTP `Date` header (`email.utils.formatdate(usegmt=True)`).
pub fn http_date(epoch: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let wd = DAYS
        .get(days.rem_euclid(7) as usize)
        .copied()
        .unwrap_or("Thu");
    let mon = MONTHS
        .get((m as usize).saturating_sub(1))
        .copied()
        .unwrap_or("Jan");
    format!(
        "{wd}, {d:02} {mon} {y:04} {:02}:{:02}:{:02} GMT",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use spine_wire::epoch_seconds;

    #[test]
    fn round_trips_through_the_wire_parser() {
        for epoch in [
            0,
            1_767_225_600,
            951_782_400,
            4_102_444_799,
            -86_400,
            1_709_164_800,
        ] {
            let t = timestamp_at(epoch);
            assert_eq!(epoch_seconds(&t.iso), Ok(epoch), "{}", t.iso);
        }
        assert_eq!(timestamp_at(1_767_225_600).iso, "2026-01-01T00:00:00+00:00");
    }

    #[test]
    fn http_dates() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1797617228), "Fri, 18 Dec 2026 18:07:08 GMT");
    }
}
