import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { fakeApi, page, pending } from "@/test/fake-api";
import type { ProjectItem } from "@/features/delivery/queries";
import { PROJECT_ID } from "@/test/fixtures";
import { twoRepos } from "@/test/settings-fixtures";
import {
  doneIntake,
  draftingIntake,
  exhaustedIntake,
  failedIntake,
  issueProject,
  planeIntake,
  trackerProject,
  waitingIntake,
} from "@/test/issue-fixtures";
import { renderWithProviders } from "@/test/render";

import { IssueGroup } from "./issue-group";

const INTAKES = `/api/v1/projects/${PROJECT_ID}/tracker-intakes`;

function at<T>(items: T[], index: number): T {
  const found = items[index];
  if (found === undefined) {
    throw new Error(`no row at ${index}`);
  }
  return found;
}

function group(): HTMLElement {
  return screen.getByRole("region", { name: "From tracker" });
}

describe("IssueGroup", () => {
  it("shows nothing for a project without a tracker or issue entry", () => {
    fakeApi({});
    renderWithProviders(
      <IssueGroup
        project={{
          ...issueProject,
          workflow: { ...issueProject.workflow, issue: null, tracker: null },
        }}
      />,
    );
    expect(screen.queryByRole("region")).toBeNull();
  });

  it("shows a busy skeleton while the intakes load", async () => {
    fakeApi({ [INTAKES]: pending });
    renderWithProviders(<IssueGroup project={issueProject} />);
    expect(
      await screen.findByRole("status", { name: "Loading tracker items" }),
    ).toHaveAttribute("aria-busy", "true");
  });

  it("says how an item gets in when none has", async () => {
    fakeApi({ [INTAKES]: { body: page([]) } });
    renderWithProviders(<IssueGroup project={issueProject} />);
    expect(
      await screen.findByText(/adds the label saka:intake/),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add item" })).toBeVisible();
  });

  it("says how a state-triggered tracker item gets in when empty", async () => {
    fakeApi({ [INTAKES]: { body: page([]) } });
    renderWithProviders(<IssueGroup project={trackerProject} />);
    expect(
      await screen.findByText(/Move an item to Ready for Spec/),
    ).toBeInTheDocument();
  });

  it("shows the error from its code and retries", async () => {
    let fail = true;
    fakeApi({
      [INTAKES]: () =>
        fail
          ? { status: 500, body: { code: "internal", params: {} } }
          : { body: page([waitingIntake]) },
    });
    renderWithProviders(<IssueGroup project={issueProject} />);
    const alert = await screen.findByRole("alert");
    expect(
      within(alert).getByText("Something went wrong on the server."),
    ).toBeInTheDocument();
    fail = false;
    await userEvent.click(
      within(alert).getByRole("button", { name: "Try again" }),
    );
    expect(await screen.findByText("Crash on start")).toBeInTheDocument();
  });

  it("lists tracker items with display_key, synced_state badge, decision mirrors, and actions", async () => {
    fakeApi({
      [INTAKES]: {
        body: page([
          planeIntake,
          waitingIntake,
          draftingIntake,
          failedIntake,
          doneIntake,
        ]),
      },
    });
    renderWithProviders(<IssueGroup project={trackerProject} />);
    await screen.findAllByRole("listitem");
    const rows = within(group()).getAllByRole("listitem");
    expect(rows).toHaveLength(5);
    const row = (index: number) => within(at(rows, index));

    const plane = row(0);
    expect(plane.getByRole("link", { name: "PROJ-12" })).toHaveAttribute(
      "href",
      planeIntake.item.url,
    );
    expect(plane.getByText("Waiting for decision")).toBeInTheDocument();
    expect(plane.getByText("Tracker: Needs Input")).toBeInTheDocument();
    expect(plane.getByText("Decision D-7K3M9Q open")).toBeInTheDocument();
    expect(plane.getByText("plane · plane")).toBeInTheDocument();
    expect(plane.getByRole("button", { name: "Dismiss" })).toBeVisible();

    const first = row(1);
    expect(first.getByRole("link", { name: "#41" })).toHaveAttribute(
      "href",
      waitingIntake.item.url,
    );
    expect(first.getByText("Waiting for approval")).toBeInTheDocument();
    expect(first.getByText("Bugfix")).toBeInTheDocument();
    expect(first.getByText("Quick bugfix spec")).toBeInTheDocument();
    expect(
      first.getByRole("link", {
        name: "Spec docs/specs/bugfix-crash-on-start-41.md",
      }),
    ).toBeInTheDocument();
    const second = row(2);
    expect(second.getByText("Architect draft")).toBeInTheDocument();
    expect(second.getByText("Draft: Drafting")).toBeInTheDocument();
    const third = row(3);
    expect(third.getByText("Failed: draft_failed")).toBeInTheDocument();
    expect(third.getByRole("button", { name: "Retry" })).toBeVisible();
    expect(third.getByRole("button", { name: "Dismiss" })).toBeVisible();
    const last = row(4);
    expect(last.queryByRole("button")).toBeNull();
  });

  it("retries a failed intake and refreshes the list", async () => {
    let retried = false;
    const { requests } = fakeApi({
      [INTAKES]: () => ({
        body: page([
          retried ? { ...failedIntake, state: "accepted" } : failedIntake,
        ]),
      }),
      [`/api/v1/tracker-intakes/${failedIntake.id}/actions/retry`]: () => {
        retried = true;
        return { status: 202, body: { ...failedIntake, state: "accepted" } };
      },
    });
    renderWithProviders(<IssueGroup project={issueProject} />);
    await userEvent.click(await screen.findByRole("button", { name: "Retry" }));
    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByText(/You can retry 2 more times/),
    ).toBeInTheDocument();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Retry" }),
    );
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    const sent = requests.filter((r) => r.method === "POST");
    expect(sent).toHaveLength(1);
    expect(sent[0]?.headers.get("idempotency-key")).toBeTruthy();
    expect(await screen.findByText("Accepted")).toBeInTheDocument();
  });

  it("offers no retry once the three retries are used", async () => {
    fakeApi({ [INTAKES]: { body: page([exhaustedIntake]) } });
    renderWithProviders(<IssueGroup project={issueProject} />);
    await screen.findByText("Failed: draft_failed");
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    expect(screen.getByRole("button", { name: "Dismiss" })).toBeVisible();
  });

  it("dismisses with an optional reason", async () => {
    const { requests } = fakeApi({
      [INTAKES]: { body: page([waitingIntake]) },
      [`/api/v1/tracker-intakes/${waitingIntake.id}/actions/dismiss`]: {
        body: { ...waitingIntake, state: "dismissed" },
      },
    });
    renderWithProviders(<IssueGroup project={issueProject} />);
    await userEvent.click(
      await screen.findByRole("button", { name: "Dismiss" }),
    );
    const dialog = await screen.findByRole("dialog");
    await userEvent.type(
      within(dialog).getByLabelText(
        "Reason, posted on the tracker item (optional)",
      ),
      "duplicate of #7",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Dismiss" }),
    );
    await waitFor(() => {
      expect(requests.filter((r) => r.method === "POST")).toHaveLength(1);
    });
    expect(requests.find((r) => r.method === "POST")?.body).toEqual({
      reason: "duplicate of #7",
    });
  });

  it("adds an issue by its number and says why a refused one was refused", async () => {
    let answer: { status: number; body: unknown } = {
      status: 404,
      body: { code: "issue_not_found", params: {} },
    };
    const { requests } = fakeApi({
      [INTAKES]: (request) =>
        request.method === "POST" ? answer : { body: page([]) },
    });
    renderWithProviders(<IssueGroup project={issueProject} />);
    await userEvent.click(
      await screen.findByRole("button", { name: "Add item" }),
    );
    const dialog = await screen.findByRole("dialog");
    const submit = within(dialog).getByRole("button", { name: "Add item" });
    expect(submit).toBeDisabled();
    await userEvent.type(within(dialog).getByLabelText("Issue number"), "99");
    await userEvent.click(submit);
    expect(
      await within(dialog).findByText("That tracker item does not exist."),
    ).toBeInTheDocument();
    answer = { status: 201, body: waitingIntake };
    await userEvent.click(submit);
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    const posts = requests.filter((r) => r.method === "POST");
    expect(posts.map((r) => r.body)).toEqual([
      { integration_id: null, container_id: null, external_id: "99" },
      { integration_id: null, container_id: null, external_id: "99" },
    ]);
  });

  it("adds a tracker item by its external_id for a workflow.tracker project", async () => {
    const { requests } = fakeApi({
      [INTAKES]: (request) =>
        request.method === "POST"
          ? { status: 201, body: planeIntake }
          : { body: page([]) },
    });
    renderWithProviders(<IssueGroup project={trackerProject} />);
    await userEvent.click(
      await screen.findByRole("button", { name: "Add item" }),
    );
    const dialog = await screen.findByRole("dialog");
    await userEvent.type(
      within(dialog).getByLabelText("Tracker item ID"),
      "wi-12",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Add item" }),
    );
    await waitFor(() => {
      expect(requests.filter((r) => r.method === "POST")).toHaveLength(1);
    });
    expect(requests.find((r) => r.method === "POST")?.body).toEqual({
      integration_id: "plane",
      container_id: "proj-uuid-1",
      external_id: "wi-12",
    });
  });

  it("asks which repo when the project has several", async () => {
    const [first] = twoRepos.repos;
    const several = {
      ...issueProject,
      repos: [
        { ...first, name: "api" },
        { ...first, name: "site" },
      ],
    } as ProjectItem;
    const { requests } = fakeApi({
      [INTAKES]: (request) =>
        request.method === "POST"
          ? { status: 201, body: waitingIntake }
          : { body: page([]) },
    });
    renderWithProviders(<IssueGroup project={several} />);
    await userEvent.click(
      await screen.findByRole("button", { name: "Add item" }),
    );
    const dialog = await screen.findByRole("dialog");
    await userEvent.type(within(dialog).getByLabelText("Issue number"), "5");
    const submit = within(dialog).getByRole("button", { name: "Add item" });
    expect(submit).toBeDisabled();
    await userEvent.selectOptions(
      within(dialog).getByLabelText("Repo"),
      "site",
    );
    await userEvent.click(submit);
    await waitFor(() => {
      expect(requests.filter((r) => r.method === "POST")).toHaveLength(1);
    });
    expect(requests.find((r) => r.method === "POST")?.body).toEqual({
      integration_id: null,
      container_id: "site",
      external_id: "5",
    });
  });
});
