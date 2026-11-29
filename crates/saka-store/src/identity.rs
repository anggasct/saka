use rusqlite::types::Value;
use rusqlite::{Connection, Row, Transaction, params, params_from_iter};
use saka_core::identity::{
    Credential, Device, InvitePayload, MAX_FAILED_ATTEMPTS, Pairing, ProjectMember,
    TOUCH_INTERVAL_MS, User,
};
use saka_core::ids::{CredentialId, DeviceId, LoginSessionId, PairingId, ProjectId, UserId};
use saka_core::time::Timestamp;
use saka_core::vocab::{InstanceRole, PairingPurpose, ProjectRole};

use crate::codec::{opt_json, opt_uuid, to_json, uuid, vocab};
use crate::error::Result;
use crate::read::{one, opt_ts, ts};

const PAIRING_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;
const SESSION_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDevice {
    pub device: Device,
    pub token_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAuth {
    pub device: Device,
    pub instance_role: InstanceRole,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCredential {
    pub credential: Credential,
    pub passkey: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialLogin {
    pub id: CredentialId,
    pub at: Timestamp,
    pub passkey: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSession {
    pub id: LoginSessionId,
    pub credential_id: CredentialId,
    pub token_sha256: String,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionHit {
    pub id: LoginSessionId,
    pub credential_id: CredentialId,
    pub user_id: UserId,
    pub instance_role: InstanceRole,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPairing {
    pub pairing: Pairing,
    pub code_sha256: String,
}

const DEVICE_COLUMNS: &str = "id, user_id, name, kind, created_at, last_used_at, revoked_at";
const CREDENTIAL_COLUMNS: &str = "id, user_id, name, created_at, last_used_at, revoked_at";

fn user_row(row: &Row<'_>) -> Result<User> {
    Ok(User {
        id: UserId(uuid(row, "id")?),
        handle: row.get("handle")?,
        display_name: row.get("display_name")?,
        instance_role: vocab(row, "instance_role")?,
        disabled_at: opt_ts(row, "disabled_at")?,
        created_at: ts(row, "created_at")?,
        updated_at: ts(row, "updated_at")?,
    })
}

fn member_row(row: &Row<'_>) -> Result<ProjectMember> {
    Ok(ProjectMember {
        project_id: ProjectId(uuid(row, "project_id")?),
        user_id: UserId(uuid(row, "user_id")?),
        role: vocab(row, "role")?,
        added_by: row.get("added_by")?,
        created_at: ts(row, "created_at")?,
        updated_at: ts(row, "updated_at")?,
    })
}

fn device_row(row: &Row<'_>) -> Result<Device> {
    Ok(Device {
        id: DeviceId(uuid(row, "id")?),
        user_id: UserId(uuid(row, "user_id")?),
        name: row.get("name")?,
        kind: vocab(row, "kind")?,
        created_at: ts(row, "created_at")?,
        last_used_at: opt_ts(row, "last_used_at")?,
        revoked_at: opt_ts(row, "revoked_at")?,
    })
}

pub fn first_owner_id(conn: &Connection) -> Result<Option<UserId>> {
    one(
        conn,
        "SELECT id FROM user
         WHERE instance_role = 'owner' AND disabled_at IS NULL
         ORDER BY created_at ASC, id ASC LIMIT 1",
        &[],
        |row| Ok(UserId(uuid(row, "id")?)),
    )
}

pub fn user(conn: &Connection, id: UserId) -> Result<Option<User>> {
    one(
        conn,
        concat!("SELECT ", user_columns!(), " FROM user WHERE id = ?1"),
        &[&id.to_string()],
        user_row,
    )
}

pub fn user_by_handle(conn: &Connection, handle: &str) -> Result<Option<User>> {
    one(
        conn,
        concat!("SELECT ", user_columns!(), " FROM user WHERE handle = ?1"),
        &[&handle],
        user_row,
    )
}

pub fn users(conn: &Connection) -> Result<Vec<User>> {
    let mut stmt = conn.prepare(concat!(
        "SELECT ",
        user_columns!(),
        " FROM user ORDER BY created_at ASC, id ASC"
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(user_row(row)?);
    }
    Ok(out)
}

pub fn teammates(conn: &Connection, user_id: UserId) -> Result<Vec<User>> {
    let mut stmt = conn.prepare(concat!(
        "SELECT ",
        user_columns!(),
        " FROM user
         WHERE id = ?1
            OR id IN (
              SELECT pm2.user_id
              FROM project_member pm1
              JOIN project_member pm2 ON pm1.project_id = pm2.project_id
              WHERE pm1.user_id = ?1
            )
         ORDER BY created_at ASC, id ASC"
    ))?;
    let mut rows = stmt.query([user_id.to_string()])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(user_row(row)?);
    }
    Ok(out)
}

pub fn active_owner_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM user WHERE instance_role = 'owner' AND disabled_at IS NULL",
        [],
        |row| row.get(0),
    )?)
}

pub fn user_handle_taken(conn: &Connection, handle: &str, now: Timestamp) -> Result<bool> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM user WHERE handle = ?1
           UNION ALL
           SELECT 1 FROM pairing_code
           WHERE purpose = 'invite'
             AND used_at IS NULL
             AND expires_at > ?2
             AND failed < ?3
             AND json_extract(invite_payload, '$.handle') = ?1
         )",
        params![handle, now.0, MAX_FAILED_ATTEMPTS],
        |row| row.get(0),
    )?;
    Ok(exists != 0)
}

pub(crate) fn insert_user(tx: &Transaction<'_>, u: &User) -> Result<()> {
    tx.execute(
        "INSERT INTO user (id, handle, display_name, instance_role, disabled_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            u.id.to_string(),
            u.handle,
            u.display_name,
            u.instance_role.as_str(),
            u.disabled_at.map(|t| t.0),
            u.created_at.0,
            u.updated_at.0,
        ],
    )?;
    Ok(())
}

pub(crate) fn update_user(tx: &Transaction<'_>, u: &User) -> Result<()> {
    tx.execute(
        "UPDATE user SET display_name = ?2, instance_role = ?3, updated_at = ?4 WHERE id = ?1",
        params![
            u.id.to_string(),
            u.display_name,
            u.instance_role.as_str(),
            u.updated_at.0,
        ],
    )?;
    Ok(())
}

pub(crate) fn disable_user(tx: &Transaction<'_>, id: UserId, at: Timestamp) -> Result<()> {
    let uid = id.to_string();
    tx.execute(
        "UPDATE user SET disabled_at = ?2, updated_at = ?2 WHERE id = ?1 AND disabled_at IS NULL",
        params![uid, at.0],
    )?;
    tx.execute(
        "UPDATE login_session SET revoked_at = ?2
         WHERE revoked_at IS NULL
           AND credential_id IN (SELECT id FROM credential WHERE user_id = ?1)",
        params![uid, at.0],
    )?;
    tx.execute(
        "UPDATE device SET revoked_at = ?2 WHERE user_id = ?1 AND revoked_at IS NULL",
        params![uid, at.0],
    )?;
    tx.execute(
        "UPDATE pairing_code SET used_at = ?2 WHERE target_user_id = ?1 AND used_at IS NULL",
        params![uid, at.0],
    )?;
    Ok(())
}

pub(crate) fn enable_user(tx: &Transaction<'_>, id: UserId, at: Timestamp) -> Result<()> {
    tx.execute(
        "UPDATE user SET disabled_at = NULL, updated_at = ?2 WHERE id = ?1 AND disabled_at IS NOT NULL",
        params![id.to_string(), at.0],
    )?;
    Ok(())
}

pub fn project_role(
    conn: &Connection,
    project_id: ProjectId,
    user_id: UserId,
) -> Result<Option<ProjectRole>> {
    one(
        conn,
        "SELECT role FROM project_member WHERE project_id = ?1 AND user_id = ?2",
        &[&project_id.to_string(), &user_id.to_string()],
        |row| vocab(row, "role"),
    )
}

pub fn project_members(conn: &Connection, project_id: ProjectId) -> Result<Vec<ProjectMember>> {
    let mut stmt = conn.prepare(concat!(
        "SELECT ",
        project_member_columns!(),
        " FROM project_member WHERE project_id = ?1 ORDER BY created_at ASC, user_id ASC"
    ))?;
    let mut rows = stmt.query([project_id.to_string()])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(member_row(row)?);
    }
    Ok(out)
}

pub fn user_memberships(conn: &Connection, user_id: UserId) -> Result<Vec<ProjectMember>> {
    let mut stmt = conn.prepare(concat!(
        "SELECT ",
        project_member_columns!(),
        " FROM project_member WHERE user_id = ?1 ORDER BY created_at ASC, project_id ASC"
    ))?;
    let mut rows = stmt.query([user_id.to_string()])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(member_row(row)?);
    }
    Ok(out)
}

pub(crate) fn upsert_project_member(tx: &Transaction<'_>, m: &ProjectMember) -> Result<()> {
    tx.execute(
        "INSERT INTO project_member (project_id, user_id, role, added_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (project_id, user_id) DO UPDATE SET
           role = excluded.role,
           added_by = excluded.added_by,
           updated_at = excluded.updated_at",
        params![
            m.project_id.to_string(),
            m.user_id.to_string(),
            m.role.as_str(),
            m.added_by,
            m.created_at.0,
            m.updated_at.0,
        ],
    )?;
    Ok(())
}

pub(crate) fn remove_project_member(
    tx: &Transaction<'_>,
    project_id: ProjectId,
    user_id: UserId,
) -> Result<()> {
    tx.execute(
        "DELETE FROM project_member WHERE project_id = ?1 AND user_id = ?2",
        params![project_id.to_string(), user_id.to_string()],
    )?;
    Ok(())
}

pub(crate) fn insert_device(tx: &Transaction<'_>, d: &NewDevice) -> Result<()> {
    tx.execute(
        "INSERT INTO device (id, user_id, name, kind, token_sha256, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            d.device.id.to_string(),
            d.device.user_id.to_string(),
            d.device.name,
            d.device.kind.as_str(),
            d.token_sha256,
            d.device.created_at.0,
        ],
    )?;
    Ok(())
}

pub(crate) fn revoke_device(tx: &Transaction<'_>, id: DeviceId, at: Timestamp) -> Result<()> {
    tx.execute(
        "UPDATE device SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL AND kind = 'client'",
        params![id.to_string(), at.0],
    )?;
    Ok(())
}

pub(crate) fn insert_pairing(tx: &Transaction<'_>, p: &NewPairing, now: Timestamp) -> Result<()> {
    tx.execute(
        "DELETE FROM pairing_code WHERE expires_at < ?1",
        [now.0 - PAIRING_RETENTION_MS],
    )?;
    let invite_payload = p.pairing.invite_payload.as_ref().map(to_json).transpose()?;
    tx.execute(
        "INSERT INTO pairing_code (id, purpose, code_sha256, target_user_id, invite_payload, created_by, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            p.pairing.id.to_string(),
            p.pairing.purpose.as_str(),
            p.code_sha256,
            p.pairing.target_user_id.map(|id| id.to_string()),
            invite_payload,
            p.pairing.created_by,
            p.pairing.created_at.0,
            p.pairing.expires_at.0,
        ],
    )?;
    Ok(())
}

pub fn device_auth_by_token(conn: &Connection, token_sha256: &str) -> Result<Option<DeviceAuth>> {
    one(
        conn,
        "SELECT d.id, d.user_id, d.name, d.kind, d.created_at, d.last_used_at, d.revoked_at,
                u.instance_role AS instance_role
         FROM device d
         JOIN user u ON u.id = d.user_id
         WHERE d.token_sha256 = ?1 AND d.revoked_at IS NULL AND u.disabled_at IS NULL",
        &[&token_sha256],
        |row| {
            Ok(DeviceAuth {
                device: device_row(row)?,
                instance_role: vocab(row, "instance_role")?,
            })
        },
    )
}

pub fn device_by_token(conn: &Connection, token_sha256: &str) -> Result<Option<Device>> {
    Ok(device_auth_by_token(conn, token_sha256)?.map(|a| a.device))
}

pub fn device(conn: &Connection, id: DeviceId) -> Result<Option<Device>> {
    one(
        conn,
        &format!("SELECT {DEVICE_COLUMNS} FROM device WHERE id = ?1"),
        &[&id.to_string()],
        device_row,
    )
}

pub fn local_cli_device(conn: &Connection) -> Result<Option<Device>> {
    one(
        conn,
        &format!("SELECT {DEVICE_COLUMNS} FROM device WHERE kind = 'local_cli'"),
        &[],
        device_row,
    )
}

pub fn active_devices(conn: &Connection) -> Result<Vec<Device>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {DEVICE_COLUMNS} FROM device WHERE revoked_at IS NULL ORDER BY created_at, id"
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(device_row(row)?);
    }
    Ok(out)
}

pub fn active_devices_for_user(conn: &Connection, user_id: UserId) -> Result<Vec<Device>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {DEVICE_COLUMNS} FROM device
         WHERE revoked_at IS NULL AND user_id = ?1
         ORDER BY created_at, id"
    ))?;
    let mut rows = stmt.query([user_id.to_string()])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(device_row(row)?);
    }
    Ok(out)
}

pub fn touch_device(tx: &Transaction<'_>, id: DeviceId, now: Timestamp) -> Result<()> {
    tx.execute(
        "UPDATE device SET last_used_at = ?2
         WHERE id = ?1 AND (last_used_at IS NULL OR last_used_at <= ?2 - ?3)",
        params![id.to_string(), now.0, TOUCH_INTERVAL_MS],
    )?;
    Ok(())
}

pub fn reissue_local_cli(
    tx: &Transaction<'_>,
    user_id: UserId,
    token_sha256: &str,
    now: Timestamp,
) -> Result<Option<DeviceId>> {
    let mut stmt = tx.prepare(
        "UPDATE device
         SET user_id = ?1, token_sha256 = ?2, created_at = ?3, last_used_at = NULL, revoked_at = NULL
         WHERE kind = 'local_cli' RETURNING id",
    )?;
    let mut rows = stmt.query(params![user_id.to_string(), token_sha256, now.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(DeviceId(uuid(row, "id")?))),
        None => Ok(None),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedPairing {
    pub id: PairingId,
    pub purpose: PairingPurpose,
    pub target_user_id: Option<UserId>,
    pub invite_payload: Option<InvitePayload>,
    pub created_by: String,
}

pub fn claim_pairing(
    tx: &Transaction<'_>,
    code_sha256: &str,
    purposes: &[PairingPurpose],
    now: Timestamp,
) -> Result<Option<ClaimedPairing>> {
    check_pairing(tx, code_sha256, purposes, now, true)
}

pub fn peek_pairing(
    tx: &Transaction<'_>,
    code_sha256: &str,
    purposes: &[PairingPurpose],
    now: Timestamp,
) -> Result<Option<ClaimedPairing>> {
    check_pairing(tx, code_sha256, purposes, now, false)
}

pub fn record_pairing_failure(tx: &Transaction<'_>, id: PairingId) -> Result<()> {
    tx.execute(
        "UPDATE pairing_code SET failed = failed + 1 WHERE id = ?1 AND used_at IS NULL",
        [id.to_string()],
    )?;
    Ok(())
}

pub fn consume_pairing(tx: &Transaction<'_>, id: PairingId, now: Timestamp) -> Result<()> {
    let changed = tx.execute(
        "UPDATE pairing_code SET used_at = ?2 WHERE id = ?1 AND used_at IS NULL AND expires_at > ?2",
        params![id.to_string(), now.0],
    )?;
    if changed == 0 {
        return Err(crate::StoreError::Corrupt(format!(
            "pairing code {id} is not available to consume"
        )));
    }
    Ok(())
}

fn check_pairing(
    tx: &Transaction<'_>,
    code_sha256: &str,
    purposes: &[PairingPurpose],
    now: Timestamp,
    consume: bool,
) -> Result<Option<ClaimedPairing>> {
    let purpose_marks = |first: usize, count: usize| {
        (first..first + count)
            .map(|n| format!("?{n}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let purpose_values = |list: &[PairingPurpose]| {
        list.iter()
            .map(|p| Value::Text(p.as_str().to_string()))
            .collect::<Vec<_>>()
    };
    let claim = if consume {
        format!(
            "UPDATE pairing_code SET used_at = ?1
             WHERE code_sha256 = ?2 AND used_at IS NULL AND expires_at > ?1 AND failed < ?3
               AND purpose IN ({})
             RETURNING id, purpose, target_user_id, invite_payload, created_by",
            purpose_marks(4, purposes.len())
        )
    } else {
        format!(
            "SELECT id, purpose, target_user_id, invite_payload, created_by FROM pairing_code
             WHERE code_sha256 = ?2 AND used_at IS NULL AND expires_at > ?1
               AND failed < ?3 AND purpose IN ({})",
            purpose_marks(4, purposes.len())
        )
    };
    let mut bound = vec![
        Value::Integer(now.0),
        Value::Text(code_sha256.to_string()),
        Value::Integer(MAX_FAILED_ATTEMPTS),
    ];
    bound.extend(purpose_values(purposes));
    let claimed = {
        let mut stmt = tx.prepare(&claim)?;
        let mut rows = stmt.query(params_from_iter(bound))?;
        match rows.next()? {
            Some(row) => Some(ClaimedPairing {
                id: PairingId(uuid(row, "id")?),
                purpose: vocab(row, "purpose")?,
                target_user_id: opt_uuid(row, "target_user_id")?.map(UserId),
                invite_payload: opt_json(row, "invite_payload")?,
                created_by: row.get("created_by")?,
            }),
            None => None,
        }
    };
    if claimed.is_none() {
        tx.execute(
            "UPDATE pairing_code SET failed = failed + 1
             WHERE code_sha256 = ?1 AND used_at IS NULL AND expires_at > ?2",
            params![code_sha256, now.0],
        )?;
        let non_invite: Vec<PairingPurpose> = purposes
            .iter()
            .copied()
            .filter(|p| *p != PairingPurpose::Invite)
            .collect();
        if !non_invite.is_empty() {
            let burn = format!(
                "UPDATE pairing_code SET failed = failed + 1
                 WHERE code_sha256 <> ?1 AND used_at IS NULL AND expires_at > ?2
                   AND purpose IN ({})",
                purpose_marks(3, non_invite.len())
            );
            let mut bound = vec![Value::Text(code_sha256.to_string()), Value::Integer(now.0)];
            bound.extend(purpose_values(&non_invite));
            tx.execute(&burn, params_from_iter(bound))?;
        }
    }
    Ok(claimed)
}

pub fn active_credentials(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*)
         FROM credential c
         JOIN user u ON u.id = c.user_id
         WHERE c.revoked_at IS NULL AND u.disabled_at IS NULL",
        [],
        |row| row.get(0),
    )?)
}

pub fn active_credentials_for_user(conn: &Connection, user_id: UserId) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*) FROM credential WHERE user_id = ?1 AND revoked_at IS NULL",
        [user_id.to_string()],
        |row| row.get(0),
    )?)
}

pub fn active_owner_credentials(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*)
         FROM credential c
         JOIN user u ON u.id = c.user_id
         WHERE c.revoked_at IS NULL AND u.instance_role = 'owner' AND u.disabled_at IS NULL",
        [],
        |row| row.get(0),
    )?)
}

pub fn active_credential_list(conn: &Connection) -> Result<Vec<Credential>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {CREDENTIAL_COLUMNS} FROM credential
         WHERE revoked_at IS NULL ORDER BY created_at, id"
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(credential_row(row)?);
    }
    Ok(out)
}

pub fn active_credential_list_for_user(
    conn: &Connection,
    user_id: UserId,
) -> Result<Vec<Credential>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {CREDENTIAL_COLUMNS} FROM credential
         WHERE revoked_at IS NULL AND user_id = ?1
         ORDER BY created_at, id"
    ))?;
    let mut rows = stmt.query([user_id.to_string()])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(credential_row(row)?);
    }
    Ok(out)
}

pub(crate) fn insert_credential(tx: &Transaction<'_>, c: &NewCredential) -> Result<()> {
    tx.execute(
        "INSERT INTO credential (id, user_id, name, passkey, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            c.credential.id.to_string(),
            c.credential.user_id.to_string(),
            c.credential.name,
            c.passkey,
            c.credential.created_at.0,
        ],
    )?;
    Ok(())
}

pub(crate) fn record_login(tx: &Transaction<'_>, l: &CredentialLogin) -> Result<()> {
    tx.execute(
        "UPDATE credential SET last_used_at = ?2, passkey = coalesce(?3, passkey)
         WHERE id = ?1 AND revoked_at IS NULL",
        params![l.id.to_string(), l.at.0, l.passkey],
    )?;
    Ok(())
}

pub(crate) fn revoke_credential(
    tx: &Transaction<'_>,
    id: CredentialId,
    at: Timestamp,
) -> Result<()> {
    tx.execute(
        "UPDATE credential SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
        params![id.to_string(), at.0],
    )?;
    tx.execute(
        "UPDATE login_session SET revoked_at = ?2 WHERE credential_id = ?1 AND revoked_at IS NULL",
        params![id.to_string(), at.0],
    )?;
    Ok(())
}

pub(crate) fn insert_session(tx: &Transaction<'_>, s: &NewSession, now: Timestamp) -> Result<()> {
    tx.execute(
        "DELETE FROM login_session WHERE expires_at < ?1",
        [now.0 - SESSION_RETENTION_MS],
    )?;
    tx.execute(
        "INSERT INTO login_session (id, credential_id, token_sha256, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            s.id.to_string(),
            s.credential_id.to_string(),
            s.token_sha256,
            s.created_at.0,
            s.expires_at.0,
        ],
    )?;
    Ok(())
}

pub(crate) fn revoke_session(
    tx: &Transaction<'_>,
    id: LoginSessionId,
    at: Timestamp,
) -> Result<()> {
    tx.execute(
        "UPDATE login_session SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
        params![id.to_string(), at.0],
    )?;
    Ok(())
}

pub fn session_by_token(
    conn: &Connection,
    token_sha256: &str,
    now: Timestamp,
) -> Result<Option<SessionHit>> {
    one(
        conn,
        "SELECT s.id AS id, s.credential_id AS credential_id,
                c.user_id AS user_id, u.instance_role AS instance_role
         FROM login_session s
         JOIN credential c ON c.id = s.credential_id
         JOIN user u ON u.id = c.user_id
         WHERE s.token_sha256 = ?1 AND s.revoked_at IS NULL AND s.expires_at > ?2
           AND c.revoked_at IS NULL AND u.disabled_at IS NULL",
        &[&token_sha256, &now.0],
        |row| {
            Ok(SessionHit {
                id: LoginSessionId(uuid(row, "id")?),
                credential_id: CredentialId(uuid(row, "credential_id")?),
                user_id: UserId(uuid(row, "user_id")?),
                instance_role: vocab(row, "instance_role")?,
            })
        },
    )
}

pub fn credential(conn: &Connection, id: CredentialId) -> Result<Option<Credential>> {
    one(
        conn,
        &format!("SELECT {CREDENTIAL_COLUMNS} FROM credential WHERE id = ?1"),
        &[&id.to_string()],
        credential_row,
    )
}

fn credential_row(row: &Row<'_>) -> Result<Credential> {
    Ok(Credential {
        id: CredentialId(uuid(row, "id")?),
        user_id: UserId(uuid(row, "user_id")?),
        name: row.get("name")?,
        created_at: ts(row, "created_at")?,
        last_used_at: opt_ts(row, "last_used_at")?,
        revoked_at: opt_ts(row, "revoked_at")?,
    })
}

pub fn active_passkeys(conn: &Connection) -> Result<Vec<(CredentialId, String)>> {
    let mut stmt = conn.prepare(
        "SELECT c.id, c.passkey
         FROM credential c
         JOIN user u ON u.id = c.user_id
         WHERE c.revoked_at IS NULL AND u.disabled_at IS NULL
         ORDER BY c.created_at, c.id",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push((CredentialId(uuid(row, "id")?), row.get("passkey")?));
    }
    Ok(out)
}

pub fn unrevoked_passkeys(conn: &Connection) -> Result<Vec<(CredentialId, String)>> {
    let mut stmt = conn.prepare(
        "SELECT id, passkey FROM credential WHERE revoked_at IS NULL ORDER BY created_at, id",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push((CredentialId(uuid(row, "id")?), row.get("passkey")?));
    }
    Ok(out)
}
