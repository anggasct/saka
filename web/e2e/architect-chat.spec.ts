import { createHash } from "node:crypto";

import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";
import type { Locator, Page } from "@playwright/test";

import { FULL_LOOP } from "./workflow";

const PROJECT_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334455";
const CHAT_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344c1";
const NO_CHANGE_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344c2";
const ATTEMPT_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344a1";
const SESSION_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344e1";
const DECISION_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344f1";
const AXE_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const AT = "2026-11-03T10:00:00.000Z";
const IDLE_AT = "2026-11-06T10:00:00.000Z";
const COMMIT = "9f1c".padEnd(40, "0");
const NOTES_PATH = "docs/notes.md";
const ARCH_PATH = "docs/architecture.md";
const NOTES_BASE = "# Notes\n\nInitial note.\n";
const NOTES_WORKTREE = "# Notes\n\nInitial note.\nAdded by architect.\n";
const ARCH_BASE = "# Architecture\n\nUnchanged file.\n";

const NOTES_DIFF = [
  `--- a/${NOTES_PATH}`,
  `+++ b/${NOTES_PATH}`,
  "@@ -1,3 +1,4 @@",
  " # Notes",
  " ",
  " Initial note.",
  "+Added by architect.",
].join("\n");

function blobOf(content: string): string {
  const bytes = Buffer.from(content, "utf8");
  return createHash("sha1")
    .update(`blob ${bytes.length}\0`)
    .update(bytes)
    .digest("hex");
}

const project = {
  id: PROJECT_ID,
  name: "tasks",
  workspace: {
    repo_id: "r",
    full_name: "acme/tasks",
    project_path: "docs",
    base_branch: "main",
  },
  repos: [],
  hooks_skipped: [],
  authorship_mode: "bot",
  workflow: FULL_LOOP,
  config_commit: COMMIT,
  created_at: AT,
  updated_at: AT,
};

const attempt = {
  id: ATTEMPT_ID,
  number: 1,
  trigger: "auto",
  reason: null,
  note: null,
  state: "running",
  base_sha: COMMIT,
  rounds: 1,
  max_rounds: 4,
  packet_sha256: "4b8e".padEnd(64, "0"),
  started_at: AT,
  ended_at: null,
};

function chatResource(id: string, state: string, extra: object = {}) {
  return {
    id,
    project_id: PROJECT_ID,
    path: null,
    slug: null,
    idea: "Summarize the retry rules and update notes.",
    locale: "en",
    mode: "session",
    target_kind: "none",
    kind: "feature",
    context_paths: [ARCH_PATH],
    deployment_id: null,
    incident_id: null,
    state,
    attempt,
    last_round: {
      attempt: 1,
      round: 1,
      outcome: "passed",
      scope: "changes",
      files: 1,
      bytes: null,
      content_hash: null,
      decisions_open: 0,
      parser_version: 4,
      issues: [],
      created_at: AT,
    },
    session: {
      id: SESSION_ID,
      state: "idle",
      cli: "claude",
      started_at: AT,
      ended_at: null,
    },
    budget: null,
    waiting_on: [],
    failure: null,
    primary_action: null,
    available_actions: ["message", "commit", "discard", "cancel"],
    retries: 0,
    spec_id: null,
    specs: [],
    register_problems: [],
    commit: null,
    idle_expires_at: state === "awaiting_operator" ? IDLE_AT : null,
    version: 3,
    created_at: AT,
    updated_at: AT,
    finished_at: null,
    ...extra,
  };
}

const session = {
  id: SESSION_ID,
  project_id: PROJECT_ID,
  owner: {
    kind: "draft_attempt",
    spec_draft_id: CHAT_ID,
    attempt_id: ATTEMPT_ID,
  },
  cli: "claude",
  cli_version: "2.1.316",
  model: "opus",
  state: "idle",
  turns: 1,
  running_ms: 12_000,
  cost_usd: null,
  input_tokens: null,
  output_tokens: null,
  resumed_from_session_id: null,
  resume_cause: null,
  end_reason: null,
  available_actions: [],
  started_at: AT,
  ended_at: null,
};

type Server = {
  state: string;
  hasChanges: boolean;
  decisionOpen: boolean;
  created: unknown[];
  posts: { path: string; body: unknown }[];
};

async function mockApi(page: Page, server: Server) {
  await page.route("**/api/v1/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname;
    const json = (body: unknown, status = 200) =>
      route.fulfill({
        status,
        contentType:
          status >= 400 ? "application/problem+json" : "application/json",
        json: body,
      });

    if (path === "/api/v1/events") {
      await route.fulfill({
        status: 200,
        contentType: "text/event-stream",
        body: "retry: 60000\n\n",
      });
    } else if (path === "/api/v1/projects") {
      await json({ items: [project], next_cursor: null });
    } else if (path === `/api/v1/projects/${PROJECT_ID}/files`) {
      await json({
        commit: COMMIT,
        base_branch: "main",
        project_path: "docs",
        files: [
          { path: ARCH_PATH, blob: blobOf(ARCH_BASE), bytes: ARCH_BASE.length },
          {
            path: NOTES_PATH,
            blob: blobOf(NOTES_BASE),
            bytes: NOTES_BASE.length,
          },
        ],
        truncated: false,
      });
    } else if (path === `/api/v1/projects/${PROJECT_ID}/file`) {
      const target = url.searchParams.get("path");
      if (target === NOTES_PATH) {
        await json({
          path: NOTES_PATH,
          commit: COMMIT,
          blob: blobOf(NOTES_BASE),
          bytes: NOTES_BASE.length,
          content: NOTES_BASE,
        });
      } else if (target === ARCH_PATH) {
        await json({
          path: ARCH_PATH,
          commit: COMMIT,
          blob: blobOf(ARCH_BASE),
          bytes: ARCH_BASE.length,
          content: ARCH_BASE,
        });
      } else {
        await json({ code: "not_found", params: {} }, 404);
      }
    } else if (
      path === `/api/v1/projects/${PROJECT_ID}/spec-drafts` &&
      request.method() === "POST"
    ) {
      server.created.push(request.postDataJSON());
      await json(chatResource(CHAT_ID, server.state), 201);
    } else if (path === `/api/v1/projects/${PROJECT_ID}/spec-drafts`) {
      await json({
        items: [
          chatResource(CHAT_ID, server.state),
          chatResource(NO_CHANGE_ID, "awaiting_operator", {
            last_round: {
              attempt: 1,
              round: 1,
              outcome: "passed",
              scope: "changes",
              files: 0,
              bytes: null,
              content_hash: null,
              decisions_open: 0,
              parser_version: 4,
              issues: [],
              created_at: AT,
            },
            available_actions: ["message", "close", "discard", "cancel"],
          }),
        ],
        next_cursor: null,
      });
    } else if (path === `/api/v1/spec-drafts/${CHAT_ID}`) {
      await json(
        chatResource(CHAT_ID, server.state, {
          available_actions:
            server.state === "awaiting_operator"
              ? server.hasChanges
                ? ["message", "commit", "discard", "cancel"]
                : ["message", "close", "discard", "cancel"]
              : [],
          commit: server.state === "succeeded" ? COMMIT : null,
          specs:
            server.state === "succeeded"
              ? [{ spec_id: "s1", revision_id: "r1", path: NOTES_PATH }]
              : [],
        }),
      );
    } else if (path === `/api/v1/spec-drafts/${NO_CHANGE_ID}`) {
      await json(
        chatResource(NO_CHANGE_ID, server.state, {
          available_actions:
            server.state === "awaiting_operator"
              ? ["message", "close", "discard", "cancel"]
              : [],
          commit: null,
        }),
      );
    } else if (path === `/api/v1/spec-drafts/${CHAT_ID}/changes`) {
      await json({
        files: server.hasChanges
          ? [
              {
                path: NOTES_PATH,
                status: "modified",
                diff: NOTES_DIFF,
                truncated: false,
              },
            ]
          : [],
        lint: { scope: "changes", passed: true, findings: [] },
      });
    } else if (path === `/api/v1/spec-drafts/${NO_CHANGE_ID}/changes`) {
      await json({
        files: [],
        lint: { scope: "changes", passed: true, findings: [] },
      });
    } else if (path === `/api/v1/spec-drafts/${CHAT_ID}/content`) {
      await json({
        attempt: 1,
        round: 1,
        path: NOTES_PATH,
        bytes: NOTES_WORKTREE.length,
        content_hash: null,
        content: NOTES_WORKTREE,
        source: "worktree",
      });
    } else if (
      request.method() === "POST" &&
      path.startsWith("/api/v1/spec-drafts/")
    ) {
      const raw = request.postData();
      server.posts.push({
        path,
        body: raw !== null && raw !== "" ? request.postDataJSON() : null,
      });
      if (path.endsWith("/commit")) {
        server.state = "succeeded";
      } else if (path.endsWith("/close")) {
        server.state = "succeeded";
      } else if (path.endsWith("/discard")) {
        server.state = "cancelled";
      }
      await json(
        chatResource(
          path.includes(NO_CHANGE_ID) ? NO_CHANGE_ID : CHAT_ID,
          server.state,
          {
            available_actions: [],
            commit: path.endsWith("/commit") ? COMMIT : null,
          },
        ),
        202,
      );
    } else if (path === "/api/v1/decision-requests") {
      await json({
        items: server.decisionOpen
          ? [
              {
                id: DECISION_ID,
                project_id: PROJECT_ID,
                owner: {
                  kind: "spec_draft",
                  spec_draft_id: CHAT_ID,
                  attempt_id: ATTEMPT_ID,
                },
                session_id: SESSION_ID,
                question: "Keep retry notes in docs/notes.md?",
                context: null,
                options: [
                  { label: "Keep in notes.md", detail: "Short and clear" },
                  { label: "Create an ADR", detail: null },
                ],
                state: "asked",
                answer: null,
                created_at: AT,
                expires_at: IDLE_AT,
              },
            ]
          : [],
        next_cursor: null,
      });
    } else if (path === `/api/v1/decision-requests/${DECISION_ID}/answer`) {
      server.decisionOpen = false;
      server.posts.push({ path, body: request.postDataJSON() });
      await json({ id: DECISION_ID, state: "answered" });
    } else if (path === "/api/v1/sessions") {
      await json({ items: [session], next_cursor: null });
    } else if (path === `/api/v1/sessions/${SESSION_ID}/timeline`) {
      await json({
        items: [
          {
            offset: 1,
            at: AT,
            kind: "text",
            summary: "Updated docs/notes.md with the retry summary.",
            data: { text: "Updated docs/notes.md with the retry summary." },
          },
        ],
        prev_before: null,
      });
    } else if (
      path === `/api/v1/projects/${PROJECT_ID}/specs` ||
      path === "/api/v1/work-items" ||
      path === "/api/v1/permission-requests"
    ) {
      await json({ items: [], next_cursor: null });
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

async function touchable(targets: Locator) {
  for (const target of await targets.all()) {
    if (!(await target.isVisible())) {
      continue;
    }
    const box = await target.boundingBox();
    expect(box?.height ?? 0).toBeGreaterThanOrEqual(44);
    expect(box?.width ?? 0).toBeGreaterThanOrEqual(44);
  }
}

for (const width of [375, 1280]) {
  test(`architect chat panel, diff highlight, read-only editor, and commit flow at ${width} px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    const server: Server = {
      state: "awaiting_operator",
      hasChanges: true,
      decisionOpen: true,
      created: [],
      posts: [],
    };
    await mockApi(page, server);

    await page.goto(
      `/docs/${PROJECT_ID}?path=${encodeURIComponent(NOTES_PATH)}`,
    );
    await expect(
      page.getByRole("textbox", { name: `Editor for ${NOTES_PATH}` }),
    ).toBeVisible();

    await page.keyboard.press("Control+j");
    const opener = page.getByRole("textbox", { name: "Ask the architect" });
    await expect(opener).toBeVisible();
    await expect(opener).toBeFocused();
    await noOverflow(page);
    await accessible(page);

    await opener.fill("Update notes with the retry policy.");
    await page.getByRole("button", { name: "Send" }).click();
    await expect.poll(() => server.created.length).toBe(1);
    expect(server.created[0]).toEqual({
      idea: "Update notes with the retry policy.",
      context_paths: [],
      locale: "en",
      mode: "session",
      target_kind: "none",
    });

    await expect(
      page.getByText("Keep retry notes in docs/notes.md?"),
    ).toBeVisible();
    await expect(page.getByText(/Expires/).first()).toBeVisible();
    await noOverflow(page);
    await touchable(page.locator("#architect-panel button"));
    await accessible(page);

    await page.getByRole("radio", { name: /Keep in notes\.md/ }).click();
    await page.getByRole("button", { name: "Send answer" }).click();
    await expect
      .poll(() =>
        server.posts.some((p) => p.path.endsWith(`/${DECISION_ID}/answer`)),
      )
      .toBe(true);

    if (width === 1280) {
      const editor = page.getByRole("textbox", {
        name: `Editor for ${NOTES_PATH}`,
      });
      await expect(editor).toHaveAttribute("aria-readonly", "true");
      await expect(
        page.getByText(/Read-only preview of the architect/),
      ).toBeVisible();
      await expect(page.getByRole("button", { name: "Save" })).toBeDisabled();
      await expect(editor.locator('[data-added-line="true"]')).toContainText(
        "Added by architect.",
      );
      await page.getByRole("link", { name: "architecture.md" }).click();
      const other = page.getByRole("textbox", {
        name: `Editor for ${ARCH_PATH}`,
      });
      await expect(other).toBeVisible();
      await expect(other).not.toHaveAttribute("aria-readonly", "true");
    }

    await page
      .locator("#architect-panel")
      .getByRole("button", { name: "Commit" })
      .click();
    const dialog = page.getByRole("dialog", { name: "Commit the changes" });
    await expect(dialog).toBeVisible();
    await accessible(page);
    await dialog
      .getByRole("textbox", { name: "Commit message (optional)" })
      .fill("docs: summarize retry rules");
    await dialog.getByRole("button", { name: "Commit" }).click();
    await expect(page.getByText("Changes committed")).toBeVisible();
    await noOverflow(page);
    await accessible(page);
  });
}

test("architect chat close dialog and Indonesian locale are accessible", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 900 });
  const server: Server = {
    state: "awaiting_operator",
    hasChanges: false,
    decisionOpen: false,
    created: [],
    posts: [],
  };
  await mockApi(page, server);

  await page.goto(`/docs/${PROJECT_ID}?chat=${NO_CHANGE_ID}`);
  await expect(page.locator("#architect-panel")).toBeVisible();
  await page.getByRole("button", { name: "Close", exact: true }).click();
  const closeDialog = page.getByRole("dialog", {
    name: "Close this conversation",
  });
  await expect(closeDialog).toBeVisible();
  await accessible(page);
  await page.keyboard.press("Escape");
  await expect(closeDialog).toBeHidden();

  await page.getByRole("button", { name: "Close", exact: true }).click();
  await page
    .getByRole("dialog", { name: "Close this conversation" })
    .getByRole("button", { name: "Close conversation" })
    .click();
  await expect(page.getByText("Conversation closed")).toBeVisible();
  await page.keyboard.press("Escape");

  await page
    .getByRole("combobox", { name: "Language" })
    .selectOption("Bahasa Indonesia");
  await expect(page.locator("html")).toHaveAttribute("lang", "id");
  await expect(
    page.getByRole("button", { name: /Tanya architect/ }),
  ).toBeVisible();
  await page.getByRole("button", { name: /Tanya architect/ }).click();
  await expect(
    page.getByRole("textbox", { name: "Tanya architect" }),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "Kirim" })).toBeVisible();
  await noOverflow(page);
  await accessible(page);
});
