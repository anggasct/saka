use rusqlite::{Connection, params};
use saka_core::ids::ProjectId;
use saka_core::job::JobKind;
use saka_core::time::Timestamp;
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::codec::{json, opt_json, opt_uuid, u32_col, uuid};
use crate::error::{Result, StoreError};

pub const LEASE_MS: i64 = 60_000;
pub const LEASE_EXTEND_MS: i64 = 20_000;

#[derive(Debug, Clone, PartialEq)]
pub struct ClaimedJob {
    pub id: Uuid,
    pub kind: JobKind,
    pub idempotency_key: String,
    pub project_id: Option<ProjectId>,
    pub payload: Value,
    pub attempts: u32,
    pub max_attempts: u32,
    pub last_error: Option<Value>,
    pub causation_id: Option<Uuid>,
    pub correlation_id: Uuid,
    pub lease_owner: String,
    pub lease_until: Timestamp,
}

impl ClaimedJob {
    pub fn is_over_limit(&self) -> bool {
        self.attempts > self.max_attempts
    }

    pub fn backoff(&self, now: Timestamp) -> Timestamp {
        let exp = self.attempts.min(10);
        let base = (5_000_i64 << exp).min(600_000);
        let half = base / 2;
        let jitter = (jitter_seed(self.id, self.attempts) % (half as u64 + 1)) as i64;
        now.plus_ms(half + jitter)
    }
}

fn jitter_seed(id: Uuid, attempts: u32) -> u64 {
    let mut hash = Sha256::new();
    hash.update(id.as_bytes());
    hash.update(attempts.to_le_bytes());
    let digest = hash.finalize();
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    u64::from_le_bytes(bytes)
}

pub(crate) fn claim(conn: &Connection, owner: &str, now: Timestamp) -> Result<Option<ClaimedJob>> {
    let mut stmt = conn.prepare(
        "UPDATE job SET state = 'leased', lease_owner = ?1, lease_until = ?2, attempts = attempts + 1, updated_at = ?3
         WHERE id = (
           SELECT id FROM job
           WHERE ((state IN ('queued', 'failed') AND run_at <= ?3) OR (state = 'leased' AND lease_until < ?3))
             AND NOT (kind = ?4 AND EXISTS (
               SELECT 1 FROM job running
               WHERE running.kind = job.kind AND running.id <> job.id
                 AND running.state = 'leased' AND running.lease_until >= ?3
                 AND json_extract(running.payload, '$.work_item_id') = json_extract(job.payload, '$.work_item_id')))
           ORDER BY run_at, id LIMIT 1)
         RETURNING id, kind, idempotency_key, project_id, payload, attempts, max_attempts, last_error, causation_id,
           correlation_id, lease_owner, lease_until",
    )?;
    let mut q = stmt.query(params![
        owner,
        now.0 + LEASE_MS,
        now.0,
        JobKind::GateVerify.as_str()
    ])?;
    let Some(row) = q.next()? else {
        return Ok(None);
    };
    let kind: String = row.get("kind")?;
    Ok(Some(ClaimedJob {
        id: uuid(row, "id")?,
        kind: JobKind::parse(&kind)
            .ok_or_else(|| StoreError::Corrupt(format!("job.kind: {kind}")))?,
        idempotency_key: row.get("idempotency_key")?,
        project_id: opt_uuid(row, "project_id")?.map(ProjectId),
        payload: json(row, "payload")?,
        attempts: u32_col(row, "attempts")?,
        max_attempts: u32_col(row, "max_attempts")?,
        last_error: opt_json(row, "last_error")?,
        causation_id: opt_uuid(row, "causation_id")?,
        correlation_id: uuid(row, "correlation_id")?,
        lease_owner: row.get("lease_owner")?,
        lease_until: Timestamp(row.get("lease_until")?),
    }))
}

pub(crate) fn extend_lease(
    conn: &Connection,
    id: Uuid,
    owner: &str,
    now: Timestamp,
) -> Result<Timestamp> {
    let until = now.plus_ms(LEASE_MS);
    let changed = conn.execute(
        "UPDATE job SET lease_until = ?3, updated_at = ?4 WHERE id = ?1 AND state = 'leased' AND lease_owner = ?2",
        params![id.to_string(), owner, until.0, now.0],
    )?;
    if changed == 1 {
        Ok(until)
    } else {
        Err(StoreError::LeaseLost {
            job: id.to_string(),
        })
    }
}

pub(crate) fn counts(conn: &Connection) -> Result<Vec<(String, String, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT kind, state, COUNT(*) FROM job GROUP BY kind, state ORDER BY kind, state",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub(crate) fn oldest_ready_age(conn: &Connection, now: Timestamp) -> Result<Option<i64>> {
    let run_at: Option<i64> = conn.query_row(
        "SELECT MIN(run_at) FROM job WHERE state IN ('queued', 'failed') AND run_at <= ?1",
        params![now.0],
        |r| r.get(0),
    )?;
    Ok(run_at.map(|at| now.0 - at))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::Value;

    use super::*;

    fn job(id: Uuid, attempts: u32) -> ClaimedJob {
        ClaimedJob {
            id,
            kind: JobKind::GateVerify,
            idempotency_key: "k".into(),
            project_id: None,
            payload: Value::Null,
            attempts,
            max_attempts: 5,
            last_error: None,
            causation_id: None,
            correlation_id: Uuid::nil(),
            lease_owner: "w".into(),
            lease_until: Timestamp(0),
        }
    }

    fn base_ms(attempts: u32) -> i64 {
        (5_000_i64 << attempts.min(10)).min(600_000)
    }

    #[test]
    fn backoff_stays_within_equal_jitter_bounds_across_attempts() {
        let now = Timestamp(1_700_000_000_000);
        let mut ids: Vec<Uuid> = (1_u128..=100).map(Uuid::from_u128).collect();
        ids.push(Uuid::nil());
        ids.push(Uuid::max());

        for attempts in (0..=20).chain([100, u32::MAX]) {
            let base = base_ms(attempts);
            let min_run_at = now.plus_ms(base / 2);
            let max_run_at = now.plus_ms(base);
            if attempts >= 10 {
                assert_eq!(base, 600_000);
            }
            for &id in &ids {
                let run_at = job(id, attempts).backoff(now);
                assert!(
                    run_at >= min_run_at && run_at <= max_run_at,
                    "attempts={attempts}, id={id}, delay={} not in [{}, {}]",
                    run_at.since(now),
                    base / 2,
                    base
                );
            }
        }
    }

    #[test]
    fn backoff_is_deterministic_and_varies_across_attempts() {
        let now_a = Timestamp(1_000_000);
        let now_b = Timestamp(9_000_000);
        let id = Uuid::from_u128(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);

        for attempts in 0..=20 {
            let candidate = job(id, attempts);
            let first = candidate.backoff(now_a);
            let second = candidate.backoff(now_a);
            assert_eq!(first, second);
            assert_eq!(first.since(now_a), candidate.backoff(now_b).since(now_b));
        }

        let capped_delays: BTreeSet<i64> = (10..=20)
            .map(|attempts| job(id, attempts).backoff(now_a).since(now_a))
            .collect();
        assert!(
            capped_delays.len() > 8,
            "expected independent jitter across attempts at cap, got {} unique delays",
            capped_delays.len()
        );
    }

    #[test]
    fn backoff_spreads_retries_across_distinct_jobs() {
        let now = Timestamp(1_700_000_000_000);

        for attempts in 0..=20 {
            let base = base_ms(attempts);
            let half = base / 2;
            let lower_quartile_end = half + half / 4;
            let upper_quartile_start = half + (half * 3) / 4;

            let delays: Vec<i64> = (1_u128..=100)
                .map(|seed| job(Uuid::from_u128(seed), attempts).backoff(now).since(now))
                .collect();
            let unique: BTreeSet<i64> = delays.iter().copied().collect();

            assert!(
                unique.len() > 80,
                "attempts={attempts}: expected > 80 unique delays across 100 jobs, got {}",
                unique.len()
            );
            assert!(
                delays.iter().any(|&d| d <= lower_quartile_end),
                "attempts={attempts}: expected at least one delay in lower quartile <= {lower_quartile_end}"
            );
            assert!(
                delays.iter().any(|&d| d >= upper_quartile_start),
                "attempts={attempts}: expected at least one delay in upper quartile >= {upper_quartile_start}"
            );
        }
    }
}
