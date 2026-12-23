//! What `jobs:batches`, `jobs:batch`, `jobs:show` and `jobs:retry` read of chains and batches:
//! the rows the drivers' queries return, and how they read. The queries themselves are at the
//! end of each driver, so a change to the core's SQL does not meet them.

use chrono::{DateTime, Utc};
use sea_orm::{DbErr, QueryResult};
use serde_json::Value;

use super::driver::{get_bool, get_int, get_json, get_time, get_time_required};

/// The columns of a batch row that the list and the detail print.
pub(crate) const BATCH_COLUMNS: &str = "id, name, total, pending, completed, failed, cancelled, \
                                        created_at, caught_at, cancelled_at, finished_at";

/// How many unfinished members `jobs:batch` lists.
pub(crate) const MEMBERS: i64 = 20;

/// A row of `rwfw_job_batches`.
#[derive(Debug, Clone)]
pub(crate) struct BatchLine {
    pub id: String,
    pub name: String,
    pub total: i64,
    pub pending: i64,
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub created_at: DateTime<Utc>,
    pub caught_at: Option<DateTime<Utc>>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// Only on the detail: the three jobs, as prepared.
    pub callbacks: Option<Value>,
}

impl BatchLine {
    pub(crate) fn read(row: &QueryResult) -> Result<Self, DbErr> {
        Ok(BatchLine {
            id: row.try_get("", "id")?,
            name: row.try_get("", "name")?,
            total: get_int(row, "total")?,
            pending: get_int(row, "pending")?,
            completed: get_int(row, "completed")?,
            failed: get_int(row, "failed")?,
            cancelled: get_int(row, "cancelled")?,
            created_at: get_time_required(row, "created_at")?,
            caught_at: get_time(row, "caught_at")?,
            cancelled_at: get_time(row, "cancelled_at")?,
            finished_at: get_time(row, "finished_at")?,
            callbacks: get_json(row, "callbacks").ok().flatten(),
        })
    }

    /// The names of the callbacks, `then`, `catch` and `finally`, never their args.
    pub(crate) fn callback_names(&self) -> Vec<(&'static str, String)> {
        let Some(callbacks) = &self.callbacks else {
            return Vec::new();
        };
        ["then", "catch", "finally"]
            .into_iter()
            .filter_map(|which| Some((which, name_of(callbacks.get(which)?)?)))
            .collect()
    }
}

/// A member of a batch that did not complete.
#[derive(Debug, Clone)]
pub(crate) struct Member {
    pub id: i64,
    pub name: String,
    pub state: String,
    pub dead_reason: Option<String>,
}

impl Member {
    pub(crate) fn read(row: &QueryResult) -> Result<Self, DbErr> {
        Ok(Member {
            id: get_int(row, "id")?,
            name: row.try_get("", "name")?,
            state: row.try_get("", "state")?,
            dead_reason: row.try_get("", "dead_reason")?,
        })
    }
}

/// The chain and the batch a job row belongs to.
#[derive(Debug, Clone)]
pub(crate) struct Grouped {
    pub chain: Option<Value>,
    pub batch_id: Option<String>,
    pub batch_name: Option<String>,
    /// The batch has the count of this row: it owes it nothing more.
    pub counted: bool,
}

impl Grouped {
    pub(crate) fn read(row: &QueryResult) -> Result<Self, DbErr> {
        Ok(Grouped {
            chain: get_json(row, "chain")?,
            batch_id: row.try_get("", "batch_id")?,
            batch_name: row.try_get("", "batch_name")?,
            counted: get_bool(row, "batch_counted")?,
        })
    }

    /// The `chain` line of `jobs:show`: the id, the step, the names of the steps to come and
    /// of the `catch`. Never an arg.
    pub(crate) fn chain_line(&self) -> String {
        let Some(chain) = &self.chain else {
            return "-".to_string();
        };
        let id = chain.get("id").and_then(Value::as_str).unwrap_or("?");
        let step = chain.get("step").and_then(Value::as_u64).unwrap_or(0);
        let remaining: Vec<String> = chain
            .get("steps")
            .and_then(Value::as_array)
            .map(|steps| steps.iter().filter_map(name_of).collect())
            .unwrap_or_default();
        let next = if remaining.is_empty() {
            "none".to_string()
        } else {
            remaining.join(", ")
        };
        let catch = chain
            .get("catch")
            .and_then(name_of)
            .unwrap_or_else(|| "none".into());
        format!("{id}, step {step}, remaining: {next}, catch: {catch}")
    }

    /// The `batch` line of `jobs:show`.
    pub(crate) fn batch_line(&self) -> String {
        match &self.batch_id {
            None => "-".to_string(),
            Some(id) => format!(
                "{id} ({}), {}",
                self.batch_name.as_deref().unwrap_or("?"),
                if self.counted {
                    "counted"
                } else {
                    "not counted yet"
                }
            ),
        }
    }
}

/// The members of a batch that still wait or run.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Live {
    pub waiting: i64,
    pub running: i64,
}

impl Live {
    pub(crate) fn read(row: &QueryResult) -> Result<Self, DbErr> {
        Ok(Live {
            waiting: get_int(row, "waiting")?,
            running: get_int(row, "running")?,
        })
    }
}

fn name_of(step: &Value) -> Option<String> {
    step.get("name")?.as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn grouped(chain: Value) -> Grouped {
        Grouped {
            chain: Some(chain),
            batch_id: None,
            batch_name: None,
            counted: false,
        }
    }

    #[test]
    fn the_chain_line_has_names_and_no_args() {
        let line = grouped(json!({
            "id": "c1", "step": 1,
            "steps": [{"name": "b", "args": {"token": "hunter2"}}, {"name": "c", "args": {}}],
            "catch": {"name": "x", "args": {"token": "hunter2"}},
        }))
        .chain_line();
        assert_eq!(line, "c1, step 1, remaining: b, c, catch: x");
        assert!(!line.contains("hunter2"));
    }

    #[test]
    fn the_last_step_has_nothing_remaining() {
        let line = grouped(json!({"id": "c1", "step": 2, "steps": [], "catch": null})).chain_line();
        assert_eq!(line, "c1, step 2, remaining: none, catch: none");
    }
}
