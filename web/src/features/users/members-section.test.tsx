import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { fakeApi } from "@/test/fake-api";
import type { Routes } from "@/test/fake-api";
import { PROJECT_ID } from "@/test/fixtures";
import { renderWithProviders } from "@/test/render";

import { MembersSection } from "./members-section";
import type { ProjectMember } from "./queries";

const AT = "2026-11-06T10:00:00.000Z";
const OWNER_ID = "00000000-0000-7000-8000-000000000001";
const ALICE_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344aa";
const BOB_ID = "0193f0c4-1b2a-7c3d-9e8f-0011223344bb";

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

const bob = {
  id: BOB_ID,
  handle: "bob",
  display_name: "Bob Viewer",
  instance_role: "member" as const,
  disabled_at: null,
  created_at: AT,
  updated_at: AT,
};

const aliceMember: ProjectMember = {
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
};

const bobMember: ProjectMember = {
  project_id: PROJECT_ID,
  user_id: BOB_ID,
  handle: "bob",
  display_name: "Bob Viewer",
  instance_role: "member",
  role: "viewer",
  added_by: `user:${OWNER_ID}`,
  disabled_at: null,
  created_at: AT,
  updated_at: AT,
};

function routes(extra: Routes = {}): Routes {
  return {
    "/api/v1/auth/me": { body: { user: owner, projects: [] } },
    "/api/v1/users": { body: { items: [owner, alice, bob] } },
    [`/api/v1/projects/${PROJECT_ID}/members`]: {
      body: { items: [aliceMember] },
    },
    ...extra,
  };
}

describe("Project members section", () => {
  it("lets an owner add a member, change role, and remove a member", async () => {
    let members: ProjectMember[] = [aliceMember];
    const { requests } = fakeApi(
      routes({
        [`/api/v1/projects/${PROJECT_ID}/members`]: () => ({
          body: { items: members },
        }),
        [`/api/v1/projects/${PROJECT_ID}/members/${BOB_ID}`]: () => {
          members = [aliceMember, bobMember];
          return { body: bobMember };
        },
        [`/api/v1/projects/${PROJECT_ID}/members/${ALICE_ID}`]: (req) => {
          if (req.method === "DELETE") {
            members = members.filter((m) => m.user_id !== ALICE_ID);
            return { status: 204, body: null };
          }
          members = members.map((m) =>
            m.user_id === ALICE_ID ? { ...m, role: "architect" as const } : m,
          );
          return { body: { ...aliceMember, role: "architect" } };
        },
      }),
    );

    renderWithProviders(<MembersSection projectId={PROJECT_ID} />);
    expect(await screen.findByText("Alice Dev")).toBeVisible();

    await userEvent.selectOptions(await screen.findByLabelText("User"), BOB_ID);
    await userEvent.selectOptions(screen.getByLabelText("Role"), "viewer");
    await userEvent.click(screen.getByRole("button", { name: "Add member" }));
    expect(await screen.findByText("Bob Viewer")).toBeVisible();

    await userEvent.selectOptions(
      screen.getByLabelText("Role for alice"),
      "architect",
    );
    await waitFor(() => {
      expect(
        requests.some(
          (r) =>
            r.method === "PUT" &&
            r.path === `/api/v1/projects/${PROJECT_ID}/members/${ALICE_ID}` &&
            (r.body as { role?: string }).role === "architect",
        ),
      ).toBe(true);
    });

    await userEvent.click(screen.getByRole("button", { name: "Remove alice" }));
    const dialog = await screen.findByRole("dialog");
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Remove member" }),
    );
    await waitFor(() => {
      expect(screen.queryByText("Alice Dev")).toBeNull();
    });
  });

  it("renders read-only membership list for non-owners", async () => {
    fakeApi(
      routes({
        "/api/v1/auth/me": {
          body: {
            user: alice,
            projects: [{ project_id: PROJECT_ID, role: "developer" }],
          },
        },
      }),
    );

    renderWithProviders(<MembersSection projectId={PROJECT_ID} />);
    expect(await screen.findByText("Alice Dev")).toBeVisible();
    expect(screen.getByText("Developer")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Add member" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Remove alice" })).toBeNull();
  });
});
