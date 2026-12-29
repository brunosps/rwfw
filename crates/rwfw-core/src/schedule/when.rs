//! When a schedule fires: `every` counts multiples of its period from 1970-01-01T00:00:00Z, and
//! `cron` is the five-field Unix cron read by `croner`, in a time zone of the tz database built
//! into the binary (`jiff`). The rest of rwfw speaks `chrono`; the conversion stays here.

use std::sync::LazyLock;
use std::time::Duration;

use chrono::{DateTime, TimeZone as _, Utc};
use croner::Cron;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};
use jiff::ZonedDateTime;
use jiff::tz::{TimeZone, TimeZoneDatabase};

/// The tz database built into the binary, never the host's: every replica of one binary
/// computes the same instants for the same text.
static TZDB: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);

/// The version of the built-in tzdata, such as `2026f`.
pub(crate) fn tzdata_version() -> &'static str {
    jiff_tzdb::VERSION
}

/// A zone of the built-in database by its IANA name, with the name as the database spells it.
pub(crate) fn zone(name: &str) -> Option<(TimeZone, String)> {
    let tz = TZDB.get(name.trim()).ok()?;
    let canonical = tz.iana_name().unwrap_or(name.trim()).to_string();
    Some((tz, canonical))
}

/// The `@` macros `croner` reads, expanded so that the definition has one spelling.
const MACROS: [(&str, &str); 6] = [
    ("@yearly", "0 0 1 1 *"),
    ("@annually", "0 0 1 1 *"),
    ("@monthly", "0 0 1 * *"),
    ("@weekly", "0 0 * * 0"),
    ("@daily", "0 0 * * *"),
    ("@hourly", "0 * * * *"),
];

/// A cron, read: its canonical text (spaces normalized, macros expanded) and the parsed form.
pub(crate) fn parse_cron(expression: &str) -> Result<(String, Cron), String> {
    let fields: Vec<&str> = expression.split_whitespace().collect();
    let canonical = match fields.as_slice() {
        [] => return Err("it is empty".to_string()),
        [single] if single.starts_with('@') => {
            let lower = single.to_ascii_lowercase();
            match MACROS.iter().find(|(name, _)| *name == lower) {
                Some((_, expanded)) => expanded.to_string(),
                None => {
                    return Err(format!(
                        "`{single}` is not supported: use @yearly, @annually, @monthly, @weekly, \
                         @daily or @hourly"
                    ));
                }
            }
        }
        fields if fields.len() == 6 => {
            return Err("SECONDS".to_string());
        }
        fields if fields.len() != 5 => {
            return Err(
                "a cron has five fields: minute, hour, day of the month, month, day of the week"
                    .to_string(),
            );
        }
        fields => fields.join(" "),
    };
    let parser = CronParser::builder()
        .seconds(Seconds::Disallowed)
        .year(Year::Disallowed)
        .dom_and_dow(false)
        .fixed_time_rule(FixedTimeRule::NoWildcard)
        .build();
    let cron = parser
        .parse(&canonical)
        .map_err(|error| error.to_string())?;
    Ok((canonical, cron))
}

/// Whether a canonical cron names an hour, a day or a month: any field past the minute that is
/// not `*`. Such a cron means a time of the wall clock, so it needs a time zone.
pub(crate) fn names_wall_time(canonical: &str) -> bool {
    canonical
        .split_whitespace()
        .skip(1)
        .any(|field| field != "*" && field != "?")
}

/// When a schedule fires.
#[derive(Debug, Clone)]
pub(crate) enum When {
    /// Every multiple of the period, in milliseconds, since 1970-01-01T00:00:00Z.
    Every { millis: i64 },
    /// A cron in a zone; `expression` is canonical and `zone` the IANA name.
    Cron {
        cron: Box<Cron>,
        tz: TimeZone,
        expression: String,
        zone: String,
    },
}

/// The times of a schedule in an interval, for a round.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Occurrences {
    /// How many, up to the cap; `more` when there were more than that.
    pub(crate) count: u64,
    pub(crate) more: bool,
    /// The most recent ones, oldest first: as many as asked for, or fewer.
    pub(crate) times: Vec<DateTime<Utc>>,
}

impl Occurrences {
    pub(crate) fn latest(&self) -> Option<DateTime<Utc>> {
        self.times.last().copied()
    }
}

impl When {
    pub(crate) fn every(period: Duration) -> Self {
        Self::Every {
            millis: period.as_millis() as i64,
        }
    }

    pub(crate) fn cron(cron: Cron, tz: TimeZone, expression: String, zone: String) -> Self {
        Self::Cron {
            cron: Box::new(cron),
            tz,
            expression,
            zone,
        }
    }

    /// The text the row keeps and compares: `every 900s`, `cron 0 3 * * * America/Sao_Paulo`.
    pub(crate) fn definition(&self) -> String {
        match self {
            Self::Every { millis } => format!("every {}s", millis / 1000),
            Self::Cron {
                expression, zone, ..
            } => format!("cron {expression} {zone}"),
        }
    }

    /// For people: `every 15m`, `At 03:00. (America/Sao_Paulo)`.
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Every { millis } => format!("every {}", short(*millis / 1000)),
            Self::Cron {
                cron,
                expression,
                zone,
                ..
            } => format!(
                "{expression} {zone} ({})",
                cron.describe().trim_end_matches('.')
            ),
        }
    }

    /// The zone of a cron, `None` for `every`.
    pub(crate) fn zone(&self) -> Option<&str> {
        match self {
            Self::Every { .. } => None,
            Self::Cron { zone, .. } => Some(zone),
        }
    }

    /// The first time strictly after `after`.
    pub(crate) fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        match self {
            Self::Every { millis } => {
                let at = after.timestamp_millis();
                let next = (at.div_euclid(*millis) + 1).checked_mul(*millis)?;
                Utc.timestamp_millis_opt(next).single()
            }
            Self::Cron { cron, tz, .. } => {
                // The times are whole minutes: from the whole second, a later time is after.
                let start = zoned(floor_second(after), tz)?;
                let next = cron.find_next_occurrence(&start, false).ok()?;
                from_zoned(&next)
            }
        }
    }

    /// The times in `(after, until]`: how many, up to `cap`, and the `keep` most recent.
    pub(crate) fn between(
        &self,
        after: DateTime<Utc>,
        until: DateTime<Utc>,
        cap: u64,
        keep: usize,
    ) -> Occurrences {
        if until <= after {
            return Occurrences::default();
        }
        match self {
            Self::Every { millis } => {
                let first = after.timestamp_millis().div_euclid(*millis) + 1;
                let last = until.timestamp_millis().div_euclid(*millis);
                if last < first {
                    return Occurrences::default();
                }
                let total = (last - first + 1) as u64;
                let kept = (keep as i64).min(last - first + 1);
                let times = ((last - kept + 1)..=last)
                    .filter_map(|k| Utc.timestamp_millis_opt(k * millis).single())
                    .collect();
                Occurrences {
                    count: total.min(cap),
                    more: total > cap,
                    times,
                }
            }
            Self::Cron { cron, tz, .. } => {
                let mut times: Vec<DateTime<Utc>> = Vec::new();
                let mut count = 0u64;
                let mut cursor = after;
                while let Some(next) = self.next_after(cursor) {
                    if next > until {
                        break;
                    }
                    count += 1;
                    if count > cap {
                        // Too many to walk: the most recent come from a start a few times back.
                        let mut back = zoned(floor_second(until), tz);
                        for _ in 0..keep + 2 {
                            back =
                                back.and_then(|at| cron.find_previous_occurrence(&at, false).ok());
                        }
                        let start = back
                            .and_then(|at| from_zoned(&at))
                            .map_or(after, |at| at.max(after));
                        let mut tail = Vec::new();
                        let mut cursor = start;
                        while let Some(next) = self.next_after(cursor) {
                            if next > until {
                                break;
                            }
                            tail.push(next);
                            cursor = next;
                        }
                        let skip = tail.len().saturating_sub(keep);
                        return Occurrences {
                            count: cap,
                            more: true,
                            times: tail.split_off(skip),
                        };
                    }
                    times.push(next);
                    if times.len() > keep {
                        times.remove(0);
                    }
                    cursor = next;
                }
                Occurrences {
                    count,
                    more: false,
                    times,
                }
            }
        }
    }

    /// The distance between the two times that follow `after`: the "interval" of the alarm of
    /// a stopped schedule.
    pub(crate) fn interval_after(&self, after: DateTime<Utc>) -> Option<Duration> {
        match self {
            Self::Every { millis } => Some(Duration::from_millis(*millis as u64)),
            Self::Cron { .. } => {
                let first = self.next_after(after)?;
                let second = self.next_after(first)?;
                (second - first).to_std().ok()
            }
        }
    }

    /// The time at `at` in the schedule's zone, for messages: `11/12 03:00`.
    pub(crate) fn local(&self, at: DateTime<Utc>) -> String {
        match self {
            Self::Every { .. } => at.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            Self::Cron { tz, .. } => match zoned(at, tz) {
                Some(local) => local.strftime("%Y-%m-%d %H:%M").to_string(),
                None => at.format("%Y-%m-%d %H:%M UTC").to_string(),
            },
        }
    }
}

fn floor_second(at: DateTime<Utc>) -> DateTime<Utc> {
    Utc.timestamp_opt(at.timestamp(), 0).single().unwrap_or(at)
}

fn zoned(at: DateTime<Utc>, tz: &TimeZone) -> Option<ZonedDateTime> {
    let timestamp = jiff::Timestamp::from_millisecond(at.timestamp_millis()).ok()?;
    Some(timestamp.to_zoned_datetime(tz.clone()))
}

/// `at` as a clock on the wall of `tz` shows it, to the minute; in UTC without one.
pub(crate) fn wall_clock(at: DateTime<Utc>, tz: Option<&TimeZone>) -> String {
    match tz.and_then(|tz| zoned(at, tz)) {
        Some(local) => local.strftime("%Y-%m-%d %H:%M").to_string(),
        None => at.format("%Y-%m-%d %H:%M").to_string(),
    }
}

fn from_zoned(at: &ZonedDateTime) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt(at.timestamp().as_millisecond())
        .single()
}

/// `15m`, `1h`, `1h 30m`, `45s`.
pub(crate) fn short(seconds: i64) -> String {
    let (hours, minutes, secs) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if secs > 0 || parts.is_empty() {
        parts.push(format!("{secs}s"));
    }
    parts.join(" ")
}

/// The `When` of a row's definition text, for the commands, which do not build the app.
pub(crate) fn from_definition(text: &str) -> Option<When> {
    if let Some(rest) = text.strip_prefix("every ") {
        let seconds: u64 = rest.strip_suffix('s')?.parse().ok()?;
        return (seconds > 0).then(|| When::every(Duration::from_secs(seconds)));
    }
    let rest = text.strip_prefix("cron ")?;
    let (expression, zone_name) = rest.rsplit_once(' ')?;
    let (canonical, cron) = parse_cron(expression).ok()?;
    let (tz, zone_name) = zone(zone_name)?;
    Some(When::cron(cron, tz, canonical, zone_name))
}
