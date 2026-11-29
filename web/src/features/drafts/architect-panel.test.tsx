import { EditorView } from "@codemirror/view";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import {
  AT,
  ATTEMPT_ID,
  DRAFT_ID,
  DRAFT_SESSION_ID,
  DRAFTS,
  draft,
  draftSession,
} from "@/test/draft-fixtures";
import {
  FILE,
  fileContent,
  FILES,
  fileTree,
  NOTES_PATH,
  NOTES_TEXT,
  PROJECTS,
  SPEC_PATH,
  SPEC_TEXT,
  SPECS,
  WORK_ITEMS,
} from "@/test/docs-fixtures";
import {
  fakeApi,
  page,
  type Recorded,
  type Route,
  type Routes,
} from "@/test/fake-api";
import { project, PROJECT_ID } from "@/test/fixtures";
import { renderApp } from "@/test/render";

const CHAT_ID = DRAFT_ID;
const CHAT_URL = `/api/v1/spec-drafts/${CHAT_ID}`;
const DECISION_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344f1";
const IDLE_AT = "2026-11-06T10:00:00.000Z";
const COMMIT = "abcd".padEnd(40, "0");

function chatDraft(extra: Partial<ReturnType<typeof draft>> = {}) {
  return draft({
    id: CHAT_ID,
    path: null,
    slug: null,
    idea: "Summarize the retry policy.",
    mode: "session",
    target_kind: "none",
    context_paths: [],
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
    available_actions: ["message", "commit", "discard", "cancel"],
    idle_expires_at: IDLE_AT,
    ...extra,
  });
}

function baseRoutes(extra: Routes = {}): Routes {
  return {
    [PROJECTS]: { body: page([project]) },
    [FILES]: { body: fileTree() },
    [FILE]: (request: Recorded): Route => {
      const path = request.search.get("path") ?? "";
      if (path === NOTES_PATH) {
        return { body: fileContent(NOTES_PATH, NOTES_TEXT) };
      }
      if (path === SPEC_PATH) {
        return { body: fileContent(SPEC_PATH, SPEC_TEXT) };
      }
      return {
        status: 404,
        body: {
          type: "",
          title: "not_found",
          status: 404,
          code: "not_found",
          params: {},
          correlation_id: null,
        },
      };
    },
    [SPECS]: { body: page([]) },
    [WORK_ITEMS]: { body: page([]) },
    "/api/v1/permission-requests": { body: page([]) },
    "/api/v1/decision-requests": { body: page([]) },
    "/api/v1/sessions": { body: page([draftSession({ state: "idle" })]) },
    [`/api/v1/sessions/${DRAFT_SESSION_ID}/timeline`]: {
      body: { items: [], prev_before: null },
    },
    [DRAFTS]: { body: page([]) },
    ...extra,
  };
}

describe("Architect panel in Docs", () => {
  it("opens with Ask architect or Ctrl+J, starts a targetless chat, and preserves text on error", async () => {
    const user = userEvent.setup();
    let failFirst = true;
    const created = chatDraft({
      state: "queued",
      available_actions: ["cancel"],
      idle_expires_at: null,
    });
    const { requests } = fakeApi(
      baseRoutes({
        [DRAFTS]: (request: Recorded): Route => {
          if (request.method === "POST") {
            if (failFirst) {
              failFirst = false;
              return {
                status: 409,
                body: {
                  type: "",
                  title: "architect_conversations_full",
                  status: 409,
                  code: "architect_conversations_full",
                  params: { limit: 5 },
                  correlation_id: null,
                },
              };
            }
            return { status: 201, body: created };
          }
          return { body: page([]) };
        },
        [CHAT_URL]: { body: created },
      }),
    );

    renderApp(`/docs/${PROJECT_ID}`);
    await screen.findByText("Choose a file");

    await user.keyboard("{Control>}j{/Control}");
    const box = await screen.findByLabelText("Ask the architect");
    expect(box).toHaveFocus();

    await user.type(box, "How does retry work?");
    await user.click(screen.getByRole("button", { name: "Send" }));

    expect(
      await screen.findByText(/already has 5 active architect conversations/),
    ).toBeInTheDocument();
    expect(box).toHaveValue("How does retry work?");

    await user.click(screen.getByRole("button", { name: "Send" }));
    expect(await screen.findByText("Preparing docs…")).toBeInTheDocument();

    const post = requests.find((r) => r.method === "POST" && r.path === DRAFTS);
    expect(post?.body).toEqual({
      idea: "How does retry work?",
      context_paths: [],
      locale: "en",
      mode: "session",
      target_kind: "none",
    });
  });

  it("renders changed files as read-only with diff highlights while keeping other files editable", async () => {
    const user = userEvent.setup();
    const updatedNotes = "# Notes\n\nFirst line.\nAdded by architect.\n";
    const diff = [
      `--- a/${NOTES_PATH}`,
      `+++ b/${NOTES_PATH}`,
      "@@ -1,3 +1,4 @@",
      " # Notes",
      " ",
      " First line.",
      "+Added by architect.",
    ].join("\n");
    const current = chatDraft({ state: "awaiting_operator" });
    fakeApi(
      baseRoutes({
        [DRAFTS]: { body: page([current]) },
        [CHAT_URL]: { body: current },
        [`${CHAT_URL}/changes`]: {
          body: {
            files: [
              { path: NOTES_PATH, status: "modified", diff, truncated: false },
            ],
            lint: { scope: "changes", passed: true, findings: [] },
          },
        },
        [`${CHAT_URL}/content`]: {
          body: {
            attempt: 1,
            round: 1,
            path: NOTES_PATH,
            bytes: updatedNotes.length,
            content_hash: null,
            content: updatedNotes,
            source: "worktree",
          },
        },
      }),
    );

    renderApp(
      `/docs/${PROJECT_ID}?path=${encodeURIComponent(NOTES_PATH)}&chat=${CHAT_ID}`,
    );

    expect(
      await screen.findByText(/Read-only preview of the architect/),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();

    const editor = await screen.findByRole("textbox", {
      name: `Editor for ${NOTES_PATH}`,
    });
    expect(editor).toHaveAttribute("aria-readonly", "true");
    const view = EditorView.findFromDOM(editor);
    expect(view?.state.sliceDoc()).toBe(updatedNotes);
    await waitFor(() => {
      const added = editor.querySelectorAll('[data-added-line="true"]');
      expect(added.length).toBe(1);
      expect(added[0]?.textContent).toContain("Added by architect.");
    });

    await user.click(screen.getByRole("button", { name: "specs" }));
    await user.click(screen.getByRole("link", { name: "tasks-done.md" }));
    const specEditor = await screen.findByRole("textbox", {
      name: `Editor for ${SPEC_PATH}`,
    });
    expect(specEditor).not.toHaveAttribute("aria-readonly", "true");
    expect(
      screen.queryByText(/Read-only preview of the architect/),
    ).not.toBeInTheDocument();
  });

  it("shows decision cards, lint findings per file, attachments on reply, and Commit/Close/Discard dialogs", async () => {
    const user = userEvent.setup();
    let current = chatDraft({
      state: "awaiting_operator",
      available_actions: ["message", "commit", "discard", "cancel"],
    });
    const decision = {
      id: DECISION_ID,
      project_id: PROJECT_ID,
      owner: {
        kind: "spec_draft",
        spec_draft_id: CHAT_ID,
        attempt_id: ATTEMPT_ID,
      },
      session_id: DRAFT_SESSION_ID,
      question: "Keep ADR separate?",
      context: "Two options exist.",
      options: [
        { label: "Separate ADR", detail: "Cleaner history" },
        { label: "Inline note", detail: null },
      ],
      state: "asked",
      answer: null,
      created_at: AT,
      expires_at: IDLE_AT,
    };

    const { requests } = fakeApi(
      baseRoutes({
        [DRAFTS]: { body: page([current]) },
        [CHAT_URL]: () => ({ body: current }),
        [`${CHAT_URL}/changes`]: {
          body: {
            files: [
              {
                path: SPEC_PATH,
                status: "modified",
                diff: `--- a/${SPEC_PATH}\n+++ b/${SPEC_PATH}\n@@ -1,1 +1,2 @@\n # Title\n+Line\n`,
                truncated: false,
              },
            ],
            lint: {
              scope: "changes",
              passed: false,
              findings: [
                {
                  code: "ac_section_missing",
                  severity: "error",
                  line: 1,
                  path: SPEC_PATH,
                  params: {},
                },
              ],
            },
          },
        },
        "/api/v1/decision-requests": { body: page([decision]) },
        [`/api/v1/decision-requests/${DECISION_ID}/answer`]: {
          body: { ...decision, state: "answered" },
        },
        [`${CHAT_URL}/message`]: () => {
          current = chatDraft({
            state: "drafting",
            available_actions: ["cancel"],
          });
          return { status: 202, body: current };
        },
        [`${CHAT_URL}/commit`]: () => {
          current = chatDraft({
            state: "succeeded",
            commit: COMMIT,
            specs: [{ spec_id: "s1", revision_id: "r1", path: SPEC_PATH }],
            available_actions: [],
            idle_expires_at: null,
          });
          return { status: 202, body: current };
        },
      }),
    );

    renderApp(`/docs/${PROJECT_ID}?chat=${CHAT_ID}`);

    expect(await screen.findByText("Keep ADR separate?")).toBeInTheDocument();
    expect(screen.getAllByText(/Expires/).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(SPEC_PATH).length).toBeGreaterThanOrEqual(1);

    await user.click(screen.getByRole("radio", { name: /Separate ADR/ }));
    await user.click(screen.getByRole("button", { name: "Send answer" }));
    await waitFor(() => {
      expect(
        requests.some(
          (r) =>
            r.method === "POST" &&
            r.path === `/api/v1/decision-requests/${DECISION_ID}/answer`,
        ),
      ).toBe(true);
    });

    await user.click(screen.getByText("Attach docs"));
    const customInput = screen.getByLabelText("Markdown path in repository");
    await user.type(customInput, "shared/glossary.md");
    await user.click(screen.getByRole("button", { name: "Add" }));

    const replyBox = screen.getByLabelText("Your message");
    await user.type(replyBox, "Please update the spec.");
    await user.click(screen.getByRole("button", { name: "Send reply" }));
    await waitFor(() => {
      const msg = requests.find(
        (r) => r.method === "POST" && r.path === `${CHAT_URL}/message`,
      );
      expect(msg?.body).toEqual({
        text: "Please update the spec.",
        attachments: ["shared/glossary.md"],
      });
    });

    current = chatDraft({
      state: "awaiting_operator",
      available_actions: ["message", "commit", "discard", "cancel"],
    });
    renderApp(`/docs/${PROJECT_ID}?chat=${CHAT_ID}`);
    await user.click(await screen.findByRole("button", { name: "Commit" }));
    const dialog = await screen.findByRole("dialog");
    await user.type(
      within(dialog).getByLabelText("Commit message (optional)"),
      "docs: update from chat",
    );
    await user.click(within(dialog).getByRole("button", { name: "Commit" }));
    expect(await screen.findByText("Changes committed")).toBeInTheDocument();
    expect(screen.getByText("Registered specs")).toBeInTheDocument();
  });

  it("closes a no-change conversation and renders failed and cancelled states", async () => {
    const user = userEvent.setup();
    let current = chatDraft({
      state: "awaiting_operator",
      available_actions: ["message", "close", "discard", "cancel"],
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
    });
    fakeApi(
      baseRoutes({
        [DRAFTS]: { body: page([current]) },
        [CHAT_URL]: () => ({ body: current }),
        [`${CHAT_URL}/changes`]: {
          body: {
            files: [],
            lint: { scope: "changes", passed: true, findings: [] },
          },
        },
        [`${CHAT_URL}/close`]: () => {
          current = chatDraft({
            state: "succeeded",
            commit: null,
            available_actions: [],
            idle_expires_at: null,
          });
          return { status: 202, body: current };
        },
      }),
    );

    renderApp(`/docs/${PROJECT_ID}?chat=${CHAT_ID}`);
    const panel = await screen.findByRole("complementary", {
      name: "Architect",
    });
    await user.click(
      await within(panel).findByRole("button", { name: "Close" }),
    );
    const dialog = await screen.findByRole("dialog");
    await user.click(
      within(dialog).getByRole("button", { name: "Close conversation" }),
    );
    expect(await screen.findByText("Conversation closed")).toBeInTheDocument();

    current = chatDraft({
      state: "failed",
      failure: { code: "session_idle_expired", params: { hours: 72 } },
      primary_action: "retry",
      available_actions: ["retry", "cancel"],
      idle_expires_at: null,
    });
    renderApp(`/docs/${PROJECT_ID}?chat=${CHAT_ID}`);
    expect(
      await screen.findByText("The conversation stopped"),
    ).toBeInTheDocument();
    expect(screen.getByText(/Nobody replied for 72 hours/)).toBeInTheDocument();

    current = chatDraft({
      state: "cancelled",
      attempt: {
        id: ATTEMPT_ID,
        number: 1,
        trigger: "auto",
        reason: "Not needed",
        note: null,
        state: "cancelled",
        base_sha: COMMIT,
        rounds: 1,
        max_rounds: 4,
        packet_sha256: null,
        started_at: AT,
        ended_at: AT,
      },
      available_actions: [],
      idle_expires_at: null,
    });
    renderApp(`/docs/${PROJECT_ID}?chat=${CHAT_ID}`);
    expect(
      await screen.findByText("Cancelled: Not needed"),
    ).toBeInTheDocument();
  });
});
