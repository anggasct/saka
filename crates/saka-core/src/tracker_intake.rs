use serde_json::Value;

use crate::Ctx;
use crate::event::Event;
use crate::ids::{DecisionRequestId, IssueIntakeId, ProjectId, RepoId, SpecDraftId, SpecId};
pub use crate::issue_intake::MANUAL_RETRY_LIMIT;
use crate::model::Coded;
use crate::rejection::Rejection;
use crate::time::Timestamp;
use crate::vocab::{IssueLane, TrackerCause, TrackerIntakeState, WorkKind};

#[derive(Debug, Clone, PartialEq)]
pub struct TrackerIntake {
    pub id: IssueIntakeId,
    pub project_id: ProjectId,
    pub integration_id: String,
    pub provider: String,
    pub container_id: String,
    pub external_id: String,
    pub display_key: String,
    pub repo_id: Option<RepoId>,
    pub url: String,
    pub title: String,
    pub author: String,
    pub state: TrackerIntakeState,
    pub lane: IssueLane,
    pub kind: WorkKind,
    pub cause: TrackerCause,
    pub actor: String,
    pub spec_id: Option<SpecId>,
    pub draft_id: Option<SpecDraftId>,
    pub synced_state: Option<String>,
    pub failure: Option<Coded>,
    pub retries: u32,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerDecisionMirror {
    pub decision_id: DecisionRequestId,
    pub intake_id: IssueIntakeId,
    pub token: String,
    pub posted_comment_id: Option<String>,
    pub reply_signal_id: Option<String>,
    pub reply_actor: Option<String>,
    pub posted_at: Option<Timestamp>,
    pub answered_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTrackerIntake {
    pub project_id: ProjectId,
    pub integration_id: String,
    pub provider: String,
    pub container_id: String,
    pub external_id: String,
    pub display_key: String,
    pub repo_id: Option<RepoId>,
    pub url: String,
    pub title: String,
    pub author: String,
    pub lane: IssueLane,
    pub kind: WorkKind,
    pub cause: TrackerCause,
    pub actor: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TrackerInput {
    Accept(NewTrackerIntake),
    DraftStarted { draft_id: SpecDraftId },
    DecisionOpened,
    DecisionResolved { spec_approved: bool },
    SpecReady { spec_id: SpecId },
    Approved,
    TaskStarted,
    ReviewStarted,
    FixStarted,
    Shipped,
    ItemClosed,
    Dismiss { reason: Option<String> },
    Fail { code: String, params: Value },
    Retry,
    StateSynced { synced_state: String },
}

impl TrackerIntake {
    pub fn is_live(&self) -> bool {
        !matches!(
            self.state,
            TrackerIntakeState::Dismissed | TrackerIntakeState::Closed | TrackerIntakeState::Done
        )
    }

    pub fn is_approved(&self) -> bool {
        matches!(
            self.state,
            TrackerIntakeState::Approved
                | TrackerIntakeState::InProgress
                | TrackerIntakeState::InReview
        ) || (self.state == TrackerIntakeState::AwaitingDecision && self.spec_id.is_some())
    }

    pub fn is_before_approval(&self) -> bool {
        matches!(
            self.state,
            TrackerIntakeState::Accepted
                | TrackerIntakeState::Drafting
                | TrackerIntakeState::AwaitingApproval
                | TrackerIntakeState::Failed
        ) || (self.state == TrackerIntakeState::AwaitingDecision && self.spec_id.is_none())
    }
}

fn invalid_state(intake: &TrackerIntake) -> Rejection {
    Rejection::InvalidState {
        state: intake.state.as_str().to_string(),
    }
}

fn change(intake: &TrackerIntake, to: TrackerIntakeState) -> Event {
    Event::TrackerIntakeStateChanged {
        intake_id: intake.id,
        from: intake.state,
        to,
    }
}

pub fn decide(
    state: Option<&TrackerIntake>,
    input: TrackerInput,
    ctx: &mut Ctx<'_>,
) -> Result<Vec<Event>, Rejection> {
    let TrackerInput::Accept(new) = input else {
        let intake = state.ok_or(Rejection::NotFound)?;
        return decide_existing(intake, input);
    };
    if state.is_some() {
        return Err(Rejection::Unsupported);
    }
    let intake_id = IssueIntakeId::new(ctx.ids);
    Ok(vec![Event::TrackerIntakeAccepted {
        intake_id,
        project_id: new.project_id,
        integration_id: new.integration_id,
        provider: new.provider,
        container_id: new.container_id,
        external_id: new.external_id,
        display_key: new.display_key,
        repo_id: new.repo_id,
        url: new.url,
        title: new.title,
        author: new.author,
        lane: new.lane,
        kind: new.kind,
        cause: new.cause,
        actor: new.actor,
    }])
}

fn decide_existing(intake: &TrackerIntake, input: TrackerInput) -> Result<Vec<Event>, Rejection> {
    use TrackerIntakeState as S;
    match input {
        TrackerInput::Accept(_) => Err(Rejection::Unsupported),
        TrackerInput::DraftStarted { draft_id } => match intake.state {
            S::Accepted if intake.lane == IssueLane::Draft => Ok(vec![
                Event::TrackerIntakeLinked {
                    intake_id: intake.id,
                    spec_id: None,
                    draft_id: Some(draft_id),
                },
                change(intake, S::Drafting),
            ]),
            _ => Err(invalid_state(intake)),
        },
        TrackerInput::DecisionOpened => match intake.state {
            S::Drafting | S::InProgress | S::InReview => {
                Ok(vec![change(intake, S::AwaitingDecision)])
            }
            _ => Err(invalid_state(intake)),
        },
        TrackerInput::DecisionResolved { spec_approved } => match intake.state {
            S::AwaitingDecision => {
                let target = if spec_approved {
                    S::InProgress
                } else {
                    S::Drafting
                };
                Ok(vec![change(intake, target)])
            }
            _ => Err(invalid_state(intake)),
        },
        TrackerInput::SpecReady { spec_id } => match intake.state {
            S::Accepted | S::Drafting => Ok(vec![
                Event::TrackerIntakeLinked {
                    intake_id: intake.id,
                    spec_id: Some(spec_id),
                    draft_id: intake.draft_id,
                },
                change(intake, S::AwaitingApproval),
            ]),
            _ => Err(invalid_state(intake)),
        },
        TrackerInput::Approved => match intake.state {
            S::AwaitingApproval => Ok(vec![change(intake, S::Approved)]),
            _ => Err(invalid_state(intake)),
        },
        TrackerInput::TaskStarted => match intake.state {
            S::Approved => Ok(vec![change(intake, S::InProgress)]),
            _ => Err(invalid_state(intake)),
        },
        TrackerInput::ReviewStarted => match intake.state {
            S::InProgress => Ok(vec![change(intake, S::InReview)]),
            _ => Err(invalid_state(intake)),
        },
        TrackerInput::FixStarted => match intake.state {
            S::InReview => Ok(vec![change(intake, S::InProgress)]),
            _ => Err(invalid_state(intake)),
        },
        TrackerInput::Shipped => match intake.state {
            S::Approved | S::InProgress | S::InReview => Ok(vec![change(intake, S::Done)]),
            _ => Err(invalid_state(intake)),
        },
        TrackerInput::ItemClosed => {
            if intake.is_before_approval() {
                Ok(vec![change(intake, S::Closed)])
            } else {
                Ok(Vec::new())
            }
        }
        TrackerInput::Dismiss { reason } => {
            if intake.is_approved() {
                return Err(Rejection::IntakeAlreadyApproved);
            }
            if !intake.is_live() {
                return Err(Rejection::IntakeClosed {
                    state: intake.state.as_str(),
                });
            }
            Ok(vec![
                change(intake, S::Dismissed),
                Event::TrackerIntakeDismissed {
                    intake_id: intake.id,
                    reason,
                },
            ])
        }
        TrackerInput::Fail { code, params } => {
            if matches!(
                intake.state,
                S::Accepted | S::Drafting | S::AwaitingApproval
            ) || (intake.state == S::AwaitingDecision && intake.is_before_approval())
            {
                Ok(vec![
                    change(intake, S::Failed),
                    Event::TrackerIntakeFailed {
                        intake_id: intake.id,
                        code,
                        params,
                    },
                ])
            } else {
                Err(invalid_state(intake))
            }
        }
        TrackerInput::Retry => {
            if intake.state != S::Failed {
                return Err(Rejection::IntakeNotFailed);
            }
            if intake.retries >= MANUAL_RETRY_LIMIT {
                return Err(Rejection::IntakeRetriesExhausted);
            }
            Ok(vec![
                Event::TrackerIntakeRetried {
                    intake_id: intake.id,
                    retries: intake.retries + 1,
                },
                change(intake, S::Accepted),
            ])
        }
        TrackerInput::StateSynced { synced_state } => Ok(vec![Event::TrackerIntakeStateSynced {
            intake_id: intake.id,
            synced_state,
        }]),
    }
}

pub fn evolve_all(
    mut intake: Option<TrackerIntake>,
    events: &[Event],
    now: Timestamp,
) -> Option<TrackerIntake> {
    for event in events {
        intake = evolve(intake, event, now);
    }
    intake
}

pub fn evolve(
    intake: Option<TrackerIntake>,
    event: &Event,
    now: Timestamp,
) -> Option<TrackerIntake> {
    if let Event::TrackerIntakeAccepted {
        intake_id,
        project_id,
        integration_id,
        provider,
        container_id,
        external_id,
        display_key,
        repo_id,
        url,
        title,
        author,
        lane,
        kind,
        cause,
        actor,
    } = event
    {
        return Some(TrackerIntake {
            id: *intake_id,
            project_id: *project_id,
            integration_id: integration_id.clone(),
            provider: provider.clone(),
            container_id: container_id.clone(),
            external_id: external_id.clone(),
            display_key: display_key.clone(),
            repo_id: *repo_id,
            url: url.clone(),
            title: title.clone(),
            author: author.clone(),
            state: TrackerIntakeState::Accepted,
            lane: *lane,
            kind: *kind,
            cause: *cause,
            actor: actor.clone(),
            spec_id: None,
            draft_id: None,
            synced_state: None,
            failure: None,
            retries: 0,
            created_at: now,
            updated_at: now,
        });
    }
    let mut intake = intake?;
    match event {
        Event::TrackerIntakeLinked {
            spec_id, draft_id, ..
        } => {
            intake.spec_id = spec_id.or(intake.spec_id);
            intake.draft_id = draft_id.or(intake.draft_id);
        }
        Event::TrackerIntakeStateChanged { to, .. } => {
            intake.state = *to;
            if *to != TrackerIntakeState::Failed {
                intake.failure = None;
            }
        }
        Event::TrackerIntakeStateSynced { synced_state, .. } => {
            intake.synced_state = Some(synced_state.clone());
        }
        Event::TrackerIntakeFailed { code, params, .. } => {
            intake.failure = Some(Coded {
                code: code.clone(),
                params: params.clone(),
            });
        }
        Event::TrackerIntakeRetried { retries, .. } => {
            intake.retries = *retries;
            intake.draft_id = None;
        }
        Event::TrackerIntakeDismissed { .. } => {}
        _ => return Some(intake),
    }
    intake.updated_at = now;
    Some(intake)
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::ids::IdSource;

    struct SeqIds(u128);
    impl IdSource for SeqIds {
        fn next_id(&mut self) -> Uuid {
            self.0 += 1;
            Uuid::from_u128(self.0)
        }
    }

    fn apply(
        state: Option<TrackerIntake>,
        input: TrackerInput,
    ) -> Result<TrackerIntake, Rejection> {
        let mut ids = SeqIds(10);
        let mut ctx = Ctx {
            now: Timestamp(1000),
            ids: &mut ids,
        };
        let events = decide(state.as_ref(), input, &mut ctx)?;
        Ok(evolve_all(state, &events, Timestamp(1000)).unwrap())
    }

    fn sample_new() -> NewTrackerIntake {
        NewTrackerIntake {
            project_id: ProjectId(Uuid::from_u128(1)),
            integration_id: "plane".into(),
            provider: "plane".into(),
            container_id: "proj-uuid".into(),
            external_id: "wi-123".into(),
            display_key: "APP-12".into(),
            repo_id: None,
            url: "https://plane.example/app/APP-12".into(),
            title: "Export invoices".into(),
            author: "user-1".into(),
            lane: IssueLane::Draft,
            kind: WorkKind::Feature,
            cause: TrackerCause::State,
            actor: "user-1".into(),
        }
    }

    #[test]
    fn full_lifecycle_covers_awaiting_decision_and_in_review_transitions() {
        let s = apply(None, TrackerInput::Accept(sample_new())).unwrap();
        assert_eq!(s.state, TrackerIntakeState::Accepted);

        let s = apply(
            Some(s),
            TrackerInput::DraftStarted {
                draft_id: SpecDraftId(Uuid::from_u128(2)),
            },
        )
        .unwrap();
        assert_eq!(s.state, TrackerIntakeState::Drafting);

        let s = apply(Some(s), TrackerInput::DecisionOpened).unwrap();
        assert_eq!(s.state, TrackerIntakeState::AwaitingDecision);
        assert!(s.is_before_approval());
        assert!(!s.is_approved());

        let s = apply(
            Some(s),
            TrackerInput::DecisionResolved {
                spec_approved: false,
            },
        )
        .unwrap();
        assert_eq!(s.state, TrackerIntakeState::Drafting);

        let s = apply(
            Some(s),
            TrackerInput::SpecReady {
                spec_id: SpecId(Uuid::from_u128(3)),
            },
        )
        .unwrap();
        assert_eq!(s.state, TrackerIntakeState::AwaitingApproval);

        let s = apply(Some(s), TrackerInput::Approved).unwrap();
        let s = apply(Some(s), TrackerInput::TaskStarted).unwrap();
        assert_eq!(s.state, TrackerIntakeState::InProgress);

        let s = apply(Some(s), TrackerInput::DecisionOpened).unwrap();
        assert_eq!(s.state, TrackerIntakeState::AwaitingDecision);
        assert!(s.is_approved());
        assert!(!s.is_before_approval());

        assert_eq!(
            apply(Some(s.clone()), TrackerInput::Dismiss { reason: None }),
            Err(Rejection::IntakeAlreadyApproved)
        );

        let s = apply(
            Some(s),
            TrackerInput::DecisionResolved {
                spec_approved: true,
            },
        )
        .unwrap();
        assert_eq!(s.state, TrackerIntakeState::InProgress);

        let s = apply(Some(s), TrackerInput::ReviewStarted).unwrap();
        assert_eq!(s.state, TrackerIntakeState::InReview);

        let s = apply(Some(s), TrackerInput::FixStarted).unwrap();
        assert_eq!(s.state, TrackerIntakeState::InProgress);

        let s = apply(Some(s), TrackerInput::ReviewStarted).unwrap();
        let s = apply(Some(s), TrackerInput::Shipped).unwrap();
        assert_eq!(s.state, TrackerIntakeState::Done);
        assert!(!s.is_live());
    }

    #[test]
    fn awaiting_decision_before_approval_can_be_dismissed_or_closed() {
        let s = apply(None, TrackerInput::Accept(sample_new())).unwrap();
        let s = apply(
            Some(s),
            TrackerInput::DraftStarted {
                draft_id: SpecDraftId(Uuid::from_u128(2)),
            },
        )
        .unwrap();
        let waiting = apply(Some(s), TrackerInput::DecisionOpened).unwrap();
        assert!(waiting.is_before_approval());

        let dismissed = apply(
            Some(waiting.clone()),
            TrackerInput::Dismiss {
                reason: Some("not needed".into()),
            },
        )
        .unwrap();
        assert_eq!(dismissed.state, TrackerIntakeState::Dismissed);

        let closed = apply(Some(waiting), TrackerInput::ItemClosed).unwrap();
        assert_eq!(closed.state, TrackerIntakeState::Closed);
    }
}
