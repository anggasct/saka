use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::authorship::SessionAuthor;
use crate::decision::DecisionOption;
use crate::deploy::{CheckRecord, Verification};
use crate::environment::VerifySpec;
use crate::gate::Check;
use crate::hook::HookContext;
use crate::ids::{
    BlockerId, ChangeRequestId, CredentialId, DecisionRequestId, DeploymentId, DeviceId,
    EnvironmentId, GateResultId, HookRunId, InboxItemId, IncidentId, IssueIntakeId, LoginSessionId,
    PairingId, PermissionRequestId, PermissionRuleId, ProjectId, RegressionCheckId, RepoId,
    ReviewId, SessionId, SpecDraftAttemptId, SpecDraftId, SpecId, SpecRevisionId, StageRunId,
    UsageRecordId, UserId, UserLinkAuthorizationId, UserLinkId, WorkItemId,
};
use crate::job::JobKind;
use crate::model::{
    Budget, Coded, ContextRef, DependsOn, DocsCheckout, DraftDocument, FixRound, PassedAfterRerun,
    ProjectRepo, RegressionRun, RunOwner, SpecLink, ToolchainUse,
};
use crate::review::Finding;
use crate::time::Timestamp;
use crate::vocab::{
    AuthorizationState, AuthorshipMode, BlockerCode, BlockerResolution, BudgetDimension,
    ChangeCredentialKind, ChangeRole, DeployActionKind, DeployCause, DeployGateState, DeployPhase,
    DeviceKind, DraftFailureCode, DraftLocale, DraftMode, Effect, ExternalCause, GateOutcome,
    GateSource, HookActionKind, HookEvent, HookMode, HookRunState, InboxSubject, IncidentCause,
    IncidentResolution, IncidentSeverity, IncidentState, InstanceRole, InterruptBy, IssueCause,
    IssueClosedBy, IssueIntakeState, IssueLane, LintOutcome, LintScope, MatchKind, MergeMethod,
    OnFailure, PairingPurpose, PermissionState, ProjectRole, RegressionOutcome, RelinkCause,
    ReloadTrigger, ResumeCause, ResumeReason, ReviewBasis, ReviewEvent, ReviewOutcome,
    SessionState, SignalStatus, SpecOrigin, Stage, StagePhase, SupersedeReason, TargetKind,
    TokenInvalidCause, Trigger, WorkKind,
};
use crate::workflow::Workflow;

fn empty_context_hash() -> String {
    EMPTY_CONTEXT_HASH.to_string()
}

pub const EMPTY_CONTEXT_HASH: &str =
    "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn scm_source() -> GateSource {
    GateSource::Scm
}

fn first_parser_version() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload")]
pub enum Event {
    #[serde(rename = "workspace.repo.registered")]
    RepoRegistered {
        repo_id: RepoId,
        integration_id: String,
        provider: String,
        full_name: String,
        url: String,
        default_branch: String,
    },
    #[serde(rename = "workspace.project.registered")]
    ProjectRegistered {
        project_id: ProjectId,
        name: String,
        workspace_repo_id: RepoId,
        project_path: String,
        base_branch: String,
        config_commit: String,
        config_sha256: String,
        workflow: Workflow,
        hook_skip: Vec<String>,
        verify: BTreeMap<String, VerifySpec>,
        repos: Vec<ProjectRepo>,
    },
    #[serde(rename = "workspace.project.config_changed")]
    ProjectConfigChanged {
        project_id: ProjectId,
        name: String,
        config_commit: String,
        config_sha256: String,
        workflow: Workflow,
        hook_skip: Vec<String>,
        verify: BTreeMap<String, VerifySpec>,
        repos: Vec<ProjectRepo>,
        trigger: ReloadTrigger,
    },
    #[serde(rename = "workspace.project.config_rejected")]
    ProjectConfigRejected {
        project_id: ProjectId,
        commit: String,
        code: String,
        params: Value,
        trigger: ReloadTrigger,
    },
    #[serde(rename = "workspace.project.config_error_cleared")]
    ProjectConfigErrorCleared {
        project_id: ProjectId,
        commit: String,
    },
    #[serde(rename = "workspace.project.removed")]
    ProjectRemoved {
        project_id: ProjectId,
        reason: String,
        actor: String,
    },
    #[serde(rename = "workspace.project.restored")]
    ProjectRestored {
        project_id: ProjectId,
        name: String,
        base_branch: String,
        config_commit: String,
        config_sha256: String,
        workflow: Workflow,
        hook_skip: Vec<String>,
        verify: BTreeMap<String, VerifySpec>,
        repos: Vec<ProjectRepo>,
    },
    #[serde(rename = "workspace.project.authorship_set")]
    ProjectAuthorshipSet {
        project_id: ProjectId,
        mode: AuthorshipMode,
    },
    #[serde(rename = "workspace.project.user_token_set")]
    ProjectUserTokenSet {
        project_id: ProjectId,
        integration_id: String,
        provider_user_id: u64,
        login: String,
        expires_at: Option<Timestamp>,
    },
    #[serde(rename = "workspace.project.user_token_removed")]
    ProjectUserTokenRemoved { project_id: ProjectId },
    #[serde(rename = "workspace.project.user_token_invalidated")]
    ProjectUserTokenInvalidated {
        project_id: ProjectId,
        cause: TokenInvalidCause,
    },
    #[serde(rename = "workspace.secret.set")]
    SecretSet { project_id: ProjectId, name: String },
    #[serde(rename = "workspace.secret.removed")]
    SecretRemoved { project_id: ProjectId, name: String },
    #[serde(rename = "workspace.doc.committed")]
    DocCommitted {
        project_id: ProjectId,
        path: String,
        commit: String,
        parent: String,
        blob: String,
        bytes: u64,
        created: bool,
    },
    #[serde(rename = "spec.spec.registered")]
    SpecRegistered {
        spec_id: SpecId,
        project_id: ProjectId,
        path: String,
        slug: String,
        origin: SpecOrigin,
    },
    #[serde(rename = "spec.revision.recorded")]
    SpecRevisionRecorded {
        spec_id: SpecId,
        revision_id: SpecRevisionId,
        source_commit: String,
        content_hash: String,
        #[serde(default = "empty_context_hash")]
        context_hash: String,
        #[serde(default)]
        context: Vec<ContextRef>,
        lint_ok: bool,
        issue_codes: Vec<String>,
        title: String,
        reused: bool,
        #[serde(default = "first_parser_version")]
        parser_version: u32,
        #[serde(default)]
        priority: i64,
        kind: WorkKind,
    },
    #[serde(rename = "spec.spec.approved")]
    SpecApproved {
        spec_id: SpecId,
        revision_id: SpecRevisionId,
        reason: Option<String>,
        #[serde(default)]
        priority: i64,
        kind: WorkKind,
        #[serde(default)]
        depends_on: Vec<DependsOn>,
        #[serde(default)]
        previous_revision_id: Option<SpecRevisionId>,
    },
    #[serde(rename = "spec.spec.withdrawn")]
    SpecWithdrawn { spec_id: SpecId, reason: String },
    #[serde(rename = "spec.spec.shipped")]
    SpecShipped {
        spec_id: SpecId,
        revision_id: SpecRevisionId,
    },

    #[serde(rename = "intake.issue.accepted")]
    IssueIntakeAccepted {
        intake_id: IssueIntakeId,
        project_id: ProjectId,
        repo_id: RepoId,
        number: u64,
        url: String,
        title: String,
        author: String,
        lane: IssueLane,
        kind: WorkKind,
        cause: IssueCause,
        actor: String,
    },
    #[serde(rename = "intake.issue.linked")]
    IssueIntakeLinked {
        intake_id: IssueIntakeId,
        spec_id: Option<SpecId>,
        draft_id: Option<SpecDraftId>,
    },
    #[serde(rename = "intake.issue.state_changed")]
    IssueIntakeStateChanged {
        intake_id: IssueIntakeId,
        from: IssueIntakeState,
        to: IssueIntakeState,
    },
    #[serde(rename = "intake.issue.failed")]
    IssueIntakeFailed {
        intake_id: IssueIntakeId,
        code: String,
        params: Value,
    },
    #[serde(rename = "intake.issue.retried")]
    IssueIntakeRetried {
        intake_id: IssueIntakeId,
        retries: u32,
    },
    #[serde(rename = "intake.issue.dismissed")]
    IssueIntakeDismissed {
        intake_id: IssueIntakeId,
        reason: Option<String>,
    },
    #[serde(rename = "intake.issue.comment_posted")]
    IssueIntakeCommentPosted {
        intake_id: IssueIntakeId,
        event: String,
    },
    #[serde(rename = "intake.issue.issue_closed")]
    IssueIntakeIssueClosed {
        intake_id: IssueIntakeId,
        by: IssueClosedBy,
    },
    #[serde(rename = "intake.tracker.accepted")]
    TrackerIntakeAccepted {
        intake_id: IssueIntakeId,
        project_id: ProjectId,
        integration_id: String,
        provider: String,
        container_id: String,
        external_id: String,
        display_key: String,
        repo_id: Option<RepoId>,
        url: String,
        title: String,
        author: String,
        lane: IssueLane,
        kind: WorkKind,
        cause: IssueCause,
        actor: String,
    },
    #[serde(rename = "intake.tracker.linked")]
    TrackerIntakeLinked {
        intake_id: IssueIntakeId,
        spec_id: Option<SpecId>,
        draft_id: Option<SpecDraftId>,
    },
    #[serde(rename = "intake.tracker.state_changed")]
    TrackerIntakeStateChanged {
        intake_id: IssueIntakeId,
        from: IssueIntakeState,
        to: IssueIntakeState,
    },
    #[serde(rename = "intake.tracker.state_synced")]
    TrackerIntakeStateSynced {
        intake_id: IssueIntakeId,
        synced_state: String,
    },
    #[serde(rename = "intake.tracker.failed")]
    TrackerIntakeFailed {
        intake_id: IssueIntakeId,
        code: String,
        params: Value,
    },
    #[serde(rename = "intake.tracker.retried")]
    TrackerIntakeRetried {
        intake_id: IssueIntakeId,
        retries: u32,
    },
    #[serde(rename = "intake.tracker.dismissed")]
    TrackerIntakeDismissed {
        intake_id: IssueIntakeId,
        reason: Option<String>,
    },
    #[serde(rename = "intake.tracker.comment_posted")]
    TrackerIntakeCommentPosted {
        intake_id: IssueIntakeId,
        event: String,
    },
    #[serde(rename = "intake.tracker.link_attached")]
    TrackerIntakeLinkAttached {
        intake_id: IssueIntakeId,
        url: String,
    },
    #[serde(rename = "intake.tracker.item_closed")]
    TrackerIntakeItemClosed {
        intake_id: IssueIntakeId,
        by: IssueClosedBy,
    },
    #[serde(rename = "intake.tracker.decision_mirrored")]
    TrackerDecisionMirrored {
        intake_id: IssueIntakeId,
        decision_id: DecisionRequestId,
        token: String,
    },
    #[serde(rename = "intake.tracker.decision_answered")]
    TrackerDecisionAnswered {
        intake_id: IssueIntakeId,
        decision_id: DecisionRequestId,
        token: String,
        actor: String,
    },

    #[serde(rename = "spec.draft.requested")]
    SpecDraftRequested {
        spec_draft_id: SpecDraftId,
        project_id: ProjectId,
        path: Option<String>,
        slug: Option<String>,
        idea: String,
        locale: DraftLocale,
        mode: DraftMode,
        target_kind: TargetKind,
        kind: WorkKind,
        context_paths: Vec<String>,
        deployment_id: Option<DeploymentId>,
        incident_id: Option<IncidentId>,
    },
    #[serde(rename = "spec.draft.attempt_started")]
    SpecDraftAttemptStarted {
        spec_draft_id: SpecDraftId,
        attempt_id: SpecDraftAttemptId,
        attempt: u32,
        trigger: Trigger,
        reason: Option<String>,
        note: Option<String>,
        budget: Budget,
    },
    #[serde(rename = "spec.draft.packet_rendered")]
    SpecDraftPacketRendered {
        spec_draft_id: SpecDraftId,
        attempt_id: SpecDraftAttemptId,
        base_sha: String,
        packet_sha256: String,
        documents: Vec<DraftDocument>,
        #[serde(default)]
        code_commits: BTreeMap<String, String>,
    },
    #[serde(rename = "spec.draft.linted")]
    SpecDraftLinted {
        spec_draft_id: SpecDraftId,
        attempt_id: SpecDraftAttemptId,
        round: u32,
        session_id: SessionId,
        turn: u32,
        outcome: LintOutcome,
        scope: LintScope,
        files: Option<u32>,
        bytes: Option<u64>,
        content_hash: Option<String>,
        issue_codes: Vec<String>,
        decisions_open: u32,
    },
    #[serde(rename = "spec.draft.awaiting_operator")]
    SpecDraftAwaitingOperator {
        spec_draft_id: SpecDraftId,
        attempt_id: SpecDraftAttemptId,
        round: u32,
    },
    #[serde(rename = "spec.draft.committing")]
    SpecDraftCommitting {
        spec_draft_id: SpecDraftId,
        attempt_id: SpecDraftAttemptId,
        round: u32,
        message: Option<String>,
    },
    #[serde(rename = "spec.draft.succeeded")]
    SpecDraftSucceeded {
        spec_draft_id: SpecDraftId,
        attempt_id: SpecDraftAttemptId,
        spec_id: Option<SpecId>,
        revision_id: Option<SpecRevisionId>,
        commit: Option<String>,
        specs: Vec<crate::model::RegisteredSpec>,
        register_problems: Vec<Value>,
        closed: bool,
    },
    #[serde(rename = "spec.draft.failed")]
    SpecDraftFailed {
        spec_draft_id: SpecDraftId,
        attempt_id: SpecDraftAttemptId,
        code: DraftFailureCode,
        params: Value,
        commit: Option<String>,
    },
    #[serde(rename = "spec.draft.retried")]
    SpecDraftRetried {
        spec_draft_id: SpecDraftId,
        reason: String,
        note: Option<String>,
    },
    #[serde(rename = "spec.draft.cancelled")]
    SpecDraftCancelled {
        spec_draft_id: SpecDraftId,
        reason: String,
    },

    #[serde(rename = "delivery.work_item.created")]
    WorkItemCreated {
        work_item_id: WorkItemId,
        project_id: ProjectId,
        spec_id: SpecId,
        spec_revision_id: SpecRevisionId,
        step_id: String,
        step_index: u32,
        task_key: String,
        work: String,
        branch: String,
        repo_id: RepoId,
        priority: i64,
        kind: WorkKind,
    },
    #[serde(rename = "delivery.work_item.repinned")]
    WorkItemRepinned {
        work_item_id: WorkItemId,
        spec_revision_id: SpecRevisionId,
        step_index: u32,
        work: String,
        repo_id: RepoId,
        priority: i64,
        kind: WorkKind,
        restored: bool,
    },
    #[serde(rename = "delivery.work_item.superseded")]
    WorkItemSuperseded {
        work_item_id: WorkItemId,
        spec_revision_id: SpecRevisionId,
        reason: SupersedeReason,
    },
    #[serde(rename = "delivery.work_item.admitted")]
    WorkItemAdmitted { work_item_id: WorkItemId },
    #[serde(rename = "delivery.stage_run.created")]
    StageRunCreated {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        stage: Stage,
        attempt: u32,
        trigger: Trigger,
        entry_phase: StagePhase,
        reason: Option<String>,
        retry_of: Option<Coded>,
        budget: Option<Budget>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head_sha: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fix: Option<FixRound>,
    },
    #[serde(rename = "delivery.stage_run.cancelled")]
    StageRunCancelled {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        reason: String,
    },
    #[serde(rename = "delivery.external_change.accepted")]
    ExternalChangeAccepted {
        work_item_id: WorkItemId,
        project_id: ProjectId,
        repo_id: RepoId,
        task_key: String,
        title: String,
        branch: String,
        change_request_id: ChangeRequestId,
        number: u64,
        url: String,
        base_branch: String,
        head_sha: String,
        author: String,
        from_fork: bool,
        draft: bool,
        spec: Option<SpecLink>,
        cause: ExternalCause,
        actor: Option<String>,
    },
    #[serde(rename = "delivery.stage_run.phase_changed")]
    StagePhaseChanged {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        phase: StagePhase,
        head_sha: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        docs_head_sha: Option<String>,
    },
    #[serde(rename = "delivery.stage_run.succeeded")]
    StageRunSucceeded {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        head_sha: Option<String>,
    },
    #[serde(rename = "delivery.review.recorded")]
    ReviewRecorded {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        review_id: ReviewId,
        session_id: SessionId,
        head_sha: String,
        outcome: ReviewOutcome,
        basis: ReviewBasis,
        summary: String,
        findings: Vec<Finding>,
        questions: Vec<String>,
    },
    #[serde(rename = "delivery.review.posted")]
    ReviewPosted {
        work_item_id: WorkItemId,
        review_id: ReviewId,
        event: ReviewEvent,
        url: Option<String>,
    },
    #[serde(rename = "delivery.regression.requested")]
    RegressionRequested {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        regression_check_id: RegressionCheckId,
        commit_sha: String,
        base_sha: String,
        attempt: u32,
    },
    #[serde(rename = "delivery.regression.observed")]
    RegressionObserved {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        regression_check_id: RegressionCheckId,
        outcome: RegressionOutcome,
        checks: Vec<RegressionRun>,
        paths: Vec<String>,
    },
    #[serde(rename = "delivery.regression.branch_reset")]
    RegressionBranchReset {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        old_head_sha: String,
        base_sha: String,
    },
    #[serde(rename = "delivery.regression.delivered")]
    RegressionDelivered {
        work_item_id: WorkItemId,
        regression_check_id: RegressionCheckId,
    },
    #[serde(rename = "delivery.gate.observed")]
    GateObserved {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        gate_result_id: GateResultId,
        #[serde(default = "scm_source")]
        source: GateSource,
        head_sha: String,
        outcome: GateOutcome,
        checks: Vec<Check>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        passed_after_rerun: Option<PassedAfterRerun>,
    },
    #[serde(rename = "delivery.gate.rerun_requested")]
    CiRerunRequested {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        head_sha: String,
        number: u32,
        checks: Vec<String>,
        manual: bool,
    },
    #[serde(rename = "delivery.gate.rerun_settled")]
    CiRerunSettled {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        head_sha: String,
        number: u32,
        rerun: Vec<String>,
        unsupported: Vec<String>,
    },
    #[serde(rename = "delivery.gate.started")]
    GateStarted {
        work_item_id: WorkItemId,
        stage_run_id: StageRunId,
        gate_result_id: GateResultId,
        source: GateSource,
        head_sha: String,
    },
    #[serde(rename = "delivery.merge.requested")]
    MergeRequested {
        work_item_id: WorkItemId,
        head_sha: String,
        merge_method: MergeMethod,
        reason: Option<String>,
    },
    #[serde(rename = "delivery.merge.rebased")]
    MergeRebased {
        work_item_id: WorkItemId,
        from_sha: String,
        head_sha: String,
        base_sha: String,
        base_branch: String,
    },
    #[serde(rename = "delivery.merge.enqueued")]
    MergeEnqueued {
        work_item_id: WorkItemId,
        head_sha: String,
    },
    #[serde(rename = "delivery.merge.dequeued")]
    MergeDequeued {
        work_item_id: WorkItemId,
        reason: String,
    },
    #[serde(rename = "delivery.work_item.blocked")]
    WorkItemBlocked {
        work_item_id: WorkItemId,
        stage_run_id: Option<StageRunId>,
        blocker_id: BlockerId,
        code: BlockerCode,
        params: Value,
        stage: Option<Stage>,
        phase: Option<StagePhase>,
    },
    #[serde(rename = "delivery.blocker.resolved")]
    BlockerResolved {
        work_item_id: WorkItemId,
        blocker_id: BlockerId,
        resolution: BlockerResolution,
        reason: Option<String>,
    },
    #[serde(rename = "delivery.work_item.awaiting_start")]
    WorkItemAwaitingStart { work_item_id: WorkItemId },
    #[serde(rename = "delivery.work_item.start_approved")]
    WorkItemStartApproved { work_item_id: WorkItemId },
    #[serde(rename = "delivery.work_item.cancelled")]
    WorkItemCancelled {
        work_item_id: WorkItemId,
        reason: String,
    },
    #[serde(rename = "delivery.work_item.taken_over")]
    WorkItemTakenOver {
        work_item_id: WorkItemId,
        reason: String,
        stage: Option<Stage>,
        phase: Option<StagePhase>,
    },
    #[serde(rename = "delivery.work_item.returned")]
    WorkItemReturned {
        work_item_id: WorkItemId,
        reason: String,
        stage: Stage,
    },
    #[serde(rename = "delivery.work_item.revert_requested")]
    WorkItemRevertRequested {
        work_item_id: WorkItemId,
        revert_id: WorkItemId,
        reason: String,
    },
    #[serde(rename = "delivery.work_item.revert_created")]
    WorkItemRevertCreated {
        work_item_id: WorkItemId,
        project_id: ProjectId,
        repo_id: RepoId,
        revert_of: WorkItemId,
        revert_of_key: String,
        task_key: String,
        work: String,
        branch: String,
        priority: i64,
        reason: String,
    },
    #[serde(rename = "delivery.work_item.redo_requested")]
    WorkItemRedoRequested {
        work_item_id: WorkItemId,
        redo_id: WorkItemId,
        reason: String,
    },
    #[serde(rename = "delivery.work_item.redo_created")]
    WorkItemRedoCreated {
        work_item_id: WorkItemId,
        project_id: ProjectId,
        spec_id: SpecId,
        spec_revision_id: SpecRevisionId,
        step_id: String,
        step_index: u32,
        repo_id: RepoId,
        kind: WorkKind,
        priority: i64,
        redo_of: WorkItemId,
        redo_of_key: String,
        task_key: String,
        work: String,
        branch: String,
        reason: String,
        note: Option<String>,
    },
    #[serde(rename = "delivery.work_item.reverted")]
    WorkItemReverted {
        work_item_id: WorkItemId,
        revert_id: WorkItemId,
        merge_commit_sha: String,
    },
    #[serde(rename = "delivery.work_item.done")]
    WorkItemDone {
        work_item_id: WorkItemId,
        merge_commit_sha: String,
    },

    #[serde(rename = "runtime.environment.prepared")]
    EnvironmentPrepared {
        owner: RunOwner,
        environment_id: EnvironmentId,
        repo_id: RepoId,
        root_path: String,
        worktree_path: String,
        branch: Option<String>,
        base_sha: String,
        port_start: Option<u16>,
        port_count: Option<u16>,
        recipe: Option<Value>,
        recipe_sha256: Option<String>,
        setup: Vec<Value>,
        #[serde(default)]
        toolchains: Vec<ToolchainUse>,
        path_scope: Vec<String>,
        docs: Option<Box<DocsCheckout>>,
    },
    #[serde(rename = "runtime.environment.torn_down")]
    EnvironmentTornDown {
        owner: RunOwner,
        environment_id: EnvironmentId,
        teardown_failures: Vec<Value>,
    },
    #[serde(rename = "runtime.environment.teardown_failed")]
    EnvironmentTeardownFailed {
        owner: RunOwner,
        environment_id: EnvironmentId,
        error: Coded,
    },
    #[serde(rename = "runtime.session.started")]
    SessionStarted {
        owner: RunOwner,
        session_id: SessionId,
        environment_id: EnvironmentId,
        cli: String,
        cli_version: Option<String>,
        model: Option<String>,
        account: String,
        runner_unit: String,
        socket_path: String,
        log_path: String,
        resumed_from_session_id: Option<SessionId>,
        resume_cause: Option<ResumeCause>,
        author: SessionAuthor,
    },
    #[serde(rename = "runtime.session.reattached")]
    SessionReattached {
        owner: RunOwner,
        session_id: SessionId,
        runner_version: String,
        from_offset: u64,
    },
    #[serde(rename = "runtime.session.steered")]
    SessionSteered {
        owner: RunOwner,
        session_id: SessionId,
        text: String,
        turn: u32,
        n: u32,
    },
    #[serde(rename = "runtime.session.interrupt_requested")]
    SessionInterruptRequested {
        owner: RunOwner,
        session_id: SessionId,
        actor: InterruptBy,
        turn: u32,
    },
    #[serde(rename = "runtime.session.stop_requested")]
    SessionStopRequested {
        owner: RunOwner,
        session_id: SessionId,
        reason: String,
    },
    #[serde(rename = "runtime.session.initialized")]
    SessionInitialized {
        owner: RunOwner,
        session_id: SessionId,
        cli_session_id: String,
        model: Option<String>,
    },
    #[serde(rename = "runtime.session.state_changed")]
    SessionStateChanged {
        owner: RunOwner,
        session_id: SessionId,
        state: SessionState,
        running_ms: i64,
    },
    #[serde(rename = "runtime.session.turn_requested")]
    SessionTurnRequested {
        owner: RunOwner,
        session_id: SessionId,
        turn: u32,
        prompt: Prompt,
    },
    #[serde(rename = "runtime.session.turn_ended")]
    SessionTurnEnded {
        owner: RunOwner,
        session_id: SessionId,
        turn: u32,
        status: String,
        cost_usd_micros: Option<i64>,
        input_tokens: Option<i64>,
        output_tokens: Option<i64>,
        running_ms: i64,
        account: String,
        usage_record_id: UsageRecordId,
    },
    #[serde(rename = "runtime.session.ended")]
    SessionEnded {
        owner: RunOwner,
        session_id: SessionId,
        end_reason: Coded,
    },
    #[serde(rename = "runtime.session.lost")]
    SessionLost {
        owner: RunOwner,
        session_id: SessionId,
        cause: String,
    },
    #[serde(rename = "runtime.permission.requested")]
    PermissionRequested {
        owner: RunOwner,
        session_id: SessionId,
        permission_request_id: PermissionRequestId,
        cli_request_id: String,
        tool: String,
        summary: String,
        input: Value,
    },
    #[serde(rename = "runtime.permission.answered")]
    PermissionAnswered {
        owner: RunOwner,
        permission_request_id: PermissionRequestId,
        state: PermissionState,
        answer_source: String,
        message: Option<String>,
    },
    #[serde(rename = "runtime.permission.delivered")]
    PermissionDelivered {
        owner: RunOwner,
        permission_request_id: PermissionRequestId,
    },
    #[serde(rename = "runtime.decision.asked")]
    DecisionAsked {
        owner: RunOwner,
        session_id: SessionId,
        decision_id: DecisionRequestId,
        question: String,
        context: Option<String>,
        options: Vec<DecisionOption>,
        expires_at: Timestamp,
    },
    #[serde(rename = "runtime.decision.answered")]
    DecisionAnswered {
        owner: RunOwner,
        decision_id: DecisionRequestId,
        option: Option<u32>,
        note: Option<String>,
        answered_by: String,
    },
    #[serde(rename = "runtime.decision.delivered")]
    DecisionDelivered {
        owner: RunOwner,
        decision_id: DecisionRequestId,
    },
    #[serde(rename = "runtime.decision.expired")]
    DecisionExpired {
        owner: RunOwner,
        decision_id: DecisionRequestId,
        cause: String,
    },
    #[serde(rename = "runtime.permission_rule.added")]
    PermissionRuleAdded {
        rule_id: PermissionRuleId,
        project_id: ProjectId,
        owner: Option<RunOwner>,
        effect: Effect,
        tool: String,
        match_kind: MatchKind,
        command: Option<String>,
        path: Option<String>,
        note: Option<String>,
        permission_request_id: Option<PermissionRequestId>,
        created_by: String,
    },
    #[serde(rename = "runtime.permission_rule.revoked")]
    PermissionRuleRevoked {
        rule_id: PermissionRuleId,
        project_id: ProjectId,
        reason: String,
    },
    #[serde(rename = "runtime.budget.warned")]
    BudgetWarned {
        owner: RunOwner,
        dimension: BudgetDimension,
        used: Value,
        limit: Value,
    },
    #[serde(rename = "runtime.quota.observed")]
    QuotaObserved {
        owner: RunOwner,
        session_id: SessionId,
        account: String,
        window: String,
        utilization: f64,
        status: String,
        resets_at: Option<Timestamp>,
    },

    #[serde(rename = "scm.branch.pushed")]
    BranchPushed {
        work_item_id: WorkItemId,
        target: ChangeRole,
        branch: String,
        sha: String,
    },
    #[serde(rename = "scm.change_request.opened")]
    ChangeRequestOpened {
        work_item_id: WorkItemId,
        change_request_id: ChangeRequestId,
        role: ChangeRole,
        repo_id: RepoId,
        number: u64,
        url: String,
        head_branch: String,
        base_branch: String,
        head_sha: String,
        opened_with: ChangeCredentialKind,
    },
    #[serde(rename = "scm.change_request.updated")]
    ChangeRequestUpdated {
        work_item_id: WorkItemId,
        change_request_id: ChangeRequestId,
        role: ChangeRole,
        head_sha: String,
        replaced_head_sha: Option<String>,
    },
    #[serde(rename = "scm.change_request.head_confirmed")]
    ChangeRequestHeadConfirmed {
        work_item_id: WorkItemId,
        change_request_id: ChangeRequestId,
        role: ChangeRole,
    },
    #[serde(rename = "delivery.change_request.update_requested")]
    ChangeRequestUpdateRequested {
        work_item_id: WorkItemId,
        change_request_id: ChangeRequestId,
        expected_head_sha: String,
    },
    #[serde(rename = "delivery.change_request.branch_updated")]
    ChangeRequestBranchUpdated {
        work_item_id: WorkItemId,
        change_request_id: ChangeRequestId,
        from_head_sha: String,
        head_sha: String,
    },
    #[serde(rename = "scm.change_request.merged")]
    ChangeRequestMerged {
        work_item_id: WorkItemId,
        change_request_id: ChangeRequestId,
        role: ChangeRole,
        merge_commit_sha: String,
        merged_at: Option<Timestamp>,
        merged_by_saka: bool,
    },
    #[serde(rename = "scm.change_request.closed")]
    ChangeRequestClosed {
        work_item_id: WorkItemId,
        change_request_id: ChangeRequestId,
        role: ChangeRole,
    },
    #[serde(rename = "delivery.docs_change.skipped")]
    DocsChangeSkipped {
        work_item_id: WorkItemId,
        change_request_id: ChangeRequestId,
        number: u64,
        reason: String,
    },
    #[serde(rename = "engine.job.exhausted")]
    JobExhausted {
        job_id: uuid::Uuid,
        kind: JobKind,
        last_error: Coded,
    },
    #[serde(rename = "scm.user_link.authorization_started")]
    UserLinkAuthorizationStarted {
        authorization_id: UserLinkAuthorizationId,
        integration_id: String,
        expires_at: Timestamp,
    },
    #[serde(rename = "scm.user_link.authorization_slowed")]
    UserLinkAuthorizationSlowed {
        authorization_id: UserLinkAuthorizationId,
        interval_secs: u32,
    },
    #[serde(rename = "scm.user_link.authorization_ended")]
    UserLinkAuthorizationEnded {
        authorization_id: UserLinkAuthorizationId,
        state: AuthorizationState,
        failure: Option<Coded>,
    },
    #[serde(rename = "scm.user_link.linked")]
    UserLinked {
        link_id: UserLinkId,
        integration_id: String,
        authorization_id: UserLinkAuthorizationId,
        provider_user_id: u64,
        login: String,
        replaced_login: Option<String>,
    },
    #[serde(rename = "scm.user_link.refreshed")]
    UserLinkRefreshed {
        link_id: UserLinkId,
        access_expires_at: Timestamp,
        refresh_expires_at: Timestamp,
    },
    #[serde(rename = "scm.user_link.relink_required")]
    UserLinkRelinkRequired {
        link_id: UserLinkId,
        cause: RelinkCause,
    },
    #[serde(rename = "scm.user_link.removed")]
    UserLinkRemoved { link_id: UserLinkId },

    #[serde(rename = "delivery.hook_run.queued")]
    HookRunQueued {
        hook_run_id: HookRunId,
        project_id: ProjectId,
        hook: String,
        action: HookActionKind,
        mode: HookMode,
        trigger: HookEvent,
        work_item_id: Option<WorkItemId>,
        spec_id: Option<SpecId>,
        repo_id: Option<RepoId>,
        sha: Option<String>,
        context: HookContext,
        source_event_id: Uuid,
        rerun_of: Option<HookRunId>,
    },
    #[serde(rename = "deploy.deployment.queued")]
    DeploymentQueued {
        deployment_id: DeploymentId,
        project_id: ProjectId,
        repo_id: RepoId,
        environment: String,
        branch: String,
        cause: DeployCause,
        action: DeployActionKind,
        target_url: Option<String>,
        on_failure: OnFailure,
        actor: Option<String>,
        reason: Option<String>,
    },
    #[serde(rename = "deploy.deployment.joined")]
    DeploymentJoined {
        deployment_id: DeploymentId,
        change_request_id: ChangeRequestId,
    },
    #[serde(rename = "deploy.deployment.started")]
    DeploymentStarted {
        deployment_id: DeploymentId,
        sha: String,
        previous_sha: Option<String>,
    },
    #[serde(rename = "deploy.deployment.phase_changed")]
    DeploymentPhaseChanged {
        deployment_id: DeploymentId,
        to: DeployPhase,
        verification: Option<Verification>,
    },
    #[serde(rename = "deploy.deployment.check_finished")]
    DeploymentCheckFinished {
        deployment_id: DeploymentId,
        check: CheckRecord,
    },
    #[serde(rename = "deploy.deployment.succeeded")]
    DeploymentSucceeded { deployment_id: DeploymentId },
    #[serde(rename = "deploy.deployment.failed")]
    DeploymentFailed {
        deployment_id: DeploymentId,
        phase: DeployPhase,
        error: Coded,
    },
    #[serde(rename = "deploy.deployment.cancelled")]
    DeploymentCancelled {
        deployment_id: DeploymentId,
        reason: String,
        actor: Option<String>,
    },
    #[serde(rename = "delivery.deploy_gate.changed")]
    DeployGateChanged {
        work_item_id: WorkItemId,
        environment: String,
        state: DeployGateState,
        deployment_id: Option<DeploymentId>,
        reason: Option<String>,
    },
    #[serde(rename = "incident.incident.opened")]
    IncidentOpened {
        incident_id: IncidentId,
        project_id: ProjectId,
        source: String,
        fingerprint: String,
        severity: IncidentSeverity,
        signal_status: SignalStatus,
        title: String,
        summary: String,
        environment: Option<String>,
        url: Option<String>,
        labels: BTreeMap<String, String>,
        started_at: Option<Timestamp>,
        deployment_id: Option<DeploymentId>,
    },
    #[serde(rename = "incident.incident.updated")]
    IncidentUpdated {
        incident_id: IncidentId,
        occurrences: u32,
        severity: IncidentSeverity,
        signal_status: SignalStatus,
    },
    #[serde(rename = "incident.incident.state_changed")]
    IncidentStateChanged {
        incident_id: IncidentId,
        from: IncidentState,
        to: IncidentState,
        cause: IncidentCause,
        resolution: Option<IncidentResolution>,
        reason: Option<String>,
        actor: Option<String>,
    },
    #[serde(rename = "incident.incident.linked")]
    IncidentLinked {
        incident_id: IncidentId,
        draft_id: Option<SpecDraftId>,
        revert_id: Option<WorkItemId>,
    },
    #[serde(rename = "delivery.inbox_item.dismissed")]
    InboxItemDismissed {
        inbox_item_id: InboxItemId,
        project_id: ProjectId,
        subject: InboxSubject,
        source_id: String,
        reason: String,
    },
    #[serde(rename = "delivery.inbox_item.assigned")]
    InboxItemAssigned {
        inbox_item_id: InboxItemId,
        project_id: ProjectId,
        assignee_user_id: Option<UserId>,
    },
    #[serde(rename = "identity.pairing.created")]
    PairingCreated {
        pairing_id: PairingId,
        purpose: PairingPurpose,
        expires_at: Timestamp,
        created_by: String,
    },
    #[serde(rename = "identity.device.paired")]
    DevicePaired {
        device_id: DeviceId,
        name: String,
        kind: DeviceKind,
        pairing_id: Option<PairingId>,
    },
    #[serde(rename = "identity.device.revoked")]
    DeviceRevoked { device_id: DeviceId },
    #[serde(rename = "identity.credential.registered")]
    CredentialRegistered {
        credential_id: CredentialId,
        name: String,
        pairing_id: Option<PairingId>,
    },
    #[serde(rename = "identity.credential.revoked")]
    CredentialRevoked { credential_id: CredentialId },
    #[serde(rename = "identity.session.opened")]
    LoginSessionOpened {
        session_id: LoginSessionId,
        credential_id: CredentialId,
        expires_at: Timestamp,
    },
    #[serde(rename = "identity.session.closed")]
    LoginSessionClosed {
        session_id: LoginSessionId,
        credential_id: CredentialId,
    },
    #[serde(rename = "identity.user.created")]
    UserCreated {
        user_id: UserId,
        handle: String,
        display_name: String,
        instance_role: InstanceRole,
    },
    #[serde(rename = "identity.user.updated")]
    UserUpdated {
        user_id: UserId,
        display_name: String,
        instance_role: InstanceRole,
    },
    #[serde(rename = "identity.user.disabled")]
    UserDisabled { user_id: UserId },
    #[serde(rename = "identity.user.enabled")]
    UserEnabled { user_id: UserId },
    #[serde(rename = "identity.project_member.set")]
    ProjectMemberSet {
        project_id: ProjectId,
        user_id: UserId,
        role: ProjectRole,
    },
    #[serde(rename = "identity.project_member.removed")]
    ProjectMemberRemoved {
        project_id: ProjectId,
        user_id: UserId,
    },
    #[serde(rename = "delivery.hook_run.finished")]
    HookRunFinished {
        hook_run_id: HookRunId,
        outcome: HookRunState,
        attempts: u32,
        duration_ms: i64,
        result: Value,
        error: Option<Coded>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Prompt {
    WorkPacket {
        retry_of: Option<Coded>,
    },
    Uncommitted {
        dirty: bool,
        commits_ahead: u32,
    },
    OutOfScope {
        paths: Vec<String>,
        count: u32,
        scope: Vec<String>,
    },
    DocsUncommitted {
        path: String,
    },
    DocsOutOfScope {
        path: String,
        paths: Vec<String>,
        count: u32,
        scope: Vec<String>,
    },
    Resume {
        cause: ResumeReason,
        retry_of: Option<Coded>,
    },
    Steer {
        text: String,
    },
    Decision {
        decision_id: DecisionRequestId,
    },
    Regression {
        regression_check_id: RegressionCheckId,
    },
    ReviewPacket,
    VerdictFormat {
        reason: String,
    },
    DraftPacket,
    DraftLint {
        round: u32,
        max_rounds: u32,
    },
    DraftMissing {
        round: u32,
        max_rounds: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Repo(RepoId),
    Project(ProjectId),
    Spec(SpecId),
    WorkItem(WorkItemId),
    SpecDraft(SpecDraftId),
    Session(SessionId),
    PermissionRequest(PermissionRequestId),
    DecisionRequest(DecisionRequestId),
    Job(uuid::Uuid),
    HookRun(HookRunId),
    UserLinkAuthorization(UserLinkAuthorizationId),
    UserLink(UserLinkId),
    InboxItem(InboxItemId),
    Pairing(PairingId),
    Device(DeviceId),
    Credential(CredentialId),
    User(UserId),
    IssueIntake(IssueIntakeId),
    Deployment(DeploymentId),
    Incident(IncidentId),
}

impl Stream {
    pub fn kind(self) -> &'static str {
        match self {
            Stream::Repo(_) => "repo",
            Stream::Project(_) => "project",
            Stream::Spec(_) => "spec",
            Stream::WorkItem(_) => "work_item",
            Stream::SpecDraft(_) => "spec_draft",
            Stream::Session(_) => "session",
            Stream::PermissionRequest(_) => "permission_request",
            Stream::DecisionRequest(_) => "decision_request",
            Stream::Job(_) => "job",
            Stream::HookRun(_) => "hook_run",
            Stream::UserLinkAuthorization(_) => "user_link_authorization",
            Stream::UserLink(_) => "user_link",
            Stream::InboxItem(_) => "inbox_item",
            Stream::Pairing(_) => "pairing",
            Stream::Device(_) => "device",
            Stream::Credential(_) => "credential",
            Stream::User(_) => "user",
            Stream::IssueIntake(_) => "issue_intake",
            Stream::Deployment(_) => "deployment",
            Stream::Incident(_) => "incident",
        }
    }

    pub fn id(self) -> uuid::Uuid {
        match self {
            Stream::Repo(id) => id.0,
            Stream::Project(id) => id.0,
            Stream::Spec(id) => id.0,
            Stream::WorkItem(id) => id.0,
            Stream::SpecDraft(id) => id.0,
            Stream::Session(id) => id.0,
            Stream::PermissionRequest(id) => id.0,
            Stream::DecisionRequest(id) => id.0,
            Stream::Job(id) => id,
            Stream::HookRun(id) => id.0,
            Stream::UserLinkAuthorization(id) => id.0,
            Stream::UserLink(id) => id.0,
            Stream::InboxItem(id) => id.0,
            Stream::Pairing(id) => id.0,
            Stream::Device(id) => id.0,
            Stream::Credential(id) => id.0,
            Stream::User(id) => id.0,
            Stream::IssueIntake(id) => id.0,
            Stream::Deployment(id) => id.0,
            Stream::Incident(id) => id.0,
        }
    }
}

impl Stream {
    pub fn of_owner(owner: &RunOwner) -> Stream {
        match owner {
            RunOwner::StageRun { work_item_id, .. } => Stream::WorkItem(*work_item_id),
            RunOwner::DraftAttempt { spec_draft_id, .. } => Stream::SpecDraft(*spec_draft_id),
        }
    }
}

impl Event {
    pub const VERSION: u32 = 1;

    pub fn kind(&self) -> String {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            _ => String::new(),
        }
    }

    pub fn payload(&self) -> Value {
        match serde_json::to_value(self) {
            Ok(Value::Object(mut map)) => map.remove("payload").unwrap_or(Value::Null),
            _ => Value::Null,
        }
    }

    pub fn stream(&self) -> Stream {
        use Event as E;
        match self {
            E::RepoRegistered { repo_id, .. } => Stream::Repo(*repo_id),
            E::ProjectRegistered { project_id, .. }
            | E::ProjectConfigChanged { project_id, .. }
            | E::ProjectConfigRejected { project_id, .. }
            | E::ProjectConfigErrorCleared { project_id, .. }
            | E::ProjectRemoved { project_id, .. }
            | E::ProjectRestored { project_id, .. }
            | E::ProjectAuthorshipSet { project_id, .. }
            | E::ProjectUserTokenSet { project_id, .. }
            | E::ProjectUserTokenRemoved { project_id }
            | E::ProjectUserTokenInvalidated { project_id, .. }
            | E::SecretSet { project_id, .. }
            | E::SecretRemoved { project_id, .. }
            | E::DocCommitted { project_id, .. } => Stream::Project(*project_id),
            E::SpecRegistered { spec_id, .. }
            | E::SpecRevisionRecorded { spec_id, .. }
            | E::SpecApproved { spec_id, .. }
            | E::SpecWithdrawn { spec_id, .. }
            | E::SpecShipped { spec_id, .. } => Stream::Spec(*spec_id),
            E::IssueIntakeAccepted { intake_id, .. }
            | E::IssueIntakeLinked { intake_id, .. }
            | E::IssueIntakeStateChanged { intake_id, .. }
            | E::IssueIntakeFailed { intake_id, .. }
            | E::IssueIntakeRetried { intake_id, .. }
            | E::IssueIntakeDismissed { intake_id, .. }
            | E::IssueIntakeCommentPosted { intake_id, .. }
            | E::IssueIntakeIssueClosed { intake_id, .. }
            | E::TrackerIntakeAccepted { intake_id, .. }
            | E::TrackerIntakeLinked { intake_id, .. }
            | E::TrackerIntakeStateChanged { intake_id, .. }
            | E::TrackerIntakeStateSynced { intake_id, .. }
            | E::TrackerIntakeFailed { intake_id, .. }
            | E::TrackerIntakeRetried { intake_id, .. }
            | E::TrackerIntakeDismissed { intake_id, .. }
            | E::TrackerIntakeCommentPosted { intake_id, .. }
            | E::TrackerIntakeLinkAttached { intake_id, .. }
            | E::TrackerIntakeItemClosed { intake_id, .. }
            | E::TrackerDecisionMirrored { intake_id, .. }
            | E::TrackerDecisionAnswered { intake_id, .. } => Stream::IssueIntake(*intake_id),
            E::SpecDraftRequested { spec_draft_id, .. }
            | E::SpecDraftAttemptStarted { spec_draft_id, .. }
            | E::SpecDraftPacketRendered { spec_draft_id, .. }
            | E::SpecDraftLinted { spec_draft_id, .. }
            | E::SpecDraftAwaitingOperator { spec_draft_id, .. }
            | E::SpecDraftCommitting { spec_draft_id, .. }
            | E::SpecDraftSucceeded { spec_draft_id, .. }
            | E::SpecDraftFailed { spec_draft_id, .. }
            | E::SpecDraftRetried { spec_draft_id, .. }
            | E::SpecDraftCancelled { spec_draft_id, .. } => Stream::SpecDraft(*spec_draft_id),
            E::SessionStarted { session_id, .. }
            | E::SessionReattached { session_id, .. }
            | E::SessionSteered { session_id, .. }
            | E::SessionInterruptRequested { session_id, .. }
            | E::SessionStopRequested { session_id, .. }
            | E::SessionInitialized { session_id, .. }
            | E::SessionStateChanged { session_id, .. }
            | E::SessionTurnRequested { session_id, .. }
            | E::SessionTurnEnded { session_id, .. }
            | E::SessionEnded { session_id, .. }
            | E::SessionLost { session_id, .. }
            | E::QuotaObserved { session_id, .. } => Stream::Session(*session_id),
            E::PermissionRuleAdded { project_id, .. }
            | E::PermissionRuleRevoked { project_id, .. } => Stream::Project(*project_id),
            E::PermissionRequested {
                permission_request_id,
                ..
            }
            | E::PermissionAnswered {
                permission_request_id,
                ..
            }
            | E::PermissionDelivered {
                permission_request_id,
                ..
            } => Stream::PermissionRequest(*permission_request_id),
            E::DecisionAsked { decision_id, .. }
            | E::DecisionAnswered { decision_id, .. }
            | E::DecisionDelivered { decision_id, .. }
            | E::DecisionExpired { decision_id, .. } => Stream::DecisionRequest(*decision_id),
            E::WorkItemCreated { work_item_id, .. }
            | E::WorkItemRepinned { work_item_id, .. }
            | E::WorkItemSuperseded { work_item_id, .. }
            | E::WorkItemAdmitted { work_item_id }
            | E::WorkItemAwaitingStart { work_item_id }
            | E::WorkItemStartApproved { work_item_id }
            | E::StageRunCreated { work_item_id, .. }
            | E::StageRunCancelled { work_item_id, .. }
            | E::ExternalChangeAccepted { work_item_id, .. }
            | E::StagePhaseChanged { work_item_id, .. }
            | E::StageRunSucceeded { work_item_id, .. }
            | E::ReviewRecorded { work_item_id, .. }
            | E::ReviewPosted { work_item_id, .. }
            | E::RegressionRequested { work_item_id, .. }
            | E::RegressionObserved { work_item_id, .. }
            | E::RegressionDelivered { work_item_id, .. }
            | E::RegressionBranchReset { work_item_id, .. }
            | E::GateObserved { work_item_id, .. }
            | E::CiRerunRequested { work_item_id, .. }
            | E::CiRerunSettled { work_item_id, .. }
            | E::GateStarted { work_item_id, .. }
            | E::MergeRequested { work_item_id, .. }
            | E::MergeRebased { work_item_id, .. }
            | E::MergeEnqueued { work_item_id, .. }
            | E::MergeDequeued { work_item_id, .. }
            | E::WorkItemBlocked { work_item_id, .. }
            | E::BlockerResolved { work_item_id, .. }
            | E::WorkItemCancelled { work_item_id, .. }
            | E::WorkItemTakenOver { work_item_id, .. }
            | E::WorkItemReturned { work_item_id, .. }
            | E::WorkItemDone { work_item_id, .. }
            | E::WorkItemRevertRequested { work_item_id, .. }
            | E::WorkItemRevertCreated { work_item_id, .. }
            | E::WorkItemRedoRequested { work_item_id, .. }
            | E::WorkItemRedoCreated { work_item_id, .. }
            | E::WorkItemReverted { work_item_id, .. }
            | E::BranchPushed { work_item_id, .. }
            | E::ChangeRequestOpened { work_item_id, .. }
            | E::ChangeRequestUpdated { work_item_id, .. }
            | E::ChangeRequestHeadConfirmed { work_item_id, .. }
            | E::ChangeRequestUpdateRequested { work_item_id, .. }
            | E::ChangeRequestBranchUpdated { work_item_id, .. }
            | E::ChangeRequestMerged { work_item_id, .. }
            | E::ChangeRequestClosed { work_item_id, .. }
            | E::DocsChangeSkipped { work_item_id, .. } => Stream::WorkItem(*work_item_id),
            E::EnvironmentPrepared { owner, .. }
            | E::EnvironmentTornDown { owner, .. }
            | E::EnvironmentTeardownFailed { owner, .. }
            | E::BudgetWarned { owner, .. } => Stream::of_owner(owner),
            E::JobExhausted { job_id, .. } => Stream::Job(*job_id),
            E::UserLinkAuthorizationStarted {
                authorization_id, ..
            }
            | E::UserLinkAuthorizationSlowed {
                authorization_id, ..
            }
            | E::UserLinkAuthorizationEnded {
                authorization_id, ..
            } => Stream::UserLinkAuthorization(*authorization_id),
            E::UserLinked { link_id, .. }
            | E::UserLinkRefreshed { link_id, .. }
            | E::UserLinkRelinkRequired { link_id, .. }
            | E::UserLinkRemoved { link_id } => Stream::UserLink(*link_id),
            E::HookRunQueued { hook_run_id, .. } | E::HookRunFinished { hook_run_id, .. } => {
                Stream::HookRun(*hook_run_id)
            }
            E::DeploymentQueued { deployment_id, .. }
            | E::DeploymentJoined { deployment_id, .. }
            | E::DeploymentStarted { deployment_id, .. }
            | E::DeploymentPhaseChanged { deployment_id, .. }
            | E::DeploymentCheckFinished { deployment_id, .. }
            | E::DeploymentSucceeded { deployment_id }
            | E::DeploymentFailed { deployment_id, .. }
            | E::DeploymentCancelled { deployment_id, .. } => Stream::Deployment(*deployment_id),
            E::IncidentOpened { incident_id, .. }
            | E::IncidentUpdated { incident_id, .. }
            | E::IncidentStateChanged { incident_id, .. }
            | E::IncidentLinked { incident_id, .. } => Stream::Incident(*incident_id),
            E::DeployGateChanged { work_item_id, .. } => Stream::WorkItem(*work_item_id),
            E::InboxItemDismissed { inbox_item_id, .. }
            | E::InboxItemAssigned { inbox_item_id, .. } => Stream::InboxItem(*inbox_item_id),
            E::PairingCreated { pairing_id, .. } => Stream::Pairing(*pairing_id),
            E::DevicePaired { device_id, .. } | E::DeviceRevoked { device_id } => {
                Stream::Device(*device_id)
            }
            E::CredentialRegistered { credential_id, .. }
            | E::CredentialRevoked { credential_id }
            | E::LoginSessionOpened { credential_id, .. }
            | E::LoginSessionClosed { credential_id, .. } => Stream::Credential(*credential_id),
            E::UserCreated { user_id, .. }
            | E::UserUpdated { user_id, .. }
            | E::UserDisabled { user_id }
            | E::UserEnabled { user_id }
            | E::ProjectMemberSet { user_id, .. }
            | E::ProjectMemberRemoved { user_id, .. } => Stream::User(*user_id),
        }
    }

    pub fn owner(&self) -> Option<&RunOwner> {
        use Event as E;
        match self {
            E::EnvironmentPrepared { owner, .. }
            | E::EnvironmentTornDown { owner, .. }
            | E::EnvironmentTeardownFailed { owner, .. }
            | E::SessionStarted { owner, .. }
            | E::SessionReattached { owner, .. }
            | E::SessionSteered { owner, .. }
            | E::SessionInterruptRequested { owner, .. }
            | E::SessionStopRequested { owner, .. }
            | E::SessionInitialized { owner, .. }
            | E::SessionStateChanged { owner, .. }
            | E::SessionTurnRequested { owner, .. }
            | E::SessionTurnEnded { owner, .. }
            | E::SessionEnded { owner, .. }
            | E::SessionLost { owner, .. }
            | E::PermissionRequested { owner, .. }
            | E::PermissionAnswered { owner, .. }
            | E::PermissionDelivered { owner, .. }
            | E::DecisionAsked { owner, .. }
            | E::DecisionAnswered { owner, .. }
            | E::DecisionDelivered { owner, .. }
            | E::DecisionExpired { owner, .. }
            | E::BudgetWarned { owner, .. }
            | E::QuotaObserved { owner, .. } => Some(owner),
            E::PermissionRuleAdded { owner, .. } => owner.as_ref(),
            _ => None,
        }
    }

    pub fn work_item_id(&self) -> Option<WorkItemId> {
        if let Some(owner) = self.owner() {
            return owner.work_item_id();
        }
        match self.stream() {
            Stream::WorkItem(id) => Some(id),
            _ => None,
        }
    }

    pub fn spec_draft_id(&self) -> Option<SpecDraftId> {
        if let Some(owner) = self.owner() {
            return owner.spec_draft_id();
        }
        match self.stream() {
            Stream::SpecDraft(id) => Some(id),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn kind_and_payload_are_split() {
        let e = Event::WorkItemAdmitted {
            work_item_id: WorkItemId(Uuid::nil()),
        };
        assert_eq!(e.kind(), "delivery.work_item.admitted");
        assert_eq!(
            e.payload(),
            serde_json::json!({ "work_item_id": Uuid::nil() })
        );
        assert_eq!(e.stream(), Stream::WorkItem(WorkItemId(Uuid::nil())));
        let back: Event = serde_json::from_value(serde_json::to_value(&e).unwrap()).unwrap();
        assert_eq!(back, e);
    }
}
