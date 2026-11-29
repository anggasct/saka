use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::scope::PathScope;
use crate::vocab::{
    Autonomy, IssueLane, IssueTrigger, Stage, TrackerIntakeState, TrackerTrigger, Trigger,
    WorkKind, WorkflowPreset,
};

pub const MAX_FILTER_ENTRIES: usize = 16;
pub const MAX_FILTER_BYTES: usize = 100;
pub const DEFAULT_TRIGGER_LABEL: &str = "saka:review";
pub const DEFAULT_FIX_ROUNDS: u32 = 2;
pub const MAX_FIX_ROUNDS: u32 = 10;
pub const DEFAULT_CI_RERUNS: u32 = 1;
pub const MAX_CI_RERUNS: u32 = 3;
pub const MAX_TEST_PATHS: usize = 32;
pub const DEFAULT_ISSUE_TRIGGER_LABEL: &str = "saka:intake";
pub const MAX_ISSUE_LABELS: usize = 20;
pub const MAX_ISSUE_LABEL_CHARS: usize = 50;
pub const DEFAULT_ISSUE_MAX_OPEN: u32 = 20;
pub const MAX_ISSUE_MAX_OPEN: u32 = 100;
pub const MAX_ISSUE_COMMANDS: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSetting {
    pub stage: Stage,
    pub trigger: Trigger,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeEntry {
    pub trigger: Trigger,
    pub labels: Vec<String>,
    pub authors: Vec<String>,
    pub branches: Vec<String>,
    pub paths: Vec<String>,
    pub include_forks: bool,
    pub include_drafts: bool,
    pub trigger_label: String,
}

impl Default for ChangeEntry {
    fn default() -> ChangeEntry {
        ChangeEntry {
            trigger: Trigger::Auto,
            labels: Vec::new(),
            authors: Vec::new(),
            branches: Vec::new(),
            paths: Vec::new(),
            include_forks: false,
            include_drafts: false,
            trigger_label: DEFAULT_TRIGGER_LABEL.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueBugfix {
    pub done_when: Vec<String>,
    pub regression: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueEntry {
    pub trigger: IssueTrigger,
    pub trigger_label: String,
    pub labels: Vec<String>,
    pub exclude_labels: Vec<String>,
    pub kind_labels: BTreeMap<String, WorkKind>,
    pub default_kind: WorkKind,
    pub include_confidential: bool,
    pub max_open: u32,
    pub bugfix: Option<IssueBugfix>,
}

impl Default for IssueEntry {
    fn default() -> IssueEntry {
        IssueEntry {
            trigger: IssueTrigger::Label,
            trigger_label: DEFAULT_ISSUE_TRIGGER_LABEL.to_string(),
            labels: Vec::new(),
            exclude_labels: ["wontfix", "duplicate", "question"]
                .map(String::from)
                .to_vec(),
            kind_labels: [
                ("bug", WorkKind::Bugfix),
                ("chore", WorkKind::Chore),
                ("refactor", WorkKind::Refactor),
                ("security", WorkKind::SecurityPatch),
            ]
            .into_iter()
            .map(|(label, kind)| (label.to_string(), kind))
            .collect(),
            default_kind: WorkKind::Feature,
            include_confidential: false,
            max_open: DEFAULT_ISSUE_MAX_OPEN,
            bugfix: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssueCandidate<'a> {
    pub labels: &'a [String],
    pub open: bool,
    pub confidential: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueSkip {
    Closed,
    Excluded,
    MissingLabel,
    Confidential,
}

impl IssueSkip {
    pub fn as_str(self) -> &'static str {
        match self {
            IssueSkip::Closed => "closed",
            IssueSkip::Excluded => "excluded",
            IssueSkip::MissingLabel => "missing_label",
            IssueSkip::Confidential => "confidential",
        }
    }
}

fn kind_safety(kind: WorkKind) -> u8 {
    match kind {
        WorkKind::SecurityPatch => 4,
        WorkKind::Bugfix => 3,
        WorkKind::Refactor => 2,
        WorkKind::Chore => 1,
        WorkKind::Feature => 0,
    }
}

impl IssueEntry {
    pub fn screen(&self, candidate: &IssueCandidate<'_>) -> Result<(), IssueSkip> {
        if !candidate.open {
            return Err(IssueSkip::Closed);
        }
        if candidate.confidential && !self.include_confidential {
            return Err(IssueSkip::Confidential);
        }
        if candidate
            .labels
            .iter()
            .any(|l| contains_ignore_case(&self.exclude_labels, l))
        {
            return Err(IssueSkip::Excluded);
        }
        if !self
            .labels
            .iter()
            .all(|required| contains_ignore_case(candidate.labels, required))
        {
            return Err(IssueSkip::MissingLabel);
        }
        Ok(())
    }

    pub fn is_trigger_label(&self, label: &str) -> bool {
        self.trigger_label.eq_ignore_ascii_case(label)
    }

    pub fn kind_for(&self, labels: &[String]) -> WorkKind {
        labels
            .iter()
            .filter_map(|l| self.kind_labels.get(&l.to_lowercase()).copied())
            .max_by_key(|kind| kind_safety(*kind))
            .unwrap_or(self.default_kind)
    }

    pub fn lane_for(&self, kind: WorkKind) -> IssueLane {
        if kind == WorkKind::Bugfix && self.bugfix.is_some() {
            IssueLane::Bugfix
        } else {
            IssueLane::Draft
        }
    }
}

pub const SYNCABLE_TRACKER_STATES: &[TrackerIntakeState] = &[
    TrackerIntakeState::Drafting,
    TrackerIntakeState::AwaitingDecision,
    TrackerIntakeState::AwaitingApproval,
    TrackerIntakeState::InProgress,
    TrackerIntakeState::InReview,
    TrackerIntakeState::Done,
    TrackerIntakeState::Dismissed,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerEntry {
    pub integration_id: String,
    pub container_id: String,
    pub trigger: TrackerTrigger,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_state: Option<String>,
    pub trigger_label: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub exclude_labels: Vec<String>,
    #[serde(default)]
    pub kind_labels: BTreeMap<String, WorkKind>,
    pub default_kind: WorkKind,
    #[serde(default)]
    pub include_confidential: bool,
    pub max_open: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bugfix: Option<IssueBugfix>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_map: BTreeMap<TrackerIntakeState, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_actors: Vec<String>,
}

impl TrackerEntry {
    pub fn with_defaults(integration_id: String, container_id: String) -> TrackerEntry {
        let defaults = IssueEntry::default();
        TrackerEntry {
            integration_id,
            container_id,
            trigger: TrackerTrigger::Label,
            trigger_state: None,
            trigger_label: defaults.trigger_label,
            labels: defaults.labels,
            exclude_labels: defaults.exclude_labels,
            kind_labels: defaults.kind_labels,
            default_kind: defaults.default_kind,
            include_confidential: defaults.include_confidential,
            max_open: defaults.max_open,
            bugfix: None,
            state_map: BTreeMap::new(),
            allowed_actors: Vec::new(),
        }
    }

    pub fn screen(&self, candidate: &IssueCandidate<'_>) -> Result<(), IssueSkip> {
        if !candidate.open {
            return Err(IssueSkip::Closed);
        }
        if candidate.confidential && !self.include_confidential {
            return Err(IssueSkip::Confidential);
        }
        if candidate
            .labels
            .iter()
            .any(|l| contains_ignore_case(&self.exclude_labels, l))
        {
            return Err(IssueSkip::Excluded);
        }
        if !self
            .labels
            .iter()
            .all(|required| contains_ignore_case(candidate.labels, required))
        {
            return Err(IssueSkip::MissingLabel);
        }
        Ok(())
    }

    pub fn is_trigger_label(&self, label: &str) -> bool {
        self.trigger_label.eq_ignore_ascii_case(label)
    }

    pub fn is_trigger_state(&self, state: &str) -> bool {
        self.trigger_state
            .as_deref()
            .is_some_and(|wanted| wanted.eq_ignore_ascii_case(state))
    }

    pub fn kind_for(&self, labels: &[String]) -> WorkKind {
        labels
            .iter()
            .filter_map(|l| self.kind_labels.get(&l.to_lowercase()).copied())
            .max_by_key(|kind| kind_safety(*kind))
            .unwrap_or(self.default_kind)
    }

    pub fn lane_for(&self, kind: WorkKind) -> IssueLane {
        if kind == WorkKind::Bugfix && self.bugfix.is_some() {
            IssueLane::Bugfix
        } else {
            IssueLane::Draft
        }
    }

    pub fn mapped_state(&self, state: TrackerIntakeState) -> Option<&str> {
        self.state_map.get(&state).map(String::as_str)
    }

    pub fn actor_allowed(&self, actor: &str) -> bool {
        self.allowed_actors.is_empty()
            || self
                .allowed_actors
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(actor))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workflow {
    pub preset: WorkflowPreset,
    pub spec: bool,
    pub change_request: Option<ChangeEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<IssueEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracker: Option<TrackerEntry>,
    pub stages: Vec<StageSetting>,
    #[serde(default = "default_fix_rounds")]
    pub fix_rounds: u32,
    #[serde(default = "default_ci_reruns")]
    pub ci_reruns: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kinds: BTreeMap<WorkKind, KindOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy_cap: Option<Autonomy>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindOverride {
    #[serde(default)]
    pub stages: BTreeMap<Stage, Option<Trigger>>,
    #[serde(default)]
    pub autonomy: Option<Autonomy>,
    #[serde(default)]
    pub test_paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkflowPolicy {
    pub allow_unreviewed_chore: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindRefusal {
    StageRequired,
    ReviewRequired,
    ReviewNotAllowed,
    StageNotAllowed,
    FixWithoutReview,
}

impl KindRefusal {
    pub fn code(self) -> &'static str {
        match self {
            KindRefusal::StageRequired => "kind_stage_required",
            KindRefusal::ReviewRequired => "kind_review_required",
            KindRefusal::ReviewNotAllowed => "kind_review_not_allowed",
            KindRefusal::StageNotAllowed => "workflow_stage_not_allowed",
            KindRefusal::FixWithoutReview => "workflow_fix_without_review",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KindIssue {
    pub kind: WorkKind,
    pub stage: Option<Stage>,
    pub refusal: KindRefusal,
}

fn default_fix_rounds() -> u32 {
    DEFAULT_FIX_ROUNDS
}

fn default_ci_reruns() -> u32 {
    DEFAULT_CI_RERUNS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowIssue {
    NoEntry,
    DevWithoutSpec,
    SpecWithoutDev,
    FixWithoutReview,
    ChangeRequestNeedsReview,
}

impl WorkflowIssue {
    pub fn code(self) -> &'static str {
        match self {
            WorkflowIssue::NoEntry => "workflow_no_entry",
            WorkflowIssue::DevWithoutSpec => "workflow_dev_without_spec",
            WorkflowIssue::SpecWithoutDev => "workflow_spec_without_dev",
            WorkflowIssue::FixWithoutReview => "workflow_fix_without_review",
            WorkflowIssue::ChangeRequestNeedsReview => "workflow_change_request_needs_review",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate<'a> {
    pub labels: &'a [String],
    pub author: &'a str,
    pub head_branch: &'a str,
    pub from_fork: bool,
    pub draft: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    Fork,
    Draft,
    Label,
    Author,
    Branch,
}

impl Skip {
    pub fn as_str(self) -> &'static str {
        match self {
            Skip::Fork => "fork",
            Skip::Draft => "draft",
            Skip::Label | Skip::Author | Skip::Branch => "filter",
        }
    }
}

fn stage(stage: Stage, trigger: Trigger) -> StageSetting {
    StageSetting { stage, trigger }
}

impl Default for Workflow {
    fn default() -> Workflow {
        Workflow::of(WorkflowPreset::FullLoop)
    }
}

impl Workflow {
    pub fn of(preset: WorkflowPreset) -> Workflow {
        match preset {
            WorkflowPreset::FullLoop => Workflow {
                preset,
                spec: true,
                change_request: None,
                issue: None,
                tracker: None,
                fix_rounds: DEFAULT_FIX_ROUNDS,
                ci_reruns: DEFAULT_CI_RERUNS,
                kinds: BTreeMap::new(),
                autonomy_cap: None,
                stages: vec![
                    stage(Stage::Dev, Trigger::Auto),
                    stage(Stage::Review, Trigger::Auto),
                    stage(Stage::Fix, Trigger::Auto),
                    stage(Stage::Merge, Trigger::Auto),
                ],
            },
            WorkflowPreset::BuildOnly => Workflow {
                preset,
                spec: true,
                change_request: None,
                issue: None,
                tracker: None,
                fix_rounds: DEFAULT_FIX_ROUNDS,
                ci_reruns: DEFAULT_CI_RERUNS,
                kinds: BTreeMap::new(),
                autonomy_cap: None,
                stages: vec![stage(Stage::Dev, Trigger::Auto)],
            },
            WorkflowPreset::ReviewOnly => Workflow {
                preset,
                spec: false,
                change_request: Some(ChangeEntry::default()),
                issue: None,
                tracker: None,
                fix_rounds: DEFAULT_FIX_ROUNDS,
                ci_reruns: DEFAULT_CI_RERUNS,
                kinds: BTreeMap::new(),
                autonomy_cap: None,
                stages: vec![
                    stage(Stage::Review, Trigger::Auto),
                    stage(Stage::Merge, Trigger::Manual),
                ],
            },
            WorkflowPreset::Custom => Workflow {
                preset,
                spec: false,
                change_request: None,
                issue: None,
                tracker: None,
                fix_rounds: DEFAULT_FIX_ROUNDS,
                ci_reruns: DEFAULT_CI_RERUNS,
                kinds: BTreeMap::new(),
                autonomy_cap: None,
                stages: Vec::new(),
            },
        }
    }

    pub fn stage_trigger(&self, stage: Stage) -> Option<Trigger> {
        self.stages
            .iter()
            .find(|s| s.stage == stage)
            .map(|s| s.trigger)
    }

    pub fn has_stage(&self, stage: Stage) -> bool {
        self.stage_trigger(stage).is_some()
    }

    pub fn remove_stage(&mut self, stage: Stage) {
        self.stages.retain(|s| s.stage != stage);
    }

    pub fn set_stage(&mut self, stage: Stage, trigger: Trigger) {
        match self.stages.iter_mut().find(|s| s.stage == stage) {
            Some(existing) => existing.trigger = trigger,
            None => {
                self.stages.push(StageSetting { stage, trigger });
                self.stages.sort_by_key(|s| s.stage);
            }
        }
    }

    pub fn for_kind(&self, kind: WorkKind, policy: &WorkflowPolicy) -> Workflow {
        self.resolve_kind(kind, policy).0
    }

    pub fn kind_issues(&self, policy: &WorkflowPolicy) -> Vec<KindIssue> {
        self.kinds
            .keys()
            .flat_map(|&kind| self.resolve_kind(kind, policy).1)
            .collect()
    }

    fn resolve_kind(&self, kind: WorkKind, policy: &WorkflowPolicy) -> (Workflow, Vec<KindIssue>) {
        let mut effective = Workflow {
            kinds: BTreeMap::new(),
            autonomy_cap: None,
            ..self.clone()
        };
        let mut issues = Vec::new();
        if kind == WorkKind::SecurityPatch {
            if !effective.has_stage(Stage::Review) {
                effective.set_stage(Stage::Review, Trigger::Auto);
            }
            effective.autonomy_cap = Some(Autonomy::Strict);
        }
        let Some(overrides) = self.kinds.get(&kind) else {
            return (effective, issues);
        };
        for (&stage, &trigger) in &overrides.stages {
            if let Err(refusal) = effective.apply_kind_stage(kind, stage, trigger, policy) {
                issues.push(KindIssue {
                    kind,
                    stage: Some(stage),
                    refusal,
                });
            }
        }
        if effective.has_stage(Stage::Fix) && !effective.has_stage(Stage::Review) {
            effective.remove_stage(Stage::Fix);
            if matches!(overrides.stages.get(&Stage::Fix), Some(Some(_))) {
                issues.push(KindIssue {
                    kind,
                    stage: Some(Stage::Fix),
                    refusal: KindRefusal::FixWithoutReview,
                });
            }
        }
        effective.autonomy_cap = match (effective.autonomy_cap, overrides.autonomy) {
            (Some(cap), Some(level)) => Some(cap.min(level)),
            (cap, level) => cap.or(level),
        };
        (effective, issues)
    }

    fn apply_kind_stage(
        &mut self,
        kind: WorkKind,
        stage: Stage,
        trigger: Option<Trigger>,
        policy: &WorkflowPolicy,
    ) -> Result<(), KindRefusal> {
        match (stage, trigger) {
            (Stage::Dev, None) => Err(KindRefusal::StageRequired),
            (Stage::Review, None) if kind != WorkKind::Chore => Err(KindRefusal::ReviewRequired),
            (Stage::Review, None) if !policy.allow_unreviewed_chore => {
                Err(KindRefusal::ReviewNotAllowed)
            }
            (_, None) => {
                self.remove_stage(stage);
                Ok(())
            }
            (Stage::Review | Stage::Fix, Some(trigger)) => {
                self.set_stage(stage, trigger);
                Ok(())
            }
            (_, Some(trigger)) if self.has_stage(stage) => {
                self.set_stage(stage, trigger);
                Ok(())
            }
            (_, Some(_)) => Err(KindRefusal::StageNotAllowed),
        }
    }

    pub fn validate(&self) -> Vec<WorkflowIssue> {
        let mut issues = Vec::new();
        if !self.spec && self.change_request.is_none() {
            issues.push(WorkflowIssue::NoEntry);
        }
        let dev = self.has_stage(Stage::Dev);
        if dev && !self.spec {
            issues.push(WorkflowIssue::DevWithoutSpec);
        }
        if self.spec && !dev {
            issues.push(WorkflowIssue::SpecWithoutDev);
        }
        let review = self.has_stage(Stage::Review);
        if self.has_stage(Stage::Fix) && !review {
            issues.push(WorkflowIssue::FixWithoutReview);
        }
        if self.change_request.is_some() && !review {
            issues.push(WorkflowIssue::ChangeRequestNeedsReview);
        }
        issues
    }
}

fn contains_ignore_case(list: &[String], value: &str) -> bool {
    list.iter().any(|v| v.eq_ignore_ascii_case(value))
}

pub fn filter_text_ok(text: &str) -> bool {
    (1..=MAX_FILTER_BYTES).contains(&text.len()) && !text.chars().any(char::is_control)
}

impl ChangeEntry {
    pub fn screen(&self, candidate: &Candidate<'_>) -> Result<(), Skip> {
        if candidate.from_fork && !self.include_forks {
            return Err(Skip::Fork);
        }
        if candidate.draft && !self.include_drafts {
            return Err(Skip::Draft);
        }
        if !self.labels.is_empty()
            && !candidate
                .labels
                .iter()
                .any(|l| contains_ignore_case(&self.labels, l))
        {
            return Err(Skip::Label);
        }
        if !self.authors.is_empty() && !contains_ignore_case(&self.authors, candidate.author) {
            return Err(Skip::Author);
        }
        if !self.branches.is_empty() {
            let matched = PathScope::parse(&self.branches)
                .is_ok_and(|scope| scope.contains(candidate.head_branch));
            if !matched {
                return Err(Skip::Branch);
            }
        }
        Ok(())
    }

    pub fn needs_files(&self) -> bool {
        !self.paths.is_empty()
    }

    pub fn touches(&self, files: &[String]) -> bool {
        PathScope::parse(&self.paths).is_ok_and(|scope| files.iter().any(|f| scope.contains(f)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> ChangeEntry {
        ChangeEntry::default()
    }

    fn candidate<'a>(labels: &'a [String]) -> Candidate<'a> {
        Candidate {
            labels,
            author: "Alice",
            head_branch: "feature/retries",
            from_fork: false,
            draft: false,
        }
    }

    #[test]
    fn the_presets_expand_to_the_documented_structure() {
        let full = Workflow::of(WorkflowPreset::FullLoop);
        assert!(full.spec && full.change_request.is_none());
        assert_eq!(
            full.stages
                .iter()
                .map(|s| (s.stage, s.trigger))
                .collect::<Vec<_>>(),
            [
                (Stage::Dev, Trigger::Auto),
                (Stage::Review, Trigger::Auto),
                (Stage::Fix, Trigger::Auto),
                (Stage::Merge, Trigger::Auto),
            ]
        );
        let build = Workflow::of(WorkflowPreset::BuildOnly);
        assert!(build.spec && build.stages == [stage(Stage::Dev, Trigger::Auto)]);
        let review = Workflow::of(WorkflowPreset::ReviewOnly);
        assert!(!review.spec);
        assert_eq!(review.change_request, Some(ChangeEntry::default()));
        assert_eq!(
            review.stages,
            [
                stage(Stage::Review, Trigger::Auto),
                stage(Stage::Merge, Trigger::Manual)
            ]
        );
        for preset in [
            WorkflowPreset::FullLoop,
            WorkflowPreset::BuildOnly,
            WorkflowPreset::ReviewOnly,
        ] {
            assert_eq!(Workflow::of(preset).validate(), []);
        }
    }

    #[test]
    fn every_meaningless_combination_reports_its_own_code() {
        let mut custom = Workflow::of(WorkflowPreset::Custom);
        assert_eq!(custom.validate(), [WorkflowIssue::NoEntry]);

        custom.set_stage(Stage::Dev, Trigger::Auto);
        assert_eq!(
            custom.validate(),
            [WorkflowIssue::NoEntry, WorkflowIssue::DevWithoutSpec]
        );

        custom.spec = true;
        custom.stages.clear();
        assert_eq!(custom.validate(), [WorkflowIssue::SpecWithoutDev]);

        custom.set_stage(Stage::Dev, Trigger::Auto);
        custom.set_stage(Stage::Fix, Trigger::Manual);
        assert_eq!(custom.validate(), [WorkflowIssue::FixWithoutReview]);

        custom.change_request = Some(entry());
        assert_eq!(
            custom.validate(),
            [
                WorkflowIssue::FixWithoutReview,
                WorkflowIssue::ChangeRequestNeedsReview
            ]
        );

        custom.set_stage(Stage::Review, Trigger::Auto);
        assert_eq!(custom.validate(), []);
        let codes: Vec<_> = [
            WorkflowIssue::NoEntry,
            WorkflowIssue::DevWithoutSpec,
            WorkflowIssue::SpecWithoutDev,
            WorkflowIssue::FixWithoutReview,
            WorkflowIssue::ChangeRequestNeedsReview,
        ]
        .iter()
        .map(|i| i.code())
        .collect();
        assert_eq!(
            codes,
            [
                "workflow_no_entry",
                "workflow_dev_without_spec",
                "workflow_spec_without_dev",
                "workflow_fix_without_review",
                "workflow_change_request_needs_review",
            ]
        );
    }

    #[test]
    fn stages_stay_in_pipeline_order() {
        let mut w = Workflow::of(WorkflowPreset::Custom);
        w.set_stage(Stage::Merge, Trigger::Manual);
        w.set_stage(Stage::Review, Trigger::Auto);
        w.set_stage(Stage::Review, Trigger::Manual);
        assert_eq!(
            w.stages,
            [
                stage(Stage::Review, Trigger::Manual),
                stage(Stage::Merge, Trigger::Manual)
            ]
        );
    }

    #[test]
    fn forks_and_drafts_are_skipped_unless_the_entry_allows_them() {
        let none: Vec<String> = Vec::new();
        let mut c = candidate(&none);
        c.from_fork = true;
        assert_eq!(entry().screen(&c), Err(Skip::Fork));
        let allowed = ChangeEntry {
            include_forks: true,
            ..entry()
        };
        assert_eq!(allowed.screen(&c), Ok(()));
        c.from_fork = false;
        c.draft = true;
        assert_eq!(entry().screen(&c), Err(Skip::Draft));
        let allowed = ChangeEntry {
            include_drafts: true,
            ..entry()
        };
        assert_eq!(allowed.screen(&c), Ok(()));
    }

    #[test]
    fn labels_authors_and_branches_each_narrow_the_set() {
        let labels = vec!["Needs-Review".to_string(), "docs".to_string()];
        let c = candidate(&labels);
        let with = |f: fn(&mut ChangeEntry)| {
            let mut e = entry();
            f(&mut e);
            e.screen(&c)
        };
        assert_eq!(with(|_| {}), Ok(()));
        assert_eq!(
            with(|e| e.labels = vec!["needs-review".into()]),
            Ok(()),
            "labels compare without case"
        );
        assert_eq!(with(|e| e.labels = vec!["wip".into()]), Err(Skip::Label));
        assert_eq!(with(|e| e.authors = vec!["alice".into()]), Ok(()));
        assert_eq!(with(|e| e.authors = vec!["bob".into()]), Err(Skip::Author));
        assert_eq!(with(|e| e.branches = vec!["feature/**".into()]), Ok(()));
        assert_eq!(
            with(|e| e.branches = vec!["feature/**".into(), "!feature/retries".into()]),
            Err(Skip::Branch)
        );
        assert_eq!(
            with(|e| e.branches = vec!["release/*".into()]),
            Err(Skip::Branch)
        );
    }

    #[test]
    fn the_path_filter_needs_one_touched_included_path() {
        let e = ChangeEntry {
            paths: vec!["services/api/**".into(), "!**/*.md".into()],
            ..entry()
        };
        assert!(e.needs_files());
        assert!(e.touches(&["services/api/src/lib.rs".into()]));
        assert!(!e.touches(&["services/api/README.md".into()]));
        assert!(!e.touches(&["web/app.ts".into()]));
        assert!(!entry().needs_files());
    }

    #[test]
    fn the_resolved_workflow_round_trips_as_json() {
        let w = Workflow::of(WorkflowPreset::ReviewOnly);
        let text = serde_json::to_string(&w).unwrap();
        assert_eq!(serde_json::from_str::<Workflow>(&text).unwrap(), w);
        assert!(text.contains(r#""preset":"review_only""#));
        assert!(text.contains(r#""trigger_label":"saka:review""#));
    }

    #[test]
    fn filter_text_is_bounded_and_printable() {
        assert!(filter_text_ok("needs-review"));
        assert!(!filter_text_ok(""));
        assert!(!filter_text_ok(&"x".repeat(MAX_FILTER_BYTES + 1)));
        assert!(!filter_text_ok("a\nb"));
    }

    fn labels(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn an_issue_is_a_candidate_when_open_visible_and_carrying_the_required_labels() {
        let entry = IssueEntry {
            labels: labels(&["triage"]),
            ..IssueEntry::default()
        };
        let candidate = |names: &[String], open, confidential| {
            entry.screen(&IssueCandidate {
                labels: names,
                open,
                confidential,
            })
        };
        let ok = labels(&["Triage", "bug"]);
        assert_eq!(candidate(&ok, true, false), Ok(()));
        assert_eq!(candidate(&ok, false, false), Err(IssueSkip::Closed));
        assert_eq!(
            candidate(&labels(&["bug"]), true, false),
            Err(IssueSkip::MissingLabel)
        );
        assert_eq!(
            candidate(&labels(&["triage", "WontFix"]), true, false),
            Err(IssueSkip::Excluded)
        );
        assert_eq!(candidate(&ok, true, true), Err(IssueSkip::Confidential));
        let open = IssueEntry {
            include_confidential: true,
            ..entry.clone()
        };
        let seen = IssueCandidate {
            labels: &ok,
            open: true,
            confidential: true,
        };
        assert_eq!(open.screen(&seen), Ok(()));
    }

    #[test]
    fn the_kind_comes_from_the_labels_with_the_strongest_safety_winning() {
        let entry = IssueEntry::default();
        assert_eq!(entry.kind_for(&labels(&[])), WorkKind::Feature);
        assert_eq!(entry.kind_for(&labels(&["docs"])), WorkKind::Feature);
        assert_eq!(entry.kind_for(&labels(&["Chore"])), WorkKind::Chore);
        assert_eq!(entry.kind_for(&labels(&["chore", "bug"])), WorkKind::Bugfix);
        assert_eq!(
            entry.kind_for(&labels(&["bug", "refactor", "security"])),
            WorkKind::SecurityPatch
        );
        let chore_default = IssueEntry {
            default_kind: WorkKind::Chore,
            ..IssueEntry::default()
        };
        assert_eq!(chore_default.kind_for(&labels(&[])), WorkKind::Chore);
    }

    #[test]
    fn only_a_bugfix_with_commands_takes_the_light_lane() {
        let mut entry = IssueEntry::default();
        assert_eq!(entry.lane_for(WorkKind::Bugfix), IssueLane::Draft);
        entry.bugfix = Some(IssueBugfix {
            done_when: vec!["cargo test".into()],
            regression: vec!["cargo test bug".into()],
        });
        assert_eq!(entry.lane_for(WorkKind::Bugfix), IssueLane::Bugfix);
        for kind in [
            WorkKind::Feature,
            WorkKind::Refactor,
            WorkKind::Chore,
            WorkKind::SecurityPatch,
        ] {
            assert_eq!(entry.lane_for(kind), IssueLane::Draft, "{kind}");
        }
        assert!(entry.is_trigger_label("SAKA:Intake"));
        assert!(!entry.is_trigger_label("saka"));
    }
}
