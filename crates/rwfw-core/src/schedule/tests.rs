//! The scheduler's pure parts: the times of `every` and `cron`, and the boot's checks.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::when::{When, from_definition, names_wall_time, parse_cron, zone};
use super::*;
use crate::config::{JobsConfig, ScheduleConfig};
use crate::jobs::registry::{JobRegistration, Registry};
use crate::jobs::{Job, JobContext, JobError, JobOptions, UniqueMode};

fn utc(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

fn cron(expression: &str, tz: &str) -> When {
    let (canonical, cron) = parse_cron(expression).unwrap();
    let (tz, name) = zone(tz).unwrap();
    When::cron(cron, tz, canonical, name)
}

fn all_between(when: &When, after: &str, until: &str) -> Vec<DateTime<Utc>> {
    when.between(utc(after), utc(until), MAX_COUNT, 1000).times
}

#[test]
fn units_make_durations_from_integers() {
    assert_eq!(15.minutes(), Duration::from_secs(900));
    assert_eq!(10.seconds(), Duration::from_secs(10));
    assert_eq!(2.hours(), Duration::from_secs(7200));
}

#[test]
fn every_counts_multiples_of_its_period_from_1970() {
    let every = When::every(15.minutes());
    assert_eq!(
        every.next_after(utc("2026-12-12T14:07:31Z")),
        Some(utc("2026-12-12T14:15:00Z"))
    );
    // A time on the dot is not after itself.
    assert_eq!(
        every.next_after(utc("2026-12-12T14:15:00Z")),
        Some(utc("2026-12-12T14:30:00Z"))
    );
    let seven = When::every(7.minutes());
    let next = seven.next_after(utc("2026-12-12T14:00:00Z")).unwrap();
    assert_eq!(next.timestamp() % 420, 0);
    let second = When::every(1.seconds());
    assert_eq!(
        second.next_after(utc("2026-12-12T14:00:00.400Z")),
        Some(utc("2026-12-12T14:00:01Z"))
    );
    assert_eq!(every.definition(), "every 900s");
    assert_eq!(every.describe(), "every 15m");
    assert_eq!(When::every(5400.seconds()).describe(), "every 1h 30m");
}

#[test]
fn every_counts_the_times_in_an_interval_without_walking_it() {
    let every = When::every(1.hours());
    let found = every.between(
        utc("2026-12-01T00:00:00Z"),
        utc("2026-12-08T00:30:00Z"),
        MAX_COUNT,
        3,
    );
    // The start is not in the interval: 01:00 on the 1st to 00:00 on the 8th.
    assert_eq!(found.count, 7 * 24);
    assert!(!found.more);
    assert_eq!(
        found.times,
        vec![
            utc("2026-12-07T22:00:00Z"),
            utc("2026-12-07T23:00:00Z"),
            utc("2026-12-08T00:00:00Z")
        ]
    );
    let year = When::every(1.seconds()).between(
        utc("2025-12-12T00:00:00Z"),
        utc("2026-12-12T00:00:00Z"),
        MAX_COUNT,
        1,
    );
    assert_eq!(year.count, MAX_COUNT);
    assert!(year.more);
    assert_eq!(year.latest(), Some(utc("2026-12-12T00:00:00Z")));
    assert_eq!(
        every.between(
            utc("2026-12-01T00:00:00Z"),
            utc("2026-12-01T00:00:00Z"),
            10,
            1
        ),
        super::when::Occurrences::default()
    );
}

#[test]
fn cron_runs_a_fixed_time_in_a_gap_at_its_end() {
    // 08/03/2026, 02:00 jumps to 03:00 in New York: 02:30 runs at 03:00 (-04:00).
    let when = cron("30 2 * * *", "America/New_York");
    assert_eq!(
        when.next_after(utc("2026-03-08T05:00:00Z")),
        Some(utc("2026-03-08T07:00:00Z"))
    );
    // 04/11/2018, midnight jumped to 01:00 in São Paulo: the daily midnight runs at 01:00.
    let midnight = cron("0 0 * * *", "America/Sao_Paulo");
    assert_eq!(
        midnight.next_after(utc("2018-11-03T15:00:00Z")),
        Some(utc("2018-11-04T03:00:00Z"))
    );
}

#[test]
fn cron_runs_a_fixed_time_once_in_a_repeated_hour() {
    // 01/11/2026, 01:xx happens twice in New York: 01:30 runs once, on the first pass.
    let when = cron("30 1 * * *", "America/New_York");
    assert_eq!(
        all_between(&when, "2026-11-01T03:00:00Z", "2026-11-01T09:00:00Z"),
        vec![utc("2026-11-01T05:30:00Z")]
    );
    // 16/02/2019, 23:xx happened twice in São Paulo.
    let night = cron("30 23 * * *", "America/Sao_Paulo");
    assert_eq!(
        all_between(&night, "2019-02-16T23:00:00Z", "2019-02-17T04:00:00Z").len(),
        1
    );
    // A list of fixed hours counts as fixed (NoWildcard), not only a single value.
    let list = cron("30 1,13 * * *", "America/New_York");
    assert_eq!(
        all_between(&list, "2026-11-01T03:00:00Z", "2026-11-01T09:00:00Z"),
        vec![utc("2026-11-01T05:30:00Z")]
    );
    // From inside the second pass, the time that ran is not run again.
    assert_eq!(
        when.next_after(utc("2026-11-01T06:10:00Z")),
        Some(utc("2026-11-02T06:30:00Z"))
    );
}

#[test]
fn an_interval_cron_runs_at_each_real_instant_in_a_repeated_hour() {
    let when = cron("*/15 * * * *", "America/New_York");
    let times = all_between(&when, "2026-11-01T04:59:00Z", "2026-11-01T06:59:00Z");
    assert_eq!(times.len(), 8);
    assert!(times.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn a_stepped_hour_is_an_interval_and_a_list_of_hours_is_fixed() {
    // 06/09/2026, midnight jumps to 01:00 in Santiago.
    let stepped = cron("0 */6 * * *", "America/Santiago");
    let listed = cron("0 0,6,12,18 * * *", "America/Santiago");
    let on_day = |when: &When| all_between(when, "2026-09-06T03:00:00Z", "2026-09-06T05:30:00Z");
    assert!(on_day(&stepped).is_empty(), "{:?}", on_day(&stepped));
    assert_eq!(on_day(&listed), vec![utc("2026-09-06T04:00:00Z")]);
}

#[test]
fn an_interval_cron_keeps_its_pace_across_the_spring_gap() {
    // 08/03/2026 in New York: 01:45 EST is followed by 03:00 EDT, 15 minutes later.
    let when = cron("*/15 * * * *", "America/New_York");
    let times = all_between(&when, "2026-03-08T05:59:00Z", "2026-03-08T08:00:00Z");
    assert_eq!(times.len(), 9);
    assert!(
        times
            .windows(2)
            .all(|pair| pair[1] - pair[0] == chrono::Duration::minutes(15)),
        "{times:?}"
    );
}

#[test]
fn a_fixed_time_whose_gap_ends_the_next_day_is_skipped_that_month() {
    // 30/03/2024 in Nuuk: 23:00 jumped to midnight, so 23:30 on the 30th never happened, and
    // the end of the gap is on the 31st, which `30` does not name (croner #74). The guide says.
    let when = cron("30 23 30 * *", "America/Nuuk");
    assert!(
        all_between(&when, "2024-03-29T00:00:00Z", "2024-04-01T00:00:00Z").is_empty(),
        "{:?}",
        all_between(&when, "2024-03-29T00:00:00Z", "2024-04-01T00:00:00Z")
    );
    let next = when.next_after(utc("2024-03-29T00:00:00Z")).unwrap();
    assert_eq!(next, utc("2024-05-01T00:30:00Z"));
}

#[test]
fn day_of_month_and_day_of_week_go_with_or() {
    let when = cron("0 0 1 * 1", "UTC");
    let times = all_between(&when, "2026-05-31T23:59:00Z", "2026-06-30T23:59:00Z");
    // 01/06/2026 is a Monday; then the Mondays 8, 15, 22, 29.
    assert_eq!(times.len(), 5);
}

#[test]
fn a_year_of_minutes_is_counted_up_to_the_cap_in_little_time() {
    let when = cron("* * * * *", "UTC");
    let started = std::time::Instant::now();
    let found = when.between(
        utc("2025-12-12T00:00:00Z"),
        utc("2026-12-12T00:00:30Z"),
        MAX_COUNT,
        3,
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(found.count, MAX_COUNT);
    assert!(found.more);
    assert_eq!(
        found.times,
        vec![
            utc("2026-12-11T23:58:00Z"),
            utc("2026-12-11T23:59:00Z"),
            utc("2026-12-12T00:00:00Z")
        ]
    );
}

#[test]
fn the_cron_is_read_with_five_fields_and_the_macros_expanded() {
    assert_eq!(parse_cron("  0   3 * *  * ").unwrap().0, "0 3 * * *");
    assert_eq!(parse_cron("@daily").unwrap().0, "0 0 * * *");
    assert_eq!(parse_cron("@HOURLY").unwrap().0, "0 * * * *");
    assert_eq!(parse_cron("@annually").unwrap().0, "0 0 1 1 *");
    assert_eq!(parse_cron("0 0 3 * * *").unwrap_err(), "SECONDS");
    assert!(parse_cron("@reboot").unwrap_err().contains("not supported"));
    assert!(parse_cron("0 3 * *").unwrap_err().contains("five fields"));
    assert!(parse_cron("0 25 * * *").is_err());
    assert!(names_wall_time("0 3 * * *"));
    assert!(names_wall_time("0 0 * * 1"));
    assert!(names_wall_time("0 */6 * * *"));
    assert!(!names_wall_time("*/5 * * * *"));
    assert!(!names_wall_time("15 * * * *"));
}

#[test]
fn the_zone_comes_from_the_built_in_database_with_its_spelling() {
    let (_, name) = zone("america/sao_paulo").unwrap();
    assert_eq!(name, "America/Sao_Paulo");
    assert!(zone("America/Sao_Pualo").is_none());
    assert!(!super::when::tzdata_version().is_empty());
}

#[test]
fn the_rounds_that_fail_wait_longer_each_time() {
    let waits: Vec<u64> = (1..=8).map(|n| scheduler::backoff(n).as_secs()).collect();
    assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
}

#[test]
fn a_macro_and_its_expression_give_the_same_definition() {
    let declarations = checked(|s| {
        s.job(Purge::default())
            .name("test.a")
            .cron("@daily")
            .tz("UTC");
        s.job(Purge::default())
            .name("test.b")
            .cron("0 0 * * *")
            .tz("UTC");
    })
    .unwrap();
    assert_eq!(
        declarations.get("test.a").unwrap().definition,
        declarations.get("test.b").unwrap().definition
    );
    // The policies and the args are not part of it: a change of either is not a new
    // definition, and does not move `defined_at`.
    let other = checked(|s| {
        s.job(Purge { days: 9 })
            .name("test.a")
            .cron("@daily")
            .tz("UTC")
            .missed(Missed::Skip);
    })
    .unwrap();
    assert_eq!(
        other.get("test.a").unwrap().definition,
        "cron 0 0 * * * UTC"
    );
}

#[test]
fn the_tz_database_is_built_in() {
    // No /usr/share/zoneinfo is read: a container without tzdata and Windows resolve the zone.
    assert_eq!(super::when::tzdata_version(), jiff_tzdb::VERSION);
    assert!(zone("America/Sao_Paulo").is_some());
    assert!(zone("Asia/Kolkata").is_some());
}

#[test]
fn a_definition_reads_back_for_the_commands() {
    let when = cron("0 3 * * *", "America/Sao_Paulo");
    let definition = when.definition();
    assert_eq!(definition, "cron 0 3 * * * America/Sao_Paulo");
    let back = from_definition(&definition).unwrap();
    assert_eq!(back.definition(), definition);
    assert_eq!(
        back.next_after(utc("2026-12-12T12:00:00Z")),
        Some(utc("2026-12-13T06:00:00Z"))
    );
    assert_eq!(
        from_definition("every 900s").unwrap().definition(),
        "every 900s"
    );
    assert!(from_definition("every 0s").is_none());
    assert!(from_definition("nonsense").is_none());
}

// The boot's checks, against a registry of three types.

#[derive(Serialize, Deserialize, Default)]
struct Purge {
    days: u32,
}

impl Job for Purge {
    const NAME: &'static str = "test.purge";
    const HAS_ON_DEAD: bool = false;
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Unique;

impl Job for Unique {
    const NAME: &'static str = "test.unique";
    const HAS_ON_DEAD: bool = false;
    fn options() -> JobOptions {
        JobOptions::default().unique(UniqueMode::Pending)
    }
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Sweep;

impl Job for Sweep {
    const NAME: &'static str = "test.sweep";
    const HAS_ON_DEAD: bool = false;
    fn options() -> JobOptions {
        JobOptions::default().unscoped("sweeps every tenant")
    }
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Unregistered;

impl Job for Unregistered {
    const NAME: &'static str = "test.unregistered";
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

static PURGE: JobRegistration = JobRegistration::new::<Purge>("Purge", "app::jobs");
static UNIQUE: JobRegistration = JobRegistration::new::<Unique>("Unique", "app::jobs");
static SWEEP: JobRegistration = JobRegistration::new::<Sweep>("Sweep", "app::jobs");

fn registry() -> Registry {
    Registry::from_registrations([&PURGE, &UNIQUE, &SWEEP], &JobsConfig::default()).unwrap()
}

fn checked(declare: impl FnOnce(&mut Schedule)) -> anyhow::Result<Declarations> {
    checked_with(declare, &ScheduleConfig::default(), false)
}

fn checked_with(
    declare: impl FnOnce(&mut Schedule),
    config: &ScheduleConfig,
    row_security: bool,
) -> anyhow::Result<Declarations> {
    let mut schedule = Schedule::new();
    declare(&mut schedule);
    check(
        schedule,
        &registry(),
        &JobsConfig::default(),
        config,
        row_security,
        utc("2026-12-12T12:00:00Z"),
    )
}

#[track_caller]
fn refused(declare: impl FnOnce(&mut Schedule), expected: &str) {
    let error = checked(declare).unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
}

#[test]
fn a_valid_schedule_gets_its_definition_and_policies() {
    let declarations = checked(|s| {
        s.job(Purge::default()).every(15.minutes());
        s.job(Purge { days: 30 })
            .name("test.purge_monthly")
            .cron("0 3 1 * *")
            .tz("America/Sao_Paulo")
            .missed(Missed::Skip);
        s.job(Unique).cron("*/5 * * * *").overlap(Overlap::Allow);
    })
    .unwrap();
    let names: Vec<&str> = declarations.list.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["test.purge", "test.purge_monthly", "test.unique"]);
    let monthly = declarations.get("test.purge_monthly").unwrap();
    assert_eq!(monthly.definition, "cron 0 3 1 * * America/Sao_Paulo");
    assert_eq!(monthly.missed, Missed::Skip);
    assert_eq!(monthly.args, serde_json::json!({"days": 30}));
    // A cron of minutes only runs on UTC's minutes without a zone.
    assert_eq!(
        declarations.get("test.unique").unwrap().definition,
        "cron */5 * * * * UTC"
    );
}

#[test]
fn the_config_zone_goes_to_the_crons_without_one() {
    let config = ScheduleConfig {
        timezone: Some("America/Sao_Paulo".to_string()),
        ..ScheduleConfig::default()
    };
    let declarations = checked_with(
        |s| {
            s.job(Purge::default()).cron("0 3 * * *");
        },
        &config,
        false,
    )
    .unwrap();
    assert_eq!(
        declarations.list[0].definition,
        "cron 0 3 * * * America/Sao_Paulo"
    );
}

#[test]
fn the_boot_refuses_what_would_not_run_as_written() {
    refused(
        |s| {
            let _ = s.job(Purge::default());
        },
        "gives neither every nor cron",
    );
    refused(
        |s| {
            s.job(Purge::default()).every(1.hours()).cron("0 * * * *");
        },
        "gives both every and cron",
    );
    refused(
        |s| {
            s.job(Purge::default()).cron("0 3 * * *");
        },
        "names an hour, a day or a month, so it needs a time zone",
    );
    refused(
        |s| {
            s.job(Purge::default()).cron("0 0 3 * * *").tz("UTC");
        },
        "seconds field",
    );
    refused(
        |s| {
            s.job(Purge::default()).cron("0 3 31 2 *").tz("UTC");
        },
        "never runs",
    );
    refused(
        |s| {
            s.job(Purge::default()).cron("0 3 * *").tz("UTC");
        },
        "is not valid",
    );
    refused(
        |s| {
            s.job(Purge::default())
                .cron("0 3 * * *")
                .tz("America/Sao_Pualo");
        },
        "`America/Sao_Pualo` is not in the tz database",
    );
    refused(
        |s| {
            s.job(Purge::default()).every(1.hours()).tz("UTC");
        },
        "tz goes with cron",
    );
    for bad in [
        Duration::ZERO,
        Duration::from_millis(1500),
        Duration::from_secs(86_400),
    ] {
        refused(
            |s| {
                s.job(Purge::default()).every(bad);
            },
            "every must be whole seconds, from 1s to under a day",
        );
    }
    refused(
        |s| {
            s.job(Purge::default()).every(1.hours());
            s.job(Purge { days: 2 }).every(2.hours());
        },
        "scheduled 2 times without .name(..)",
    );
    refused(
        |s| {
            s.job(Purge::default()).name("a.b").every(1.hours());
            s.job(Unique).name("a.b").every(2.hours());
        },
        "schedule `a.b` is declared twice",
    );
    refused(
        |s| {
            s.job(Purge::default())
                .name("rwfw.cleanup")
                .every(1.hours());
        },
        "reserved for rwfw",
    );
    refused(
        |s| {
            s.job(Purge::default()).name("Bad Name").every(1.hours());
        },
        "schedule name `Bad Name` is not valid",
    );
    refused(
        |s| {
            s.job(Unregistered).every(1.hours());
        },
        "is not registered",
    );
    refused(
        |s| {
            s.job(Purge::default())
                .every(1.hours())
                .missed(Missed::All { max: 24 });
        },
        "missed All needs overlap Allow",
    );
    refused(
        |s| {
            s.job(Unique)
                .every(1.hours())
                .missed(Missed::All { max: 24 })
                .overlap(Overlap::Allow);
        },
        "missed All needs a job without unique",
    );
    refused(
        |s| {
            s.job(Purge::default())
                .every(1.hours())
                .missed(Missed::All { max: 0 })
                .overlap(Overlap::Allow);
        },
        "max from 1 to 1000",
    );
}

#[test]
fn one_entry_of_a_type_keeps_the_type_name_and_the_others_are_named() {
    let declarations = checked(|s| {
        s.job(Purge::default()).every(1.hours());
        s.job(Purge { days: 30 })
            .name("test.purge_monthly")
            .cron("0 3 1 * *")
            .tz("UTC");
    })
    .unwrap();
    assert_eq!(declarations.list[0].name, "test.purge");
}

#[test]
fn large_args_are_refused_at_the_boot() {
    let config = JobsConfig {
        max_args_bytes: 8,
        ..JobsConfig::default()
    };
    let mut schedule = Schedule::new();
    schedule.job(Purge { days: 123_456 }).every(1.hours());
    let error = check(
        schedule,
        &registry(),
        &config,
        &ScheduleConfig::default(),
        false,
        utc("2026-12-12T12:00:00Z"),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("its job args are"), "{error}");
}

#[test]
fn row_security_needs_an_unscoped_job() {
    let error = checked_with(
        |s| {
            s.job(Purge::default()).every(1.hours());
        },
        &ScheduleConfig::default(),
        true,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("declare the job #[job(unscoped = \"..\")]"),
        "{error}"
    );
    checked_with(
        |s| {
            s.job(Sweep).every(1.hours());
        },
        &ScheduleConfig::default(),
        true,
    )
    .unwrap();
}

#[test]
fn a_disabled_schedule_is_declared_but_not_active() {
    let config = ScheduleConfig {
        disabled: vec!["test.purge".to_string(), "test.nothing".to_string()],
        ..ScheduleConfig::default()
    };
    let declarations = checked_with(
        |s| {
            s.job(Purge::default()).every(1.hours());
            s.job(Unique).every(1.hours());
        },
        &config,
        false,
    )
    .unwrap();
    assert!(declarations.get("test.purge").unwrap().disabled);
    let active: Vec<&str> = declarations
        .active()
        .iter()
        .map(|d| d.name.as_str())
        .collect();
    assert_eq!(active, ["test.unique"]);
}

#[test]
fn the_config_reads_a_list_or_a_comma_separated_string() {
    let config: ScheduleConfig =
        serde_json::from_value(serde_json::json!({"disabled": "a.b, c.d ,"})).unwrap();
    assert_eq!(config.disabled, ["a.b", "c.d"]);
    let config: ScheduleConfig =
        serde_json::from_value(serde_json::json!({"disabled": ["a.b"], "enabled": false})).unwrap();
    assert_eq!(config.disabled, ["a.b"]);
    assert!(!config.enabled);
    let config: ScheduleConfig = serde_json::from_value(serde_json::json!({})).unwrap();
    assert!(config.enabled);
    assert!(config.timezone.is_none());
    assert!(serde_json::from_value::<ScheduleConfig>(serde_json::json!({"zone": "UTC"})).is_err());
}

#[test]
fn the_start_of_a_round_follows_the_definition_rule() {
    let declarations = checked(|s| {
        s.job(Purge::default()).every(1.hours());
    })
    .unwrap();
    let declared = &declarations.list[0];
    let through = utc("2026-12-01T00:00:00Z");
    let now = utc("2026-12-12T12:00:00Z");
    // Same definition, changed long ago: from the mark.
    assert_eq!(
        scheduler::start_of(
            declared,
            "every 3600s",
            utc("2026-11-01T00:00:00Z"),
            through,
            now
        ),
        through
    );
    // Same definition, written at a boot after the mark: a minute before it.
    assert_eq!(
        scheduler::start_of(
            declared,
            "every 3600s",
            utc("2026-12-10T00:00:00Z"),
            through,
            now
        ),
        utc("2026-12-09T23:59:00Z")
    );
    // Another definition (an old binary): only the last minute.
    assert_eq!(
        scheduler::start_of(
            declared,
            "every 60s",
            utc("2026-11-01T00:00:00Z"),
            through,
            now
        ),
        utc("2026-12-12T11:59:00Z")
    );
}
