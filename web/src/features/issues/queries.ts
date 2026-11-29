import { useQuery } from "@tanstack/react-query";

import { api, unwrap } from "@/api/client";
import { QUERY_ROOTS } from "@/api/events";
import type { components } from "@/api/schema";

export type TrackerIntake = components["schemas"]["TrackerIntake"];
export type IssueIntake = TrackerIntake;

const LIMIT = 200;

export const issueKeys = {
  list: (projectId: string) => [QUERY_ROOTS.issueIntakes, projectId] as const,
};

export function useIssueIntakes(projectId: string, enabled: boolean) {
  return useQuery({
    queryKey: issueKeys.list(projectId),
    enabled,
    queryFn: async ({ signal }) =>
      unwrap(
        await api.GET("/api/v1/projects/{project_id}/tracker-intakes", {
          params: {
            path: { project_id: projectId },
            query: { limit: LIMIT },
          },
          signal,
        }),
      ).items,
  });
}

export async function createTrackerIntake(
  projectId: string,
  body: {
    integration_id?: string | null;
    container_id?: string | null;
    external_id: string;
  },
  idempotencyKey: string,
): Promise<TrackerIntake> {
  return unwrap(
    await api.POST("/api/v1/projects/{project_id}/tracker-intakes", {
      params: {
        path: { project_id: projectId },
        header: { "Idempotency-Key": idempotencyKey },
      },
      body,
    }),
  );
}

export async function dismissIssueIntake(
  intakeId: string,
  reason: string | null,
  idempotencyKey: string,
): Promise<void> {
  unwrap(
    await api.POST("/api/v1/tracker-intakes/{intake_id}/actions/dismiss", {
      params: {
        path: { intake_id: intakeId },
        header: { "Idempotency-Key": idempotencyKey },
      },
      body: { reason },
    }),
  );
}

export async function retryIssueIntake(
  intakeId: string,
  idempotencyKey: string,
): Promise<void> {
  unwrap(
    await api.POST("/api/v1/tracker-intakes/{intake_id}/actions/retry", {
      params: {
        path: { intake_id: intakeId },
        header: { "Idempotency-Key": idempotencyKey },
      },
      body: {},
    }),
  );
}
