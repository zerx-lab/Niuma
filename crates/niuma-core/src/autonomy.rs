//! What the team may do without asking the owner first.

use crate::{Autonomy, PublicPolicy, Settings, Source, Trust};

/// The member's own level, else the team's.
pub fn level(settings: &Settings, member: &str) -> Autonomy {
    settings
        .members
        .get(member)
        .and_then(|member| member.autonomy)
        .unwrap_or(settings.autonomy)
}

/// Whether a new task waits for the owner's approval.
///
/// `policy` is what the project lets strangers start; it matters only with
/// trust [`Trust::Public`]. A webhook of the owner or of a member never waits:
/// the owner opted the repository in.
pub fn needs_approval(
    settings: &Settings,
    member: &str,
    source: &Source,
    trust: Trust,
    policy: PublicPolicy,
    readonly_routine: bool,
) -> bool {
    let onboarding = level(settings, member) == Autonomy::Onboarding;
    match source {
        // Idle work is a menu the owner picks from, so it asks already.
        Source::Owner | Source::System | Source::Idle => false,
        Source::Guest(_) => true,
        // Anything but an explicit `run` fails closed for a stranger's text.
        _ if trust == Trust::Public && policy != PublicPolicy::Run => true,
        Source::Webhook(_) => false,
        // A read-only routine only observes; what it wants changed comes back
        // as follow-ups.
        Source::Routine(_) => onboarding && !readonly_routine,
        Source::Followup(_) => onboarding,
    }
}

/// Whether the judge's answer counts; in onboarding it only shadows.
pub fn judge_may_decide(level: Autonomy) -> bool {
    level != Autonomy::Onboarding
}

/// The items an answer to a numbered menu of `count` items picks, as the
/// numbers on the card (from 1), in order and without repeats.
///
/// `none` is an empty list. None means the answer is not a pick, so the card
/// stays open. What follows a colon is the owner's note.
pub fn parse_picks(answer: &str, count: usize) -> Option<Vec<usize>> {
    let choice = answer.split([':', '：']).next().unwrap_or_default().trim();
    if choice.eq_ignore_ascii_case("all") || choice == "全部" {
        return Some((1..=count).collect());
    }
    if choice.eq_ignore_ascii_case("none") || choice == "都不要" {
        return Some(Vec::new());
    }
    let mut picks = Vec::new();
    for word in choice.split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '、')) {
        if word.is_empty() {
            continue;
        }
        let pick: usize = word.parse().ok()?;
        if !(1..=count).contains(&pick) {
            return None;
        }
        picks.push(pick);
    }
    if picks.is_empty() {
        return None;
    }
    picks.sort_unstable();
    picks.dedup();
    Some(picks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemberSettings;

    const LEVELS: [Autonomy; 3] = [
        Autonomy::Onboarding,
        Autonomy::Assisted,
        Autonomy::Autonomous,
    ];

    #[test]
    fn a_member_may_have_its_own_level() {
        let mut settings = Settings {
            autonomy: Autonomy::Assisted,
            ..Settings::default()
        };
        settings.members.insert(
            "lead".to_owned(),
            MemberSettings {
                autonomy: Some(Autonomy::Autonomous),
                ..MemberSettings::default()
            },
        );
        settings
            .members
            .insert("reviewer".to_owned(), MemberSettings::default());
        assert_eq!(level(&settings, "lead"), Autonomy::Autonomous);
        assert_eq!(level(&settings, "reviewer"), Autonomy::Assisted);
        assert_eq!(level(&settings, "nobody"), Autonomy::Assisted);
    }

    #[test]
    fn what_waits_for_approval() {
        use PublicPolicy::{Ignore, Propose, Run};
        use Trust::{Member, Owner, Public};
        let routine = Source::Routine("daily".to_owned());
        let followup = Source::Followup("T-0001".to_owned());
        let webhook = Source::Webhook("github".to_owned());
        // (source, trust, policy, readonly, waits at onboarding/assisted/autonomous)
        let cases = [
            (Source::Owner, Owner, Propose, false, [false, false, false]),
            (Source::System, Owner, Propose, false, [false, false, false]),
            (Source::Idle, Owner, Propose, false, [false, false, false]),
            (webhook.clone(), Public, Propose, false, [true, true, true]),
            (webhook.clone(), Public, Ignore, false, [true, true, true]),
            (webhook.clone(), Public, Run, false, [false, false, false]),
            (
                webhook.clone(),
                Member,
                Propose,
                false,
                [false, false, false],
            ),
            (webhook, Owner, Propose, false, [false, false, false]),
            (routine.clone(), Owner, Propose, false, [true, false, false]),
            (routine, Owner, Propose, true, [false, false, false]),
            (
                followup.clone(),
                Owner,
                Propose,
                false,
                [true, false, false],
            ),
            (followup.clone(), Owner, Propose, true, [true, false, false]),
            (followup, Public, Propose, false, [true, true, true]),
        ];
        for (source, trust, policy, readonly, expected) in cases {
            for (autonomy, waits) in LEVELS.into_iter().zip(expected) {
                let settings = Settings {
                    autonomy,
                    ..Settings::default()
                };
                assert_eq!(
                    needs_approval(&settings, "lead", &source, trust, policy, readonly),
                    waits,
                    "{source} {trust:?} {policy:?} readonly={readonly} at {autonomy:?}"
                );
            }
        }
    }

    #[test]
    fn the_judge_only_shadows_in_onboarding() {
        assert_eq!(LEVELS.map(judge_may_decide), [false, true, true]);
    }

    #[test]
    fn picks() {
        let cases: [(&str, Option<&[usize]>); 18] = [
            ("all", Some(&[1, 2, 3])),
            (" ALL ", Some(&[1, 2, 3])),
            ("全部", Some(&[1, 2, 3])),
            ("none", Some(&[])),
            ("都不要", Some(&[])),
            ("1,3", Some(&[1, 3])),
            ("1、3", Some(&[1, 3])),
            ("1 3", Some(&[1, 3])),
            ("3，1, 3", Some(&[1, 3])),
            ("2: after the release", Some(&[2])),
            ("1,3：第二个先不做", Some(&[1, 3])),
            ("none: not this week", Some(&[])),
            ("4", None),
            ("0", None),
            ("1,4", None),
            ("", None),
            ("1 no 2 yes", None),
            ("what is the second one?", None),
        ];
        for (answer, expected) in cases {
            assert_eq!(parse_picks(answer, 3).as_deref(), expected, "{answer:?}");
        }
    }
}
