import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import { platform } from "@/platform";
import { fakeApi, page } from "@/test/fake-api";
import type { Routes } from "@/test/fake-api";
import { project, PROJECT_ID } from "@/test/fixtures";
import { renderApp } from "@/test/render";

import type { User } from "./queries";

const AT = "2026-11-06T10:00:00.000Z";
const OWNER_ID = "00000000-0000-7000-8000-000000000001";
const ALICE_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344aa";

const owner = {
  id: OWNER_ID,
  handle: "owner",
  display_name: "Instance Owner",
  instance_role: "owner" as const,
  disabled_at: null,
  created_at: AT,
  updated_at: AT,
};

const alice = {
  id: ALICE_ID,
  handle: "alice",
  display_name: "Alice Dev",
  instance_role: "member" as const,
  disabled_at: null,
  created_at: AT,
  updated_at: AT,
};

function routes(extra: Routes = {}): Routes {
  return {
    "/api/v1/auth/me": { body: { user: owner, projects: [] } },
    "/api/v1/users": { body: { items: [owner, alice] } },
    "/api/v1/projects": { body: page([project]) },
    ...extra,
  };
}

describe("Users and invites page", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("lists users and creates a one-time invite code with copy", async () => {
    const copy = vi.spyOn(platform, "copyText").mockResolvedValue(true);
    const { requests } = fakeApi(
      routes({
        "/api/v1/users/invites": {
          status: 201,
          body: {
            id: "0193f0c4-1b2a-7c3d-9e8f-0011223344bb",
            code: "ABCD1234EF",
            handle: "bob",
            display_name: "Bob Arch",
            instance_role: "member",
            projects: [{ project_id: PROJECT_ID, role: "architect" }],
            expires_at: new Date(Date.now() + 72 * 3600_000).toISOString(),
          },
        },
      }),
    );

    renderApp("/settings/users");
    expect(
      await screen.findByRole("heading", { name: "Users and invites" }),
    ).toBeVisible();
    expect(await screen.findByText("Instance Owner")).toBeVisible();
    expect(screen.getByText("@alice")).toBeVisible();

    await userEvent.click(screen.getByRole("button", { name: "Invite user" }));
    const dialog = await screen.findByRole("dialog");
    await userEvent.type(within(dialog).getByLabelText("Handle"), "bob");
    await userEvent.type(
      within(dialog).getByLabelText("Display name"),
      "Bob Arch",
    );
    await userEvent.selectOptions(
      within(dialog).getByLabelText("tasks"),
      "architect",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Create invite" }),
    );

    expect(await within(dialog).findByText("ABCD1234EF")).toBeVisible();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Copy code" }),
    );
    expect(copy).toHaveBeenCalledWith("ABCD1234EF");
    expect(await within(dialog).findByText("Copied")).toBeVisible();

    const invitePost = requests.find(
      (r) => r.method === "POST" && r.path === "/api/v1/users/invites",
    );
    expect(invitePost?.body).toEqual({
      handle: "bob",
      display_name: "Bob Arch",
      instance_role: "member",
      projects: [{ project_id: PROJECT_ID, role: "architect" }],
    });
  });

  it("edits a user, disables and enables a member, and shows last_owner error", async () => {
    let list: User[] = [owner, alice];
    const { requests } = fakeApi(
      routes({
        "/api/v1/users": () => ({ body: { items: list } }),
        [`/api/v1/users/${ALICE_ID}`]: () => {
          list = [owner, { ...alice, display_name: "Alice Lead" }];
          return { body: list[1] };
        },
        [`/api/v1/users/${ALICE_ID}/actions/disable`]: () => {
          list = [
            owner,
            { ...alice, display_name: "Alice Lead", disabled_at: AT },
          ];
          return { body: list[1] };
        },
        [`/api/v1/users/${ALICE_ID}/actions/enable`]: () => {
          list = [
            owner,
            { ...alice, display_name: "Alice Lead", disabled_at: null },
          ];
          return { body: list[1] };
        },
        [`/api/v1/users/${OWNER_ID}/actions/disable`]: {
          status: 409,
          body: { code: "last_owner", params: {} },
        },
      }),
    );

    renderApp("/settings/users");
    await screen.findByText("Alice Dev");

    await userEvent.click(screen.getByRole("button", { name: "Edit alice" }));
    const editDialog = await screen.findByRole("dialog");
    const nameInput = within(editDialog).getByLabelText("Display name");
    await userEvent.clear(nameInput);
    await userEvent.type(nameInput, "Alice Lead");
    await userEvent.click(
      within(editDialog).getByRole("button", { name: "Save changes" }),
    );
    expect(await screen.findByText("Alice Lead")).toBeVisible();

    await userEvent.click(
      screen.getByRole("button", { name: "Disable alice" }),
    );
    const disableDialog = await screen.findByRole("dialog");
    await userEvent.click(
      within(disableDialog).getByRole("button", { name: "Disable user" }),
    );
    expect(await screen.findByText("Disabled")).toBeVisible();

    await userEvent.click(
      await screen.findByRole("button", { name: "Enable alice" }),
    );
    const enableDialog = await screen.findByRole("dialog");
    await userEvent.click(
      within(enableDialog).getByRole("button", { name: "Enable user" }),
    );
    await waitFor(() => {
      expect(screen.queryByText("Disabled")).toBeNull();
    });

    await userEvent.click(
      screen.getByRole("button", { name: "Disable owner" }),
    );
    const ownerDialog = await screen.findByRole("dialog");
    await userEvent.click(
      within(ownerDialog).getByRole("button", { name: "Disable user" }),
    );
    expect(
      await within(ownerDialog).findByText(
        "At least one active owner must remain.",
      ),
    ).toBeVisible();

    expect(
      requests.some(
        (r) => r.method === "PATCH" && r.path === `/api/v1/users/${ALICE_ID}`,
      ),
    ).toBe(true);
  });

  it("hides admin actions for non-owner members", async () => {
    fakeApi(
      routes({
        "/api/v1/auth/me": {
          body: {
            user: alice,
            projects: [{ project_id: PROJECT_ID, role: "developer" }],
          },
        },
        "/api/v1/users": { body: { items: [alice] } },
      }),
    );

    renderApp("/settings/users");
    expect(await screen.findByText("Alice Dev")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Invite user" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Disable alice" })).toBeNull();
  });
});
