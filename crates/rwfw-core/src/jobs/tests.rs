//! Unit tests of the queue that need no database.

use std::time::Duration;

use super::*;

#[test]
fn the_options_default_to_the_guide() {
    let options = JobOptions::default();
    assert_eq!(options.queue, "default");
    assert_eq!(options.priority, 0);
    assert_eq!(options.attempts, 10);
    assert_eq!(options.backoff, Duration::from_secs(15));
    assert_eq!(options.backoff_max, Duration::from_secs(3600));
    assert_eq!(options.timeout, Duration::from_secs(300));
    assert_eq!(options.dedupe, Dedupe::None);
    assert_eq!(options.after_dead, None);
    assert_eq!(options.expire_after, None);
    assert!(!options.sensitive);
    assert_eq!(options.unscoped, None);
    assert_eq!(options.max_snoozes, 100);
    assert_eq!(options.check("a.b"), Ok(()));
}

#[test]
fn debounce_waits_ten_times_at_most_unless_told() {
    let wait = Duration::from_secs(60);
    assert_eq!(
        JobOptions::default().debounce(wait, None).dedupe,
        Dedupe::Debounce {
            wait,
            max_wait: Duration::from_secs(600)
        }
    );
    assert_eq!(
        JobOptions::default()
            .debounce(wait, Some(Duration::from_secs(90)))
            .dedupe,
        Dedupe::Debounce {
            wait,
            max_wait: Duration::from_secs(90)
        }
    );
}

#[test]
fn options_written_by_hand_are_checked_at_boot() {
    let refused = |options: JobOptions, expected: &str| {
        let error = options.check("a.b").unwrap_err();
        assert!(error.starts_with("job `a.b`: "), "{error}");
        assert!(error.contains(expected), "{error}");
    };
    refused(JobOptions::default().queue("Mail"), "queue name `Mail`");
    refused(
        JobOptions::default().attempts(0),
        "attempts must be at least 1",
    );
    refused(JobOptions::default().timeout(Duration::ZERO), "timeout");
    refused(
        JobOptions::default().timeout(Duration::from_secs(24 * 3600 + 1)),
        "timeout",
    );
    refused(
        JobOptions::default()
            .backoff(Duration::from_secs(60))
            .backoff_max(Duration::from_secs(30)),
        "backoff_max",
    );
    refused(
        JobOptions::default().after_dead(Duration::from_secs(60)),
        "after_dead needs unique or debounce",
    );
    refused(
        JobOptions::default()
            .throttle(Duration::from_secs(60), false)
            .after_dead(Duration::from_secs(60)),
        "after_dead",
    );
    refused(
        JobOptions::default().debounce(Duration::ZERO, None),
        "debounce must be above 0",
    );
    refused(
        JobOptions::default().debounce(Duration::from_secs(60), Some(Duration::from_secs(30))),
        "max_wait",
    );
    refused(
        JobOptions::default().throttle(Duration::ZERO, true),
        "throttle must be above 0",
    );
    let fine = JobOptions::default()
        .unique(UniqueMode::Active)
        .after_dead(Duration::from_secs(3600))
        .timeout(Duration::from_secs(24 * 3600));
    assert_eq!(fine.check("a.b"), Ok(()));
}

#[test]
fn the_backoff_doubles_up_to_its_ceiling_with_a_quarter_of_jitter() {
    let base = Duration::from_secs(15);
    let max = Duration::from_secs(3600);
    for (attempt, raw) in [
        (1, 15.0),
        (2, 30.0),
        (3, 60.0),
        (5, 240.0),
        (8, 1920.0),
        (9, 3600.0),
    ] {
        for _ in 0..200 {
            let delay = backoff(base, max, attempt).as_secs_f64();
            assert!(
                (raw * 0.75..=raw * 1.25).contains(&delay),
                "attempt {attempt}: {delay} outside {raw} ± 25%"
            );
        }
    }
}

#[test]
fn the_backoff_saturates_instead_of_overflowing() {
    let max = Duration::from_secs(3600);
    for attempt in [0, 21, 64, 127_481, u32::MAX] {
        let delay = backoff(Duration::from_secs(15), max, attempt);
        assert!(delay <= max.mul_f64(1.25), "attempt {attempt}: {delay:?}");
    }
    // Attempt 0 waits as attempt 1 does.
    assert!(backoff(Duration::from_secs(15), max, 0) <= Duration::from_secs_f64(18.75));
    // A base and a ceiling at the limit of a Duration do not panic, and stop at 100 years.
    let huge = Duration::from_secs(u64::MAX / 4);
    for delay in [
        backoff(huge, Duration::MAX, u32::MAX),
        backoff(Duration::MAX, Duration::MAX, 1),
    ] {
        assert!(
            delay <= MAX_DELAY && delay >= MAX_DELAY.mul_f64(0.75),
            "{delay:?}"
        );
    }
}

#[test]
fn the_jitter_stays_in_its_bounds() {
    for _ in 0..10_000 {
        let unit = random_unit();
        assert!((0.0..1.0).contains(&unit), "{unit}");
    }
}

#[test]
fn the_args_of_a_key_are_canonical() {
    let a = serde_json::json!({"z": 1, "a": {"y": [1, 2], "b": null}, "m": "x"});
    let b = serde_json::json!({"m": "x", "a": {"b": null, "y": [1, 2]}, "z": 1});
    assert_eq!(canonical_json(&a), canonical_json(&b));
    assert_eq!(
        canonical_json(&a),
        r#"{"a":{"b":null,"y":[1,2]},"m":"x","z":1}"#
    );
    // The order of an array is part of the args.
    assert_ne!(
        canonical_json(&serde_json::json!([1, 2])),
        canonical_json(&serde_json::json!([2, 1]))
    );
    assert_eq!(MAX_KEY, 200);
}

#[test]
fn an_error_is_cleaned_for_a_text_column() {
    assert_eq!(clean_error("a\0b"), "a\u{FFFD}b");
    let long = "é".repeat(MAX_ERROR);
    let cut = clean_error(&long);
    assert!(cut.len() <= MAX_ERROR);
    assert!(cut.len() >= MAX_ERROR - 1);
    assert!(cut.chars().all(|c| c == 'é'));
    assert_eq!(clean_error("short"), "short");
}

#[test]
fn counts_and_durations_read_as_people_write_them() {
    assert_eq!(thousands(0), "0");
    assert_eq!(thousands(999), "999");
    assert_eq!(thousands(1000), "1,000");
    assert_eq!(thousands(1_000_000), "1,000,000");
    assert_eq!(human(Duration::from_millis(500)), "500ms");
    assert_eq!(human(Duration::from_secs(45)), "45s");
    assert_eq!(human(Duration::from_secs(300)), "5m");
    assert_eq!(human(Duration::from_secs(7200)), "2h");
    assert_eq!(human(Duration::from_secs(2 * 86_400)), "2d");
    assert_eq!(human(Duration::from_secs(90)), "90s");
}

#[test]
fn states_and_reasons_read_back_as_stored() {
    for state in [
        JobState::Scheduled,
        JobState::Available,
        JobState::Running,
        JobState::Completed,
        JobState::Cancelled,
        JobState::Dead,
    ] {
        assert_eq!(JobState::parse(state.as_str()), Some(state));
    }
    for reason in [
        DeadReason::Exhausted,
        DeadReason::Fatal,
        DeadReason::Expired,
        DeadReason::LostTooOften,
    ] {
        assert_eq!(DeadReason::parse(reason.as_str()), Some(reason));
    }
    assert_eq!(JobState::parse("done"), None);
    assert_eq!(DeadReason::parse("unknown_kind"), None);
}

#[test]
fn queue_errors_say_what_to_do() {
    let error = QueueError::ArgsTooLarge {
        size: 70_000,
        limit: 65_536,
    };
    assert_eq!(
        error.to_string(),
        "job args are 69 KB; the limit is 64 KB (jobs.max_args_bytes): store the data in a \
         table and pass its id"
    );
    let error = QueueError::Backlog {
        queue: "mail".into(),
        waiting: 1_000_000,
    };
    assert!(
        error
            .to_string()
            .starts_with("queue `mail` has about 1,000,000 jobs waiting"),
        "{error}"
    );
    assert_eq!(
        QueueError::KeyTooLong.to_string(),
        "job key is longer than 200 bytes"
    );
}

#[test]
fn a_queue_error_or_a_missing_service_is_an_internal_error() {
    use crate::error::AppError;
    let error = AppError::from(QueueError::UnknownQueue("mail".into()));
    let AppError::Internal(error) = error else {
        panic!("not internal: {error:?}");
    };
    assert!(error.to_string().starts_with("queue `mail` is not served"));
    // A database error goes through From<DbErr>, so a policy's refusal is still a 404.
    let error = AppError::from(QueueError::Database(sea_orm::DbErr::Custom(
        "new row violates row-level security policy for table \"items\"".into(),
    )));
    assert!(matches!(error, AppError::NotFound(_)), "{error:?}");
    let error = AppError::from(MissingService {
        type_name: "my_app::Mailer",
    });
    let AppError::Internal(error) = error else {
        panic!("not internal: {error:?}");
    };
    assert_eq!(
        error.to_string(),
        "service `my_app::Mailer` was not provided; call RwfwApp::provide(..) in build_app"
    );
}

#[test]
fn an_older_table_says_to_run_migrate() {
    let outdated =
        |text: &str| QueueError::from_db(sea_orm::DbErr::Custom(text.to_string())).to_string();
    let message = "the rwfw_jobs table is older than this rwfw: run `migrate`";
    assert_eq!(
        outdated("column \"waits\" of relation \"rwfw_jobs\" does not exist"),
        message
    );
    assert_eq!(
        outdated("table rwfw_jobs has no column named schedule"),
        message
    );
    assert_eq!(
        outdated("column \"chain\" of relation \"rwfw_jobs\" does not exist"),
        message
    );
    assert_eq!(
        outdated("table rwfw_jobs has no column named batch_id"),
        message
    );
    assert_eq!(
        outdated("relation \"public.rwfw_job_batches\" does not exist"),
        "the rwfw_jobs table is missing: run the app's `migrate` command"
    );
    assert_eq!(
        outdated("relation \"public.rwfw_jobs\" does not exist"),
        "the rwfw_jobs table is missing: run the app's `migrate` command"
    );
}

/// The SQLSTATEs of a lock that was not got send a grouped completion back without a failure.
#[test]
fn a_lock_that_was_not_got_is_told_from_a_failure() {
    use super::driver::is_lock_code;
    for code in ["55P03", "40P01", "40001"] {
        assert!(is_lock_code(code), "{code}");
    }
    for code in ["23505", "22001", "42P01", "57014", "08006", ""] {
        assert!(!is_lock_code(code), "{code}");
    }
}
