use async_trait::async_trait;
use saka_core::decision::{DecisionOption, Question};
use saka_core::decision_mirror::{DECISION_TOKEN_LEN, generate_token};
use saka_core::event::Event;
use saka_core::ids::{DecisionRequestId, SessionId};
use saka_core::model::RunOwner;
use saka_core::redact::Redactor;
use saka_core::rejection::Rejection;
use saka_core::session::SessionInput;
use saka_core::tracker_intake::{TrackerDecisionMirror, TrackerInput, TrackerIntake};
use saka_core::vocab::{SpecState, TrackerIntakeState};
use saka_ports::{AskRefusal, Asked, Decisions};
use saka_store::tracker_intake as tracker_rows;
use saka_store::{Batch, read};

use crate::action::Action;
use crate::{Cause, Engine, EngineError, Extra, Result, Shows};

pub const AGENT_ACTOR: &str = "agent:decision";

fn redacted(question: Question, redactor: &Redactor) -> Question {
    let clean = |text: &str| redactor.text(text).into_owned();
    Question {
        question: clean(&question.question),
        options: question
            .options
            .iter()
            .map(|o| DecisionOption {
                label: clean(&o.label),
                detail: o.detail.as_deref().map(clean),
            })
            .collect(),
        context: question.context.as_deref().map(clean),
    }
}

fn refusal(error: &EngineError) -> AskRefusal {
    match error {
        EngineError::Rejected(Rejection::DecisionOnePerSession) => AskRefusal::OnePerSession,
        EngineError::Rejected(Rejection::DecisionLimitReached) => AskRefusal::LimitReached,
        EngineError::Rejected(Rejection::Invalid { .. }) => AskRefusal::InvalidInput,
        EngineError::Rejected(Rejection::InvalidState { .. } | Rejection::NotFound) => {
            AskRefusal::SessionNotRunning
        }
        _ => AskRefusal::Unavailable,
    }
}

impl Engine {
    pub fn answer_decision(
        &self,
        id: DecisionRequestId,
        option: Option<u32>,
        note: Option<String>,
        cause: &Cause,
    ) -> Result<()> {
        self.answer_decision_with(id, option, note, crate::OPERATOR, cause, None)
            .map(|_| ())
    }

    pub fn answer_decision_with(
        &self,
        id: DecisionRequestId,
        option: Option<u32>,
        note: Option<String>,
        actor: &str,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        self.answer_decision_internal(id, option, note, actor, None, cause, action)
    }

    pub(crate) fn answer_decision_from_tracker(
        &self,
        id: DecisionRequestId,
        option: Option<u32>,
        note: Option<String>,
        actor: &str,
        reply_signal_id: String,
        cause: &Cause,
    ) -> Result<Vec<Event>> {
        self.answer_decision_internal(id, option, note, actor, Some(reply_signal_id), cause, None)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "internal helper threads reply_signal_id and action cleanly"
    )]
    fn answer_decision_internal(
        &self,
        id: DecisionRequestId,
        option: Option<u32>,
        note: Option<String>,
        actor: &str,
        reply_signal_id: Option<String>,
        cause: &Cause,
        action: Option<&Action<'_>>,
    ) -> Result<Vec<Event>> {
        let owner = self
            .store
            .read(|c| read::decision_owner(c, id))?
            .ok_or(EngineError::Rejected(Rejection::DecisionNotFound))?;
        let input = SessionInput::AnswerDecision {
            decision_id: id,
            option,
            note,
            actor: actor.to_string(),
        };
        let extra = Extra {
            action: action.map(|a| (a, Shows::Decision(id))),
            ..Extra::default()
        };
        let events = self.decide_owner(owner, input, cause, extra)?;
        self.finalize_decision_mirror(id, option, actor, reply_signal_id, cause)?;
        Ok(events)
    }

    fn linked_tracker_intake(&self, owner: &RunOwner) -> Result<Option<TrackerIntake>> {
        self.store
            .read(|c| match owner {
                RunOwner::DraftAttempt { spec_draft_id, .. } => {
                    tracker_rows::of_draft(c, *spec_draft_id)
                }
                RunOwner::StageRun { work_item_id, .. } => {
                    let Some(task) = read::load_task(c, *work_item_id, &self.cfg.workflow_policy)?
                    else {
                        return Ok(None);
                    };
                    match task.item.spec_id {
                        Some(spec_id) => tracker_rows::of_spec(c, spec_id),
                        None => Ok(None),
                    }
                }
            })
            .map_err(Into::into)
    }

    fn mirror_opened_decision(
        &self,
        owner: &RunOwner,
        decision_id: DecisionRequestId,
        question: &Question,
        cause: &Cause,
    ) -> Result<()> {
        let Some(intake) = self.linked_tracker_intake(owner)? else {
            return Ok(());
        };
        if !intake.is_live() {
            return Ok(());
        }
        let can_mirror = self
            .ports
            .tracker
            .capabilities(&intake.integration_id)
            .is_some_and(|c| c.decision_replies);
        if !can_mirror {
            return Ok(());
        }
        let mut entropy = [0u8; DECISION_TOKEN_LEN];
        self.ports.entropy.fill(&mut entropy)?;
        let token = generate_token(entropy);

        let _guard = self.locked()?;
        let Some(fresh) = self.store.read(|c| tracker_rows::load(c, intake.id))? else {
            return Ok(());
        };
        if !fresh.is_live() {
            return Ok(());
        }
        let now = self.now();
        let mut batch = Batch::new(now);
        let after = if matches!(
            fresh.state,
            TrackerIntakeState::Drafting
                | TrackerIntakeState::InProgress
                | TrackerIntakeState::InReview
        ) {
            self.tracker_step(
                &mut batch,
                Some(&fresh),
                TrackerInput::DecisionOpened,
                cause,
            )?
        } else {
            fresh
        };
        batch.tracker_decision_mirrors.push(TrackerDecisionMirror {
            decision_id,
            intake_id: after.id,
            token: token.clone(),
            posted_comment_id: None,
            reply_signal_id: None,
            reply_actor: None,
            posted_at: None,
            answered_at: None,
        });
        let mirrored = Event::TrackerDecisionMirrored {
            intake_id: after.id,
            decision_id,
            token: token.clone(),
        };
        self.push_event(&mut batch, &mirrored, Some(after.project_id), cause, now);
        self.push_tracker_decision_comment(
            &mut batch,
            &after,
            decision_id,
            &token,
            question,
            cause,
        );
        self.commit(&batch)?;
        Ok(())
    }

    fn finalize_decision_mirror(
        &self,
        decision_id: DecisionRequestId,
        option: Option<u32>,
        actor: &str,
        reply_signal_id: Option<String>,
        cause: &Cause,
    ) -> Result<()> {
        let _guard = self.locked()?;
        let Some(mut mirror) = self
            .store
            .read(|c| tracker_rows::load_decision_mirror(c, decision_id))?
        else {
            return Ok(());
        };
        if mirror.answered_at.is_some() {
            return Ok(());
        }
        let now = self.now();
        let Some(intake) = self
            .store
            .read(|c| tracker_rows::load(c, mirror.intake_id))?
        else {
            return Ok(());
        };
        mirror.answered_at = Some(now);
        mirror.reply_actor = Some(actor.to_string());
        mirror.reply_signal_id = reply_signal_id;
        let token = mirror.token.clone();

        let mut batch = Batch::new(now);
        batch.tracker_decision_mirrors.push(mirror);
        let answered_event = Event::TrackerDecisionAnswered {
            intake_id: intake.id,
            decision_id,
            token: token.clone(),
            actor: actor.to_string(),
        };
        self.push_event(
            &mut batch,
            &answered_event,
            Some(intake.project_id),
            cause,
            now,
        );

        let other_open_mirrors = self
            .store
            .read(|c| tracker_rows::open_decision_mirrors(c, intake.id))?
            .into_iter()
            .any(|m| m.decision_id != decision_id);

        let after = if intake.state == TrackerIntakeState::AwaitingDecision && !other_open_mirrors {
            let spec_approved = match intake.spec_id {
                Some(spec_id) => self
                    .store
                    .read(|c| read::load_spec(c, spec_id))?
                    .is_some_and(|s| matches!(s.state, SpecState::Approved | SpecState::Shipped)),
                None => false,
            };
            match self.tracker_step(
                &mut batch,
                Some(&intake),
                TrackerInput::DecisionResolved { spec_approved },
                cause,
            ) {
                Ok(updated) => updated,
                Err(EngineError::Rejected(_)) => intake,
                Err(e) => return Err(e),
            }
        } else {
            intake
        };

        if !actor.starts_with("tracker:") {
            let decision = self
                .store
                .read(|c| saka_store::list::load_decision(c, decision_id))?
                .map(|(d, _)| d);
            let chosen = option.and_then(|idx| {
                decision
                    .as_ref()
                    .and_then(|d| d.options.get(idx as usize))
                    .map(|opt| (idx, opt.label.as_str()))
            });
            self.push_tracker_inbox_confirmation(
                &mut batch,
                &after,
                decision_id,
                &saka_core::decision_mirror::format_inbox_confirmation(&token, chosen, actor),
                cause,
            );
        }

        self.commit(&batch)?;
        Ok(())
    }
}

#[async_trait]
impl Decisions for Engine {
    async fn ask(
        &self,
        session: SessionId,
        question: Question,
    ) -> std::result::Result<Asked, AskRefusal> {
        let owner = self
            .store
            .read(|c| read::session_owner(c, session))
            .map_err(|_| AskRefusal::Unavailable)?
            .ok_or(AskRefusal::SessionNotRunning)?;
        let redactor = self
            .store
            .read(|c| read::session_project(c, session))
            .map_err(|_| AskRefusal::Unavailable)?
            .ok_or(AskRefusal::SessionNotRunning)
            .and_then(|project| {
                self.project_redactor(project).map_err(|e| {
                    tracing::warn!(session_id = %session, code = %e.code, "decision request failed");
                    AskRefusal::Unavailable
                })
            })?;
        let decision_id = DecisionRequestId(self.new_id());
        let clean_question = redacted(question, &redactor);
        let input = SessionInput::AskDecision {
            decision_id,
            question: clean_question.clone(),
        };
        let cause = self.cause(AGENT_ACTOR);
        match self.decide_owner(owner, input, &cause, Extra::default()) {
            Ok(_) => {
                if let Err(err) =
                    self.mirror_opened_decision(&owner, decision_id, &clean_question, &cause)
                {
                    tracing::warn!(
                        decision_id = %decision_id,
                        error = %err,
                        "intake.tracker.decision_mirror_failed"
                    );
                }
                Ok(Asked { decision_id })
            }
            Err(error) => {
                let refusal = refusal(&error);
                if refusal == AskRefusal::Unavailable {
                    tracing::warn!(session_id = %session, error = %error, "decision request failed");
                }
                Err(refusal)
            }
        }
    }
}
