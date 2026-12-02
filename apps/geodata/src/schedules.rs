//! Refresh schedules: a cron expression in a table, and a tick that turns it into a job.
//!
//! ## Why a row and a tick, not a cron loop in the container
//!
//! A timer inside a replica fires once per replica, and a restart silently resets it — which is
//! how "the nightly refresh stopped three weeks ago" becomes invisible. The schedule is a row;
//! the tick claims a slot with `ops.job`'s unique `(kind, scheduled_for)` index, so two replicas
//! ticking at the same moment produce one job, and a replica that was down catches up on the next
//! tick rather than skipping the day.
//!
//! ## What a schedule can fire
//!
//! `import.refresh` creates an `import_run` with **no snapshot** for a source the worker fetches
//! itself (`wfs_geojson`, `arcgis`). A file that arrives by upload cannot be refreshed by a
//! timer: there are no bytes to fetch, and a schedule for one is refused at creation with a
//! sentence saying so rather than firing a job that fails every night.
//!
//! ## The parser
//!
//! Five fields, UTC, `*`, `n`, `a-b`, `a-b/n`, `*/n` and comma lists — the subset every
//! five-field cron a data provider publishes uses. A hand-written parser rather than a crate
//! because the error message is the whole user-visible behaviour of `POST …/schedules`: the
//! contract says the refusal must carry the parser's own error, and "invalid cron" is not one.

use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// The formats a schedule can refresh: a service the worker fetches from, not a file it is given.
pub const REFRESHABLE_FORMATS: &[&str] = &["wfs_geojson", "arcgis"];

/// How far ahead the parser will look for the next slot before calling a schedule impossible.
///
/// Four years: `0 0 29 2 *` fires once every four years, and a leap day that falls on a century
/// is the one case it misses — which is a schedule nobody writes and whose absence is harmless.
const SEARCH_HORIZON_DAYS: i64 = 366 * 4;

/// One parsed five-field cron.
#[derive(Debug, Clone)]
pub struct Cron {
    minutes: Vec<u32>,
    hours: Vec<u32>,
    days: Vec<u32>,
    months: Vec<u32>,
    weekdays: Vec<u32>,
    /// Whether the day-of-month field is restricted. Cron's rule: when **both** day-of-month and
    /// day-of-week are restricted, either matching is enough; when one is `*`, the other decides.
    dom_restricted: bool,
    dow_restricted: bool,
}

impl Cron {
    /// Parses a five-field expression, or says exactly what is wrong with it.
    pub fn parse(expression: &str) -> Result<Self, String> {
        let fields: Vec<&str> = expression.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(format!(
                "`{expression}` has {} field(s); a schedule is five: minute hour day-of-month \
                 month day-of-week.",
                fields.len()
            ));
        }
        Ok(Self {
            minutes: field("minute", fields[0], 0, 59)?,
            hours: field("hour", fields[1], 0, 23)?,
            days: field("day-of-month", fields[2], 1, 31)?,
            months: field("month", fields[3], 1, 12)?,
            weekdays: field("day-of-week", fields[4], 0, 6)?,
            dom_restricted: fields[2] != "*",
            dow_restricted: fields[4] != "*",
        })
    }

    /// The first slot strictly after `after`, or `None` when the expression never fires.
    ///
    /// Minute-by-minute rather than arithmetic: a cron that fires "on the last Sunday of March"
    /// has no closed form worth writing, the horizon bounds the work, and a loop that is obviously
    /// correct is worth more here than one that is fast.
    #[must_use]
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let mut candidate = (after + Duration::minutes(1))
            .with_second(0)?
            .with_nanosecond(0)?;
        let horizon = after + Duration::days(SEARCH_HORIZON_DAYS);
        while candidate <= horizon {
            if self.matches(candidate) {
                return Some(candidate);
            }
            candidate += Duration::minutes(1);
        }
        None
    }

    fn matches(&self, at: DateTime<Utc>) -> bool {
        if !self.minutes.contains(&at.minute()) || !self.hours.contains(&at.hour()) {
            return false;
        }
        if !self.months.contains(&at.month()) {
            return false;
        }
        let dom = self.days.contains(&at.day());
        let dow = self
            .weekdays
            .contains(&(at.weekday().num_days_from_sunday()));
        match (self.dom_restricted, self.dow_restricted) {
            (true, true) => dom || dow,
            (true, false) => dom,
            (false, true) => dow,
            (false, false) => true,
        }
    }
}

/// Parses one field into the values it names.
fn field(name: &str, raw: &str, low: u32, high: u32) -> Result<Vec<u32>, String> {
    let mut values = Vec::new();
    for part in raw.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step: u32 = step
                    .parse()
                    .map_err(|_| format!("The {name} step `{step}` is not a number."))?;
                if step == 0 {
                    return Err(format!("The {name} step cannot be zero."));
                }
                (range, step)
            }
            None => (part, 1),
        };
        let (start, end) = if range == "*" {
            (low, high)
        } else if let Some((start, end)) = range.split_once('-') {
            (
                start
                    .parse::<u32>()
                    .map_err(|_| format!("The {name} value `{start}` is not a number."))?,
                end.parse::<u32>()
                    .map_err(|_| format!("The {name} value `{end}` is not a number."))?,
            )
        } else {
            let value: u32 = range
                .parse()
                .map_err(|_| format!("The {name} value `{range}` is not a number."))?;
            // `5/15` means "from 5 to the end, every 15" — which is what a provider's
            // documentation means by it, and what cron accepts.
            (value, if step > 1 { high } else { value })
        };
        if start < low || end > high || start > end {
            return Err(format!(
                "The {name} range `{range}` is outside {low}–{high}."
            ));
        }
        let mut value = start;
        while value <= end {
            values.push(value);
            value += step;
        }
    }
    values.sort_unstable();
    values.dedup();
    Ok(values)
}

/// What one tick did.
#[derive(Debug, Default)]
pub struct Tick {
    /// Schedules considered.
    pub considered: usize,
    /// Jobs enqueued, one per due schedule.
    pub fired: usize,
}

/// One schedule row, as the tick reads it.
type ScheduleRow = (
    Uuid,
    Uuid,
    Option<Uuid>,
    String,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);

/// Fires every enabled schedule whose next slot has arrived.
///
/// Runs in one transaction per schedule rather than one for the whole tick: a schedule whose
/// source was deleted must not hold the others' inserts open, and `ON CONFLICT DO NOTHING` on
/// `(kind, scheduled_for)` is what makes two replicas safe without a lock.
pub async fn tick(pool: &PgPool, now: DateTime<Utc>) -> Result<Tick, sqlx::Error> {
    let rows: Vec<ScheduleRow> = sqlx::query_as(
        "SELECT id, source_id, programme_id, cron, last_run_at, created_at
               FROM import_schedule WHERE enabled",
    )
    .fetch_all(pool)
    .await?;

    let mut ticked = Tick {
        considered: rows.len(),
        fired: 0,
    };
    for (schedule_id, source_id, programme_id, expression, last_run_at, created_at) in rows {
        // A schedule that no longer parses — a row edited in SQL — is skipped rather than
        // stopping the tick: the others are still due, and this one is visible in the log.
        let Ok(cron) = Cron::parse(&expression) else {
            tracing::warn!(%schedule_id, %expression, "a schedule does not parse; skipping it");
            continue;
        };
        let Some(programme_id) = programme_id else {
            tracing::warn!(
                %schedule_id,
                "a schedule names no programme, so a run it fires could not be categorised"
            );
            continue;
        };
        let after = last_run_at.unwrap_or(created_at);
        let Some(slot) = cron.next_after(after) else {
            continue;
        };
        if slot > now {
            continue;
        }

        let mut transaction = pool.begin().await?;
        // The slot is the key: two replicas ticking at once produce one job, and a replica that
        // was down fires the missed slot on its next tick rather than skipping the day.
        let inserted = sqlx::query(
            "INSERT INTO ops.job (id, kind, payload, scheduled_for)
             VALUES ($1, 'import.refresh', $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({
            "scheduleId": schedule_id,
            "sourceId": source_id,
            "programmeId": programme_id,
        }))
        .bind(slot)
        .execute(&mut *transaction)
        .await?;

        if inserted.rows_affected() == 0 {
            // Another replica fired this slot. It still owns the slot, so `last_run_at` moves:
            // otherwise this replica would try the same slot on every tick.
            sqlx::query(
                "UPDATE import_schedule SET last_run_at = $2, updated_at = now() WHERE id = $1",
            )
            .bind(schedule_id)
            .bind(slot)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            continue;
        }

        sqlx::query(
            "UPDATE import_schedule SET last_run_at = $2, updated_at = now() WHERE id = $1",
        )
        .bind(schedule_id)
        .bind(slot)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        ticked.fired += 1;
    }
    Ok(ticked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn a_daily_schedule_fires_at_the_named_minute_in_utc() {
        let cron = Cron::parse("0 3 * * *").unwrap();
        assert_eq!(
            cron.next_after(at("2026-11-18T02:59:00Z")),
            Some(at("2026-11-18T03:00:00Z"))
        );
        // Strictly after: the slot it just fired is not due again.
        assert_eq!(
            cron.next_after(at("2026-11-18T03:00:00Z")),
            Some(at("2026-11-19T03:00:00Z"))
        );
    }

    #[test]
    fn a_step_and_a_list_are_both_understood() {
        let cron = Cron::parse("*/15 0,12 * * *").unwrap();
        assert_eq!(
            cron.next_after(at("2026-11-18T00:14:00Z")),
            Some(at("2026-11-18T00:15:00Z"))
        );
        assert_eq!(
            cron.next_after(at("2026-11-18T00:45:00Z")),
            Some(at("2026-11-18T12:00:00Z"))
        );
    }

    #[test]
    fn when_both_day_fields_are_restricted_either_matches() {
        // The 1st of the month, or any Monday — cron's rule, and the one people are surprised by.
        let cron = Cron::parse("0 0 1 * 1").unwrap();
        // 2026-11-30 is a Monday.
        assert_eq!(
            cron.next_after(at("2026-11-29T00:00:00Z")),
            Some(at("2026-11-30T00:00:00Z"))
        );
        // 2026-12-01 is a Tuesday, and the 1st.
        assert_eq!(
            cron.next_after(at("2026-11-30T00:00:00Z"))
                .map(|slot| slot.day()),
            Some(1)
        );
    }

    #[test]
    fn a_schedule_that_can_never_fire_says_so() {
        // 30 February: a real expression nobody should deploy.
        let cron = Cron::parse("0 0 30 2 *").unwrap();
        assert_eq!(cron.next_after(at("2026-01-01T00:00:00Z")), None);
    }

    #[test]
    fn a_malformed_expression_is_refused_with_its_own_reason() {
        let cases = [
            ("0 3 * *", "4 field(s)"),
            ("0 3 * * * *", "6 field(s)"),
            ("60 3 * * *", "minute range `60` is outside 0–59"),
            ("0 24 * * *", "hour range `24` is outside 0–23"),
            ("0 3 * * mon", "day-of-week value `mon` is not a number"),
            ("*/0 * * * *", "step cannot be zero"),
        ];
        for (expression, expected) in cases {
            let error = Cron::parse(expression).expect_err(expression);
            assert!(
                error.contains(expected),
                "`{expression}` should say {expected:?}, said {error:?}"
            );
        }
    }
}
