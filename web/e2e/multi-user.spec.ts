import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";

import { FULL_LOOP } from "./workflow";

const PROJECT_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334455";
const TASK_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344a1";
const SPEC_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334466";
const BLOCKER_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344b1";
const OWNER_ID = "00000000-0000-7000-8000-000000000001";
const ALICE_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344aa";
const BOB_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344bb";
const ITEM_A = "0193f0c4-1b2a-7c3d-9e8f-001122339901";
const ITEM_B = "0193f0c4-1b2a-7c3d-9e8f-001122339902";
const AXE_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const AT = "2026-11-06T10:00:00.000Z";
const FUTURE = "2099-01-01T00:00:00.000Z";

const project = {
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

const owner = {
  id: OWNER_ID,
  handle: "owner",
  display_name: "Instance Owner",
  instance_role: "owner",
  disabled_at: null,
  created_at: AT,
  updated_at: AT,
};

const alice = {
  id: ALICE_ID,
  handle: "alice",
  display_name: "Alice Dev",
  instance_role: "member",
  disabled_at: null,
  created_at: AT,
  updated_at: AT,
};

const bob = {
  id: BOB_ID,
  handle: "bob",
  display_name: "Bob Arch",
  instance_role: "member",
  disabled_at: null,
  created_at: AT,
  updated_at: AT,
};

function inboxItem(id: string, taskKey: string, assignee: string | null) {
  return {
    id,
    project_id: PROJECT_ID,
    project_name: "tasks",
    kind: "blocker",
    subject: "blocker",
    state: "open",
    work_item_id: TASK_ID,
    spec_id: SPEC_ID,
    assignee_user_id: assignee,
    title: {
      task_key: taskKey,
      stage: "dev",
      spec_slug: "tasks-done",
      spec_title: "Mark tasks as done",
      spec_path: "docs/specs/tasks-done.md",
      draft_path: null,
    },
    params: { code: "ci_red", head_sha: "a9e3d95".padEnd(40, "0") },
    action: { kind: "retry", params: { blocker_id: BLOCKER_ID } },
    dismissible: false,
    opened_at: AT,
    closed_at: null,
  };
}

async function mockMultiUser(page: Page) {
  const users = [owner, alice, bob];
  let members = [
    {
      project_id: PROJECT_ID,
      user_id: ALICE_ID,
      handle: "alice",
      display_name: "Alice Dev",
      instance_role: "member",
      role: "developer",
      added_by: `user:${OWNER_ID}`,
      disabled_at: null,
      created_at: AT,
      updated_at: AT,
    },
  ];
  let items = [
    inboxItem(ITEM_A, "tasks-done/s1", OWNER_ID),
    inboxItem(ITEM_B, "tasks-done/s2", null),
  ];

  await page.route("**/api/v1/**", async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const path = url.pathname;
    const json = (body: unknown, status = 200) =>
      route.fulfill({ status, json: body });

    if (path === "/api/v1/events") {
      await route.fulfill({ status: 204 });
    } else if (path === "/api/v1/auth/status") {
      await json({
        enabled: false,
        setup_required: false,
        authenticated: false,
        actor: null,
      });
    } else if (path === "/api/v1/auth/me") {
      await json({ user: owner, projects: [] });
    } else if (path === "/api/v1/users") {
      await json({ items: users });
    } else if (path === "/api/v1/users/invites" && req.method() === "POST") {
      const body = req.postDataJSON() as Record<string, unknown>;
      await json(
        {
          id: "0193f0c4-1b2a-7c3d-9e8f-0011223344cc",
          code: "INVITE1234",
          handle: body.handle,
          display_name: body.display_name,
          instance_role: body.instance_role,
          projects: body.projects,
          expires_at: FUTURE,
        },
        201,
      );
    } else if (path === "/api/v1/projects") {
      await json({ items: [project], next_cursor: null });
    } else if (path === `/api/v1/projects/${PROJECT_ID}`) {
      await json(project);
    } else if (path === `/api/v1/projects/${PROJECT_ID}/members`) {
      await json({ items: members });
    } else if (
      path === `/api/v1/projects/${PROJECT_ID}/members/${BOB_ID}` &&
      req.method() === "PUT"
    ) {
      const body = req.postDataJSON() as { role: string };
      const added = {
        project_id: PROJECT_ID,
        user_id: BOB_ID,
        handle: "bob",
        display_name: "Bob Arch",
        instance_role: "member",
        role: body.role,
        added_by: `user:${OWNER_ID}`,
        disabled_at: null,
        created_at: AT,
        updated_at: AT,
      };
      members = [...members.filter((m) => m.user_id !== BOB_ID), added];
      await json(added);
    } else if (path === "/api/v1/inbox") {
      const mine = url.searchParams.get("assignee") === "me";
      const filtered = mine
        ? items.filter((i) => i.assignee_user_id === OWNER_ID)
        : items;
      await json({ items: filtered, next_cursor: null });
    } else if (path === "/api/v1/inbox/summary") {
      await json({
        open: items.length,
        by_kind: {
          decision: 0,
          approval: 0,
          permission: 0,
          blocker: items.length,
          spec_unclear: 0,
        },
        running: 1,
        merged_today: 0,
      });
    } else if (
      path.startsWith("/api/v1/inbox/") &&
      path.endsWith("/actions/assign") &&
      req.method() === "POST"
    ) {
      const itemId = path.split("/")[4];
      const body = req.postDataJSON() as { assignee_user_id: string | null };
      items = items.map((i) =>
        i.id === itemId ? { ...i, assignee_user_id: body.assignee_user_id } : i,
      );
      const updated = items.find((i) => i.id === itemId);
      await json(updated);
    } else if (
      path === `/api/v1/projects/${PROJECT_ID}/secrets` ||
      path === `/api/v1/projects/${PROJECT_ID}/environments` ||
      path === `/api/v1/projects/${PROJECT_ID}/incident-sources` ||
      path === `/api/v1/projects/${PROJECT_ID}/hooks` ||
      path === `/api/v1/projects/${PROJECT_ID}/permission-rules` ||
      path === "/api/v1/hook-runs" ||
      path === "/api/v1/permission-requests"
    ) {
      await json({ items: [], operator_rules: [], next_cursor: null });
    } else if (path === `/api/v1/projects/${PROJECT_ID}/authorship`) {
      await json({
        project_id: PROJECT_ID,
        mode: "bot",
        mode_updated_at: null,
        author: {
          source: "saka",
          name: "Saka",
          email: "saka@users.noreply.github.com",
          login: null,
        },
        integrations: [],
        user_token: null,
      });
    } else if (path === "/api/v1/diagnostics") {
      await json({
        mode: "online",
        server_version: "0.1.0",
        generated_at: AT,
        summary: { pass: 0, warn: 0, fail: 0, skip: 0 },
        checks: [],
      });
    } else {
      await json({ code: "not_found", params: {} }, 404);
    }
  });
}

async function accessible(page: Page) {
  const results = await new AxeBuilder({ page }).withTags(AXE_TAGS).analyze();
  expect(results.violations).toEqual([]);
}

async function noOverflow(page: Page) {
  const overflow = await page.evaluate(
    () =>
      document.documentElement.scrollWidth -
      document.documentElement.clientWidth,
  );
  expect(overflow).toBeLessThanOrEqual(0);
}

for (const width of [375, 1280]) {
  test(`multi-user screens are accessible with zero overflow at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 800 });
    await mockMultiUser(page);

    await page.goto("/settings/users");
    await expect(
      page.getByRole("heading", { name: "Users and invites" }),
    ).toBeVisible();
    await expect(page.getByText("Alice Dev")).toBeVisible();
    await accessible(page);
    await noOverflow(page);

    await page.getByRole("button", { name: "Invite user" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("Handle").fill("carol");
    await dialog.getByLabel("Display name").fill("Carol Dev");
    await dialog.getByRole("button", { name: "Create invite" }).click();
    await expect(dialog.getByText("INVITE1234")).toBeVisible();
    await dialog.getByRole("button", { name: "Done" }).click();

    await page.goto(`/settings/${PROJECT_ID}`);
    await expect(page.getByRole("heading", { name: "Members" })).toBeVisible();
    await expect(page.getByText("Alice Dev")).toBeVisible();
    await page.getByLabel("User", { exact: true }).selectOption(BOB_ID);
    await page.getByLabel("Role", { exact: true }).selectOption("architect");
    await page.getByRole("button", { name: "Add member" }).click();
    await expect(page.getByText("Bob Arch")).toBeVisible();
    await accessible(page);
    await noOverflow(page);

    await page.goto("/");
    await expect(page.getByRole("article")).toHaveCount(2);
    await page.getByLabel("Assignee for tasks-done/s2").selectOption(ALICE_ID);
    await expect(page.getByText("Assigned to Alice Dev")).toBeVisible();
    await page.getByLabel("Assigned to me").check();
    await expect(page.getByRole("article")).toHaveCount(1);
    await accessible(page);
    await noOverflow(page);
  });
}
