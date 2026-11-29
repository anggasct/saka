use std::collections::BTreeMap;

use rusqlite::{Connection, Row, ToSql, Transaction, params};
use saka_core::ids::{InboxItemId, ProjectId, SpecId, UserId, WorkItemId};
use saka_core::inbox::{InboxAction, InboxDraft, Scope};
use saka_core::time::Timestamp;
use saka_core::vocab::{InboxKind, InboxState, InboxSubject};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::codec::{json, opt_uuid, uuid, value_json, vocab};
use crate::error::Result;
use crate::list::{Key, Page};
use crate::read::{opt_ts, ts};

#[derive(Debug, Clone, PartialEq)]
pub struct InboxSync {
    pub scope: Scope,
    pub desired: Vec<InboxDraft>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenedItem {
    pub id: InboxItemId,
    pub project_id: ProjectId,
    pub kind: InboxKind,
    pub subject: InboxSubject,
    pub source_id: String,
    pub work_item_id: Option<WorkItemId>,
    pub task_key: Option<String>,
    pub spec_id: Option<SpecId>,
    pub spec_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboxDismissal {
    pub id: InboxItemId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboxAssignment {
    pub id: InboxItemId,
    pub assignee_user_id: Option<UserId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InboxItem {
    pub id: InboxItemId,
    pub project_id: ProjectId,
    pub project_name: String,
    pub kind: InboxKind,
    pub subject: InboxSubject,
    pub source_id: String,
    pub state: InboxState,
    pub work_item_id: Option<WorkItemId>,
    pub spec_id: Option<SpecId>,
    pub task_key: Option<String>,
    pub stage: Option<String>,
    pub spec_slug: Option<String>,
    pub spec_title: Option<String>,
    pub spec_path: Option<String>,
    pub draft_path: Option<String>,
    pub params: Value,
    pub action: InboxAction,
    pub assignee_user_id: Option<UserId>,
    pub opened_at: Timestamp,
    pub closed_at: Option<Timestamp>,
}

impl InboxItem {
    pub fn dismissible(&self) -> bool {
        saka_core::inbox::dismissible(self.kind, self.subject)
    }
}

#[derive(Debug, Clone, Default)]
pub struct InboxFilter {
    pub project: Option<ProjectId>,
    pub kind: Option<InboxKind>,
    pub closed: bool,
    pub assignee: Option<UserId>,
    pub allowed_projects: Option<Vec<ProjectId>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxSummary {
    pub open: i64,
    pub by_kind: BTreeMap<InboxKind, i64>,
    pub running: i64,
    pub merged_today: i64,
}

const SELECT: &str = concat!("SELECT ", inbox_item_columns!("i."), ", p.name AS project_name, w.task_key, w.stage AS stage,
    s.slug AS spec_slug, s.title AS spec_title, s.path AS spec_path, d.path AS draft_path
  FROM inbox_item i
  JOIN project p ON p.id = i.project_id
  LEFT JOIN work_item w ON w.id = i.work_item_id
  LEFT JOIN spec s ON s.id = i.spec_id
  LEFT JOIN permission_request pr ON i.subject = 'permission' AND i.work_item_id IS NULL AND pr.id = i.source_id
  LEFT JOIN decision_request dr ON i.subject = 'decision' AND i.work_item_id IS NULL AND dr.id = i.source_id
  LEFT JOIN spec_draft d ON d.id = COALESCE(pr.spec_draft_id, json_extract(dr.owner, '$.spec_draft_id'))");

fn item_row(row: &Row<'_>) -> Result<InboxItem> {
    let action: Value = json(row, "action")?;
    Ok(InboxItem {
        id: InboxItemId(uuid(row, "id")?),
        project_id: ProjectId(uuid(row, "project_id")?),
        project_name: row.get("project_name")?,
        kind: vocab(row, "kind")?,
        subject: vocab(row, "subject")?,
        source_id: row.get("source_id")?,
        state: vocab(row, "state")?,
        work_item_id: opt_uuid(row, "work_item_id")?.map(WorkItemId),
        spec_id: opt_uuid(row, "spec_id")?.map(SpecId),
        task_key: row.get("task_key")?,
        stage: row.get("stage")?,
        spec_slug: row.get("spec_slug")?,
        spec_title: row.get("spec_title")?,
        spec_path: row.get("spec_path")?,
        draft_path: row.get("draft_path")?,
        params: json(row, "params")?,
        action: InboxAction {
            kind: serde_json::from_value(action.get("kind").cloned().unwrap_or(Value::Null))?,
            params: action.get("params").cloned().unwrap_or(Value::Null),
        },
        assignee_user_id: opt_uuid(row, "assignee_user_id")?.map(UserId),
        opened_at: ts(row, "opened_at")?,
        closed_at: opt_ts(row, "closed_at")?,
    })
}

pub fn load(conn: &Connection, id: InboxItemId) -> Result<Option<InboxItem>> {
    let mut stmt = conn.prepare(&format!("{SELECT} WHERE i.id = ?1"))?;
    let mut rows = stmt.query([id.to_string()])?;
    match rows.next()? {
        Some(row) => Ok(Some(item_row(row)?)),
        None => Ok(None),
    }
}

pub fn list(conn: &Connection, filter: &InboxFilter, page: &Page) -> Result<Vec<(InboxItem, Key)>> {
    let mut clauses: Vec<String> = Vec::new();
    let mut binds: Vec<Box<dyn ToSql>> = Vec::new();
    if let Some(allowed) = &filter.allowed_projects {
        if allowed.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = allowed.iter().map(|p| p.0.to_string()).collect();
        let json = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into());
        binds.push(Box::new(json));
        clauses.push(format!(
            "i.project_id IN (SELECT value FROM json_each(?{}))",
            binds.len()
        ));
    }
    clauses.push(
        if filter.closed {
            "i.state IN ('resolved', 'dismissed')"
        } else {
            "i.state = 'open' AND p.removed_at IS NULL"
        }
        .to_string(),
    );
    if let Some(p) = filter.project {
        binds.push(Box::new(p.to_string()));
        clauses.push(format!("i.project_id = ?{}", binds.len()));
    }
    if let Some(k) = filter.kind {
        binds.push(Box::new(k.as_str().to_string()));
        clauses.push(format!("i.kind = ?{}", binds.len()));
    }
    if let Some(u) = filter.assignee {
        binds.push(Box::new(u.to_string()));
        clauses.push(format!("i.assignee_user_id = ?{}", binds.len()));
    }
    if let Some((key, id)) = page.after {
        binds.push(Box::new(key));
        let k = binds.len();
        binds.push(Box::new(id.to_string()));
        let i = binds.len();
        clauses.push(format!(
            "(i.opened_at < ?{k} OR (i.opened_at = ?{k} AND i.id < ?{i}))"
        ));
    }
    binds.push(Box::new(i64::from(page.limit)));
    let limit = binds.len();
    let sql = format!(
        "{SELECT} WHERE {} ORDER BY i.opened_at DESC, i.id DESC LIMIT ?{limit}",
        clauses.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let refs: Vec<&dyn ToSql> = binds.iter().map(|b| b.as_ref()).collect();
    let mut rows = stmt.query(refs.as_slice())?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let item = item_row(row)?;
        let key = (item.opened_at.0, item.id.0);
        out.push((item, key));
    }
    Ok(out)
}

pub fn summary(conn: &Connection, day_start: Timestamp) -> Result<InboxSummary> {
    summary_scoped(conn, day_start, None)
}

pub fn summary_scoped(
    conn: &Connection,
    day_start: Timestamp,
    allowed_projects: Option<&[ProjectId]>,
) -> Result<InboxSummary> {
    let mut by_kind: BTreeMap<InboxKind, i64> = InboxKind::ALL.iter().map(|k| (*k, 0)).collect();
    let scope_json = match allowed_projects {
        Some([]) => {
            return Ok(InboxSummary {
                open: 0,
                by_kind,
                running: 0,
                merged_today: 0,
            });
        }
        Some(list) => {
            let ids: Vec<String> = list.iter().map(|p| p.0.to_string()).collect();
            Some(serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into()))
        }
        None => None,
    };
    let mut open = 0;
    if let Some(scope) = &scope_json {
        let mut stmt = conn.prepare(
            "SELECT i.kind, COUNT(*)
             FROM inbox_item i
             JOIN project p ON p.id = i.project_id
             WHERE i.state = 'open' AND p.removed_at IS NULL
               AND i.project_id IN (SELECT value FROM json_each(?1))
             GROUP BY i.kind",
        )?;
        let mut rows = stmt.query([scope])?;
        while let Some(row) = rows.next()? {
            let kind: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            open += count;
            if let Ok(kind) = kind.parse::<InboxKind>() {
                by_kind.insert(kind, count);
            }
        }
    } else {
        let mut stmt = conn.prepare(
            "SELECT i.kind, COUNT(*)
             FROM inbox_item i
             JOIN project p ON p.id = i.project_id
             WHERE i.state = 'open' AND p.removed_at IS NULL
             GROUP BY i.kind",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let kind: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            open += count;
            if let Ok(kind) = kind.parse::<InboxKind>() {
                by_kind.insert(kind, count);
            }
        }
    }
    let running = match &scope_json {
        Some(scope) => conn.query_row(
            "SELECT COUNT(*) FROM work_item w
             JOIN project p ON p.id = w.project_id
             WHERE w.state = 'in_stage' AND p.removed_at IS NULL
               AND w.project_id IN (SELECT value FROM json_each(?1))",
            [scope],
            |r| r.get(0),
        )?,
        None => conn.query_row(
            "SELECT COUNT(*) FROM work_item w
             JOIN project p ON p.id = w.project_id
             WHERE w.state = 'in_stage' AND p.removed_at IS NULL",
            [],
            |r| r.get(0),
        )?,
    };
    let merged_today = match &scope_json {
        Some(scope) => conn.query_row(
            "SELECT COUNT(*) FROM change_request
             WHERE role = 'code' AND state = 'merged' AND merged_at >= ?1
               AND project_id IN (SELECT value FROM json_each(?2))",
            params![day_start.0, scope],
            |r| r.get(0),
        )?,
        None => conn.query_row(
            "SELECT COUNT(*) FROM change_request WHERE role = 'code' AND state = 'merged' AND merged_at >= ?1",
            [day_start.0],
            |r| r.get(0),
        )?,
    };
    Ok(InboxSummary {
        open,
        by_kind,
        running,
        merged_today,
    })
}

pub fn open_of_project(conn: &Connection, project: ProjectId) -> Result<Vec<InboxItem>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE i.project_id = ?1 AND i.state = 'open' ORDER BY i.opened_at, i.id"
    ))?;
    let mut rows = stmt.query([project.0.to_string()])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(item_row(row)?);
    }
    Ok(out)
}

pub(crate) fn dismiss(tx: &Transaction<'_>, d: &InboxDismissal, now: Timestamp) -> Result<()> {
    tx.execute(
        "UPDATE inbox_item SET state = 'dismissed', closed_at = ?2 WHERE id = ?1 AND state = 'open'",
        params![d.id.to_string(), now.0],
    )?;
    Ok(())
}

pub(crate) fn assign(tx: &Transaction<'_>, a: &InboxAssignment) -> Result<()> {
    tx.execute(
        "UPDATE inbox_item SET assignee_user_id = ?2 WHERE id = ?1 AND state = 'open'",
        params![a.id.to_string(), a.assignee_user_id.map(|u| u.to_string())],
    )?;
    Ok(())
}

struct Live {
    id: String,
    subject: String,
    source_id: String,
    params: String,
    action: String,
    state: String,
}

fn live_items(tx: &Transaction<'_>, scope: Scope) -> Result<Vec<Live>> {
    let (clause, bind) = match scope {
        Scope::WorkItem(id) => ("work_item_id = ?1", id.to_string()),
        Scope::Spec(id) => ("subject = 'spec' AND spec_id = ?1", id.to_string()),
        Scope::Intake(id) => ("subject = 'intake' AND source_id = ?1", id.to_string()),
        Scope::Deployment(id) => ("subject = 'deployment' AND source_id = ?1", id.to_string()),
        Scope::Incident(id) => ("subject = 'incident' AND source_id = ?1", id.to_string()),
        Scope::Draft(id) => (
            "work_item_id IS NULL AND (
               (subject = 'permission'
                AND source_id IN (SELECT id FROM permission_request WHERE spec_draft_id = ?1))
               OR (subject = 'decision'
                AND source_id IN (SELECT id FROM decision_request
                                  WHERE json_extract(owner, '$.spec_draft_id') = ?1)))",
            id.to_string(),
        ),
    };
    let mut stmt = tx.prepare(&format!(
        "SELECT id, subject, source_id, params, action, state FROM inbox_item
         WHERE state IN ('open', 'answered') AND {clause}"
    ))?;
    let rows = stmt.query_map([bind], |r| {
        Ok(Live {
            id: r.get(0)?,
            subject: r.get(1)?,
            source_id: r.get(2)?,
            params: r.get(3)?,
            action: r.get(4)?,
            state: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn action_json(a: &InboxAction) -> Value {
    serde_json::json!({ "kind": a.kind, "params": a.params })
}

fn names(tx: &Transaction<'_>, d: &InboxDraft) -> Result<(Option<String>, Option<String>)> {
    let task_key = match d.work_item_id {
        Some(id) => tx
            .query_row(
                "SELECT task_key FROM work_item WHERE id = ?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .ok(),
        None => None,
    };
    let spec_path = match d.spec_id {
        Some(id) => tx
            .query_row(
                "SELECT path FROM spec WHERE id = ?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .ok(),
        None => None,
    };
    Ok((task_key, spec_path))
}

fn item_id(subject: &str, source_id: &str, opened_at: Timestamp, ordinal: i64) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"inbox_item\0");
    hash.update(subject.as_bytes());
    hash.update(b"\0");
    hash.update(source_id.as_bytes());
    hash.update(b"\0");
    hash.update(opened_at.0.to_be_bytes());
    hash.update(ordinal.to_be_bytes());
    let digest = hash.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

pub(crate) fn sync(
    tx: &Transaction<'_>,
    s: &InboxSync,
    now: Timestamp,
    opened: &mut Vec<OpenedItem>,
) -> Result<()> {
    let live = live_items(tx, s.scope)?;
    for item in &live {
        let wanted = s
            .desired
            .iter()
            .find(|d| d.subject.as_str() == item.subject && d.source_id == item.source_id);
        match wanted {
            None => {
                tx.execute(
                    "UPDATE inbox_item SET state = 'resolved', closed_at = ?2 WHERE id = ?1",
                    params![item.id, now.0],
                )?;
            }
            Some(d) => {
                let params_json = value_json(&d.params)?;
                let action = value_json(&action_json(&d.action))?;
                if params_json != item.params || action != item.action {
                    tx.execute(
                        "UPDATE inbox_item SET params = ?2, action = ?3 WHERE id = ?1",
                        params![item.id, params_json, action],
                    )?;
                }
                if d.state.as_str() != item.state {
                    tx.execute(
                        "UPDATE inbox_item SET state = ?2,
                           answered_at = CASE WHEN ?2 = 'answered' THEN ?3 ELSE answered_at END
                         WHERE id = ?1",
                        params![item.id, d.state.as_str(), now.0],
                    )?;
                }
            }
        }
    }
    for d in &s.desired {
        if live
            .iter()
            .any(|l| l.subject == d.subject.as_str() && l.source_id == d.source_id)
        {
            continue;
        }
        let (dismissed, prior): (i64, i64) = tx.query_row(
            "SELECT COUNT(*) FILTER (WHERE state = 'dismissed'), COUNT(*) FROM inbox_item
             WHERE subject = ?1 AND source_id = ?2",
            params![d.subject.as_str(), d.source_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if dismissed > 0 {
            continue;
        }
        let id = item_id(d.subject.as_str(), &d.source_id, now, prior);
        tx.execute(
            "INSERT INTO inbox_item (id, project_id, kind, subject, source_id, work_item_id, spec_id, state,
               params, action, opened_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?11, ?8, ?9, ?10)",
            params![
                id.to_string(),
                d.project_id.to_string(),
                d.kind.as_str(),
                d.subject.as_str(),
                d.source_id,
                d.work_item_id.map(|x| x.to_string()),
                d.spec_id.map(|x| x.to_string()),
                value_json(&d.params)?,
                value_json(&action_json(&d.action))?,
                now.0,
                d.state.as_str(),
            ],
        )?;
        let (task_key, spec_path) = names(tx, d)?;
        opened.push(OpenedItem {
            id: InboxItemId(id),
            project_id: d.project_id,
            kind: d.kind,
            subject: d.subject,
            source_id: d.source_id.clone(),
            work_item_id: d.work_item_id,
            task_key,
            spec_id: d.spec_id,
            spec_path,
        });
    }
    Ok(())
}

pub fn open_deployment_items(
    conn: &Connection,
    project: ProjectId,
    environment: &str,
) -> Result<Vec<saka_core::ids::DeploymentId>> {
    let mut stmt = conn.prepare(
        "SELECT source_id FROM inbox_item
         WHERE subject = 'deployment' AND state IN ('open','answered') AND project_id = ?1
           AND json_extract(params, '$.environment') = ?2",
    )?;
    let ids = stmt.query_map(params![project.to_string(), environment], |r| {
        r.get::<_, String>(0)
    })?;
    let mut out = Vec::new();
    for id in ids {
        if let Ok(parsed) = Uuid::parse_str(&id?) {
            out.push(saka_core::ids::DeploymentId(parsed));
        }
    }
    Ok(out)
}
