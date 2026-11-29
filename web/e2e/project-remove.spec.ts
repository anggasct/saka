import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";
import type { Locator, Page } from "@playwright/test";

import { FULL_LOOP } from "./workflow";

const PROJECT_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334455";
const WORK_ITEM_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334499";
const DRAFT_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334488";
const AXE_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const AT = "2026-10-31T10:00:00.000Z";

type ProjectFixture = {
  id: string;
  name: string;
  workspace: {
    repo_id: string;
    full_name: string;
    project_path: string;
    base_branch: string;
  };
  repos: never[];
  hooks_skipped: never[];
  authorship_mode: string;
  workflow: typeof FULL_LOOP;
  allow_unreviewed_chore: boolean;
  config_commit: string;
  config_sha256: string;
  config_error: null;
  warnings: never[];
  status: string;
  removed_at: string | null;
  removed_reason: string | null;
  created_at: string;
  updated_at: string;
};

function makeProject(): ProjectFixture {
  return {
    id: PROJECT_ID,
    name: "tasks",
    workspace: {
      repo_id: "0193f0c4-1b2a-7c3d-9e8f-001122334400",
      full_name: "acme/tasks",
      project_path: "docs",
      base_branch: "main",
    },
    repos: [],
    hooks_skipped: [],
    authorship_mode: "bot",
    workflow: FULL_LOOP,
    allow_unreviewed_chore: false,
    config_commit: "9f1c".padEnd(40, "0"),
    config_sha256: `sha256:${"4b8e".padEnd(64, "0")}`,
    config_error: null,
    warnings: [],
    status: "active",
    removed_at: null,
    removed_reason: null,
    created_at: AT,
    updated_at: AT,
  };
}

const authorship = {
  project_id: PROJECT_ID,
  mode: "bot",
  mode_updated_at: null,
  author: {
    source: "saka",
    name: "Saka",
    email: "saka@users.noreply.github.com",
    login: null,
  },
  integrations: [{ integration_id: "github", user_link_state: "missing" }],
  user_token: null,
};

async function mockApi(page: Page, state: { project: ProjectFixture }) {
  await page.route("**/api/v1/**", async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const path = url.pathname;
    if (path === "/api/v1/events") {
      await route.fulfill({
        status: 200,
        contentType: "text/event-stream",
        body: ": keep-alive\n\n",
      });
    } else if (path === "/api/v1/auth/status") {
      await route.fulfill({
        json: { configured: false, authenticated: true, kind: "local" },
      });
    } else if (path === "/api/v1/projects") {
      const includeRemoved = url.searchParams.get("include_removed") === "true";
      const items =
        state.project.status === "removed" && !includeRemoved
          ? []
          : [state.project];
      await route.fulfill({ json: { items, next_cursor: null } });
    } else if (path === `/api/v1/projects/${PROJECT_ID}`) {
      await route.fulfill({ json: state.project });
    } else if (
      path === `/api/v1/projects/${PROJECT_ID}/actions/remove` &&
      req.method() === "POST"
    ) {
      const body = req.postDataJSON() as {
        reason: string;
        cancel_tasks?: boolean;
      };
      if (body.cancel_tasks !== true) {
        await route.fulfill({
          status: 409,
          contentType: "application/problem+json",
          json: {
            type: "urn:saka:problem:project_has_active_tasks",
            title: "project_has_active_tasks",
            status: 409,
            code: "project_has_active_tasks",
            params: {
              tasks: [
                {
                  work_item_id: WORK_ITEM_ID,
                  task_key: "tasks/S1",
                  state: "in_stage",
                },
              ],
              drafts: [
                {
                  spec_draft_id: DRAFT_ID,
                  path: "docs/specs/next.md",
                  state: "drafting",
                },
              ],
            },
            correlation_id: "0193f0c4-1b2a-7c3d-9e8f-001122334477",
          },
        });
      } else {
        state.project = {
          ...state.project,
          status: "removed",
          removed_at: "2026-11-29T10:00:00.000Z",
          removed_reason: body.reason,
        };
        await route.fulfill({ json: state.project });
      }
    } else if (path === `/api/v1/projects/${PROJECT_ID}/secrets`) {
      await route.fulfill({ json: { items: [] } });
    } else if (path === `/api/v1/projects/${PROJECT_ID}/environments`) {
      await route.fulfill({ json: { items: [] } });
    } else if (path === `/api/v1/projects/${PROJECT_ID}/incident-sources`) {
      await route.fulfill({ json: { items: [] } });
    } else if (path === `/api/v1/projects/${PROJECT_ID}/hooks`) {
      await route.fulfill({ json: { items: [] } });
    } else if (path === "/api/v1/hook-runs") {
      await route.fulfill({ json: { items: [], next_cursor: null } });
    } else if (path === `/api/v1/projects/${PROJECT_ID}/permission-rules`) {
      await route.fulfill({ json: { items: [], operator_rules: [] } });
    } else if (path === "/api/v1/permission-requests") {
      await route.fulfill({ json: { items: [], next_cursor: null } });
    } else if (path === `/api/v1/projects/${PROJECT_ID}/authorship`) {
      await route.fulfill({ json: authorship });
    } else if (path === "/api/v1/user-links/github") {
      await route.fulfill({
        status: 404,
        contentType: "application/problem+json",
        json: { code: "user_link_not_found", params: {} },
      });
    } else {
      await route.fulfill({
        status: 404,
        json: { code: "not_found", params: {} },
      });
    }
  });
}

async function touchable(targets: Locator) {
  for (const target of await targets.all()) {
    if (!(await target.isVisible())) {
      continue;
    }
    const box = await target.boundingBox();
    expect(box?.height ?? 0).toBeGreaterThanOrEqual(44);
  }
}

async function accessible(page: Page) {
  const results = await new AxeBuilder({ page }).withTags(AXE_TAGS).analyze();
  expect(results.violations).toEqual([]);
}

for (const width of [375, 1280]) {
  test(`operator removes a project and filters removed projects at ${width} px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    const state = { project: makeProject() };
    await mockApi(page, state);

    await page.goto(`/settings/${PROJECT_ID}`);
    await expect(
      page.getByRole("heading", { name: "Settings of tasks" }),
    ).toBeVisible();
    await accessible(page);

    await page.getByRole("button", { name: "Remove project" }).click();
    const dialog = page.getByRole("dialog", { name: "Remove tasks?" });
    await expect(dialog).toBeVisible();
    await dialog.getByLabel("Reason").fill("Client project finished");
    await accessible(page);

    await dialog.getByRole("button", { name: "Confirm removal" }).click();
    await expect(dialog.getByRole("alert")).toContainText("tasks/S1");
    await expect(dialog.getByRole("alert")).toContainText("docs/specs/next.md");
    await accessible(page);

    await dialog
      .getByLabel(
        "Cancel active tasks and drafts, and dismiss open inbox items",
      )
      .check();
    await dialog.getByRole("button", { name: "Confirm removal" }).click();
    await expect(dialog).toBeHidden();

    await expect(page.getByText("Project removed")).toBeVisible();
    await expect(
      page.getByText("Reason: Client project finished"),
    ).toBeVisible();
    await accessible(page);

    await page.getByRole("link", { name: "Back to settings" }).click();
    await expect(page).toHaveURL("/settings");
    await expect(page.getByText("No projects yet")).toBeVisible();
    await accessible(page);

    await page.getByLabel("Show removed").check();
    await expect(page.getByRole("link", { name: /tasks/ })).toBeVisible();
    await expect(page.getByText("Removed", { exact: true })).toBeVisible();
    await accessible(page);

    const overflow = await page.evaluate(
      () =>
        document.documentElement.scrollWidth -
        document.documentElement.clientWidth,
    );
    expect(overflow).toBeLessThanOrEqual(0);
    if (width === 375) {
      await touchable(page.locator("main").locator("button, a, label"));
    }
  });
}

test("remove project settings follow Indonesian locale", async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 900 });
  const state = { project: makeProject() };
  await mockApi(page, state);

  await page.goto(`/settings/${PROJECT_ID}`);
  await page
    .getByRole("combobox", { name: "Language" })
    .selectOption("Bahasa Indonesia");
  await expect(page.locator("html")).toHaveAttribute("lang", "id");
  await page.getByRole("button", { name: "Lepas project" }).click();
  const dialog = page.getByRole("dialog", { name: "Lepas tasks?" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByLabel("Alasan")).toBeVisible();
  await accessible(page);
});
