//! The only place that decides whether the team rests. See the Rest hours
//! section of `docs/architecture.md`. All times are in the owner's zone.

use jiff::{SignedDuration, Timestamp, tz::TimeZone};

use crate::{
    Hold, Language, Priority, Project, RestMode, RestSettings, RestState, RestWindow, Settings,
    Source,
    schedule::{clock, zone},
};

/// Days of windows looked at from the day before yesterday on.
const HORIZON_DAYS: u8 = 19;

/// A rest that goes on for this long never ends. Windows repeat weekly, but a
/// gap of an hour can vanish in one week's daylight-saving change and join two
/// weeks of rest, so one week is not enough to tell.
const ENDLESS: SignedDuration = SignedDuration::from_secs(15 * 24 * 60 * 60);

/// Why a task may not start now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resting {
    /// [`Timestamp::MAX`] when the rest never ends by itself.
    pub until: Timestamp,
}

impl From<Resting> for Hold {
    fn from(resting: Resting) -> Self {
        Hold::Rest {
            until: resting.until,
        }
    }
}

/// A project with its own rest hours follows those instead of the owner's.
fn effective<'a>(settings: &'a Settings, project: Option<&'a Project>) -> &'a RestSettings {
    project
        .and_then(|project| project.rest.as_ref())
        .unwrap_or(&settings.rest)
}

/// Whether the project, or the team when there is none, rests at `now`.
pub fn state(settings: &Settings, project: Option<&Project>, now: Timestamp) -> RestState {
    let rest = effective(settings, project);
    // The owner's own switch reaches a project with hours of its own too,
    // unless that project was switched by itself.
    let manual = [rest.manual, settings.rest.manual]
        .into_iter()
        .flatten()
        .find(|manual| manual.until > now);
    let Some(manual) = manual else {
        let zone = zone(&settings.owner.timezone);
        let (resting, until) = scheduled(rest, &zone, now);
        return RestState {
            resting,
            until,
            manual: false,
        };
    };
    let resting = manual.mode == RestMode::Rest;
    // When what follows the switch agrees with it, nothing changes at its end.
    let after = state(settings, project, manual.until);
    RestState {
        resting,
        until: if after.resting == resting {
            after.until
        } else {
            Some(manual.until)
        },
        manual: true,
    }
}

/// What the windows alone say at `at`, and when that changes.
fn scheduled(rest: &RestSettings, zone: &TimeZone, at: Timestamp) -> (bool, Option<Timestamp>) {
    if !rest.enabled {
        return (false, None);
    }
    let today = at.to_zoned_datetime(zone.clone()).date();
    let first = today
        .yesterday()
        .and_then(|date| date.yesterday())
        .unwrap_or(today);
    let mut spans = Vec::new();
    for window in &rest.windows {
        let (Some(start), Some(end)) = (clock(&window.start), clock(&window.end)) else {
            continue;
        };
        let mut date = first;
        for _ in 0..HORIZON_DAYS {
            let Ok(tomorrow) = date.tomorrow() else {
                break;
            };
            // 1 to 7, so the sign never matters.
            let weekday = date.weekday().to_monday_one_offset().unsigned_abs();
            if window.days.is_empty() || window.days.contains(&weekday) {
                let last = if end > start { date } else { tomorrow };
                let from = zone
                    .to_ambiguous_timestamp(date.to_datetime(start))
                    .compatible();
                let to = zone
                    .to_ambiguous_timestamp(last.to_datetime(end))
                    .compatible();
                // A window inside a daylight-saving gap can end up empty.
                if let (Ok(from), Ok(to)) = (from, to)
                    && from < to
                {
                    spans.push((from, to));
                }
            }
            date = tomorrow;
        }
    }
    spans.sort_unstable();

    // The first run of overlapping or touching windows that ends after `at`.
    let mut run: Option<(Timestamp, Timestamp)> = None;
    for (from, to) in spans {
        match &mut run {
            Some((_, end)) if from <= *end => *end = (*end).max(to),
            Some((_, end)) if *end > at => break,
            _ => run = Some((from, to)),
        }
    }
    match run {
        Some((from, to)) if to > at => {
            if from > at {
                (false, Some(from))
            } else {
                let endless = at.checked_add(ENDLESS).unwrap_or(Timestamp::MAX);
                (true, (to < endless).then_some(to))
            }
        }
        _ => (false, None),
    }
}

/// Whether a task from `source` may start at `now`. While resting only the
/// urgent tasks the settings except do.
pub fn may_start(
    settings: &Settings,
    project: Option<&Project>,
    source: &Source,
    priority: Priority,
    now: Timestamp,
) -> Result<(), Resting> {
    let except = &effective(settings, project).except;
    let excepted = priority == Priority::Urgent
        && match source {
            Source::Owner => except.owner_urgent,
            Source::Webhook(_) => except.webhook_urgent,
            _ => false,
        };
    if excepted {
        return Ok(());
    }
    let state = state(settings, project, now);
    if state.resting {
        Err(Resting {
            until: state.until.unwrap_or(Timestamp::MAX),
        })
    } else {
        Ok(())
    }
}

/// Whether the chat answers the owner at `now`.
pub fn chat_answers(settings: &Settings, now: Timestamp) -> bool {
    settings.rest.except.chat || !state(settings, None, now).resting
}

/// Why a form may not save the window, said in `language`.
pub fn check(window: &RestWindow, language: Language) -> Result<(), String> {
    for (zh, en, time) in [
        ("开始", "Start", &window.start),
        ("结束", "End", &window.end),
    ] {
        if clock(time).is_none() {
            return Err(match language {
                Language::Zh => format!("{zh}时间「{time}」不对，要写成 HH:MM（00:00 到 23:59）"),
                Language::En => {
                    format!("{en} time \"{time}\" is not HH:MM (00:00 to 23:59)")
                }
            });
        }
    }
    match window.days.iter().find(|day| !(1..=7).contains(*day)) {
        Some(day) => Err(match language {
            Language::Zh => format!("星期「{day}」不对，只能是 1（周一）到 7（周日）"),
            Language::En => format!("\"{day}\" is not a day: 1 (Monday) to 7 (Sunday)"),
        }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RestOverride;

    const SHANGHAI: &str = "Asia/Shanghai";
    const NEW_YORK: &str = "America/New_York";

    type Window<'a> = (&'a [u8], &'a str, &'a str);

    fn at(text: &str) -> Timestamp {
        text.parse().expect("test time")
    }

    fn window(&(days, start, end): &Window<'_>) -> RestWindow {
        RestWindow {
            days: days.to_vec(),
            start: start.to_owned(),
            end: end.to_owned(),
        }
    }

    fn settings(zone: &str, windows: &[Window<'_>]) -> Settings {
        let mut settings = Settings::default();
        settings.owner.timezone = zone.to_owned();
        settings.rest.windows = windows.iter().map(window).collect();
        settings
    }

    /// Every case is `(now, resting, until)`.
    fn expect(settings: &Settings, cases: &[(&str, bool, Option<&str>)]) {
        for &(now, resting, until) in cases {
            let state = state(settings, None, at(now));
            assert_eq!(
                (state.resting, state.until),
                (resting, until.map(at)),
                "at {now}"
            );
        }
    }

    #[test]
    fn nightly_window() {
        expect(
            &settings(SHANGHAI, &[(&[], "23:00", "09:00")]),
            &[
                (
                    "2026-03-02T22:00:00+08:00",
                    false,
                    Some("2026-03-02T23:00:00+08:00"),
                ),
                (
                    "2026-03-02T23:00:00+08:00",
                    true,
                    Some("2026-03-03T09:00:00+08:00"),
                ),
                (
                    "2026-03-03T08:59:59+08:00",
                    true,
                    Some("2026-03-03T09:00:00+08:00"),
                ),
                (
                    "2026-03-03T09:00:00+08:00",
                    false,
                    Some("2026-03-03T23:00:00+08:00"),
                ),
            ],
        );
    }

    #[test]
    fn over_midnight_on_given_days() {
        // Friday 23:00 to Saturday 09:00; 2026-03-06 is a Friday.
        expect(
            &settings(SHANGHAI, &[(&[5], "23:00", "09:00")]),
            &[
                (
                    "2026-03-06T00:30:00+08:00",
                    false,
                    Some("2026-03-06T23:00:00+08:00"),
                ),
                (
                    "2026-03-06T22:59:00+08:00",
                    false,
                    Some("2026-03-06T23:00:00+08:00"),
                ),
                (
                    "2026-03-07T08:59:00+08:00",
                    true,
                    Some("2026-03-07T09:00:00+08:00"),
                ),
                (
                    "2026-03-07T23:30:00+08:00",
                    false,
                    Some("2026-03-13T23:00:00+08:00"),
                ),
            ],
        );
    }

    #[test]
    fn windows_merge() {
        expect(
            &settings(
                SHANGHAI,
                &[
                    (&[], "13:30", "15:00"),
                    (&[], "12:00", "13:00"),
                    (&[], "13:00", "14:00"),
                    (&[], "22:00", "00:00"),
                    (&[], "00:00", "09:00"),
                ],
            ),
            &[
                (
                    "2026-03-02T11:00:00+08:00",
                    false,
                    Some("2026-03-02T12:00:00+08:00"),
                ),
                (
                    "2026-03-02T12:30:00+08:00",
                    true,
                    Some("2026-03-02T15:00:00+08:00"),
                ),
                (
                    "2026-03-02T22:30:00+08:00",
                    true,
                    Some("2026-03-03T09:00:00+08:00"),
                ),
            ],
        );
    }

    #[test]
    fn same_start_and_end_is_a_whole_day() {
        expect(
            &settings(SHANGHAI, &[(&[1], "08:00", "08:00")]),
            &[
                (
                    "2026-03-02T07:00:00+08:00",
                    false,
                    Some("2026-03-02T08:00:00+08:00"),
                ),
                (
                    "2026-03-03T07:59:00+08:00",
                    true,
                    Some("2026-03-03T08:00:00+08:00"),
                ),
            ],
        );
    }

    #[test]
    fn the_whole_week_never_ends() {
        let cases: [&[Window<'_>]; 3] = [
            &[(&[], "00:00", "00:00")],
            &[(&[], "12:00", "12:00")],
            &[(&[], "09:00", "21:00"), (&[], "21:00", "09:00")],
        ];
        for windows in cases {
            expect(
                &settings(SHANGHAI, windows),
                &[("2026-03-02T10:00:00+08:00", true, None)],
            );
        }
    }

    #[test]
    fn a_gap_that_daylight_saving_skips_joins_two_weeks() {
        // Everything but Sunday 02:00–03:00, which does not exist on 8 March.
        expect(
            &settings(
                NEW_YORK,
                &[
                    (&[1, 2, 3, 4, 5, 6], "00:00", "00:00"),
                    (&[7], "00:00", "02:00"),
                    (&[7], "03:00", "00:00"),
                ],
            ),
            &[(
                "2026-03-01T04:00:00-05:00",
                true,
                Some("2026-03-15T02:00:00-04:00"),
            )],
        );
    }

    #[test]
    fn daylight_saving_in_new_york() {
        // The night the clocks go forward is an hour short.
        expect(
            &settings(NEW_YORK, &[(&[], "23:00", "09:00")]),
            &[
                (
                    "2026-03-07T23:30:00-05:00",
                    true,
                    Some("2026-03-08T09:00:00-04:00"),
                ),
                (
                    "2026-10-31T23:30:00-04:00",
                    true,
                    Some("2026-11-01T09:00:00-05:00"),
                ),
            ],
        );
        // A start in the gap moves past it.
        expect(
            &settings(NEW_YORK, &[(&[], "02:30", "04:00")]),
            &[(
                "2026-03-08T00:00:00-05:00",
                false,
                Some("2026-03-08T03:30:00-04:00"),
            )],
        );
        // A time that happens twice means the first one.
        expect(
            &settings(NEW_YORK, &[(&[], "01:30", "03:00")]),
            &[
                (
                    "2026-11-01T00:00:00-04:00",
                    false,
                    Some("2026-11-01T01:30:00-04:00"),
                ),
                (
                    "2026-11-01T01:15:00-05:00",
                    true,
                    Some("2026-11-01T03:00:00-05:00"),
                ),
            ],
        );
        // A window that the gap leaves empty is skipped that day.
        expect(
            &settings(NEW_YORK, &[(&[], "02:30", "03:00")]),
            &[(
                "2026-03-08T00:00:00-05:00",
                false,
                Some("2026-03-09T02:30:00-04:00"),
            )],
        );
    }

    #[test]
    fn manual_override() {
        use RestMode::{Rest, Work};
        let nightly: &[Window<'_>] = &[(&[], "23:00", "09:00")];
        let always: &[Window<'_>] = &[(&[], "00:00", "00:00")];
        // (windows, mode, override end, now, resting, until, manual)
        let cases = [
            // work during the night until before it ends
            (
                nightly,
                Work,
                "2026-03-03T02:00:00+08:00",
                "2026-03-03T01:00:00+08:00",
                false,
                Some("2026-03-03T02:00:00+08:00"),
                true,
            ),
            // work past its end: the next change is the next night
            (
                nightly,
                Work,
                "2026-03-03T10:00:00+08:00",
                "2026-03-03T01:00:00+08:00",
                false,
                Some("2026-03-03T23:00:00+08:00"),
                true,
            ),
            // rest by day, over before the night
            (
                nightly,
                Rest,
                "2026-03-02T15:00:00+08:00",
                "2026-03-02T14:00:00+08:00",
                true,
                Some("2026-03-02T15:00:00+08:00"),
                true,
            ),
            // rest into the night: only the night's end changes anything
            (
                nightly,
                Rest,
                "2026-03-02T23:30:00+08:00",
                "2026-03-02T22:00:00+08:00",
                true,
                Some("2026-03-03T09:00:00+08:00"),
                true,
            ),
            // rest until the very start of the night
            (
                nightly,
                Rest,
                "2026-03-02T23:00:00+08:00",
                "2026-03-02T22:00:00+08:00",
                true,
                Some("2026-03-03T09:00:00+08:00"),
                true,
            ),
            // expired
            (
                nightly,
                Work,
                "2026-03-03T01:00:00+08:00",
                "2026-03-03T01:00:00+08:00",
                true,
                Some("2026-03-03T09:00:00+08:00"),
                false,
            ),
            (
                always,
                Work,
                "2026-03-02T15:00:00+08:00",
                "2026-03-02T14:00:00+08:00",
                false,
                Some("2026-03-02T15:00:00+08:00"),
                true,
            ),
            (
                always,
                Rest,
                "2026-03-02T15:00:00+08:00",
                "2026-03-02T14:00:00+08:00",
                true,
                None,
                true,
            ),
        ];
        for (windows, mode, end, now, resting, until, manual) in cases {
            let mut settings = settings(SHANGHAI, windows);
            settings.rest.manual = Some(RestOverride {
                mode,
                until: at(end),
            });
            assert_eq!(
                state(&settings, None, at(now)),
                RestState {
                    resting,
                    until: until.map(at),
                    manual,
                },
                "{mode:?} until {end}, at {now}"
            );
        }
    }

    #[test]
    fn bad_input_is_ignored() {
        let night = "2026-03-02T23:30:00+08:00";
        expect(
            &settings(
                SHANGHAI,
                &[
                    (&[], "25:00", "09:00"),
                    (&[], "noon", "13:00"),
                    (&[0, 9], "00:00", "00:00"),
                    (&[], "23:00", "09:00"),
                ],
            ),
            &[(night, true, Some("2026-03-03T09:00:00+08:00"))],
        );
        expect(
            &settings(SHANGHAI, &[(&[], "23:00", "")]),
            &[(night, false, None)],
        );
        // An unknown zone is UTC.
        expect(
            &settings("Nowhere/City", &[(&[], "23:00", "09:00")]),
            &[("2026-03-02T23:30:00Z", true, Some("2026-03-03T09:00:00Z"))],
        );
    }

    #[test]
    fn disabled_rest_and_project_rest() {
        let night = at("2026-03-02T23:30:00+08:00");
        let mut settings = settings(SHANGHAI, &[(&[], "23:00", "09:00")]);
        let mut project: Project = serde_json::from_value(serde_json::json!({
            "slug": "site",
            "name": "Site",
            "created": "2026-01-01T00:00:00Z",
        }))
        .expect("test project");

        assert!(state(&settings, Some(&project), night).resting);
        project.rest = Some(RestSettings {
            enabled: false,
            ..RestSettings::default()
        });
        assert_eq!(
            state(&settings, Some(&project), night),
            RestState::default()
        );

        settings.rest.enabled = false;
        assert_eq!(state(&settings, None, night), RestState::default());
        project.rest = Some(RestSettings::default());
        assert!(state(&settings, Some(&project), night).resting);
    }

    #[test]
    fn the_owners_switch_covers_projects_with_their_own_hours() {
        let noon = at("2026-03-02T12:00:00+08:00");
        let one = at("2026-03-02T13:00:00+08:00");
        let two = at("2026-03-02T14:00:00+08:00");
        let mut settings = settings(SHANGHAI, &[]);
        settings.rest.manual = Some(RestOverride {
            mode: RestMode::Rest,
            until: two,
        });
        let mut project: Project = serde_json::from_value(serde_json::json!({
            "slug": "site",
            "name": "Site",
            "created": "2026-01-01T00:00:00Z",
            "rest": { "enabled": false },
        }))
        .expect("test project");
        let rests = |settings: &Settings, project: &Project, now| {
            let state = state(settings, Some(project), now);
            (state.resting, state.until)
        };
        assert_eq!(rests(&settings, &project, noon), (true, Some(two)));

        // Switched to work by itself, the project joins the rest after that.
        project.rest.as_mut().expect("own hours").manual = Some(RestOverride {
            mode: RestMode::Work,
            until: one,
        });
        assert_eq!(rests(&settings, &project, noon), (false, Some(one)));
        assert_eq!(rests(&settings, &project, one), (true, Some(two)));
    }

    #[test]
    fn what_may_start() {
        let night = at("2026-03-02T23:30:00+08:00");
        let morning = Some(at("2026-03-03T09:00:00+08:00"));
        let mut settings = settings(SHANGHAI, &[(&[], "23:00", "09:00")]);
        let owner = Source::Owner;
        let webhook = Source::Webhook("github".to_owned());
        let routine = Source::Routine("daily".to_owned());
        // (source, priority, owner_urgent, webhook_urgent, starts)
        let cases = [
            (&owner, Priority::Urgent, true, false, true),
            (&owner, Priority::Urgent, false, true, false),
            (&owner, Priority::High, true, true, false),
            (&webhook, Priority::Urgent, true, false, false),
            (&webhook, Priority::Urgent, false, true, true),
            (&webhook, Priority::Normal, true, true, false),
            (&routine, Priority::Urgent, true, true, false),
            (&Source::System, Priority::Urgent, true, true, false),
        ];
        for (source, priority, owner_urgent, webhook_urgent, starts) in cases {
            settings.rest.except.owner_urgent = owner_urgent;
            settings.rest.except.webhook_urgent = webhook_urgent;
            let held = may_start(&settings, None, source, priority, night)
                .err()
                .map(|resting| resting.until);
            assert_eq!(
                held,
                if starts { None } else { morning },
                "{source} {priority:?}"
            );
        }
        let day = at("2026-03-02T12:00:00+08:00");
        assert_eq!(
            may_start(&settings, None, &routine, Priority::Low, day),
            Ok(())
        );
    }

    #[test]
    fn an_endless_rest_holds_until_the_far_future() {
        let settings = settings(SHANGHAI, &[(&[], "00:00", "00:00")]);
        let held = may_start(
            &settings,
            None,
            &Source::Idle,
            Priority::Normal,
            at("2026-03-02T10:00:00+08:00"),
        );
        assert_eq!(
            held.map_err(Hold::from),
            Err(Hold::Rest {
                until: Timestamp::MAX
            })
        );
    }

    #[test]
    fn chat_during_rest() {
        let night = at("2026-03-02T23:30:00+08:00");
        let day = at("2026-03-02T12:00:00+08:00");
        let mut settings = settings(SHANGHAI, &[(&[], "23:00", "09:00")]);
        assert!(chat_answers(&settings, night));
        settings.rest.except.chat = false;
        assert!(!chat_answers(&settings, night));
        assert!(chat_answers(&settings, day));
    }

    #[test]
    fn checks_a_window() {
        let cases: [(Window<'_>, bool); 7] = [
            ((&[], "23:00", "09:00"), true),
            ((&[1, 7], "00:00", "00:00"), true),
            ((&[], "24:00", "09:00"), false),
            ((&[], "23:00", "9"), false),
            ((&[], "", "09:00"), false),
            ((&[0], "23:00", "09:00"), false),
            ((&[8], "23:00", "09:00"), false),
        ];
        for (case, valid) in cases {
            assert_eq!(
                check(&window(&case), Language::En).is_ok(),
                valid,
                "{case:?}"
            );
        }
    }
}
