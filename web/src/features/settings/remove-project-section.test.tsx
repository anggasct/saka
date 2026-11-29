import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { AUTHORSHIP, botAuthorship, LINK } from "@/test/authorship-fixtures";
import { ENVIRONMENTS } from "@/test/deploy-fixtures";
import { fakeApi, page } from "@/test/fake-api";
import type { Routes } from "@/test/fake-api";
import { project, PROJECT_ID } from "@/test/fixtures";
import { HOOK_RUNS, HOOKS } from "@/test/hooks-fixtures";
import { INCIDENT_SOURCES } from "@/test/incident-fixtures";
import { REQUESTS, RULES } from "@/test/permission-fixtures";
import { renderApp } from "@/test/render";
import {
  OTHER_PROJECT_ID,
  problemBody,
  PROJECT,
  PROJECTS,
  SECRETS,
} from "@/test/settings-fixtures";

const SETTINGS = `/settings/${PROJECT_ID}`;
const REMOVE = `/api/v1/projects/${PROJECT_ID}/actions/remove`;
const WORK_ITEM_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334499";
const DRAFT_ID = "0193f0c4-1b2a-7c3d-9e8f-001122334488";

const removedProject = {
  ...project,
  status: "removed",
  removed_at: "2026-11-29T10:00:00.000Z",
  removed_reason: "client handoff complete",
};

function routes(extra: Routes = {}): Routes {
  return {
    [PROJECTS]: { body: page([project]) },
    [PROJECT]: { body: project },
    [SECRETS]: { body: { items: [] } },
    [ENVIRONMENTS]: { body: { items: [] } },
    [INCIDENT_SOURCES]: { body: { items: [] } },
    [HOOKS]: { body: { items: [] } },
    [HOOK_RUNS]: { body: page([]) },
    [RULES]: { body: { items: [], operator_rules: [] } },
    [REQUESTS]: { body: page([]) },
    [AUTHORSHIP]: { body: botAuthorship },
    [LINK]: problemBody(404, "user_link_not_found"),
    ...extra,
  };
}

describe("Remove project", () => {
  it("shows active tasks and drafts on conflict, then removes with cancel_tasks", async () => {
    const user = userEvent.setup();
    let current = project;
    const calls: { reason: string; cancel_tasks: boolean }[] = [];
    fakeApi(
      routes({
        [PROJECT]: () => ({ body: current }),
        [REMOVE]: (req) => {
          const body = req.body as {
            reason: string;
            cancel_tasks: boolean;
          };
          calls.push(body);
          if (!body.cancel_tasks) {
            return problemBody(409, "project_has_active_tasks", {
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
            });
          }
          current = {
            ...removedProject,
            removed_reason: body.reason,
          };
          return { body: current };
        },
      }),
    );

    renderApp(SETTINGS);
    const trigger = await screen.findByRole("button", {
      name: "Remove project",
    });
    await user.click(trigger);

    const dialog = await screen.findByRole("dialog", { name: "Remove tasks?" });
    const confirm = within(dialog).getByRole("button", {
      name: "Confirm removal",
    });
    expect(confirm).toBeDisabled();

    await user.type(
      within(dialog).getByLabelText("Reason"),
      "client handoff complete",
    );
    expect(confirm).toBeEnabled();
    await user.click(confirm);

    const alert = await within(dialog).findByRole("alert");
    expect(alert).toHaveTextContent("active tasks or drafts");
    expect(
      within(alert).getByRole("link", { name: "tasks/S1" }),
    ).toHaveAttribute("href", `/delivery/tasks/${WORK_ITEM_ID}`);
    expect(alert).toHaveTextContent("docs/specs/next.md");

    await user.click(
      within(dialog).getByLabelText(
        "Cancel active tasks and drafts, and dismiss open inbox items",
      ),
    );
    await user.click(confirm);

    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });
    expect(calls).toEqual([
      { reason: "client handoff complete", cancel_tasks: false },
      { reason: "client handoff complete", cancel_tasks: true },
    ]);
    expect(await screen.findByText("Project removed")).toBeInTheDocument();
    expect(
      screen.getByText("Reason: client handoff complete"),
    ).toBeInTheDocument();
    const removedAt = screen.getByText(/Removed at/);
    expect(removedAt.tagName).toBe("TIME");
    expect(removedAt).toHaveAttribute("dateTime", "2026-11-29T10:00:00.000Z");
    expect(removedAt.textContent).not.toContain("2026-11-29T10:00:00.000Z");
    expect(
      screen.queryByRole("button", { name: "Remove project" }),
    ).not.toBeInTheDocument();
  });

  it("toggles Show removed on the settings index page", async () => {
    const user = userEvent.setup();
    const otherRemoved = {
      ...removedProject,
      id: OTHER_PROJECT_ID,
      name: "legacy",
    };
    fakeApi(
      routes({
        [PROJECTS]: (req) => {
          const all = req.search.get("include_removed") === "true";
          return { body: page(all ? [otherRemoved] : []) };
        },
      }),
    );

    renderApp("/settings");
    expect(await screen.findByText("No projects yet")).toBeInTheDocument();

    await user.click(screen.getByLabelText("Show removed"));

    const link = await screen.findByRole("link", { name: /legacy/ });
    expect(link).toHaveAttribute("href", `/settings/${OTHER_PROJECT_ID}`);
    expect(within(link).getByText("Removed")).toBeInTheDocument();
  });
});
