//! When routines run, when a failed run is tried again and which task starts
//! first.

use std::{cmp::Ordering, str::FromStr};

use jiff::{
    SignedDuration, Timestamp,
    civil::{Time, Weekday},
    tz::TimeZone,
};

use crate::Task;

/// The shortest interval a routine may have.
const MIN_INTERVAL_SECS: i64 = 5 * 60;

/// A parsed `Routine.every`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Every {
    /// Counted from the last run; `hourly` is one hour.
    Interval(SignedDuration),
    Daily(Time),
    /// Monday to Friday.
    Weekdays(Time),
    Weekly(Weekday, Time),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EveryError {
    #[error(
        "看不懂执行周期「{0}」，可以写 15m、2h、hourly、daily 09:00、weekdays 09:00 或 weekly MON 09:00"
    )]
    Unknown(String),
    #[error("间隔「{0}」太短，至少 5m")]
    TooShort(String),
}

impl FromStr for Every {
    type Err = EveryError;

    fn from_str(text: &str) -> Result<Self, EveryError> {
        let unknown = || EveryError::Unknown(text.to_owned());
        let time = |at: &str| clock(at).ok_or_else(unknown);
        let lower = text.to_ascii_lowercase();
        let words: Vec<&str> = lower.split_whitespace().collect();
        Ok(match words.as_slice() {
            ["hourly"] => Self::Interval(SignedDuration::from_secs(60 * 60)),
            ["daily", at] => Self::Daily(time(at)?),
            ["weekdays", at] => Self::Weekdays(time(at)?),
            ["weekly", day, at] => Self::Weekly(weekday(day).ok_or_else(unknown)?, time(at)?),
            [interval] => {
                let (count, unit) = if let Some(count) = interval.strip_suffix('m') {
                    (count, 60)
                } else if let Some(count) = interval.strip_suffix('h') {
                    (count, 60 * 60)
                } else {
                    return Err(unknown());
                };
                if !digits(count) {
                    return Err(unknown());
                }
                let seconds = i64::from(count.parse::<u32>().map_err(|_| unknown())?) * unit;
                if seconds < MIN_INTERVAL_SECS {
                    return Err(EveryError::TooShort(text.to_owned()));
                }
                Self::Interval(SignedDuration::from_secs(seconds))
            }
            _ => return Err(unknown()),
        })
    }
}

fn weekday(name: &str) -> Option<Weekday> {
    Some(match name {
        "mon" => Weekday::Monday,
        "tue" => Weekday::Tuesday,
        "wed" => Weekday::Wednesday,
        "thu" => Weekday::Thursday,
        "fri" => Weekday::Friday,
        "sat" => Weekday::Saturday,
        "sun" => Weekday::Sunday,
        _ => return None,
    })
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// `HH:MM`; the hour may have one digit.
pub(crate) fn clock(text: &str) -> Option<Time> {
    let (hour, minute) = text.split_once(':')?;
    if !digits(hour) || hour.len() > 2 || !digits(minute) || minute.len() != 2 {
        return None;
    }
    Time::new(hour.parse().ok()?, minute.parse().ok()?, 0, 0).ok()
}

/// The owner's time zone; UTC when the name is unknown.
pub fn zone(name: &str) -> TimeZone {
    TimeZone::get(name).unwrap_or(TimeZone::UTC)
}

/// The time the routine becomes due, which is in the past when it is overdue.
///
/// It counts from the later of the last run and the moment the routine was
/// created or enabled, so neither a new nor a re-enabled routine runs at once.
pub fn next(
    every: Every,
    last_run: Option<Timestamp>,
    created_or_enabled: Timestamp,
    zone: &TimeZone,
) -> Timestamp {
    let after = last_run.map_or(created_or_enabled, |run| run.max(created_or_enabled));
    match every {
        Every::Interval(gap) => after.checked_add(gap).unwrap_or(Timestamp::MAX),
        Every::Daily(at) => next_at(after, at, zone, |_| true),
        Every::Weekdays(at) => next_at(after, at, zone, |day| {
            !matches!(day, Weekday::Saturday | Weekday::Sunday)
        }),
        Every::Weekly(weekly, at) => next_at(after, at, zone, |day| day == weekly),
    }
}

/// Whether the routine should run now. However many times it was missed, one
/// run makes it up.
pub fn due(
    every: Every,
    last_run: Option<Timestamp>,
    created_or_enabled: Timestamp,
    zone: &TimeZone,
    now: Timestamp,
) -> bool {
    next(every, last_run, created_or_enabled, zone) <= now
}

/// The first time after `after` that the clock reads `at` on a matching day.
fn next_at(after: Timestamp, at: Time, zone: &TimeZone, on: impl Fn(Weekday) -> bool) -> Timestamp {
    // From the day before: a daylight-saving gap at midnight can move that
    // day's time past `after`.
    let today = after.to_zoned_datetime(zone.clone()).date();
    let mut date = today.yesterday().unwrap_or(today);
    for _ in 0..10 {
        if on(date.weekday())
            && let Ok(time) = zone
                .to_ambiguous_timestamp(date.to_datetime(at))
                .compatible()
            && time > after
        {
            return time;
        }
        let Ok(tomorrow) = date.tomorrow() else {
            break;
        };
        date = tomorrow;
    }
    Timestamp::MAX
}

/// How long to wait after the `attempt`th failed run: 30 s, 2 min, then
/// 10 min, each scaled by 0.8–1.2 as `jitter` goes from 0 to 1.
pub fn retry_delay(attempt: u32, jitter: f64) -> SignedDuration {
    let base_millis: f64 = match attempt {
        0 | 1 => 30_000.0,
        2 => 120_000.0,
        _ => 600_000.0,
    };
    let factor = 0.8 + 0.4 * jitter.clamp(0.0, 1.0);
    SignedDuration::from_millis((base_millis * factor).round() as i64)
}

/// The order in which queued tasks are offered to a machine.
pub fn candidate_order(a: &Task, b: &Task) -> Ordering {
    (a.meta.priority, a.meta.created, &a.meta.id).cmp(&(
        b.meta.priority,
        b.meta.created,
        &b.meta.id,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().expect("test time")
    }

    fn every(text: &str) -> Every {
        text.parse().expect("test schedule")
    }

    fn time(hour: i8, minute: i8) -> Time {
        Time::constant(hour, minute, 0, 0)
    }

    fn minutes(count: i64) -> Every {
        Every::Interval(SignedDuration::from_secs(count * 60))
    }

    #[test]
    fn parses_every_form() {
        let cases = [
            ("15m", minutes(15)),
            ("5m", minutes(5)),
            ("2h", minutes(120)),
            ("hourly", minutes(60)),
            ("daily 09:00", Every::Daily(time(9, 0))),
            ("daily 9:05", Every::Daily(time(9, 5))),
            (" weekdays  18:30 ", Every::Weekdays(time(18, 30))),
            (
                "weekly MON 09:00",
                Every::Weekly(Weekday::Monday, time(9, 0)),
            ),
            (
                "weekly sun 23:59",
                Every::Weekly(Weekday::Sunday, time(23, 59)),
            ),
            (
                "Weekly Fri 00:00",
                Every::Weekly(Weekday::Friday, time(0, 0)),
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(text.parse(), Ok(expected), "{text}");
        }
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        for text in [
            "",
            "daily",
            "daily 24:00",
            "daily 09:60",
            "daily 0900",
            "weekly 09:00",
            "weekly FOO 09:00",
            "monthly 09:00",
            "1d",
            "30s",
            "+15m",
            "m",
            "1.5h",
            "99999999999m",
        ] {
            assert_eq!(
                text.parse::<Every>(),
                Err(EveryError::Unknown(text.to_owned())),
                "{text}"
            );
        }
        for text in ["4m", "0h", "0m"] {
            assert_eq!(
                text.parse::<Every>(),
                Err(EveryError::TooShort(text.to_owned())),
                "{text}"
            );
        }
    }

    #[test]
    fn next_run() {
        // 2026-03-02 is a Monday.
        let cases = [
            // never ran: the next time, not at once
            (
                "daily 09:00",
                None,
                "2026-03-02T08:00:00+08:00",
                "2026-03-02T09:00:00+08:00",
            ),
            (
                "daily 09:00",
                None,
                "2026-03-02T10:00:00+08:00",
                "2026-03-03T09:00:00+08:00",
            ),
            (
                "daily 09:00",
                Some("2026-03-02T09:00:00+08:00"),
                "2026-01-01T00:00:00+08:00",
                "2026-03-03T09:00:00+08:00",
            ),
            (
                "weekdays 09:00",
                Some("2026-03-06T09:00:10+08:00"),
                "2026-01-01T00:00:00+08:00",
                "2026-03-09T09:00:00+08:00",
            ),
            (
                "weekly MON 09:00",
                None,
                "2026-03-03T12:00:00+08:00",
                "2026-03-09T09:00:00+08:00",
            ),
            (
                "15m",
                None,
                "2026-03-02T08:00:00+08:00",
                "2026-03-02T08:15:00+08:00",
            ),
            (
                "2h",
                Some("2026-03-02T09:00:00+08:00"),
                "2026-03-01T00:00:00+08:00",
                "2026-03-02T11:00:00+08:00",
            ),
            // enabled again after its last run: old slots are not made up
            (
                "daily 09:00",
                Some("2026-02-01T09:00:00+08:00"),
                "2026-03-02T10:00:00+08:00",
                "2026-03-03T09:00:00+08:00",
            ),
        ];
        let zone = zone("Asia/Shanghai");
        for (text, last, created, expected) in cases {
            let last = last.map(at);
            assert_eq!(
                next(every(text), last, at(created), &zone),
                at(expected),
                "{text} after {last:?}, created {created}"
            );
        }
    }

    #[test]
    fn several_missed_runs_are_due_once() {
        let zone = zone("Asia/Shanghai");
        let daily = every("daily 09:00");
        let created = at("2026-03-01T00:00:00+08:00");
        let last = at("2026-03-02T09:00:00+08:00");
        let now = at("2026-03-06T12:00:00+08:00");
        assert!(due(daily, Some(last), created, &zone, now));
        assert!(!due(daily, Some(now), created, &zone, now));
        assert_eq!(
            next(daily, Some(now), created, &zone),
            at("2026-03-07T09:00:00+08:00")
        );
    }

    #[test]
    fn due_from_its_time_on() {
        let zone = zone("Asia/Shanghai");
        let daily = every("daily 09:00");
        let created = at("2026-03-02T08:00:00+08:00");
        for (now, expected) in [
            ("2026-03-02T08:00:00+08:00", false),
            ("2026-03-02T08:59:59+08:00", false),
            ("2026-03-02T09:00:00+08:00", true),
        ] {
            assert_eq!(due(daily, None, created, &zone, at(now)), expected, "{now}");
        }
    }

    #[test]
    fn daylight_saving_runs_once_a_day() {
        let zone = zone("America/New_York");
        let created = at("2026-03-01T00:00:00-05:00");
        // 02:30 does not exist on 8 March.
        assert_eq!(
            next(
                every("daily 02:30"),
                Some(at("2026-03-07T02:30:00-05:00")),
                created,
                &zone
            ),
            at("2026-03-08T03:30:00-04:00")
        );
        // 01:30 happens twice on 1 November; only the first one counts.
        let daily = every("daily 01:30");
        let first = next(daily, Some(at("2026-10-31T01:30:00-04:00")), created, &zone);
        assert_eq!(first, at("2026-11-01T01:30:00-04:00"));
        assert_eq!(
            next(daily, Some(first), created, &zone),
            at("2026-11-02T01:30:00-05:00")
        );
    }

    #[test]
    fn unknown_zone_is_utc() {
        assert_eq!(zone("Mars/Olympus"), TimeZone::UTC);
    }

    #[test]
    fn retry_delays() {
        let cases = [
            (1, 0.5, 30_000),
            (1, 0.0, 24_000),
            (1, 1.0, 36_000),
            (2, 0.5, 120_000),
            (2, 1.0, 144_000),
            (3, 0.0, 480_000),
            (9, 0.5, 600_000),
        ];
        for (attempt, jitter, millis) in cases {
            assert_eq!(
                retry_delay(attempt, jitter),
                SignedDuration::from_millis(millis),
                "attempt {attempt}, jitter {jitter}"
            );
        }
    }

    #[test]
    fn candidates_by_priority_then_age_then_id() {
        let task = |id: &str, priority: &str, created: &str| -> Task {
            serde_json::from_value(serde_json::json!({
                "state": "inbox",
                "id": id,
                "title": "",
                "member": "lead",
                "source": "owner",
                "priority": priority,
                "created": created,
                "updated": created,
            }))
            .expect("test task")
        };
        let mut tasks = [
            task("T-0001", "low", "2026-03-01T00:00:00Z"),
            task("T-0004", "normal", "2026-03-02T00:00:00Z"),
            task("T-0003", "normal", "2026-03-02T00:00:00Z"),
            task("T-0005", "normal", "2026-03-01T00:00:00Z"),
            task("T-0006", "urgent", "2026-03-09T00:00:00Z"),
            task("T-0002", "high", "2026-03-09T00:00:00Z"),
        ];
        tasks.sort_by(candidate_order);
        let order: Vec<&str> = tasks.iter().map(|t| t.meta.id.as_str()).collect();
        assert_eq!(
            order,
            ["T-0006", "T-0002", "T-0005", "T-0003", "T-0004", "T-0001"]
        );
    }
}
