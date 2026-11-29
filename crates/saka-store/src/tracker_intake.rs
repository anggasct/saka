use rusqlite::{Connection, Row};
use saka_core::ids::{DecisionRequestId, IssueIntakeId, ProjectId, RepoId, SpecDraftId, SpecId};
use saka_core::model::{Repo, Spec};
use saka_core::time::Timestamp;
use saka_core::tracker_intake::{TrackerDecisionMirror, TrackerIntake};
use saka_core::vocab::SpecDraftState;
use uuid::Uuid;

use crate::codec::{opt_json, opt_uuid, u32_col, uuid, vocab};
use crate::error::Result;
use crate::list::Page;
use crate::read::{load_repo, load_spec, one, opt_ts, ts};

fn tracker_intake(row: &Row<'_>) -> Result<TrackerIntake> {
    Ok(TrackerIntake {
        id: IssueIntakeId(uuid(row, "id")?),
        project_id: ProjectId(uuid(row, "project_id")?),
        integration_id: row.get("integration_id")?,
        provider: row.get("provider")?,
        container_id: row.get("container_id")?,
        external_id: row.get("external_id")?,
        display_key: row.get("display_key")?,
        repo_id: opt_uuid(row, "repo_id")?.map(RepoId),
        url: row.get("url")?,
        title: row.get("title")?,
        author: row.get("author")?,
        state: vocab(row, "state")?,
        lane: vocab(row, "lane")?,
        kind: vocab(row, "kind")?,
        cause: vocab(row, "cause")?,
        actor: row.get("actor")?,
        spec_id: opt_uuid(row, "spec_id")?.map(SpecId),
        draft_id: opt_uuid(row, "draft_id")?.map(SpecDraftId),
        synced_state: row.get("synced_state")?,
        failure: opt_json(row, "failure")?,
        retries: u32_col(row, "retries")?,
        created_at: ts(row, "created_at")?,
        updated_at: ts(row, "updated_at")?,
    })
}

fn mirror(row: &Row<'_>) -> Result<TrackerDecisionMirror> {
    Ok(TrackerDecisionMirror {
        decision_id: DecisionRequestId(uuid(row, "decision_id")?),
        intake_id: IssueIntakeId(uuid(row, "intake_id")?),
        token: row.get("token")?,
        posted_comment_id: row.get("posted_comment_id")?,
        reply_signal_id: row.get("reply_signal_id")?,
        reply_actor: row.get("reply_actor")?,
        posted_at: opt_ts(row, "posted_at")?,
        answered_at: opt_ts(row, "answered_at")?,
    })
}

const SELECT: &str = concat!("SELECT ", tracker_intake_columns!(), " FROM tracker_intake");
const SELECT_MIRROR: &str = concat!(
    "SELECT ",
    tracker_decision_mirror_columns!(),
    " FROM tracker_decision_mirror"
);

pub fn load(conn: &Connection, id: IssueIntakeId) -> Result<Option<TrackerIntake>> {
    one(
        conn,
        &format!("{SELECT} WHERE id = ?1"),
        &[&id.to_string()],
        tracker_intake,
    )
}

pub fn live_for_item(
    conn: &Connection,
    integration_id: &str,
    container_id: &str,
    external_id: &str,
) -> Result<Option<TrackerIntake>> {
    one(
        conn,
        &format!(
            "{SELECT} WHERE integration_id = ?1 AND container_id = ?2 AND external_id = ?3
               AND state NOT IN ('dismissed', 'closed', 'done')"
        ),
        &[&integration_id, &container_id, &external_id],
        tracker_intake,
    )
}

pub fn live_of_container(
    conn: &Connection,
    project_id: ProjectId,
    integration_id: &str,
    container_id: &str,
) -> Result<Vec<TrackerIntake>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE project_id = ?1 AND integration_id = ?2 AND container_id = ?3
           AND state NOT IN ('dismissed', 'closed', 'done')
         ORDER BY created_at, id"
    ))?;
    let mut rows = stmt.query([
        project_id.to_string(),
        integration_id.to_string(),
        container_id.to_string(),
    ])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(tracker_intake(row)?);
    }
    Ok(out)
}

pub fn live_all(conn: &Connection) -> Result<Vec<TrackerIntake>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE state NOT IN ('dismissed', 'closed', 'done')
           AND project_id IN (SELECT id FROM project WHERE removed_at IS NULL)
         ORDER BY created_at, id"
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(tracker_intake(row)?);
    }
    Ok(out)
}

pub fn of_project(conn: &Connection, project_id: ProjectId) -> Result<Vec<TrackerIntake>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE project_id = ?1 ORDER BY created_at DESC, id DESC"
    ))?;
    let mut rows = stmt.query([project_id.to_string()])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(tracker_intake(row)?);
    }
    Ok(out)
}

pub fn tracker_intakes(
    conn: &Connection,
    project_id: ProjectId,
    states: &[String],
    integration_id: Option<&str>,
    page: &Page,
) -> Result<Vec<(TrackerIntake, (i64, Uuid))>> {
    let mut sql = format!("{SELECT} WHERE project_id = ?1");
    let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(project_id.to_string())];
    if !states.is_empty() {
        binds.push(Box::new(
            serde_json::to_string(states).unwrap_or_else(|_| "[]".into()),
        ));
        sql.push_str(&format!(
            " AND state IN (SELECT value FROM json_each(?{}))",
            binds.len()
        ));
    }
    if let Some(integration_id) = integration_id {
        binds.push(Box::new(integration_id.to_string()));
        sql.push_str(&format!(" AND integration_id = ?{}", binds.len()));
    }
    if let Some((key, id)) = page.after {
        binds.push(Box::new(key));
        binds.push(Box::new(id.to_string()));
        let (k, i) = (binds.len() - 1, binds.len());
        sql.push_str(&format!(
            " AND (created_at < ?{k} OR (created_at = ?{k} AND id < ?{i}))"
        ));
    }
    binds.push(Box::new(i64::from(page.limit)));
    sql.push_str(&format!(
        " ORDER BY created_at DESC, id DESC LIMIT ?{}",
        binds.len()
    ));
    let mut stmt = conn.prepare(&sql)?;
    let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
    let mut q = stmt.query(refs.as_slice())?;
    let mut out = Vec::new();
    while let Some(row) = q.next()? {
        let found = tracker_intake(row)?;
        let key: (i64, Uuid) = (found.created_at.0, found.id.0);
        out.push((found, key));
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackerIntakeLinks {
    pub repo: Option<Repo>,
    pub spec: Option<Spec>,
    pub draft: Option<SpecDraftState>,
    pub decision_mirrors: Vec<TrackerDecisionMirror>,
}

pub fn tracker_intake_links(
    conn: &Connection,
    intake: &TrackerIntake,
) -> Result<TrackerIntakeLinks> {
    let repo = match intake.repo_id {
        Some(id) => load_repo(conn, id)?,
        None => None,
    };
    let spec = match intake.spec_id {
        Some(id) => load_spec(conn, id)?,
        None => None,
    };
    let draft = match intake.draft_id {
        Some(id) => one(
            conn,
            "SELECT state FROM spec_draft WHERE id = ?1",
            &[&id.to_string()],
            |row| vocab(row, "state"),
        )?,
        None => None,
    };
    let decision_mirrors = decision_mirrors_of(conn, intake.id)?;
    Ok(TrackerIntakeLinks {
        repo,
        spec,
        draft,
        decision_mirrors,
    })
}

pub fn decision_mirrors_of(
    conn: &Connection,
    intake_id: IssueIntakeId,
) -> Result<Vec<TrackerDecisionMirror>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT_MIRROR} WHERE intake_id = ?1 ORDER BY posted_at, decision_id"
    ))?;
    let mut rows = stmt.query([intake_id.to_string()])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(mirror(row)?);
    }
    Ok(out)
}

pub fn of_spec(conn: &Connection, spec_id: SpecId) -> Result<Option<TrackerIntake>> {
    one(
        conn,
        &format!("{SELECT} WHERE spec_id = ?1 ORDER BY created_at DESC, id DESC LIMIT 1"),
        &[&spec_id.to_string()],
        tracker_intake,
    )
}

pub fn of_draft(conn: &Connection, draft_id: SpecDraftId) -> Result<Option<TrackerIntake>> {
    one(
        conn,
        &format!("{SELECT} WHERE draft_id = ?1 ORDER BY created_at DESC, id DESC LIMIT 1"),
        &[&draft_id.to_string()],
        tracker_intake,
    )
}

pub fn open_count(conn: &Connection, project_id: ProjectId) -> Result<u32> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM tracker_intake WHERE project_id = ?1
           AND state IN ('accepted', 'drafting', 'awaiting_decision', 'awaiting_approval', 'failed')",
        [project_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

pub fn load_decision_mirror(
    conn: &Connection,
    decision_id: DecisionRequestId,
) -> Result<Option<TrackerDecisionMirror>> {
    one(
        conn,
        &format!("{SELECT_MIRROR} WHERE decision_id = ?1"),
        &[&decision_id.to_string()],
        mirror,
    )
}

pub fn open_decision_mirrors(
    conn: &Connection,
    intake_id: IssueIntakeId,
) -> Result<Vec<TrackerDecisionMirror>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT_MIRROR} WHERE intake_id = ?1 AND answered_at IS NULL ORDER BY posted_at, decision_id"
    ))?;
    let mut rows = stmt.query([intake_id.to_string()])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(mirror(row)?);
    }
    Ok(out)
}

pub fn live_intakes_with_open_mirrors(
    conn: &Connection,
    project_id: ProjectId,
    integration_id: &str,
    container_id: &str,
) -> Result<Vec<TrackerIntake>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT DISTINCT {} FROM tracker_intake ti
           JOIN tracker_decision_mirror m ON m.intake_id = ti.id
          WHERE ti.project_id = ?1
            AND ti.integration_id = ?2
            AND ti.container_id = ?3
            AND ti.state NOT IN ('dismissed', 'closed', 'done')
            AND m.answered_at IS NULL
          ORDER BY ti.created_at, ti.id",
        tracker_intake_columns!("ti.")
    ))?;
    let mut rows = stmt.query([
        project_id.to_string(),
        integration_id.to_string(),
        container_id.to_string(),
    ])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(tracker_intake(row)?);
    }
    Ok(out)
}

pub fn comment_posted(conn: &Connection, intake_id: IssueIntakeId, event: &str) -> Result<bool> {
    let found: i64 = conn.query_row(
        "SELECT count(*) FROM event
          WHERE kind IN ('intake.tracker.comment_posted', 'intake.issue.comment_posted')
            AND stream_id = ?1 AND json_extract(payload, '$.event') = ?2",
        rusqlite::params![intake_id.to_string(), event],
        |r| r.get(0),
    )?;
    Ok(found > 0)
}

pub fn link_attached(conn: &Connection, intake_id: IssueIntakeId, url: &str) -> Result<bool> {
    let found: i64 = conn.query_row(
        "SELECT count(*) FROM event
          WHERE kind = 'intake.tracker.link_attached'
            AND stream_id = ?1 AND json_extract(payload, '$.url') = ?2",
        rusqlite::params![intake_id.to_string(), url],
        |r| r.get(0),
    )?;
    Ok(found > 0)
}

pub fn item_closed(conn: &Connection, intake_id: IssueIntakeId) -> Result<bool> {
    let found: i64 = conn.query_row(
        "SELECT count(*) FROM event
          WHERE kind IN ('intake.tracker.item_closed', 'intake.issue.issue_closed')
            AND stream_id = ?1",
        rusqlite::params![intake_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(found > 0)
}

pub fn signal_cursor(
    conn: &Connection,
    integration_id: &str,
    container_id: &str,
    external_id: &str,
) -> Result<Option<crate::write::TrackerSignalCursorRow>> {
    one(
        conn,
        "SELECT external_id, updated_at, through, seen_ids FROM tracker_signal_cursor
          WHERE integration_id = ?1 AND container_id = ?2 AND external_id = ?3",
        &[&integration_id, &container_id, &external_id],
        |row| {
            Ok(crate::write::TrackerSignalCursorRow {
                integration_id: integration_id.to_string(),
                container_id: container_id.to_string(),
                external_id: row.get("external_id")?,
                updated_at: ts(row, "updated_at")?,
                through: ts(row, "through")?,
                seen_ids: crate::codec::json(row, "seen_ids")?,
            })
        },
    )
}

pub fn scan_cursor(
    conn: &Connection,
    project_id: ProjectId,
    integration_id: &str,
    container_id: &str,
) -> Result<Option<Timestamp>> {
    crate::issue_intake::tracker_scan_cursor(conn, project_id, integration_id, container_id)
}
