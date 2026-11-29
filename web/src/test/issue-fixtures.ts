import type { TrackerIntake } from "@/features/issues/queries";
import type { ProjectItem } from "@/features/delivery/queries";

import { PROJECT_ID, SPEC_ID, project } from "./fixtures";

export const REPO_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334400";

export const issueProject: ProjectItem = {
  ...project,
  workflow: {
    ...project.workflow,
    tracker: null,
    issue: {
      trigger: "label",
      trigger_label: "saka:intake",
      labels: [],
      exclude_labels: ["wontfix", "duplicate"],
      kind_labels: { bug: "bugfix", chore: "chore" },
      default_kind: "feature",
      include_confidential: false,
      max_open: 20,
      bugfix: {
        done_when: ["cargo test --locked"],
        regression: ["cargo test --locked crash"],
      },
    },
  },
};

export const trackerProject: ProjectItem = {
  ...project,
  workflow: {
    ...project.workflow,
    issue: null,
    tracker: {
      integration_id: "plane",
      container_id: "proj-uuid-1",
      trigger: "state",
      trigger_label: "saka:intake",
      trigger_state: "Ready for Spec",
      labels: [],
      exclude_labels: ["wontfix"],
      kind_labels: { bug: "bugfix" },
      default_kind: "feature",
      include_confidential: false,
      max_open: 20,
      allowed_actors: ["pm-user-1"],
      state_map: {
        drafting: "Spec Drafting",
        awaiting_decision: "Needs Input",
        awaiting_approval: "Ready for Approval",
        in_progress: "In Progress",
        in_review: "In Review",
        done: "Done",
        dismissed: "Cancelled",
      },
      bugfix: null,
    },
  },
};

let next = 0;

export function intake(overrides: Partial<TrackerIntake> = {}): TrackerIntake {
  next += 1;
  const n = String(next).padStart(2, "0");
  const num = 40 + next;
  return {
    id: `0193f0c4-1b2a-7c3d-9e8f-0011223388${n}`,
    project_id: PROJECT_ID,
    integration_id: "github",
    provider: "github",
    container_id: "acme/tasks",
    repo: { id: REPO_ID, name: "app", full_name: "acme/tasks" },
    item: {
      external_id: String(num),
      display_key: `#${num}`,
      url: `https://github.com/acme/tasks/issues/${num}`,
      title: "Crash on start",
      author: "alice",
    },
    state: "awaiting_approval",
    lane: "bugfix",
    kind: "bugfix",
    cause: "label",
    actor: "maintainer",
    synced_state: null,
    decision_mirrors: [],
    spec: {
      id: SPEC_ID,
      path: "docs/specs/bugfix-crash-on-start-41.md",
      state: "ready",
    },
    draft: null,
    failure: null,
    retries: 0,
    created_at: "2026-11-13T10:00:00.000Z",
    updated_at: "2026-11-13T10:00:00.000Z",
    ...overrides,
  };
}

export const waitingIntake = intake();

export const planeIntake = intake({
  integration_id: "plane",
  provider: "plane",
  container_id: "proj-uuid-1",
  repo: null,
  item: {
    external_id: "wi-12",
    display_key: "PROJ-12",
    url: "https://plane.example/acme/projects/proj-uuid-1/issues/wi-12",
    title: "Export invoices as CSV",
    author: "pm-user-1",
  },
  state: "awaiting_decision",
  lane: "draft",
  kind: "feature",
  cause: "state",
  actor: "pm-user-1",
  synced_state: "Needs Input",
  decision_mirrors: [
    {
      decision_id: "0193f0c4-1b2a-7c3d-9e8f-001122336601",
      token: "D-7K3M9Q",
      posted_comment_id: "c-1",
      reply_actor: null,
      posted_at: "2026-11-13T10:01:00.000Z",
      answered_at: null,
    },
  ],
  spec: null,
  draft: {
    id: "0193f0c4-1b2a-7c3d-9e8f-001122337709",
    state: "drafting",
  },
});

export const draftingIntake = intake({
  state: "drafting",
  lane: "draft",
  kind: "chore",
  spec: null,
  draft: {
    id: "0193f0c4-1b2a-7c3d-9e8f-001122337701",
    state: "drafting",
  },
});

export const failedIntake = intake({
  state: "failed",
  lane: "draft",
  kind: "feature",
  spec: null,
  draft: null,
  failure: { code: "draft_failed", params: {} },
  retries: 1,
});

export const exhaustedIntake = intake({
  state: "failed",
  lane: "draft",
  kind: "feature",
  spec: null,
  failure: { code: "draft_failed", params: {} },
  retries: 3,
});

export const doneIntake = intake({ state: "done" });
