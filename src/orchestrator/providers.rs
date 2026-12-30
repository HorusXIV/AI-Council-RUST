//! Python module: `orchestrator/providers.py`.
//!
//! Whether a provider can be used right now, and if not, until when.

use std::rc::Rc;

use rand::random;
use serde::{Deserialize, Serialize};

use crate::db::{Database, DbError, EventAt, Row};
use crate::models::{Outcome, now};

pub const BACKOFF_START: f64 = 60.0;
pub const BACKOFF_MAX: f64 = 3600.0;
pub const UNKNOWN_QUOTA_WAIT: f64 = 3600.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStatus {
    pub name: String,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub down_until: f64,
    #[serde(default)]
    pub reset_known: bool,
    #[serde(default)]
    pub failures: i64,
    #[serde(default)]
    pub detail: String,
}

impl ProviderStatus {
    pub fn available(&self) -> bool {
        !self.paused && self.down_until <= now()
    }
}

pub struct Providers {
    pub db: Rc<Database>,
}

impl Providers {
    pub fn new(db: Rc<Database>) -> Self {
        Providers { db }
    }

    pub fn status(&self, name: &str) -> Result<ProviderStatus, DbError> {
        let row = self.db.one(
            "SELECT * FROM providers WHERE name = ?",
            &[&name],
        )?;
        let Some(row) = row else {
            return Ok(ProviderStatus {
                name: name.to_string(),
                paused: false,
                down_until: 0.0,
                reset_known: false,
                failures: 0,
                detail: String::new(),
            });
        };
        Ok(status_from_row(&row))
    }

    fn save(&self, status: &ProviderStatus) -> Result<ProviderStatus, DbError> {
        self.db.tx(|| -> Result<ProviderStatus, DbError> {
            let paused = i64::from(status.paused);
            let reset_known = i64::from(status.reset_known);
            let detail: String = status.detail.chars().take(500).collect();
            let updated_at = now();
            let params: [&dyn rusqlite::ToSql; 7] = [
                &status.name,
                &paused,
                &status.down_until,
                &status.failures,
                &reset_known,
                &detail,
                &updated_at,
            ];
            self.db.execute(
                "INSERT OR REPLACE INTO providers (name, paused, down_until, failures, reset_known, detail, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                &params,
            )?;
            let data = serde_json::json!({
                "name": &status.name,
                "paused": status.paused,
                "down_until": status.down_until,
                "reset_known": status.reset_known,
                "failures": status.failures,
                "detail": &status.detail,
            });
            self.db.event("provider.status", EventAt::default(), data)?;
            Ok(status.clone())
        })
    }

    pub fn pause(&self, name: &str, paused: bool, reason: Option<&str>) -> Result<(), DbError> {
        let mut status = self.status(name)?;
        status.paused = paused;
        status.detail = reason.unwrap_or("").to_string();
        self.save(&status)?;
        Ok(())
    }

    pub fn succeeded(&self, name: &str) -> Result<(), DbError> {
        let status = self.status(name)?;
        if status.failures != 0 || status.down_until != 0.0 {
            self.save(&ProviderStatus {
                name: name.to_string(),
                paused: status.paused,
                down_until: 0.0,
                reset_known: false,
                failures: 0,
                detail: String::new(),
            })?;
        }
        Ok(())
    }

    /// Record a failure that concerns the provider, not the task. Unknown reset times stay marked as unknown.
    pub fn failed(
        &self,
        name: &str,
        outcome: Outcome,
        detail: &str,
        retry_at: Option<f64>,
    ) -> Result<ProviderStatus, DbError> {
        let status = self.status(name)?;
        let failures = status.failures + 1;
        let (until, known) = match retry_at {
            Some(retry_at) if retry_at != 0.0 && retry_at > now() => (retry_at, true),
            _ => {
                let first = if outcome == Outcome::Quota {
                    UNKNOWN_QUOTA_WAIT
                } else {
                    BACKOFF_START
                };
                let exponent = (failures - 1).clamp(0, 1023) as i32;
                let grown = first * 2f64.powi(exponent);
                let wait = grown.min(first.max(BACKOFF_MAX));
                let jitter = 1.0 + random::<f64>() * 0.2;
                (now() + wait * jitter, false)
            }
        };
        self.save(&ProviderStatus {
            name: name.to_string(),
            paused: status.paused,
            down_until: until,
            failures,
            reset_known: known,
            detail: detail.to_string(),
        })
    }
}

fn status_from_row(row: &Row) -> ProviderStatus {
    ProviderStatus {
        name: row.get("name"),
        paused: row.get::<i64>("paused") != 0,
        down_until: row.get("down_until"),
        reset_known: row.get::<i64>("reset_known") != 0,
        failures: row.get("failures"),
        detail: row.get("detail"),
    }
}
