//! The SQL of the budgets, on Postgres and SQLite. The lock order is always the reservation
//! before the spend: the settlement and the charge of the expired reservations follow it, and
//! a reservation locks only the spend, since the row it inserts is new.

use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, TransactionTrait};
use uuid::Uuid;

use crate::limits::gcra::Params;
use crate::services::{
    Store, epoch, get_bool, get_micros, get_micros_required, greatest, plus, time_sql,
};
use crate::sql::{Sql, sql};

/// The lock wait of the budgets' writes.
const LOCK_MS: u32 = 1000;

fn table(backend: DatabaseBackend, name: &'static str) -> Sql {
    match (backend, name) {
        (DatabaseBackend::Sqlite, "budgets") => sql!("rwfw_budgets"),
        (DatabaseBackend::Sqlite, "slots") => sql!("rwfw_budget_slots"),
        (DatabaseBackend::Sqlite, "spend") => sql!("rwfw_budget_spend"),
        (DatabaseBackend::Sqlite, _) => sql!("rwfw_budget_reservations"),
        (_, "budgets") => sql!("public.rwfw_budgets"),
        (_, "slots") => sql!("public.rwfw_budget_slots"),
        (_, "spend") => sql!("public.rwfw_budget_spend"),
        (_, _) => sql!("public.rwfw_budget_reservations"),
    }
}

/// A UUID as the column takes it: `uuid` on Postgres, text on SQLite.
fn id_sql(backend: DatabaseBackend, id: Uuid) -> Sql {
    match backend {
        DatabaseBackend::Sqlite => {
            let text = id.to_string();
            sql!("{text}")
        }
        _ => sql!("{id}"),
    }
}

/// A period's first day as the column takes it: `DATE` on Postgres, text on SQLite.
fn period_sql(backend: DatabaseBackend, period: &str) -> Sql {
    let period = period.to_string();
    match backend {
        DatabaseBackend::Sqlite => sql!("{period}"),
        _ => sql!("{period}::date"),
    }
}

/// The row of a budget's partition, as step 1 of an acquire reads it.
#[derive(Debug, Clone, Default)]
pub(crate) struct State {
    pub(crate) now: i64,
    pub(crate) tat: Option<i64>,
    pub(crate) paused_until: Option<i64>,
    pub(crate) pause_reason: Option<String>,
    pub(crate) probe_until: Option<i64>,
    pub(crate) failures: i64,
}

fn state_of(row: &sea_orm::QueryResult) -> Result<State, DbErr> {
    Ok(State {
        now: get_micros_required(row, "now_at")?,
        tat: get_micros(row, "tat")?,
        paused_until: get_micros(row, "paused_until")?,
        pause_reason: row.try_get("", "pause_reason")?,
        probe_until: get_micros(row, "probe_until")?,
        failures: row
            .try_get::<Option<i32>>("", "failures")
            .map(|n| i64::from(n.unwrap_or(0)))
            .or_else(|_| {
                row.try_get::<Option<i64>>("", "failures")
                    .map(Option::unwrap_or_default)
            })?,
    })
}

/// Step 1: the pause, the probe and the rate, without writing.
pub(crate) async fn read(store: &Store, name: &str, partition: &str) -> Result<State, DbErr> {
    let budgets = table(store.backend(), "budgets");
    let now = store.now_sql();
    let row = sql!(
        "SELECT {now} AS now_at, b.tat, b.paused_until, b.pause_reason, b.probe_until, b.failures
           FROM (SELECT 1 AS one) AS o
           LEFT JOIN {budgets} b ON b.name = {name} AND b.partition = {partition}"
    )
    .one(store.db())
    .await?;
    state_of(&row)
}

/// Step 2: the first free slot below `n`, or one whose lease expired, for `holder`. Skips the
/// slots another instance is taking (`SKIP LOCKED`).
pub(crate) async fn take_slot(
    store: &Store,
    name: &str,
    partition: &str,
    n: u32,
    holder: Uuid,
    lease_us: i64,
) -> Result<Option<i32>, DbErr> {
    let backend = store.backend();
    let slots = table(backend, "slots");
    let now = store.now_sql();
    let lease = plus(backend, lease_us);
    let settings = store.async_item(200);
    let holder = id_sql(backend, holder);
    let n = i64::from(n);
    let skip = match backend {
        DatabaseBackend::Sqlite => Sql::new(),
        _ => sql!(" FOR UPDATE OF s SKIP LOCKED"),
    };
    let row = sql!(
        "UPDATE {slots} SET holder = {holder}, lease_until = {now}{lease}
          WHERE (name, partition, slot) IN (
            SELECT s.name, s.partition, s.slot FROM {slots} AS s, {settings}
             WHERE s.name = {name} AND s.partition = {partition} AND s.slot < {n}
               AND s.lease_until <= {now}
             ORDER BY s.slot LIMIT 1{skip})
          RETURNING slot"
    )
    .optional(store.db())
    .await?;
    match row {
        Some(row) => {
            Ok(Some(row.try_get::<i32>("", "slot").or_else(|_| {
                row.try_get::<i64>("", "slot").map(|slot| slot as i32)
            })?))
        }
        None => Ok(None),
    }
}

/// The slots below `n` that are missing (deleted by hand, lost in a crash, `n` that grew), made.
/// `true` when another [`take_slot`] may find one: some were made, here or by another caller since
/// the first try.
pub(crate) async fn ensure_slots(
    store: &Store,
    name: &str,
    partition: &str,
    n: u32,
) -> Result<bool, DbErr> {
    let backend = store.backend();
    let slots = table(backend, "slots");
    let now = store.now_sql();
    let n = i64::from(n);
    let count = sql!(
        "SELECT count(*) AS n, count(CASE WHEN lease_until <= {now} THEN 1 END) AS free
           FROM {slots}
          WHERE name = {name} AND partition = {partition} AND slot < {n}"
    )
    .one(store.db())
    .await?;
    let have: i64 = count.try_get("", "n")?;
    if have >= n {
        return Ok(count.try_get::<i64>("", "free")? > 0);
    }
    // A slot made now counts as used now, so the cleanup leaves it for a week.
    let insert = match backend {
        DatabaseBackend::Sqlite => sql!(
            "WITH RECURSIVE s(x) AS (SELECT 0 UNION ALL SELECT x + 1 FROM s WHERE x + 1 < {n})
             INSERT INTO {slots} (name, partition, slot, lease_until)
             SELECT {name}, {partition}, x, {now} FROM s WHERE true
             ON CONFLICT DO NOTHING"
        ),
        _ => sql!(
            "INSERT INTO {slots} (name, partition, slot, lease_until)
             SELECT {name}, {partition}, s, {now} FROM generate_series(0, {n} - 1) AS s
             ON CONFLICT DO NOTHING"
        ),
    };
    insert.execute(store.db()).await?;
    Ok(true)
}

/// Renew a slot's lease, only while `holder` holds it; `false` when the lease was lost.
pub(crate) async fn renew_slot(
    store: &Store,
    name: &str,
    partition: &str,
    slot: i32,
    holder: Uuid,
    lease_us: i64,
) -> Result<bool, DbErr> {
    let backend = store.backend();
    let slots = table(backend, "slots");
    let now = store.now_sql();
    let lease = plus(backend, lease_us);
    let settings = store.async_commit(200);
    let holder = id_sql(backend, holder);
    let changed = sql!(
        "UPDATE {slots} SET lease_until = {now}{lease}
          WHERE (name, partition, slot) IN (SELECT {name}, {partition}, {slot}{settings})
            AND holder = {holder}"
    )
    .execute(store.db())
    .await?;
    Ok(changed > 0)
}

/// Free a slot, only while `holder` holds it; `false` when the lease was lost.
pub(crate) async fn release_slot(
    store: &Store,
    name: &str,
    partition: &str,
    slot: i32,
    holder: Uuid,
) -> Result<bool, DbErr> {
    let backend = store.backend();
    let slots = table(backend, "slots");
    let now = store.now_sql();
    let settings = store.async_commit(200);
    let holder = id_sql(backend, holder);
    let changed = sql!(
        "UPDATE {slots} SET holder = NULL, lease_until = {now}
          WHERE (name, partition, slot) IN (SELECT {name}, {partition}, {slot}{settings})
            AND holder = {holder}"
    )
    .execute(store.db())
    .await?;
    Ok(changed > 0)
}

/// Free any slot `holder` holds: after a step 2 whose answer did not come (a timeout), the
/// statement may still have taken one.
pub(crate) async fn release_holder(
    store: &Store,
    name: &str,
    partition: &str,
    holder: Uuid,
) -> Result<bool, DbErr> {
    let backend = store.backend();
    let slots = table(backend, "slots");
    let now = store.now_sql();
    let settings = store.async_commit(200);
    let holder = id_sql(backend, holder);
    let changed = sql!(
        "UPDATE {slots} SET holder = NULL, lease_until = {now}
          WHERE (name, partition) IN (SELECT {name}, {partition}{settings})
            AND holder = {holder}"
    )
    .execute(store.db())
    .await?;
    Ok(changed > 0)
}

/// Step 3: reserve `amount` of the period's `cap`, durably. It goes in when
/// `spent + reserved + amount ≤ cap` and `spent + reserved < cap`; the insert of the period's
/// first reservation checks the same.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn reserve(
    store: &Store,
    name: &str,
    partition: &str,
    period: &str,
    amount: i64,
    cap: i64,
    id: Uuid,
    expires_us: i64,
) -> Result<bool, DbErr> {
    let backend = store.backend();
    let spend = table(backend, "spend");
    let reservations = table(backend, "reservations");
    let day = period_sql(backend, period);
    let expires = time_sql(backend, expires_us);
    let id = id_sql(backend, id);
    let settings = store.sync_commit(LOCK_MS);
    let upsert = sql!(
        "INSERT INTO {spend} (name, partition, period_start, spent, reserved, cap)
         SELECT {name}, {partition}, {day}, 0, {amount}, {cap}{settings}
          WHERE {amount} <= {cap}
         ON CONFLICT (name, partition, period_start) DO UPDATE SET
           reserved = rwfw_budget_spend.reserved + {amount}, cap = {cap}
          WHERE rwfw_budget_spend.spent + rwfw_budget_spend.reserved + {amount} <= {cap}
            AND rwfw_budget_spend.spent + rwfw_budget_spend.reserved < {cap}"
    );
    if backend == DatabaseBackend::Sqlite {
        let txn = store.db().begin().await?;
        let mut taken = upsert;
        taken.push(sql!(" RETURNING 1 AS one"));
        if taken.optional(&txn).await?.is_none() {
            txn.rollback().await?;
            return Ok(false);
        }
        sql!(
            "INSERT INTO {reservations} (id, name, partition, period_start, amount, expires_at)
             VALUES ({id}, {name}, {partition}, {day}, {amount}, {expires})"
        )
        .execute(&txn)
        .await?;
        txn.commit().await?;
        return Ok(true);
    }
    let row = sql!(
        "WITH take AS ({upsert} RETURNING 1)
         INSERT INTO {reservations} (id, name, partition, period_start, amount, expires_at)
         SELECT {id}, {name}, {partition}, {day}, {amount}, {expires} FROM take
         RETURNING id"
    )
    .optional(store.db())
    .await?;
    Ok(row.is_some())
}

/// What a period has spent and holds reserved, for the log of a refusal and the commands.
pub(crate) async fn spend_of(
    store: &Store,
    name: &str,
    partition: &str,
    period: &str,
) -> Result<(i64, i64), DbErr> {
    let backend = store.backend();
    let spend = table(backend, "spend");
    let day = period_sql(backend, period);
    let row = sql!(
        "SELECT spent, reserved FROM {spend}
          WHERE name = {name} AND partition = {partition} AND period_start = {day}"
    )
    .optional(store.db())
    .await?;
    match row {
        Some(row) => Ok((row.try_get("", "spent")?, row.try_get("", "reserved")?)),
        None => Ok((0, 0)),
    }
}

/// Settle a reservation: it leaves, `reserved` loses its amount and `spent` gains `spent`.
/// `false` when the reservation is gone (it expired and was charged at its estimate).
pub(crate) async fn settle(store: &Store, id: Uuid, spent: i64) -> Result<bool, DbErr> {
    let backend = store.backend();
    let spend = table(backend, "spend");
    let reservations = table(backend, "reservations");
    let id = id_sql(backend, id);
    if backend == DatabaseBackend::Sqlite {
        let txn = store.db().begin().await?;
        let gone = sql!(
            "DELETE FROM {reservations} WHERE id = {id}
             RETURNING name, partition, period_start, amount"
        )
        .optional(&txn)
        .await?;
        let Some(gone) = gone else {
            txn.rollback().await?;
            return Ok(false);
        };
        let (name, partition, period, amount): (String, String, String, i64) = (
            gone.try_get("", "name")?,
            gone.try_get("", "partition")?,
            gone.try_get("", "period_start")?,
            gone.try_get("", "amount")?,
        );
        sql!(
            "UPDATE {spend} SET reserved = reserved - {amount}, spent = spent + {spent}
              WHERE name = {name} AND partition = {partition} AND period_start = {period}"
        )
        .execute(&txn)
        .await?;
        txn.commit().await?;
        return Ok(true);
    }
    let (settings, first) = store.sync_gate(LOCK_MS);
    let row = sql!(
        "WITH {settings},
         r AS (
           DELETE FROM {reservations} WHERE id = {id} AND {first}
           RETURNING name, partition, period_start, amount)
         UPDATE {spend} AS s SET reserved = s.reserved - r.amount, spent = s.spent + {spent}
           FROM r
          WHERE s.name = r.name AND s.partition = r.partition AND s.period_start = r.period_start
         RETURNING 1 AS one"
    )
    .optional(store.db())
    .await?;
    Ok(row.is_some())
}

/// Add `extra` to the spend of a period: what a settlement after the reservation expired owes
/// beyond the estimate already charged.
pub(crate) async fn charge(
    store: &Store,
    name: &str,
    partition: &str,
    period: &str,
    extra: i64,
) -> Result<(), DbErr> {
    let backend = store.backend();
    let spend = table(backend, "spend");
    let day = period_sql(backend, period);
    let settings = store.sync_commit(LOCK_MS);
    sql!(
        "UPDATE {spend} SET spent = spent + {extra}
          WHERE (name, partition, period_start) IN (SELECT {name}, {partition}, {day}{settings})"
    )
    .execute(store.db())
    .await?;
    Ok(())
}

/// Charge the reservations that expired at their estimate, a batch of 500: moving an amount from
/// `reserved` to `spent` keeps the sum, so the cap does not depend on when this runs.
pub(crate) async fn charge_expired(store: &Store) -> Result<u64, DbErr> {
    let backend = store.backend();
    let spend = table(backend, "spend");
    let reservations = table(backend, "reservations");
    let now = store.now_sql();
    if backend == DatabaseBackend::Sqlite {
        let txn = store.db().begin().await?;
        let gone = sql!(
            "DELETE FROM {reservations}
              WHERE id IN (SELECT id FROM {reservations} WHERE expires_at <= {now} LIMIT 500)
             RETURNING name, partition, period_start, amount"
        )
        .all(&txn)
        .await?;
        let mut sums: std::collections::BTreeMap<(String, String, String), i64> =
            std::collections::BTreeMap::new();
        for row in &gone {
            let id = (
                row.try_get("", "name")?,
                row.try_get("", "partition")?,
                row.try_get("", "period_start")?,
            );
            *sums.entry(id).or_default() += row.try_get::<i64>("", "amount")?;
        }
        for ((name, partition, period), amount) in sums {
            sql!(
                "UPDATE {spend} SET reserved = reserved - {amount}, spent = spent + {amount}
                  WHERE name = {name} AND partition = {partition} AND period_start = {period}"
            )
            .execute(&txn)
            .await?;
        }
        txn.commit().await?;
        return Ok(gone.len() as u64);
    }
    let (settings, first) = store.sync_gate(LOCK_MS);
    sql!(
        "WITH {settings},
         d AS (
           DELETE FROM {reservations}
            WHERE id IN (SELECT id FROM {reservations} WHERE expires_at <= {now} LIMIT 500)
              AND {first}
           RETURNING name, partition, period_start, amount),
         sums AS (
           SELECT name, partition, period_start, sum(amount) AS amount FROM d
            GROUP BY name, partition, period_start)
         UPDATE {spend} AS t SET reserved = t.reserved - sums.amount, spent = t.spent + sums.amount
           FROM sums
          WHERE t.name = sums.name AND t.partition = sums.partition
            AND t.period_start = sums.period_start"
    )
    .execute(store.db())
    .await
}

/// What step 4 decided, with the row as it is now.
#[derive(Debug, Clone)]
pub(crate) struct Taken {
    pub(crate) allowed: bool,
    pub(crate) state: State,
}

/// Step 4: the rate and the pause, in one upsert that takes the rate's slot only when the
/// budget is neither paused nor probed by another permit. When the pause that ended was the
/// circuit's, this acquire becomes the probe: `probe_until` is set in the same statement.
/// `extra_us` widens the rate's tolerance for a `max_wait`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn take_rate(
    store: &Store,
    name: &str,
    partition: &str,
    rate: Option<(u32, Params)>,
    extra_us: i64,
    lease_us: i64,
    circuit: bool,
    holder: Uuid,
) -> Result<Taken, DbErr> {
    let backend = store.backend();
    let budgets = table(backend, "budgets");
    let now = store.now_sql();
    let settings = store.async_commit(200);
    let max = greatest(backend);
    let yes = match backend {
        DatabaseBackend::Sqlite => sql!("1"),
        _ => sql!("TRUE"),
    };
    let lease = plus(backend, lease_us);
    // Without a circuit declared, a row the circuit left (the declaration changed) only pauses.
    let free = if circuit {
        sql!(
            "(rwfw_budgets.paused_until IS NULL OR rwfw_budgets.paused_until <= {now})
             AND NOT (COALESCE(rwfw_budgets.pause_reason, '') = 'circuit'
                      AND rwfw_budgets.probe_until IS NOT NULL
                      AND rwfw_budgets.probe_until > {now})"
        )
    } else {
        sql!("(rwfw_budgets.paused_until IS NULL OR rwfw_budgets.paused_until <= {now})")
    };
    let (ok, next, first) = match rate {
        Some((n, params)) => {
            let cost = plus(backend, params.cost(n));
            let tolerance = plus(backend, params.tolerance().saturating_add(extra_us));
            (
                sql!("({free} AND {max}(rwfw_budgets.tat, {now}){cost} <= {now}{tolerance})"),
                sql!("{max}(rwfw_budgets.tat, {now}){cost}"),
                sql!("{now}{cost}"),
            )
        }
        None => (sql!("({free})"), sql!("rwfw_budgets.tat"), epoch(backend)),
    };
    let probe = if circuit {
        let probes = sql!("{ok} AND COALESCE(rwfw_budgets.pause_reason, '') = 'circuit'");
        let holder = id_sql(backend, holder);
        sql!(
            ",
           probe_until = CASE WHEN {probes} THEN {now}{lease} ELSE rwfw_budgets.probe_until END,
           probe_holder = CASE WHEN {probes} THEN {holder} ELSE rwfw_budgets.probe_holder END"
        )
    } else {
        Sql::new()
    };
    let row = sql!(
        "INSERT INTO {budgets} (name, partition, tat, allowed)
         SELECT {name}, {partition}, {first}, {yes}{settings}
          WHERE true
         ON CONFLICT (name, partition) DO UPDATE SET
           allowed = {ok},
           tat = CASE WHEN {ok} THEN {next} ELSE rwfw_budgets.tat END{probe}
         RETURNING allowed, tat, paused_until, pause_reason, probe_until, failures, {now} AS now_at"
    )
    .one(store.db())
    .await?;
    Ok(Taken {
        allowed: get_bool(&row, "allowed")?,
        state: state_of(&row)?,
    })
}

/// Give back a rate's slot taken by this permit, only the part still ahead of the clock; a
/// probe also gives the probe back, so the next acquire probes at once.
pub(crate) async fn give_back(
    store: &Store,
    name: &str,
    partition: &str,
    rate: Option<(u32, Params, i64)>,
    probe: Option<Uuid>,
) -> Result<(), DbErr> {
    let backend = store.backend();
    let budgets = table(backend, "budgets");
    let now = store.now_sql();
    let settings = store.sync_commit(LOCK_MS);
    let mut sets = Vec::new();
    if let Some((n, params, taken)) = rate {
        let cost = params.cost(n);
        let taken_at = time_sql(backend, taken);
        sets.push(match backend {
            DatabaseBackend::Sqlite => {
                sql!("tat = tat - min({cost}, max({taken_at} - {now}, 0))")
            }
            _ => {
                let cost = cost as f64 / 1_000_000.0;
                sql!(
                    "tat = tat - make_interval(secs => LEAST({cost}::float8,
                       GREATEST(EXTRACT(EPOCH FROM ({taken_at} - {now}))::float8, 0)))"
                )
            }
        });
    }
    // Only this permit's probe: a probe that ran past its lease lets another one out, whose
    // probe a late give-back must not end.
    if let Some(holder) = probe {
        let holder = id_sql(backend, holder);
        sets.push(sql!(
            "probe_until = CASE WHEN COALESCE(pause_reason, '') = 'circuit'
                                     AND probe_holder = {holder}
                                THEN NULL ELSE probe_until END"
        ));
    }
    if sets.is_empty() {
        return Ok(());
    }
    let sets = Sql::join(sets, ", ");
    sql!(
        "UPDATE {budgets} SET {sets}
          WHERE (name, partition) IN (SELECT {name}, {partition}{settings})"
    )
    .execute(store.db())
    .await?;
    Ok(())
}

/// Pause the budget until `now + pause_us`, never shortening a longer pause; the instant it is
/// paused until. A pause of the circuit stays the circuit's, only longer: a probe still follows it.
pub(crate) async fn pause(
    store: &Store,
    name: &str,
    partition: &str,
    pause_us: i64,
) -> Result<i64, DbErr> {
    let backend = store.backend();
    let budgets = table(backend, "budgets");
    let now = store.now_sql();
    let until = plus(backend, pause_us);
    let settings = store.sync_commit(LOCK_MS);
    let longer = sql!(
        "(rwfw_budgets.paused_until IS NULL OR rwfw_budgets.paused_until < excluded.paused_until)"
    );
    let row = sql!(
        "INSERT INTO {budgets} (name, partition, paused_until, pause_reason)
         SELECT {name}, {partition}, {now}{until}, 'retry_after'{settings}
          WHERE true
         ON CONFLICT (name, partition) DO UPDATE SET
           pause_reason = CASE WHEN {longer}
                                    AND COALESCE(rwfw_budgets.pause_reason, '') <> 'circuit'
                               THEN 'retry_after' ELSE rwfw_budgets.pause_reason END,
           paused_until = CASE WHEN {longer} THEN excluded.paused_until
                               ELSE rwfw_budgets.paused_until END
         RETURNING paused_until"
    )
    .one(store.db())
    .await?;
    get_micros_required(&row, "paused_until")
}

/// An `Outcome::Ok`: the failures in a row go back to zero; the probe's closes the circuit.
/// `true` when a row changed.
pub(crate) async fn succeed(
    store: &Store,
    name: &str,
    partition: &str,
    probe: bool,
) -> Result<bool, DbErr> {
    let backend = store.backend();
    let budgets = table(backend, "budgets");
    let now = store.now_sql();
    let settings = store.sync_commit(LOCK_MS);
    let closes = if probe {
        sql!(
            ", pause_reason = CASE WHEN COALESCE(pause_reason, '') = 'circuit'
                                    AND (paused_until IS NULL OR paused_until <= {now})
                               THEN NULL ELSE pause_reason END,
               probe_until = CASE WHEN COALESCE(pause_reason, '') = 'circuit' THEN NULL
                                  ELSE probe_until END"
        )
    } else {
        Sql::new()
    };
    let changes = if probe {
        sql!("(failures <> 0 OR COALESCE(pause_reason, '') = 'circuit')")
    } else {
        sql!("failures <> 0")
    };
    let changed = sql!(
        "UPDATE {budgets} SET failures = 0, failed_at = NULL{closes}
          WHERE (name, partition) IN (SELECT {name}, {partition}{settings})
            AND {changes}"
    )
    .execute(store.db())
    .await?;
    Ok(changed > 0)
}

/// An `Outcome::Failed` of a budget with a circuit: one more failure in a row (counted from
/// the first within `within_us`); the `failures`-th, or the probe's, opens the circuit for
/// `open_us`, or for the longer pause the provider asked for. The row as it is now.
pub(crate) async fn fail(
    store: &Store,
    name: &str,
    partition: &str,
    failures: u32,
    within_us: i64,
    open_us: i64,
    probe: bool,
) -> Result<State, DbErr> {
    let backend = store.backend();
    let budgets = table(backend, "budgets");
    let now = store.now_sql();
    let settings = store.sync_commit(LOCK_MS);
    let ago = plus(backend, -within_us);
    let open_for = plus(backend, open_us);
    let failures = i64::from(failures);
    let max = greatest(backend);
    let restart = sql!("(rwfw_budgets.failed_at IS NULL OR rwfw_budgets.failed_at <= {now}{ago})");
    let count = sql!("(CASE WHEN {restart} THEN 1 ELSE rwfw_budgets.failures + 1 END)");
    let opens = sql!("({count} >= {failures} OR {probe})");
    // A new row: one failure.
    let first_opens = probe || failures <= 1;
    let no_time = match backend {
        DatabaseBackend::Sqlite => sql!("NULL"),
        _ => sql!("NULL::timestamptz"),
    };
    let (first_count, first_at, first_until, first_reason) = if first_opens {
        (
            sql!("0"),
            no_time,
            sql!("{now}{open_for}"),
            sql!("'circuit'"),
        )
    } else {
        (sql!("1"), sql!("{now}"), no_time, sql!("NULL"))
    };
    let row = sql!(
        "INSERT INTO {budgets} (name, partition, failures, failed_at, paused_until, pause_reason)
         SELECT {name}, {partition}, {first_count}, {first_at}, {first_until}, {first_reason}{settings}
          WHERE true
         ON CONFLICT (name, partition) DO UPDATE SET
           failures = CASE WHEN {opens} THEN 0 ELSE {count} END,
           failed_at = CASE WHEN {opens} THEN NULL WHEN {restart} THEN {now}
                            ELSE rwfw_budgets.failed_at END,
           paused_until = CASE WHEN {opens}
                               THEN {max}(COALESCE(rwfw_budgets.paused_until, {now}{open_for}),
                                          {now}{open_for})
                               ELSE rwfw_budgets.paused_until END,
           pause_reason = CASE WHEN {opens} THEN 'circuit' ELSE rwfw_budgets.pause_reason END,
           probe_until = CASE WHEN {opens} THEN NULL ELSE rwfw_budgets.probe_until END
         RETURNING tat, paused_until, pause_reason, probe_until, failures, {now} AS now_at"
    )
    .one(store.db())
    .await?;
    state_of(&row)
}

/// How long the spend of a period is kept.
const KEEP_SPEND_DAYS: i64 = 400;
/// How long a partition stays idle before the cleanup deletes its rows.
const IDLE_US: i64 = 7 * 86_400 * 1_000_000;
/// The rows one statement of the cleanup deletes.
const PRUNE_BATCH: i64 = 500;

/// One batch of the cleanup, a statement per table: the periods older than 400 days, the slots
/// free for a week, and the rows of the partitions idle for a week (no pause, no failure, the
/// rate's `tat` past). `(deleted, done)`, `done` when no batch was full. Each `DELETE` checks
/// its condition again under the row's lock, so a row written meanwhile stays.
pub(crate) async fn prune(store: &Store) -> Result<(u64, bool), DbErr> {
    let backend = store.backend();
    let (budgets, slots, spend) = (
        table(backend, "budgets"),
        table(backend, "slots"),
        table(backend, "spend"),
    );
    let now = store.now_sql();
    let week_ago = plus(backend, -IDLE_US);
    let oldest = (store.now() - chrono::Duration::days(KEEP_SPEND_DAYS))
        .date_naive()
        .to_string();
    let oldest = period_sql(backend, &oldest);
    let periods = sql!(
        "DELETE FROM {spend}
          WHERE (name, partition, period_start) IN (
            SELECT name, partition, period_start FROM {spend}
             WHERE period_start < {oldest} LIMIT {PRUNE_BATCH})"
    )
    .execute(store.db())
    .await?;
    let free = sql!("lease_until <= {now}{week_ago}");
    let free_slots = sql!(
        "DELETE FROM {slots}
          WHERE (name, partition, slot) IN (
            SELECT name, partition, slot FROM {slots} WHERE {free} LIMIT {PRUNE_BATCH})
            AND {free}"
    )
    .execute(store.db())
    .await?;
    let idle = sql!(
        "tat <= {now}{week_ago} AND failures = 0
         AND (paused_until IS NULL OR paused_until <= {now}{week_ago})
         AND (probe_until IS NULL OR probe_until <= {now}{week_ago})"
    );
    let partitions = sql!(
        "DELETE FROM {budgets}
          WHERE (name, partition) IN (
            SELECT name, partition FROM {budgets} WHERE {idle} LIMIT {PRUNE_BATCH})
            AND {idle}"
    )
    .execute(store.db())
    .await?;
    let full = |n: u64| n >= PRUNE_BATCH as u64;
    Ok((
        periods + free_slots + partitions,
        !(full(periods) || full(free_slots) || full(partitions)),
    ))
}

/// The periods of `name` in `partition`, the latest first: `(first day, spent, reserved, cap)`.
pub(crate) async fn periods(
    store: &Store,
    name: &str,
    partition: &str,
    n: i64,
) -> Result<Vec<(String, i64, i64, i64)>, DbErr> {
    let spend = table(store.backend(), "spend");
    let day = match store.backend() {
        DatabaseBackend::Sqlite => sql!("period_start"),
        _ => sql!("period_start::text"),
    };
    let rows = sql!(
        "SELECT {day} AS period, spent, reserved, cap FROM {spend}
          WHERE name = {name} AND partition = {partition}
          ORDER BY period_start DESC LIMIT {n}"
    )
    .all(store.db())
    .await?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("", "period")?,
                row.try_get("", "spent")?,
                row.try_get("", "reserved")?,
                row.try_get("", "cap")?,
            ))
        })
        .collect()
}

/// Lift the pause and zero the failures (`rwfw budgets resume`).
pub(crate) async fn resume(
    db: &impl ConnectionTrait,
    name: &str,
    partition: &str,
) -> Result<u64, DbErr> {
    let budgets = table(db.get_database_backend(), "budgets");
    sql!(
        "UPDATE {budgets} SET paused_until = NULL, pause_reason = NULL, probe_until = NULL,
                probe_holder = NULL, failures = 0, failed_at = NULL
          WHERE name = {name} AND partition = {partition}"
    )
    .execute(db)
    .await
}

/// How many slots are held now (a holder whose lease has not expired).
pub(crate) async fn slots_taken(store: &Store, name: &str, partition: &str) -> Result<i64, DbErr> {
    let slots = table(store.backend(), "slots");
    let now = store.now_sql();
    let row = sql!(
        "SELECT count(*) AS n FROM {slots}
          WHERE name = {name} AND partition = {partition} AND holder IS NOT NULL
            AND lease_until > {now}"
    )
    .one(store.db())
    .await?;
    row.try_get("", "n")
}
