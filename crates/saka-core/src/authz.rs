pub use crate::identity::Principal;
pub use crate::ids::UserId;
pub use crate::rejection::Rejection;
pub use crate::vocab::{InstanceRole, ProjectRole};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    ManageUsers,
    ManageInvites,
    ManageProjectMembers,
    ManageGlobalSettings,
    ManageProjectSecrets,
    ManageProjectAuthorship,
    ManagePermissionPolicy,
    ManageProjectLifecycle,
    ReadGlobalDiagnostics,
    ReadProjectMembers,
    ReadUsers,
    ReadProject,
    EditDocs,
    ManageDrafts,
    ApproveSpec,
    AnswerDecision,
    AssignInbox,
    TakeoverTask,
    QuickBugfix,
    TriggerReviewOrFix,
    AnswerTaskBlocker,
    LinkPr,
    ManageOwnIdentity { target_user_id: UserId },
}

impl Permission {
    pub fn requires_project_membership(self) -> bool {
        matches!(
            self,
            Permission::ReadProjectMembers
                | Permission::ReadProject
                | Permission::EditDocs
                | Permission::ManageDrafts
                | Permission::ApproveSpec
                | Permission::AnswerDecision
                | Permission::AssignInbox
                | Permission::TakeoverTask
                | Permission::QuickBugfix
                | Permission::TriggerReviewOrFix
                | Permission::AnswerTaskBlocker
                | Permission::LinkPr
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AuthzError {
    #[error("forbidden")]
    Forbidden,
    #[error("not found")]
    NotFound,
}

impl From<AuthzError> for Rejection {
    fn from(err: AuthzError) -> Rejection {
        match err {
            AuthzError::Forbidden => Rejection::Forbidden,
            AuthzError::NotFound => Rejection::NotFound,
        }
    }
}

pub fn authorize(
    principal: &Principal,
    membership: Option<ProjectRole>,
    permission: Permission,
) -> Result<(), AuthzError> {
    if principal.instance_role == InstanceRole::Owner {
        return Ok(());
    }
    match permission {
        Permission::ManageUsers
        | Permission::ManageInvites
        | Permission::ManageProjectMembers
        | Permission::ManageGlobalSettings
        | Permission::ManageProjectSecrets
        | Permission::ManageProjectAuthorship
        | Permission::ManagePermissionPolicy
        | Permission::ManageProjectLifecycle
        | Permission::ReadGlobalDiagnostics => Err(AuthzError::Forbidden),
        Permission::ReadUsers => Ok(()),
        Permission::ManageOwnIdentity { target_user_id } => {
            if target_user_id == principal.user_id {
                Ok(())
            } else {
                Err(AuthzError::Forbidden)
            }
        }
        Permission::ReadProjectMembers | Permission::ReadProject => match membership {
            Some(ProjectRole::Architect | ProjectRole::Developer | ProjectRole::Viewer) => Ok(()),
            None => Err(AuthzError::NotFound),
        },
        Permission::EditDocs
        | Permission::ManageDrafts
        | Permission::ApproveSpec
        | Permission::AnswerDecision
        | Permission::AssignInbox => match membership {
            Some(ProjectRole::Architect) => Ok(()),
            Some(ProjectRole::Developer | ProjectRole::Viewer) => Err(AuthzError::Forbidden),
            None => Err(AuthzError::NotFound),
        },
        Permission::TakeoverTask
        | Permission::QuickBugfix
        | Permission::TriggerReviewOrFix
        | Permission::AnswerTaskBlocker
        | Permission::LinkPr => match membership {
            Some(ProjectRole::Architect | ProjectRole::Developer) => Ok(()),
            Some(ProjectRole::Viewer) => Err(AuthzError::Forbidden),
            None => Err(AuthzError::NotFound),
        },
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::identity::Actor;

    fn principal(user_id: UserId, instance_role: InstanceRole) -> Principal {
        Principal {
            user_id,
            instance_role,
            actor: Actor::Local,
            device_kind: None,
            session: None,
        }
    }

    fn uid(n: u128) -> UserId {
        UserId(Uuid::from_u128(n))
    }

    #[test]
    fn owner_is_allowed_every_permission_regardless_of_project_membership() {
        let owner = principal(uid(1), InstanceRole::Owner);
        let other = uid(2);
        let all = [
            Permission::ManageUsers,
            Permission::ManageInvites,
            Permission::ManageProjectMembers,
            Permission::ManageGlobalSettings,
            Permission::ManageProjectSecrets,
            Permission::ManageProjectAuthorship,
            Permission::ManagePermissionPolicy,
            Permission::ManageProjectLifecycle,
            Permission::ReadGlobalDiagnostics,
            Permission::ReadProjectMembers,
            Permission::ReadUsers,
            Permission::ReadProject,
            Permission::EditDocs,
            Permission::ManageDrafts,
            Permission::ApproveSpec,
            Permission::AnswerDecision,
            Permission::AssignInbox,
            Permission::TakeoverTask,
            Permission::QuickBugfix,
            Permission::TriggerReviewOrFix,
            Permission::AnswerTaskBlocker,
            Permission::LinkPr,
            Permission::ManageOwnIdentity {
                target_user_id: uid(1),
            },
            Permission::ManageOwnIdentity {
                target_user_id: other,
            },
        ];
        for perm in all {
            for membership in [
                None,
                Some(ProjectRole::Architect),
                Some(ProjectRole::Developer),
                Some(ProjectRole::Viewer),
            ] {
                assert_eq!(authorize(&owner, membership, perm), Ok(()), "{perm:?}");
            }
        }
    }

    #[test]
    fn owner_only_admin_permissions_return_forbidden_for_all_members_and_non_members() {
        let member = principal(uid(2), InstanceRole::Member);
        let admin_perms = [
            Permission::ManageUsers,
            Permission::ManageInvites,
            Permission::ManageProjectMembers,
            Permission::ManageGlobalSettings,
            Permission::ManageProjectSecrets,
            Permission::ManageProjectAuthorship,
            Permission::ManagePermissionPolicy,
            Permission::ManageProjectLifecycle,
            Permission::ReadGlobalDiagnostics,
        ];
        for perm in admin_perms {
            assert!(!perm.requires_project_membership());
            for membership in [
                Some(ProjectRole::Architect),
                Some(ProjectRole::Developer),
                Some(ProjectRole::Viewer),
                None,
            ] {
                assert_eq!(
                    authorize(&member, membership, perm),
                    Err(AuthzError::Forbidden),
                    "{perm:?} with {membership:?}"
                );
            }
        }
    }

    #[test]
    fn read_project_and_members_allow_any_project_member_and_hide_from_non_members() {
        let member = principal(uid(2), InstanceRole::Member);
        for perm in [Permission::ReadProjectMembers, Permission::ReadProject] {
            assert!(perm.requires_project_membership());
            for role in [
                ProjectRole::Architect,
                ProjectRole::Developer,
                ProjectRole::Viewer,
            ] {
                assert_eq!(authorize(&member, Some(role), perm), Ok(()));
            }
            assert_eq!(authorize(&member, None, perm), Err(AuthzError::NotFound));
        }
        assert!(!Permission::ReadUsers.requires_project_membership());
        for membership in [
            Some(ProjectRole::Architect),
            Some(ProjectRole::Developer),
            Some(ProjectRole::Viewer),
            None,
        ] {
            assert_eq!(
                authorize(&member, membership, Permission::ReadUsers),
                Ok(())
            );
        }
    }

    #[test]
    fn architect_permissions_allow_architect_forbid_dev_and_viewer_and_hide_from_non_members() {
        let member = principal(uid(2), InstanceRole::Member);
        let architect_perms = [
            Permission::EditDocs,
            Permission::ManageDrafts,
            Permission::ApproveSpec,
            Permission::AnswerDecision,
            Permission::AssignInbox,
        ];
        for perm in architect_perms {
            assert!(perm.requires_project_membership());
            assert_eq!(
                authorize(&member, Some(ProjectRole::Architect), perm),
                Ok(()),
                "{perm:?} architect"
            );
            assert_eq!(
                authorize(&member, Some(ProjectRole::Developer), perm),
                Err(AuthzError::Forbidden),
                "{perm:?} developer"
            );
            assert_eq!(
                authorize(&member, Some(ProjectRole::Viewer), perm),
                Err(AuthzError::Forbidden),
                "{perm:?} viewer"
            );
            assert_eq!(
                authorize(&member, None, perm),
                Err(AuthzError::NotFound),
                "{perm:?} non-member"
            );
        }
    }

    #[test]
    fn developer_permissions_allow_architect_and_developer_forbid_viewer_and_hide_from_non_members()
    {
        let member = principal(uid(2), InstanceRole::Member);
        let dev_perms = [
            Permission::TakeoverTask,
            Permission::QuickBugfix,
            Permission::TriggerReviewOrFix,
            Permission::AnswerTaskBlocker,
            Permission::LinkPr,
        ];
        for perm in dev_perms {
            assert!(perm.requires_project_membership());
            assert_eq!(
                authorize(&member, Some(ProjectRole::Architect), perm),
                Ok(()),
                "{perm:?} architect"
            );
            assert_eq!(
                authorize(&member, Some(ProjectRole::Developer), perm),
                Ok(()),
                "{perm:?} developer"
            );
            assert_eq!(
                authorize(&member, Some(ProjectRole::Viewer), perm),
                Err(AuthzError::Forbidden),
                "{perm:?} viewer"
            );
            assert_eq!(
                authorize(&member, None, perm),
                Err(AuthzError::NotFound),
                "{perm:?} non-member"
            );
        }
    }

    #[test]
    fn self_identity_permission_scopes_members_to_own_user_id() {
        let alice = principal(uid(10), InstanceRole::Member);
        let bob_id = uid(20);
        for membership in [
            Some(ProjectRole::Architect),
            Some(ProjectRole::Developer),
            Some(ProjectRole::Viewer),
            None,
        ] {
            assert_eq!(
                authorize(
                    &alice,
                    membership,
                    Permission::ManageOwnIdentity {
                        target_user_id: alice.user_id,
                    }
                ),
                Ok(())
            );
            assert_eq!(
                authorize(
                    &alice,
                    membership,
                    Permission::ManageOwnIdentity {
                        target_user_id: bob_id,
                    }
                ),
                Err(AuthzError::Forbidden)
            );
        }
    }

    #[test]
    fn authz_errors_map_to_domain_rejections() {
        assert_eq!(Rejection::from(AuthzError::Forbidden), Rejection::Forbidden);
        assert_eq!(Rejection::from(AuthzError::NotFound), Rejection::NotFound);
    }
}
