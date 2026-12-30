//! The accounts of the runtimes on this machine: which one a run uses, which
//! reached a limit or has to sign in again. Ported from Noop's `accounts.ts`.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{LazyLock, Mutex, PoisonError},
};

use anyhow::{Context as _, Result};
use jiff::{
    SignedDuration, Timestamp,
    civil::{Date, Time},
    tz::TimeZone,
};
use niuma_acp::catalog::{self, How};
use niuma_core::{Account, AccountState, AccountView, EventKind, HubEvent, Language, Settings};
use regex_lite::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ctx::Ctx, events, runtimes};

/// The account that is the CLI's own sign-in; a runtime with none configured
/// has only this one.
pub const DEFAULT: &str = "default";

/// Only the end of a long output is its failure.
const TAIL: usize = 4000;
/// A signed-out account is tried again after this: the owner may have signed in
/// by hand, which the daemon cannot see.
const LOGIN_RETRY: SignedDuration = SignedDuration::from_mins(30);
/// A fault that stays is told again after this.
const RETELL: SignedDuration = SignedDuration::from_hours(24);
/// Added to a stated reset time, for clocks that differ.
const LAG: SignedDuration = SignedDuration::from_mins(2);

fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("the patterns of this module are valid")
}

/// The model API refusing this machine's network. Every account goes through
/// the same one, so no other account and no new sign-in helps.
static NETWORK: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)blocked before it reached [^.\n]*API|the reply came from a network proxy, not Anthropic|network this request came from isn't allowed|supported-countries|not currently available in your location|a web page, not an API reply[^\n]*?(?:Unable to load site|using a VPN)|Unable to load site[^\n]*?using a VPN|user location is not supported|unsupported_country_region_territory|country, region, or territory not supported",
    )
});

static LOGIN: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)not logged in|please run /login|invalid api key|authentication[_ ]error|\b401\b|oauth (token|session) (has )?expired|login reached its time limit|login required|unauthorized|codex login|no valid authentication found|please sign in|matches no signed-in account",
        r"|authentication required|invalid x-api-key|incorrect api key|invalid_api_key|api key not valid|api_key_invalid|unauthenticated|invalid[_ ]authentication|please set an auth method|refresh token (has )?(expired|already been used)",
        r"|请(先|重新)登录|登录(状态)?(已)?(过期|失效)|(api ?key|密钥|令牌)\s*(无效|错误|已过期)|无效的\s*(api ?key|密钥|令牌)|身份验证失败|认证失败",
    ))
});

static QUOTA: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)usage limit|rate[ _-]?limit|limit reached|quota|credit balance is too low|no credits remaining|insufficient credits|purchase more credits|out of credits|\b402\b|add credits to continue|payment is past due|too many requests|\b429\b|overloaded|hit your .*limit",
        r"|credit_balance_too_low|resource[_ ]exhausted|resource has been exhausted|insufficient[_ ]balance|max request per minute",
        r"|(用量|使用量|额度|配额|限额)(已经?)?(达到?了?上限|超出?限[制额]?|用完|用尽|耗尽|不足)|(超出|超过)了?(配额|限额|额度|用量|速率限制|频率限制)|(速率|频率|调用次数|请求次数)已?达到?了?上限|余额不足|请求过于频繁|请求频率过高|限流",
    ))
});

/// "try again at 3pm" names a reset; "try again in a moment" is what a gateway
/// says about its own trouble.
static TRY_AGAIN: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)try again (at|in)"));
static VAGUE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)^ (a|a few|some) (moments?|bit|while|seconds?|minutes?)\b"));

/// What an error says is wrong with the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Network,
    Login,
    Quota,
}

/// Reads the error a runtime or its model API reported. It is made for error
/// text only, never for what an agent writes.
pub fn classify(error: &str) -> Option<Kind> {
    let text = tail(error);
    if NETWORK.is_match(text) {
        Some(Kind::Network)
    } else if LOGIN.is_match(text) {
        Some(Kind::Login)
    } else if QUOTA.is_match(text)
        || TRY_AGAIN
            .find_iter(text)
            .any(|found| !VAGUE.is_match(&text[found.end()..]))
    {
        Some(Kind::Quota)
    } else {
        None
    }
}

fn tail(text: &str) -> &str {
    let mut start = text.len().saturating_sub(TAIL);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// When a limit is over, by what the message says; else in one hour. `zone` is
/// this machine's, for a time the message gives without one.
pub fn reset_time(text: &str, now: Timestamp, zone: &TimeZone) -> Timestamp {
    stated_reset(text, now, zone).unwrap_or(now + SignedDuration::from_hours(1))
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// `Claude AI usage limit reached|1767225600`.
static EPOCH: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)usage limit reached\|(\d{10})\b"));
/// Claude names its zone: `resets 7:20pm (Asia/Singapore)`.
static ZONE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\(([A-Za-z]+/[A-Za-z_+\-/]+)\)"));
/// `resets Dec 1, 4pm`, `try again at Dec 10th, 2026 3:38 PM`.
static DAY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)(?:resets?|again\s+at)\s+(?:on\s+)?([a-z]{3})[a-z]*\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(?:(\d{4}),?\s+)?(?:at\s+)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)?",
    )
});
/// `明天 0 点恢复`.
static CHINESE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(今天|明天)\s*(\d{1,2})\s*[点點時时](?:\s*(\d{1,2})\s*分)?\s*恢复"));
/// `resets 7pm`, `try again at 19:20`, `resets 19:20`. Without am or pm and
/// without `at` the minutes are required, so that a bare number is no time.
static CLOCK: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        pattern(r"(?i)(?:resets?|again)\s+(?:at\s+)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)\b"),
        pattern(r"(?i)(?:resets?|again)\s+at\s+(\d{1,2})(?::(\d{2}))?"),
        pattern(r"(?i)(?:resets?|again)\s+(\d{1,2}):(\d{2})"),
    ]
});
/// `in 2h 13m`, `in 3 days 2 hours and 5 minutes`.
static AFTER: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)\bin\s+((?:\d+\s*[a-z]+[\s,]*(?:and\s+)?)+)"));
static AMOUNT: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)(\d+)\s*([a-z]+)"));

/// The reset time the message itself names.
fn stated_reset(text: &str, now: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
    let text = tail(text);
    if let Some(found) = EPOCH.captures(text)
        && let Some(at) = found[1]
            .parse()
            .ok()
            .and_then(|second| Timestamp::from_second(second).ok())
        && at > now
    {
        return Some(at);
    }

    let named = ZONE
        .captures(text)
        .and_then(|found| TimeZone::get(&found[1]).ok());
    let clock = named.as_ref().unwrap_or(zone);
    let wall = now.to_zoned_datetime(clock.clone()).date();

    // A weekly limit names a date.
    if let Some(found) = DAY.captures(text)
        && let Some(month) = MONTHS
            .iter()
            .position(|month| found[1].eq_ignore_ascii_case(month))
    {
        let day: i8 = found[2].parse().ok()?;
        let hour = hour_of(found[4].parse().ok()?, found.get(6).map(|m| m.as_str()));
        let minute: i8 = found.get(5).map_or(Some(0), |m| m.as_str().parse().ok())?;
        let in_year = |year: i16| {
            let date = Date::new(year, month as i8 + 1, day).ok()?;
            instant(clock, date, hour, minute)
        };
        let mut at = match found.get(3) {
            Some(year) => in_year(year.as_str().parse().ok()?)?,
            None => in_year(wall.year())?,
        };
        if found.get(3).is_none() && at < now - SignedDuration::from_hours(24) {
            at = in_year(wall.year() + 1)?;
        }
        if at > now {
            return Some(at);
        }
    }

    if let Some(found) = CHINESE.captures(text) {
        let mut date = now.to_zoned_datetime(zone.clone()).date();
        if &found[1] == "明天" {
            date = date.tomorrow().ok()?;
        }
        let hour = found[2].parse().ok()?;
        let minute = found.get(3).map_or(Some(0), |m| m.as_str().parse().ok())?;
        if let Some(at) = instant(zone, date, hour, minute)
            && at > now
        {
            return Some(at);
        }
    }

    if let Some(found) = CLOCK.iter().find_map(|form| form.captures(text)) {
        let hour = hour_of(found[1].parse().ok()?, found.get(3).map(|m| m.as_str()));
        let minute = found.get(2).map_or(Some(0), |m| m.as_str().parse().ok())?;
        let at = instant(clock, wall, hour, minute)?;
        if at >= now {
            return Some(at);
        }
        // A time just gone, from a late report, is now and not tomorrow.
        if now.duration_since(at) < SignedDuration::from_mins(30) {
            return Some(now + LAG);
        }
        return instant(clock, wall.tomorrow().ok()?, hour, minute);
    }

    AFTER.captures_iter(text).find_map(|found| {
        let mut minutes: i64 = 0;
        for amount in AMOUNT.captures_iter(&found[1]) {
            let count: i64 = amount[1].parse().ok().filter(|count| *count < 10_000)?;
            minutes += count
                * match amount[2].to_ascii_lowercase().as_str() {
                    "d" | "day" | "days" => 24 * 60,
                    "h" | "hr" | "hrs" | "hour" | "hours" => 60,
                    "m" | "min" | "mins" | "minute" | "minutes" => 1,
                    _ => break,
                };
        }
        (minutes > 0).then(|| now + SignedDuration::from_mins(minutes) + LAG)
    })
}

fn hour_of(hour: i8, half: Option<&str>) -> i8 {
    match half {
        Some(half) if half.eq_ignore_ascii_case("pm") => hour % 12 + 12,
        Some(_) => hour % 12,
        None => hour,
    }
}

/// `hour:minute` of `date` in `zone`, plus the lag. None when it is no time.
fn instant(zone: &TimeZone, date: Date, hour: i8, minute: i8) -> Option<Timestamp> {
    let time = Time::new(hour, minute, 0, 0).ok()?;
    let at = date
        .to_datetime(time)
        .to_zoned_datetime(zone.clone())
        .ok()?;
    Some(at.timestamp() + LAG)
}

/// An account of one runtime.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AccountId {
    pub runtime: String,
    pub id: String,
}

impl AccountId {
    fn key(&self) -> String {
        format!("{}/{}", self.runtime, self.id)
    }
}

/// The account for the next run of a runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    Use(AccountId),
    /// None can be used. The earliest time a limit is over, when one is known.
    Wait(Option<Timestamp>),
}

/// What a failed run means for its account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Quota { until: Timestamp },
    Login,
    Network,
}

/// What this machine remembers about an account, in `accounts.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    /// Of the account's environment: with a new key it starts clean.
    fingerprint: String,
    cooldown_until: Option<Timestamp>,
    needs_login: bool,
    retry_at: Option<Timestamp>,
    login_told: Option<Timestamp>,
    network_told: Option<Timestamp>,
    last_error: Option<String>,
}

type Records = BTreeMap<String, Record>;

/// The accounts' state. It lives in the file, which `niumad` commands change
/// too, so it is read each time.
#[derive(Default)]
pub struct Accounts {
    writing: Mutex<()>,
}

impl Accounts {
    /// The first usable account by priority. A signed-out one is only tried
    /// again when nothing else is left.
    pub fn pick(&self, ctx: &Ctx, runtime: &str) -> Pick {
        let settings = ctx.settings();
        let records = records(ctx);
        let now = ctx.now();
        let mut retry = None;
        let mut reset: Option<Timestamp> = None;
        for account in accounts_of(&settings, runtime) {
            if account.disabled {
                continue;
            }
            let record = current(ctx, &records, &account);
            let id = AccountId {
                runtime: account.runtime,
                id: account.id,
            };
            let Some(record) = record else {
                return Pick::Use(id);
            };
            if let Some(until) = record.cooldown_until.filter(|until| *until > now) {
                reset = Some(reset.map_or(until, |earliest| earliest.min(until)));
            } else if !record.needs_login {
                return Pick::Use(id);
            } else if record.retry_at.is_none_or(|at| at <= now) {
                retry.get_or_insert(id);
            }
        }
        retry.map_or(Pick::Wait(reset), Pick::Use)
    }

    /// Takes note of a failed run of `account`. The events tell the owner of a
    /// fault once; a text that is none of the faults changes nothing.
    pub fn report(
        &self,
        ctx: &Ctx,
        account: &AccountId,
        error: &str,
    ) -> (Option<Fault>, Vec<HubEvent>) {
        let Some(kind) = classify(error) else {
            return (None, Vec::new());
        };
        let settings = ctx.settings();
        let spec = accounts_of(&settings, &account.runtime)
            .into_iter()
            .find(|spec| spec.id == account.id);
        let fingerprint = spec
            .as_ref()
            .map_or_else(String::new, |spec| fingerprint(ctx, spec));
        let now = ctx.now();

        let guard = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut records = records(ctx);
        let record = records.entry(account.key()).or_default();
        if record.fingerprint != fingerprint {
            *record = Record {
                fingerprint,
                ..Record::default()
            };
        }
        record.last_error = Some(one_line(error));
        let due = |told: Option<Timestamp>| told.is_none_or(|at| now.duration_since(at) >= RETELL);
        let (fault, tell) = match kind {
            Kind::Quota => {
                let zone = TimeZone::system();
                let running = record.cooldown_until.filter(|until| *until > now);
                // Runs that fail together share one cooldown; only a reset
                // stated well past it moves it.
                let until = match running {
                    Some(until) => stated_reset(error, now, &zone)
                        .filter(|at| at.duration_since(until) > SignedDuration::from_mins(5))
                        .unwrap_or(until),
                    None => reset_time(error, now, &zone),
                };
                record.cooldown_until = Some(until);
                (Fault::Quota { until }, running.is_none())
            }
            Kind::Login => {
                let tell = !record.needs_login || due(record.login_told);
                record.needs_login = true;
                record.retry_at = Some(now + LOGIN_RETRY);
                if tell {
                    record.login_told = Some(now);
                }
                (Fault::Login, tell)
            }
            Kind::Network => {
                let tell = due(record.network_told);
                if tell {
                    record.network_told = Some(now);
                }
                (Fault::Network, tell)
            }
        };
        save(ctx, &records);
        drop(guard);

        let events = if tell {
            vec![self.notice(ctx, &settings, account, spec.as_ref(), fault)]
        } else {
            Vec::new()
        };
        (Some(fault), events)
    }

    /// Forgets the faults of `account`: it signed in, or a run of it worked.
    pub fn clear(&self, ctx: &Ctx, account: &AccountId) {
        let _guard = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut records = records(ctx);
        if records.remove(&account.key()).is_some() {
            save(ctx, &records);
        }
    }

    /// The accounts of the runtimes installed here, and those configured.
    pub fn views(&self, ctx: &Ctx) -> Vec<AccountView> {
        let settings = ctx.settings();
        let records = records(ctx);
        let now = ctx.now();
        let mut names = runtimes::available(ctx);
        for account in &settings.accounts {
            if !names.contains(&account.runtime) {
                names.push(account.runtime.clone());
            }
        }
        names
            .iter()
            .flat_map(|runtime| accounts_of(&settings, runtime))
            .map(|account| {
                let record = current(ctx, &records, &account);
                let cooldown = record
                    .and_then(|record| record.cooldown_until)
                    .filter(|until| *until > now);
                let (state, until) = if account.disabled {
                    (AccountState::Off, None)
                } else if record.is_some_and(|record| record.needs_login) {
                    (AccountState::NeedsLogin, None)
                } else if cooldown.is_some() {
                    (AccountState::Cooldown, cooldown)
                } else {
                    (AccountState::Ok, None)
                };
                let label = if account.label.is_empty() {
                    account.id.clone()
                } else {
                    account.label
                };
                AccountView {
                    id: account.id,
                    runtime: account.runtime,
                    label,
                    state,
                    until,
                }
            })
            .collect()
    }

    /// The environment a run of `account` gets: its values with the secrets
    /// filled in, and for another account than the CLI's own the folder that
    /// keeps its sign-in.
    pub fn env(&self, ctx: &Ctx, account: &AccountId) -> Result<Vec<(String, String)>> {
        let spec = accounts_of(&ctx.settings(), &account.runtime)
            .into_iter()
            .find(|spec| spec.id == account.id)
            .with_context(|| format!("{} has no account `{}`", account.runtime, account.id))?;
        let mut env = spec
            .env
            .iter()
            .map(|(key, value)| Ok((key.clone(), ctx.expand(value)?)))
            .collect::<Result<Vec<_>>>()?;
        if account.id != DEFAULT
            && let Some(variable) =
                catalog::runtime(&account.runtime).and_then(|runtime| runtime.account_env)
            && !spec.env.contains_key(variable)
        {
            let folder = ctx.home.path(&format!("accounts/{}", account.id));
            create_private(&folder)
                .with_context(|| format!("cannot create {}", folder.display()))?;
            env.push((variable.to_owned(), folder.to_string_lossy().into_owned()));
        }
        Ok(env)
    }

    fn notice(
        &self,
        ctx: &Ctx,
        settings: &Settings,
        account: &AccountId,
        spec: Option<&Account>,
        fault: Fault,
    ) -> HubEvent {
        let english = settings.owner.language == Language::En;
        let name = runtimes::name(settings, &account.runtime);
        let label = spec
            .map(|spec| spec.label.as_str())
            .filter(|label| !label.is_empty())
            .unwrap_or(&account.id);
        let host = &ctx.local.host;
        let now = ctx.now();
        let (kind, text) = match fault {
            Fault::Quota { until } => {
                let zone =
                    TimeZone::get(&settings.owner.timezone).unwrap_or_else(|_| TimeZone::system());
                let at = until.to_zoned_datetime(zone.clone());
                let format = if at.date() == now.to_zoned_datetime(zone).date() {
                    "%H:%M"
                } else {
                    "%m-%d %H:%M"
                };
                let at = at.strftime(format);
                let mut text = if english {
                    format!("{name} account `{label}` on {host} hit its limit; it is back at {at}.")
                } else {
                    format!("{host} 上的 {name} 账号 {label} 到了用量上限，{at} 恢复。")
                };
                if let Pick::Use(other) = self.pick(ctx, &account.runtime)
                    && other != *account
                {
                    let other = other.id;
                    text.push_str(&if english {
                        format!(" Using `{other}` meanwhile.")
                    } else {
                        format!("这期间改用账号 {other}。")
                    });
                }
                (EventKind::Notice, text)
            }
            Fault::Login => {
                let command = login_command(ctx, account);
                let key = spec.is_some_and(|spec| !spec.env.is_empty());
                let text = match (english, key) {
                    (true, false) => format!(
                        "{name} account `{label}` on {host} has to log in. Run there: `{command}`"
                    ),
                    (true, true) => format!(
                        "{name} account `{label}` on {host} was refused. Update its key in the settings, or run there: `{command}`"
                    ),
                    (false, false) => format!(
                        "{host} 上的 {name} 账号 {label} 需要重新登录，请在那台机器上运行 `{command}`"
                    ),
                    (false, true) => format!(
                        "{host} 上的 {name} 账号 {label} 认证失败。请在设置里更新它的密钥，或在那台机器上运行 `{command}`"
                    ),
                };
                (EventKind::Login, text)
            }
            Fault::Network => {
                let text = if english {
                    format!(
                        "{name} refuses the network of {host} (VPN, proxy or region). Another account will not help; check that machine's network."
                    )
                } else {
                    format!(
                        "{name} 拒绝了 {host} 的网络（VPN、代理或地区限制）。换账号没用，请检查这台机器的网络。"
                    )
                };
                (EventKind::Notice, text)
            }
        };
        events::say(kind, "hub", text).build(now)
    }
}

/// The accounts of a runtime on this machine, the preferred first.
fn accounts_of(settings: &Settings, runtime: &str) -> Vec<Account> {
    let mut accounts: Vec<Account> = settings
        .accounts
        .iter()
        .filter(|account| account.runtime == runtime)
        .cloned()
        .collect();
    if accounts.is_empty() {
        accounts.push(Account {
            id: DEFAULT.to_owned(),
            runtime: runtime.to_owned(),
            label: String::new(),
            priority: 0,
            disabled: false,
            env: BTreeMap::new(),
        });
    }
    accounts.sort_by_key(|account| std::cmp::Reverse(account.priority));
    accounts
}

fn fingerprint(ctx: &Ctx, account: &Account) -> String {
    let mut hash = Sha256::new();
    for (key, value) in &account.env {
        let value = ctx.expand(value).unwrap_or_else(|_| value.clone());
        for part in [key.as_str(), &value] {
            hash.update(part.as_bytes());
            hash.update([0]);
        }
    }
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The account's record, unless its environment changed since.
fn current<'a>(ctx: &Ctx, records: &'a Records, account: &Account) -> Option<&'a Record> {
    records
        .get(&format!("{}/{}", account.runtime, account.id))
        .filter(|record| record.fingerprint == fingerprint(ctx, account))
}

fn records(ctx: &Ctx) -> Records {
    runtimes::read_state(&ctx.home.path("accounts.json"))
}

fn save(ctx: &Ctx, records: &Records) {
    if let Err(error) = runtimes::write_state(&ctx.home.path("accounts.json"), records) {
        tracing::warn!("cannot save accounts.json: {error:#}");
    }
}

fn one_line(error: &str) -> String {
    let line = tail(error).split_whitespace().collect::<Vec<_>>().join(" ");
    let skip = line.chars().count().saturating_sub(300);
    line.chars().skip(skip).collect()
}

/// What the owner types to sign `account` in.
fn login_command(ctx: &Ctx, account: &AccountId) -> String {
    let Some(runtime) = catalog::runtime(&account.runtime) else {
        return account.runtime.clone();
    };
    let words = catalog::login_command(runtime).map_or_else(
        // Signing in is part of the CLI's own interface.
        || match runtime.how {
            How::Native { program, .. } => program.to_owned(),
            How::Adapter { cli, .. } => cli.to_owned(),
        },
        |words| words.join(" "),
    );
    match runtime.account_env.filter(|_| account.id != DEFAULT) {
        Some(variable) => {
            let folder = ctx.home.path(&format!("accounts/{}", account.id));
            format!("{variable}='{}' {words}", folder.display())
        }
        None => words,
    }
}

fn create_private(folder: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    #[test]
    fn errors_are_classified() {
        use Kind::{Login, Network, Quota};
        let cases = [
            (
                "You've hit your limit · resets 7:20pm (Asia/Singapore)",
                Some(Quota),
            ),
            ("Claude AI usage limit reached|1767225600", Some(Quota)),
            (
                r#"API Error: 429 {"type":"error","error":{"type":"rate_limit_error","message":"This request would exceed your organization's rate limit of 30,000 input tokens per minute"}}"#,
                Some(Quota),
            ),
            (
                r#"API Error: 529 {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
                Some(Quota),
            ),
            (
                "Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits.",
                Some(Quota),
            ),
            (
                "You've hit your usage limit. Upgrade to Pro or try again in 3 days 2 hours 5 minutes.",
                Some(Quota),
            ),
            (
                "Rate limit reached for gpt-5.2 in organization org-x on tokens per min (TPM): Limit 30000. Please try again in 1.2s.",
                Some(Quota),
            ),
            (
                "You exceeded your current quota, please check your plan and billing details.",
                Some(Quota),
            ),
            (
                "[API Error: RESOURCE_EXHAUSTED: Resource has been exhausted (e.g. check quota).]",
                Some(Quota),
            ),
            (
                r#"{"error":{"message":"Your account is suspended, please check your plan and billing details","type":"exceeded_current_quota_error"}}"#,
                Some(Quota),
            ),
            (
                "engine_overloaded_error: The engine is currently overloaded, please try again later",
                Some(Quota),
            ),
            (
                "今日 Claude 模型的用量已达上限 $600（分组 vip），明天 0 点恢复",
                Some(Quota),
            ),
            ("请求过于频繁，请稍后再试", Some(Quota)),
            ("账户余额不足，请充值后重试", Some(Quota)),
            ("Not logged in · Please run /login", Some(Login)),
            (
                r#"API Error: 401 {"type":"error","error":{"type":"authentication_error","message":"OAuth token has expired"}}"#,
                Some(Login),
            ),
            (
                "Incorrect API key provided: sk-proj-abc. You can find your API key at https://platform.openai.com/account/api-keys.",
                Some(Login),
            ),
            (
                "[API Error: API key not valid. Please pass a valid API key.]",
                Some(Login),
            ),
            ("Invalid Authentication", Some(Login)),
            ("Authentication required", Some(Login)),
            ("登录已过期，请重新登录", Some(Login)),
            ("无效的令牌", Some(Login)),
            (
                "API Error: 403 Request blocked before it reached the Claude API",
                Some(Network),
            ),
            (
                "User location is not supported for the API use.",
                Some(Network),
            ),
            ("401 unsupported_country_region_territory", Some(Network)),
            ("error: test failed, expected 3 but got 4", None),
            ("connection reset by peer", None),
            (
                "503 Service Unavailable. Please try again in a moment",
                None,
            ),
            ("Server busy, try again in a few seconds", None),
            ("500 Internal server error", None),
            ("the agent process exited with status 1", None),
            ("找不到文件 src/main.rs", None),
            ("测试失败：期望 3，实际 4", None),
        ];
        for (text, kind) in cases {
            assert_eq!(classify(text), kind, "{text}");
        }
    }

    #[test]
    fn reset_times_cross_midnight_and_zones() {
        let shanghai = "Asia/Shanghai";
        let cases = [
            // (zone of the machine, now, message, expected)
            (
                shanghai,
                "2026-12-30T23:50:00+08:00",
                "resets 12:30am",
                "2026-12-31T00:32:00+08:00",
            ),
            (
                shanghai,
                "2026-12-30T23:50:00+08:00",
                "resets at 23:45",
                "2026-12-30T23:52:00+08:00",
            ),
            (
                shanghai,
                "2026-12-30T10:00:00+08:00",
                "try again at 3am",
                "2026-12-31T03:02:00+08:00",
            ),
            (
                "UTC",
                "2026-12-30T05:00:00Z",
                "You've hit your limit · resets 7:20pm (Asia/Singapore)",
                "2026-12-30T19:22:00+08:00",
            ),
            (
                shanghai,
                "2026-12-30T12:00:00+08:00",
                "Weekly limit reached, resets Jan 1, 9am (Europe/London)",
                "2027-01-01T09:02:00Z",
            ),
            (
                shanghai,
                "2026-12-30T12:00:00+08:00",
                "try again at Jan 2nd, 2027 3:38 PM",
                "2027-01-02T15:40:00+08:00",
            ),
            (
                shanghai,
                "2026-12-30T23:00:00+08:00",
                "用量已达上限，明天 0 点恢复",
                "2026-12-31T00:02:00+08:00",
            ),
            (
                shanghai,
                "2026-12-30T23:00:00+08:00",
                "usage limit reached, try again in 2h 13m",
                "2026-12-31T01:15:00+08:00",
            ),
            (
                shanghai,
                "2026-12-30T10:00:00+08:00",
                "try again in 3 days 2 hours and 5 minutes",
                "2027-01-02T12:07:00+08:00",
            ),
            (
                shanghai,
                "2026-12-30T10:00:00+08:00",
                "Claude AI usage limit reached|1798617600",
                "2026-12-30T08:00:00Z",
            ),
            (
                shanghai,
                "2026-12-30T10:00:00+08:00",
                "rate limited; the test passed in 812ms",
                "2026-12-30T11:00:00+08:00",
            ),
            (
                shanghai,
                "2026-12-30T10:00:00+08:00",
                "429 Too Many Requests",
                "2026-12-30T11:00:00+08:00",
            ),
        ];
        for (zone, now, text, expected) in cases {
            let zone = TimeZone::get(zone).unwrap();
            let at = reset_time(text, now.parse().unwrap(), &zone);
            assert_eq!(at, expected.parse::<Timestamp>().unwrap(), "{text}");
        }
    }

    #[tokio::test]
    async fn a_limited_account_gives_way_until_its_key_changes() {
        let hub = testing::Hub::start().await;
        let ctx = testing::ctx(&hub, "mac", true).await;
        let now: Timestamp = "2026-12-30T02:00:00Z".parse().unwrap();
        ctx.set_now(now);
        let account = |id: &str, priority, key: &str| Account {
            id: id.to_owned(),
            runtime: "claude".to_owned(),
            label: String::new(),
            priority,
            disabled: false,
            env: BTreeMap::from([("KEY".to_owned(), key.to_owned())]),
        };
        let mut settings = Settings {
            accounts: vec![account("spare", 0, "two"), account("main", 10, "one")],
            ..Settings::default()
        };
        ctx.store().save_settings(&settings).unwrap();
        let id = |id: &str| AccountId {
            runtime: "claude".to_owned(),
            id: id.to_owned(),
        };
        assert_eq!(ctx.accounts.pick(&ctx, "claude"), Pick::Use(id("main")));

        let error = "usage limit reached, try again in 3h";
        let (fault, events) = ctx.accounts.report(&ctx, &id("main"), error);
        let until = now + SignedDuration::from_mins(3 * 60 + 2);
        assert_eq!(fault, Some(Fault::Quota { until }));
        assert_eq!(events.len(), 1);
        assert!(ctx.accounts.report(&ctx, &id("main"), error).1.is_empty());
        assert_eq!(ctx.accounts.pick(&ctx, "claude"), Pick::Use(id("spare")));

        let (fault, events) =
            ctx.accounts
                .report(&ctx, &id("spare"), "Not logged in · Please run /login");
        assert_eq!(fault, Some(Fault::Login));
        assert_eq!(events[0].kind, EventKind::Login);
        assert_eq!(ctx.accounts.pick(&ctx, "claude"), Pick::Wait(Some(until)));

        settings.accounts[1] = account("main", 10, "three");
        ctx.store().save_settings(&settings).unwrap();
        assert_eq!(ctx.accounts.pick(&ctx, "claude"), Pick::Use(id("main")));
    }
}
