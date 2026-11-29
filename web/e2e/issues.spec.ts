import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";

import { FULL_LOOP } from "./workflow";

const PROJECT_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334455";
const SPEC_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334466";
const REVISION_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334477";
const INTAKE_ID = "0193f0c4-1b2a-7c3d-9e8f-001122338801";
const AXE_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const AT = "2026-11-13T10:00:00.000Z";
const TITLE =
  "The service crashes on start when the configuration file is empty and the data directory is missing";

const project = {
  id: PROJECT_ID,
  name: "tasks-with-a-rather-long-project-name",
  workspace: {
    repo_id: "0193f0c4-1b2a-7c3d-9e8f-001122334400",
    full_name: "acme/tasks",
    project_path: "docs",
    base_branch: "main",
  },
  repos: [],
  hooks_skipped: [],
  authorship_mode: "bot",
  workflow: {
    ...FULL_LOOP,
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
  allow_unreviewed_chore: false,
  config_commit: "9f1c".padEnd(40, "0"),
  created_at: AT,
  updated_at: AT,
};

function intake(id: string, over: Record<string, unknown>) {
  return {
    id,
    project_id: PROJECT_ID,
    integration_id: "plane",
    provider: "plane",
    container_id: "proj-uuid-1",
    repo: null,
    item: {
      external_id: "wi-12",
      display_key: "PROJ-12",
      url: "https://plane.example/acme/projects/proj-uuid-1/issues/wi-12",
      title: TITLE,
      author: "pm-user-1",
    },
    state: "awaiting_approval",
    lane: "draft",
    kind: "feature",
    cause: "state",
    actor: "pm-user-1",
    synced_state: "Ready for Approval",
    decision_mirrors: [
      {
        decision_id: "0193f0c4-1b2a-7c3d-9e8f-001122336601",
        token: "D-7K3M9Q",
        posted_comment_id: "c-1",
        reply_actor: "pm-user-1",
        posted_at: AT,
        answered_at: AT,
      },
    ],
    spec: {
      id: SPEC_ID,
      path: "docs/specs/export-invoices-proj-12.md",
      state: "ready",
    },
    draft: null,
    failure: null,
    retries: 0,
    created_at: AT,
    updated_at: AT,
    ...over,
  };
}

const intakes = [
  intake(INTAKE_ID, {}),
  intake("0193f0c4-1b2a-7c3d-9e8f-001122338802", {
    integration_id: "github",
    provider: "github",
    container_id: "acme/tasks",
    repo: { id: "r", name: "app", full_name: "acme/tasks" },
    state: "failed",
    lane: "draft",
    kind: "chore",
    synced_state: null,
    decision_mirrors: [],
    spec: null,
    failure: { code: "draft_failed", params: {} },
    retries: 1,
    item: {
      external_id: "42",
      display_key: "#42",
      url: "https://github.com/acme/tasks/issues/42",
      title: "Bump the linter",
      author: "bob",
    },
  }),
];

const trackerMeta = {
  integration_id: "plane",
  provider: "plane",
  container_id: "proj-uuid-1",
  external_id: "wi-12",
  display_key: "PROJ-12",
  url: "https://plane.example/acme/projects/proj-uuid-1/issues/wi-12",
  title: TITLE,
};

const inboxItems = [
  {
    id: "0193f0c4-1b2a-7c3d-9e8f-001122339901",
    project_id: PROJECT_ID,
    project_name: project.name,
    kind: "approval",
    subject: "spec",
    state: "open",
    work_item_id: null,
    spec_id: SPEC_ID,
    title: {
      task_key: null,
      stage: null,
      spec_slug: "export-invoices-proj-12",
      spec_title: TITLE,
      spec_path: "docs/specs/export-invoices-proj-12.md",
      draft_path: null,
    },
    params: { revision: REVISION_ID, tracker: trackerMeta },
    action: {
      kind: "approve_spec",
      params: { spec_id: SPEC_ID, revision: REVISION_ID },
    },
    dismissible: true,
    opened_at: AT,
    closed_at: null,
  },
  {
    id: "0193f0c4-1b2a-7c3d-9e8f-001122339902",
    project_id: PROJECT_ID,
    project_name: project.name,
    kind: "intake",
    subject: "intake",
    state: "open",
    work_item_id: null,
    spec_id: null,
    title: {
      task_key: null,
      stage: null,
      spec_slug: null,
      spec_title: null,
      spec_path: null,
      draft_path: null,
    },
    params: {
      tracker: {
        ...trackerMeta,
        external_id: "42",
        display_key: "#42",
        title: "Bump the linter",
      },
      code: "draft_failed",
      failure: {},
      lane: "draft",
      kind: "chore",
      retries: 1,
      can_retry: true,
    },
    action: { kind: "retry_intake", params: { intake_id: INTAKE_ID } },
    dismissible: false,
    opened_at: AT,
    closed_at: null,
  },
];

const list = (items: unknown[]) => ({ items, next_cursor: null });

async function mockApi(page: Page, empty: boolean) {
  await page.route("**/api/v1/**", async (route) => {
    const path = new URL(route.request().url()).pathname;
    const json = (body: unknown) => route.fulfill({ json: body });
    if (path === "/api/v1/events") {
      await route.fulfill({
        status: 200,
        contentType: "text/event-stream",
        body: ": keep-alive\n\n",
      });
    } else if (path === "/api/v1/projects") {
      await json(list([project]));
    } else if (path === `/api/v1/projects/${PROJECT_ID}/tracker-intakes`) {
      await json(list(empty ? [] : intakes));
    } else if (path.endsWith("/specs")) {
      await json(list([]));
    } else if (path === "/api/v1/work-items") {
      await json(list([]));
    } else if (path === "/api/v1/permission-requests") {
      await json(list([]));
    } else if (path === "/api/v1/inbox") {
      await json(list(inboxItems));
    } else if (path === "/api/v1/inbox/summary") {
      await json({
        open: inboxItems.length,
        by_kind: { approval: 1, intake: 1 },
        running: 0,
        merged_today: 0,
      });
    } else if (path === `/api/v1/projects/${PROJECT_ID}`) {
      await json(project);
    } else {
      await route.fulfill({
        status: 404,
        json: { code: "not_found", params: {} },
      });
    }
  });
}

async function noOverflow(page: Page) {
  const overflow = await page.evaluate(
    () =>
      document.documentElement.scrollWidth -
      document.documentElement.clientWidth,
  );
  expect(overflow).toBeLessThanOrEqual(0);
}

async function accessible(page: Page) {
  const results = await new AxeBuilder({ page }).withTags(AXE_TAGS).analyze();
  expect(results.violations).toEqual([]);
}

for (const width of [375, 1280]) {
  test(`delivery shows tracker items with display_key and synced_state at ${width} px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    await mockApi(page, false);
    await page.goto("/delivery");
    const group = page.getByRole("region", { name: "From tracker" });
    await expect(group).toBeVisible();
    await expect(
      group.getByRole("link", { name: "PROJ-12", exact: true }),
    ).toHaveAttribute(
      "href",
      "https://plane.example/acme/projects/proj-uuid-1/issues/wi-12",
    );
    await expect(group.getByText("Waiting for approval")).toBeVisible();
    await expect(group.getByText("Tracker: Ready for Approval")).toBeVisible();
    await expect(group.getByText("Decision D-7K3M9Q answered")).toBeVisible();
    await expect(group.getByRole("link", { name: "#42" })).toBeVisible();
    await expect(group.getByText("Failed: draft_failed")).toBeVisible();
    await expect(group.getByRole("button", { name: "Retry" })).toBeVisible();
    await expect(group.getByRole("button", { name: "Add item" })).toBeVisible();
    await noOverflow(page);
    await accessible(page);
  });

  test(`the add-item dialog and the empty list are accessible at ${width} px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    await mockApi(page, true);
    await page.goto("/delivery");
    await expect(
      page.getByText(/Move an item to Ready for Spec/),
    ).toBeVisible();
    await noOverflow(page);
    await accessible(page);
    await page.getByRole("button", { name: "Add item" }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog).toBeVisible();
    await expect(dialog.getByLabel("Tracker item ID")).toBeVisible();
    await noOverflow(page);
    await accessible(page);
  });

  test(`inbox shows tracker origin links and failed intakes at ${width} px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    await mockApi(page, false);
    await page.goto("/");
    await expect(
      page.getByRole("link", { name: "From PROJ-12" }),
    ).toBeVisible();
    await expect(page.getByText("#42: Bump the linter")).toBeVisible();
    await noOverflow(page);
    await accessible(page);
  });
}
