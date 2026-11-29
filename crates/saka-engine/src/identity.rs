use saka_core::event::Event;
pub use saka_core::identity::Principal;
use saka_core::identity::{
    Actor, Credential, DEVICE_TOKEN_PREFIX, Device, InvitePayload, Pairing, ProjectMember,
    SECRET_BYTES, SESSION_TOKEN_PREFIX, TOUCH_INTERVAL_MS, User, display_name_valid, handle_valid,
    name_valid, normalize_code, pairing_code, secret_token, token_shape_valid, user_owner_key,
};
use saka_core::ids::{CredentialId, DeviceId, LoginSessionId, PairingId, ProjectId, UserId};
use saka_core::rejection::Rejection;
use saka_core::secret::SecretText;
use saka_core::time::Timestamp;
use saka_core::vocab::{DeviceKind, InstanceRole, PairingPurpose, ProjectRole};
use saka_store::Batch;
use saka_store::identity::{
    self as rows, ClaimedPairing, CredentialLogin, NewCredential, NewDevice, NewPairing, NewSession,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::action::{Action, Produced};
use crate::{Cause, Engine, EngineError, Result};

const LOCAL_CLI_NAME: &str = "Local CLI";

#[derive(Debug, Clone)]
pub struct SessionIssued {
    pub session_id: LoginSessionId,
    pub token: SecretText,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone)]
pub struct Registered {
    pub credential: Credential,
    pub session: SessionIssued,
}

#[derive(Debug, Clone)]
pub struct PairingIssued {
    pub pairing: Pairing,
    pub code: SecretText,
}

#[derive(Debug, Clone)]
pub struct DeviceIssued {
    pub device: Device,
    pub token: SecretText,
}

pub fn digest(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Engine {
    fn random<const N: usize>(&self) -> Result<[u8; N]> {
        let mut bytes = [0u8; N];
        self.ports
            .entropy
            .fill(&mut bytes)
            .map_err(|e| EngineError::Internal(format!("entropy: {}", e.code)))?;
        Ok(bytes)
    }

    fn device_token(&self) -> Result<SecretText> {
        let entropy = self.random::<SECRET_BYTES>()?;
        Ok(SecretText::new(secret_token(DEVICE_TOKEN_PREFIX, &entropy)))
    }

    fn require_active_user(&self, user_id: UserId) -> Result<User> {
        let user = self
            .store
            .read(|c| rows::user(c, user_id))?
            .ok_or(EngineError::Rejected(Rejection::NotFound))?;
        if user.disabled_at.is_some() {
            return Err(EngineError::Rejected(Rejection::UserDisabled));
        }
        Ok(user)
    }

    pub fn next_user_id(&self) -> UserId {
        UserId(self.new_id())
    }

    pub fn first_owner_id(&self) -> Result<UserId> {
        self.store
            .read(rows::first_owner_id)?
            .ok_or_else(|| EngineError::Internal("no active owner user".into()))
    }

    pub fn user(&self, id: UserId) -> Result<Option<User>> {
        Ok(self.store.read(|c| rows::user(c, id))?)
    }

    pub fn users(&self) -> Result<Vec<User>> {
        Ok(self.store.read(rows::users)?)
    }

    pub fn teammates(&self, user_id: UserId) -> Result<Vec<User>> {
        Ok(self.store.read(|c| rows::teammates(c, user_id))?)
    }

    pub fn project_members(
        &self,
        project_id: ProjectId,
    ) -> Result<Option<Vec<(ProjectMember, User)>>> {
        self.store
            .read(|c| {
                if saka_store::read::load_project(c, project_id)?.is_none() {
                    return Ok(None);
                }
                let members = rows::project_members(c, project_id)?;
                let mut out = Vec::with_capacity(members.len());
                for member in members {
                    if let Some(user) = rows::user(c, member.user_id)? {
                        out.push((member, user));
                    }
                }
                Ok(Some(out))
            })
            .map_err(Into::into)
    }

    pub fn create_invite(
        &self,
        mut payload: InvitePayload,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<PairingIssued> {
        payload.handle = payload.handle.trim().to_ascii_lowercase();
        payload.display_name = payload.display_name.trim().to_string();
        if !handle_valid(&payload.handle) {
            return Err(EngineError::Invalid {
                field: "handle",
                code: "invalid".into(),
            });
        }
        if !display_name_valid(&payload.display_name) {
            return Err(EngineError::Invalid {
                field: "display_name",
                code: "invalid".into(),
            });
        }
        let mut seen = std::collections::HashSet::new();
        let mut deduped = Vec::with_capacity(payload.projects.len());
        for entry in payload.projects {
            if seen.insert(entry.project_id) {
                deduped.push(entry);
            }
        }
        payload.projects = deduped;

        let _guard = self.locked()?;
        let now = self.now();
        let (handle_taken, missing_project) = self.store.read(|c| {
            let taken = rows::user_handle_taken(c, &payload.handle, now)?;
            let mut missing = false;
            for entry in &payload.projects {
                match saka_store::read::load_project(c, entry.project_id)? {
                    Some(p) if !p.is_removed() => {}
                    _ => {
                        missing = true;
                        break;
                    }
                }
            }
            Ok((taken, missing))
        })?;
        if missing_project {
            return Err(EngineError::Invalid {
                field: "projects",
                code: "project_not_found".into(),
            });
        }
        if handle_taken {
            return Err(Rejection::UserHandleTaken.into());
        }
        let code = SecretText::new(pairing_code(&self.random()?));
        let pairing = Pairing {
            id: PairingId(self.new_id()),
            purpose: PairingPurpose::Invite,
            target_user_id: None,
            invite_payload: Some(payload),
            created_by: cause.actor.clone(),
            created_at: now,
            expires_at: Timestamp(now.0 + PairingPurpose::Invite.ttl_ms()),
        };
        let event = Event::PairingCreated {
            pairing_id: pairing.id,
            purpose: PairingPurpose::Invite,
            expires_at: pairing.expires_at,
            created_by: cause.actor.clone(),
        };
        let mut batch = Batch::new(now);
        self.push_event(&mut batch, &event, None, cause, now);
        if let Some(a) = action {
            let reply = (a.respond)(Produced::Pairing(&pairing));
            batch.action = Some(a.record(self, cause, None, Some(pairing.id.0), reply));
        }
        batch.new_pairings.push(NewPairing {
            pairing: pairing.clone(),
            code_sha256: digest(code.expose()),
        });
        self.commit(&batch)?;
        Ok(PairingIssued { pairing, code })
    }

    pub fn update_user(
        &self,
        id: UserId,
        display_name: Option<String>,
        instance_role: Option<InstanceRole>,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<User> {
        let display_name = match display_name {
            Some(raw) => {
                let trimmed = raw.trim().to_string();
                if !display_name_valid(&trimmed) {
                    return Err(EngineError::Invalid {
                        field: "display_name",
                        code: "invalid".into(),
                    });
                }
                Some(trimmed)
            }
            None => None,
        };
        let _guard = self.locked()?;
        let now = self.now();
        let mut user = self
            .store
            .read(|c| rows::user(c, id))?
            .ok_or(EngineError::Rejected(Rejection::NotFound))?;
        let next_role = instance_role.unwrap_or(user.instance_role);
        if user.instance_role == InstanceRole::Owner
            && next_role != InstanceRole::Owner
            && user.disabled_at.is_none()
            && self.store.read(rows::active_owner_count)? <= 1
        {
            return Err(Rejection::LastOwner.into());
        }
        let next_name = display_name.unwrap_or_else(|| user.display_name.clone());
        let changed = next_name != user.display_name || next_role != user.instance_role;
        let mut batch = Batch::new(now);
        if changed {
            user.display_name = next_name;
            user.instance_role = next_role;
            user.updated_at = now;
            self.push_event(
                &mut batch,
                &Event::UserUpdated {
                    user_id: id,
                    display_name: user.display_name.clone(),
                    instance_role: user.instance_role,
                },
                None,
                cause,
                now,
            );
            batch.updated_users.push(user.clone());
        }
        if let Some(a) = action {
            let reply = (a.respond)(Produced::User(&user));
            batch.action = Some(a.record(self, cause, None, Some(id.0), reply));
        }
        self.commit(&batch)?;
        Ok(user)
    }

    pub fn disable_user(
        &self,
        id: UserId,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<User> {
        let _guard = self.locked()?;
        let now = self.now();
        let mut user = self
            .store
            .read(|c| rows::user(c, id))?
            .ok_or(EngineError::Rejected(Rejection::NotFound))?;
        let mut batch = Batch::new(now);
        if user.disabled_at.is_none() {
            if user.instance_role == InstanceRole::Owner
                && self.store.read(rows::active_owner_count)? <= 1
            {
                return Err(Rejection::LastOwner.into());
            }
            user.disabled_at = Some(now);
            user.updated_at = now;
            self.push_event(
                &mut batch,
                &Event::UserDisabled { user_id: id },
                None,
                cause,
                now,
            );
            batch.disabled_users.push(id);
        }
        if let Some(a) = action {
            let reply = (a.respond)(Produced::User(&user));
            batch.action = Some(a.record(self, cause, None, Some(id.0), reply));
        }
        self.commit(&batch)?;
        Ok(user)
    }

    pub fn enable_user(
        &self,
        id: UserId,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<User> {
        let _guard = self.locked()?;
        let now = self.now();
        let mut user = self
            .store
            .read(|c| rows::user(c, id))?
            .ok_or(EngineError::Rejected(Rejection::NotFound))?;
        let mut batch = Batch::new(now);
        if user.disabled_at.is_some() {
            user.disabled_at = None;
            user.updated_at = now;
            self.push_event(
                &mut batch,
                &Event::UserEnabled { user_id: id },
                None,
                cause,
                now,
            );
            batch.enabled_users.push(id);
        }
        if let Some(a) = action {
            let reply = (a.respond)(Produced::User(&user));
            batch.action = Some(a.record(self, cause, None, Some(id.0), reply));
        }
        self.commit(&batch)?;
        Ok(user)
    }

    pub fn set_project_member(
        &self,
        project_id: ProjectId,
        user_id: UserId,
        role: ProjectRole,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<(ProjectMember, User)> {
        let _guard = self.locked()?;
        let now = self.now();
        let (project, user) = self.store.read(|c| {
            Ok((
                saka_store::read::load_project(c, project_id)?,
                rows::user(c, user_id)?,
            ))
        })?;
        let Some(project) = project else {
            return Err(EngineError::Rejected(Rejection::NotFound));
        };
        if project.is_removed() {
            return Err(EngineError::Rejected(Rejection::ProjectRemoved));
        }
        let user = user.ok_or(EngineError::Rejected(Rejection::NotFound))?;
        let member = ProjectMember {
            project_id,
            user_id,
            role,
            added_by: self.owner_key_for(&cause.actor)?,
            created_at: now,
            updated_at: now,
        };
        let mut batch = Batch::new(now);
        self.push_event(
            &mut batch,
            &Event::ProjectMemberSet {
                project_id,
                user_id,
                role,
            },
            None,
            cause,
            now,
        );
        batch.project_members.push(member.clone());
        if let Some(a) = action {
            let reply = (a.respond)(Produced::ProjectMember(&member, &user));
            batch.action = Some(a.record(self, cause, Some(project_id), Some(user_id.0), reply));
        }
        self.commit(&batch)?;
        Ok((member, user))
    }

    pub fn remove_project_member(
        &self,
        project_id: ProjectId,
        user_id: UserId,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<()> {
        let _guard = self.locked()?;
        let now = self.now();
        if self
            .store
            .read(|c| saka_store::read::load_project(c, project_id))?
            .is_none()
        {
            return Err(EngineError::Rejected(Rejection::NotFound));
        }
        let mut batch = Batch::new(now);
        self.push_event(
            &mut batch,
            &Event::ProjectMemberRemoved {
                project_id,
                user_id,
            },
            None,
            cause,
            now,
        );
        batch.removed_project_members.push((project_id, user_id));
        if let Some(a) = action {
            let reply = (a.respond)(Produced::Nothing);
            batch.action = Some(a.record(self, cause, Some(project_id), Some(user_id.0), reply));
        }
        self.commit(&batch)?;
        Ok(())
    }

    pub fn project_role(
        &self,
        project_id: ProjectId,
        user_id: UserId,
    ) -> Result<Option<ProjectRole>> {
        Ok(self
            .store
            .read(|c| rows::project_role(c, project_id, user_id))?)
    }

    pub fn user_memberships(&self, user_id: UserId) -> Result<Vec<ProjectMember>> {
        Ok(self.store.read(|c| rows::user_memberships(c, user_id))?)
    }

    pub fn user_id_for_actor(&self, actor: &str) -> Result<Option<UserId>> {
        if let Some(raw) = actor.strip_prefix("user:") {
            return Ok(Uuid::parse_str(raw).ok().map(UserId));
        }
        if actor == crate::OPERATOR {
            return Ok(Some(self.first_owner_id()?));
        }
        if let Some(raw) = actor.strip_prefix("operator:device:")
            && let Ok(id) = Uuid::parse_str(raw)
        {
            return Ok(self
                .store
                .read(|c| rows::device(c, DeviceId(id)))?
                .map(|d| d.user_id));
        }
        if let Some(raw) = actor.strip_prefix("operator:passkey:")
            && let Ok(id) = Uuid::parse_str(raw)
        {
            return Ok(self
                .store
                .read(|c| rows::credential(c, CredentialId(id)))?
                .map(|cr| cr.user_id));
        }
        Ok(None)
    }

    pub fn owner_key_for(&self, actor_or_owner: &str) -> Result<String> {
        match self.user_id_for_actor(actor_or_owner)? {
            Some(uid) => Ok(user_owner_key(uid)),
            None => Ok(actor_or_owner.to_string()),
        }
    }

    pub fn device(&self, id: DeviceId) -> Result<Option<Device>> {
        Ok(self.store.read(|c| rows::device(c, id))?)
    }

    pub fn credential(&self, id: CredentialId) -> Result<Option<Credential>> {
        Ok(self.store.read(|c| rows::credential(c, id))?)
    }

    pub fn devices_for_user(&self, user_id: UserId) -> Result<Vec<Device>> {
        Ok(self
            .store
            .read(|c| rows::active_devices_for_user(c, user_id))?)
    }

    pub fn credentials_for_user(&self, user_id: UserId) -> Result<Vec<Credential>> {
        Ok(self
            .store
            .read(|c| rows::active_credential_list_for_user(c, user_id))?)
    }

    pub fn authenticate_token(&self, token: &str) -> Result<Option<Principal>> {
        if !token_shape_valid(DEVICE_TOKEN_PREFIX, token) {
            return Ok(None);
        }
        let hash = digest(token);
        let Some(auth) = self.store.read(|c| rows::device_auth_by_token(c, &hash))? else {
            return Ok(None);
        };
        let now = self.now();
        let stale = auth
            .device
            .last_used_at
            .is_none_or(|t| now.0.saturating_sub(t.0) >= TOUCH_INTERVAL_MS);
        if stale {
            self.store
                .transact(|tx| rows::touch_device(tx, auth.device.id, now))?;
        }
        Ok(Some(Principal {
            user_id: auth.device.user_id,
            instance_role: auth.instance_role,
            actor: Actor::Device(auth.device.id),
            device_kind: Some(auth.device.kind),
            session: None,
        }))
    }

    pub fn issue_local_cli_token(&self) -> Result<SecretText> {
        let _guard = self.locked()?;
        let owner_id = self.first_owner_id()?;
        let token = self.device_token()?;
        let hash = digest(token.expose());
        let now = self.now();
        let reissued = self
            .store
            .transact(|tx| rows::reissue_local_cli(tx, owner_id, &hash, now))?;
        if reissued.is_some() {
            return Ok(token);
        }
        let id = DeviceId(self.new_id());
        let device = Device {
            id,
            user_id: owner_id,
            name: LOCAL_CLI_NAME.to_string(),
            kind: DeviceKind::LocalCli,
            created_at: now,
            last_used_at: None,
            revoked_at: None,
        };
        let cause = self.cause(&Actor::Device(id).to_string());
        let mut batch = Batch::new(now);
        let event = Event::DevicePaired {
            device_id: id,
            name: device.name.clone(),
            kind: device.kind,
            pairing_id: None,
        };
        self.push_event(&mut batch, &event, None, &cause, now);
        batch.new_devices.push(NewDevice {
            device,
            token_sha256: hash,
        });
        self.commit(&batch)?;
        Ok(token)
    }

    pub fn create_pairing(
        &self,
        purpose: PairingPurpose,
        target_user_id: Option<UserId>,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<PairingIssued> {
        let _guard = self.locked()?;
        let now = self.now();
        let target_user = match (purpose, target_user_id) {
            (PairingPurpose::Setup, _) => Some(self.first_owner_id()?),
            (PairingPurpose::Passkey | PairingPurpose::Token, Some(uid)) => {
                self.require_active_user(uid)?;
                Some(uid)
            }
            (PairingPurpose::Passkey | PairingPurpose::Token, None) => Some(self.first_owner_id()?),
            (PairingPurpose::Invite, _) => {
                return Err(EngineError::Rejected(Rejection::PairingCodeInvalid));
            }
        };
        let code = SecretText::new(pairing_code(&self.random()?));
        let pairing = Pairing {
            id: PairingId(self.new_id()),
            purpose,
            target_user_id: target_user,
            invite_payload: None,
            created_by: cause.actor.clone(),
            created_at: now,
            expires_at: Timestamp(now.0 + purpose.ttl_ms()),
        };
        let event = Event::PairingCreated {
            pairing_id: pairing.id,
            purpose,
            expires_at: pairing.expires_at,
            created_by: cause.actor.clone(),
        };
        let mut batch = Batch::new(now);
        self.push_event(&mut batch, &event, None, cause, now);
        if let Some(a) = action {
            let reply = (a.respond)(Produced::Pairing(&pairing));
            batch.action = Some(a.record(self, cause, None, Some(pairing.id.0), reply));
        }
        batch.new_pairings.push(NewPairing {
            pairing: pairing.clone(),
            code_sha256: digest(code.expose()),
        });
        self.commit(&batch)?;
        Ok(PairingIssued { pairing, code })
    }

    pub fn claim_pairing(
        &self,
        code: &str,
        purposes: &[PairingPurpose],
    ) -> Result<saka_store::identity::ClaimedPairing> {
        let _guard = self.locked()?;
        let now = self.now();
        let hash = digest(&normalize_code(code).unwrap_or_else(|| code.to_string()));
        self.store
            .transact(|tx| rows::claim_pairing(tx, &hash, purposes, now))?
            .ok_or(EngineError::Rejected(Rejection::PairingCodeInvalid))
    }

    pub fn redeem_device_pairing(
        &self,
        code: &str,
        name: &str,
        correlation_id: Uuid,
    ) -> Result<DeviceIssued> {
        if !name_valid(name) {
            return Err(EngineError::Invalid {
                field: "name",
                code: "invalid".into(),
            });
        }
        let _guard = self.locked()?;
        let now = self.now();
        let hash = digest(&normalize_code(code).unwrap_or_else(|| code.to_string()));
        let claimed = self
            .store
            .transact(|tx| rows::peek_pairing(tx, &hash, &[PairingPurpose::Token], now))?
            .ok_or(EngineError::Rejected(Rejection::PairingCodeInvalid))?;
        let user_id = match claimed.target_user_id {
            Some(uid) => uid,
            None => self.first_owner_id()?,
        };
        self.require_active_user(user_id)?;
        let token = self.device_token()?;
        let device = Device {
            id: DeviceId(self.new_id()),
            user_id,
            name: name.to_string(),
            kind: DeviceKind::Client,
            created_at: now,
            last_used_at: None,
            revoked_at: None,
        };
        let cause = Cause {
            actor: Actor::Device(device.id).to_string(),
            causation_id: Some(claimed.id.0),
            correlation_id,
        };
        let event = Event::DevicePaired {
            device_id: device.id,
            name: device.name.clone(),
            kind: device.kind,
            pairing_id: Some(claimed.id),
        };
        let mut batch = Batch::new(now);
        batch.consumed_pairings.push(claimed.id);
        self.push_event(&mut batch, &event, None, &cause, now);
        batch.new_devices.push(NewDevice {
            device: device.clone(),
            token_sha256: digest(token.expose()),
        });
        self.commit(&batch)?;
        Ok(DeviceIssued { device, token })
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        Ok(self.store.read(rows::active_devices)?)
    }

    pub fn revoke_device(
        &self,
        id: DeviceId,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Device> {
        let _guard = self.locked()?;
        let now = self.now();
        let mut device = self
            .store
            .read(|c| rows::device(c, id))?
            .ok_or(EngineError::Rejected(Rejection::NotFound))?;
        if device.kind == DeviceKind::LocalCli {
            return Err(Rejection::DeviceNotRevocable.into());
        }
        let mut batch = Batch::new(now);
        if device.revoked_at.is_none() {
            self.push_event(
                &mut batch,
                &Event::DeviceRevoked { device_id: id },
                None,
                cause,
                now,
            );
            batch.revoked_devices.push(id);
            device.revoked_at = Some(now);
        }
        if let Some(a) = action {
            let reply = (a.respond)(Produced::Device(&device));
            batch.action = Some(a.record(self, cause, None, Some(id.0), reply));
        }
        self.commit(&batch)?;
        Ok(device)
    }

    pub fn credentials(&self) -> Result<Vec<Credential>> {
        Ok(self.store.read(rows::active_credential_list)?)
    }

    pub fn setup_required(&self) -> Result<bool> {
        Ok(self.store.read(rows::active_credentials)? == 0)
    }

    pub fn ceremony_id(&self) -> Result<String> {
        Ok(self
            .random::<16>()?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }

    pub fn authenticate_session(&self, cookie: &str) -> Result<Option<Principal>> {
        if !token_shape_valid(SESSION_TOKEN_PREFIX, cookie) {
            return Ok(None);
        }
        let hash = digest(cookie);
        let now = self.now();
        Ok(self
            .store
            .read(|c| rows::session_by_token(c, &hash, now))?
            .map(|hit| Principal {
                user_id: hit.user_id,
                instance_role: hit.instance_role,
                actor: Actor::Passkey(hit.credential_id),
                device_kind: None,
                session: Some(hit.id),
            }))
    }

    pub fn passkeys(&self) -> Result<Vec<(CredentialId, serde_json::Value)>> {
        self.store
            .read(rows::active_passkeys)?
            .into_iter()
            .map(|(id, json)| {
                serde_json::from_str(&json)
                    .map(|value| (id, value))
                    .map_err(|_| EngineError::Internal("stored passkey is not json".into()))
            })
            .collect()
    }

    pub fn unrevoked_passkeys(&self) -> Result<Vec<(CredentialId, serde_json::Value)>> {
        self.store
            .read(rows::unrevoked_passkeys)?
            .into_iter()
            .map(|(id, json)| {
                serde_json::from_str(&json)
                    .map(|value| (id, value))
                    .map_err(|_| EngineError::Internal("stored passkey is not json".into()))
            })
            .collect()
    }

    pub fn check_pairing_code(
        &self,
        code: &str,
        purposes: &[PairingPurpose],
    ) -> Result<ClaimedPairing> {
        let _guard = self.locked()?;
        let now = self.now();
        let hash = digest(&normalize_code(code).unwrap_or_else(|| code.to_string()));
        let claimed = self
            .store
            .transact(|tx| rows::peek_pairing(tx, &hash, purposes, now))?
            .ok_or(EngineError::Rejected(Rejection::PairingCodeInvalid))?;
        if let Some(uid) = claimed.target_user_id {
            self.require_active_user(uid)?;
        }
        if claimed.purpose == PairingPurpose::Invite {
            let Some(payload) = &claimed.invite_payload else {
                return Err(EngineError::Rejected(Rejection::PairingCodeInvalid));
            };
            if self
                .store
                .read(|c| rows::user_by_handle(c, &payload.handle))?
                .is_some()
            {
                return Err(Rejection::UserHandleTaken.into());
            }
        }
        Ok(claimed)
    }

    fn open_session(
        &self,
        batch: &mut Batch,
        credential_id: CredentialId,
        ttl_ms: i64,
        correlation_id: Uuid,
    ) -> Result<SessionIssued> {
        let now = self.now();
        let entropy = self.random::<SECRET_BYTES>()?;
        let token = SecretText::new(secret_token(SESSION_TOKEN_PREFIX, &entropy));
        let session_id = LoginSessionId(self.new_id());
        let expires_at = Timestamp(now.0.saturating_add(ttl_ms));
        let cause = Cause {
            actor: Actor::Passkey(credential_id).to_string(),
            causation_id: None,
            correlation_id,
        };
        let event = Event::LoginSessionOpened {
            session_id,
            credential_id,
            expires_at,
        };
        self.push_event(batch, &event, None, &cause, now);
        batch.new_sessions.push(NewSession {
            id: session_id,
            credential_id,
            token_sha256: digest(token.expose()),
            created_at: now,
            expires_at,
        });
        Ok(SessionIssued {
            session_id,
            token,
            expires_at,
        })
    }

    pub fn register_credential(
        &self,
        name: &str,
        passkey: &serde_json::Value,
        code: Option<&str>,
        target_user_id: Option<UserId>,
        ttl_ms: i64,
        correlation_id: Uuid,
    ) -> Result<Registered> {
        if !name_valid(name) {
            return Err(EngineError::Invalid {
                field: "name",
                code: "invalid".into(),
            });
        }
        let _guard = self.locked()?;
        let now = self.now();
        let claimed = match code {
            Some(code) => {
                let hash = digest(&normalize_code(code).unwrap_or_else(|| code.to_string()));
                let purposes = [
                    PairingPurpose::Setup,
                    PairingPurpose::Passkey,
                    PairingPurpose::Invite,
                ];
                let peeked = self
                    .store
                    .transact(|tx| rows::peek_pairing(tx, &hash, &purposes, now))?
                    .ok_or(EngineError::Rejected(Rejection::PairingCodeInvalid))?;
                if peeked.purpose == PairingPurpose::Invite {
                    let Some(payload) = &peeked.invite_payload else {
                        return Err(EngineError::Rejected(Rejection::PairingCodeInvalid));
                    };
                    if self
                        .store
                        .read(|c| rows::user_by_handle(c, &payload.handle))?
                        .is_some()
                    {
                        return Err(Rejection::UserHandleTaken.into());
                    }
                }
                Some(peeked)
            }
            None => None,
        };
        let pairing_id = claimed.as_ref().map(|c| c.id);
        let mut batch = Batch::new(now);
        if let Some(pid) = pairing_id {
            batch.consumed_pairings.push(pid);
        }
        let user_id = match &claimed {
            Some(c) if c.purpose == PairingPurpose::Invite => {
                let payload = c
                    .invite_payload
                    .clone()
                    .ok_or(EngineError::Rejected(Rejection::PairingCodeInvalid))?;
                let uid = target_user_id.unwrap_or_else(|| UserId(self.new_id()));
                let user = User {
                    id: uid,
                    handle: payload.handle.clone(),
                    display_name: payload.display_name.clone(),
                    instance_role: payload.instance_role,
                    disabled_at: None,
                    created_at: now,
                    updated_at: now,
                };
                let invite_cause = Cause {
                    actor: c.created_by.clone(),
                    causation_id: pairing_id.map(|p| p.0),
                    correlation_id,
                };
                self.push_event(
                    &mut batch,
                    &Event::UserCreated {
                        user_id: uid,
                        handle: user.handle.clone(),
                        display_name: user.display_name.clone(),
                        instance_role: user.instance_role,
                    },
                    None,
                    &invite_cause,
                    now,
                );
                batch.new_users.push(user);
                let added_by = self.owner_key_for(&c.created_by)?;
                for entry in payload.projects {
                    let live = self.store.read(|conn| {
                        Ok(saka_store::read::load_project(conn, entry.project_id)?
                            .is_some_and(|p| !p.is_removed()))
                    })?;
                    if live {
                        self.push_event(
                            &mut batch,
                            &Event::ProjectMemberSet {
                                project_id: entry.project_id,
                                user_id: uid,
                                role: entry.role,
                            },
                            None,
                            &invite_cause,
                            now,
                        );
                        batch.project_members.push(ProjectMember {
                            project_id: entry.project_id,
                            user_id: uid,
                            role: entry.role,
                            added_by: added_by.clone(),
                            created_at: now,
                            updated_at: now,
                        });
                    }
                }
                uid
            }
            _ => {
                let uid = match claimed
                    .as_ref()
                    .and_then(|c| c.target_user_id)
                    .or(target_user_id)
                {
                    Some(uid) => uid,
                    None => self.first_owner_id()?,
                };
                self.require_active_user(uid)?;
                uid
            }
        };
        let credential = Credential {
            id: CredentialId(self.new_id()),
            user_id,
            name: name.to_string(),
            created_at: now,
            last_used_at: None,
            revoked_at: None,
        };
        let cause = Cause {
            actor: Actor::Passkey(credential.id).to_string(),
            causation_id: pairing_id.map(|p| p.0),
            correlation_id,
        };
        let event = Event::CredentialRegistered {
            credential_id: credential.id,
            name: credential.name.clone(),
            pairing_id,
        };
        self.push_event(&mut batch, &event, None, &cause, now);
        batch.new_credentials.push(NewCredential {
            credential: credential.clone(),
            passkey: passkey.to_string(),
        });
        let session = self.open_session(&mut batch, credential.id, ttl_ms, correlation_id)?;
        self.commit(&batch)?;
        Ok(Registered {
            credential,
            session,
        })
    }

    pub fn login(
        &self,
        credential_id: CredentialId,
        passkey: Option<&serde_json::Value>,
        ttl_ms: i64,
        correlation_id: Uuid,
    ) -> Result<SessionIssued> {
        let _guard = self.locked()?;
        let now = self.now();
        let cred = self
            .store
            .read(|c| rows::credential(c, credential_id))?
            .ok_or(EngineError::Rejected(Rejection::NotFound))?;
        if cred.revoked_at.is_some() {
            return Err(EngineError::Rejected(Rejection::NotFound));
        }
        self.require_active_user(cred.user_id)?;
        let mut batch = Batch::new(now);
        batch.credential_logins.push(CredentialLogin {
            id: credential_id,
            at: now,
            passkey: passkey.map(ToString::to_string),
        });
        let session = self.open_session(&mut batch, credential_id, ttl_ms, correlation_id)?;
        self.commit(&batch)?;
        Ok(session)
    }

    pub fn close_session(&self, principal: &Principal, cause: &Cause) -> Result<()> {
        let (Some(session_id), Actor::Passkey(credential_id)) =
            (principal.session, &principal.actor)
        else {
            return Err(EngineError::Rejected(Rejection::NotFound));
        };
        let _guard = self.locked()?;
        let now = self.now();
        let mut batch = Batch::new(now);
        let event = Event::LoginSessionClosed {
            session_id,
            credential_id: *credential_id,
        };
        self.push_event(&mut batch, &event, None, cause, now);
        batch.revoked_sessions.push(session_id);
        self.commit(&batch)?;
        Ok(())
    }

    pub fn revoke_credential(
        &self,
        id: CredentialId,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Credential> {
        self.revoke_credential_for(id, true, cause, action)
    }

    pub fn revoke_credential_for(
        &self,
        id: CredentialId,
        caller_is_owner: bool,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Credential> {
        let _guard = self.locked()?;
        let now = self.now();
        let mut credential = self
            .store
            .read(|c| rows::credential(c, id))?
            .ok_or(EngineError::Rejected(Rejection::NotFound))?;
        let mut batch = Batch::new(now);
        if credential.revoked_at.is_none() {
            let target_user = self.store.read(|c| rows::user(c, credential.user_id))?;
            let is_active_owner = target_user
                .as_ref()
                .is_some_and(|u| u.instance_role == InstanceRole::Owner && u.disabled_at.is_none());
            if is_active_owner && self.store.read(rows::active_owner_credentials)? <= 1 {
                return Err(Rejection::LastCredential.into());
            }
            if !caller_is_owner
                && self
                    .store
                    .read(|c| rows::active_credentials_for_user(c, credential.user_id))?
                    <= 1
            {
                return Err(Rejection::LastCredential.into());
            }
            self.push_event(
                &mut batch,
                &Event::CredentialRevoked { credential_id: id },
                None,
                cause,
                now,
            );
            batch.revoked_credentials.push(id);
            credential.revoked_at = Some(now);
        }
        if let Some(a) = action {
            let reply = (a.respond)(Produced::Credential(&credential));
            batch.action = Some(a.record(self, cause, None, Some(id.0), reply));
        }
        self.commit(&batch)?;
        Ok(credential)
    }
}
