import { useQuery } from "@tanstack/react-query";
import type { QueryClient } from "@tanstack/react-query";

import { api, newIdempotencyKey, unwrap } from "@/api/client";
import { QUERY_ROOTS } from "@/api/events";
import type { components } from "@/api/schema";

export type User = components["schemas"]["User"];
export type InstanceRole = components["schemas"]["InstanceRole"];
export type ProjectRole = components["schemas"]["ProjectRole"];
export type InviteCreated = components["schemas"]["InviteCreated"];
export type ProjectMember = components["schemas"]["ProjectMember"];
export type ProjectMembershipRef =
  components["schemas"]["ProjectMembershipRef"];

export const userKeys = {
  list: [QUERY_ROOTS.users, "list"] as const,
  members: (projectId: string) => [QUERY_ROOTS.members, projectId] as const,
};

function headers(idempotencyKey: string) {
  return { "Idempotency-Key": idempotencyKey };
}

export function useUsers(enabled = true) {
  return useQuery({
    queryKey: userKeys.list,
    enabled,
    queryFn: async ({ signal }): Promise<User[] | null> => {
      const result = await api.GET("/api/v1/users", { signal });
      if (result.data !== undefined) {
        return result.data.items;
      }
      if (result.response.status === 404) {
        return null;
      }
      return unwrap(result);
    },
  });
}

export function useProjectMembers(projectId: string, enabled = true) {
  return useQuery({
    queryKey: userKeys.members(projectId),
    enabled,
    queryFn: async ({ signal }): Promise<ProjectMember[] | null> => {
      const result = await api.GET("/api/v1/projects/{project_id}/members", {
        params: { path: { project_id: projectId } },
        signal,
      });
      if (result.data !== undefined) {
        return result.data.items;
      }
      if (result.response.status === 404) {
        return null;
      }
      return unwrap(result);
    },
  });
}

export async function createInvite(
  body: {
    handle: string;
    display_name: string;
    instance_role: InstanceRole;
    projects: ProjectMembershipRef[];
  },
  idempotencyKey: string,
): Promise<InviteCreated> {
  return unwrap(
    await api.POST("/api/v1/users/invites", {
      params: { header: headers(idempotencyKey) },
      body,
    }),
  );
}

export async function updateUser(
  userId: string,
  body: { display_name?: string; instance_role?: InstanceRole },
  idempotencyKey: string,
): Promise<User> {
  return unwrap(
    await api.PATCH("/api/v1/users/{user_id}", {
      params: {
        path: { user_id: userId },
        header: headers(idempotencyKey),
      },
      body,
    }),
  );
}

export async function disableUser(
  userId: string,
  idempotencyKey: string,
): Promise<User> {
  return unwrap(
    await api.POST("/api/v1/users/{user_id}/actions/disable", {
      params: {
        path: { user_id: userId },
        header: headers(idempotencyKey),
      },
    }),
  );
}

export async function enableUser(
  userId: string,
  idempotencyKey: string,
): Promise<User> {
  return unwrap(
    await api.POST("/api/v1/users/{user_id}/actions/enable", {
      params: {
        path: { user_id: userId },
        header: headers(idempotencyKey),
      },
    }),
  );
}

export async function setProjectMember(
  projectId: string,
  userId: string,
  role: ProjectRole,
  idempotencyKey: string,
): Promise<ProjectMember> {
  return unwrap(
    await api.PUT("/api/v1/projects/{project_id}/members/{user_id}", {
      params: {
        path: { project_id: projectId, user_id: userId },
        header: headers(idempotencyKey),
      },
      body: { role },
    }),
  );
}

export async function removeProjectMember(
  projectId: string,
  userId: string,
  idempotencyKey: string,
): Promise<void> {
  const result = await api.DELETE(
    "/api/v1/projects/{project_id}/members/{user_id}",
    {
      params: {
        path: { project_id: projectId, user_id: userId },
        header: headers(idempotencyKey),
      },
    },
  );
  if (result.error !== undefined) {
    unwrap(result);
  }
}

export async function invalidateUsers(client: QueryClient): Promise<void> {
  await Promise.all([
    client.invalidateQueries({ queryKey: [QUERY_ROOTS.users] }),
    client.invalidateQueries({ queryKey: [QUERY_ROOTS.auth] }),
    client.invalidateQueries({ queryKey: [QUERY_ROOTS.members] }),
  ]);
}

export async function invalidateMembers(
  client: QueryClient,
  projectId: string,
): Promise<void> {
  await Promise.all([
    client.invalidateQueries({ queryKey: userKeys.members(projectId) }),
    client.invalidateQueries({ queryKey: [QUERY_ROOTS.users] }),
  ]);
}

export { newIdempotencyKey };
