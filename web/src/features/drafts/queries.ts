import { keepPreviousData, useQuery } from "@tanstack/react-query";

import { api, unwrap } from "@/api/client";
import { QUERY_ROOTS } from "@/api/events";
import type { components } from "@/api/schema";

export type SpecDraft = components["schemas"]["SpecDraft"];
export type SpecDraftContent = components["schemas"]["SpecDraftContent"];
export type SpecDraftChanges = components["schemas"]["SpecDraftChanges"];
export type CreateSpecDraftBody = components["schemas"]["CreateSpecDraftBody"];

export type DraftFilter = "active" | "all";

const LIMIT = 200;

export const draftKeys = {
  list: (projectId: string, filter: DraftFilter) =>
    [QUERY_ROOTS.specDrafts, "project", projectId, filter] as const,
  detail: (id: string) => [QUERY_ROOTS.specDrafts, "detail", id] as const,
  content: (id: string, path?: string) =>
    path === undefined
      ? ([QUERY_ROOTS.specDrafts, "content", id] as const)
      : ([QUERY_ROOTS.specDrafts, "content", id, path] as const),
  changes: (id: string) => [QUERY_ROOTS.specDrafts, "changes", id] as const,
};

export function useProjectDrafts(projectId: string, filter: DraftFilter) {
  return useQuery({
    queryKey: draftKeys.list(projectId, filter),
    placeholderData: keepPreviousData,
    queryFn: async ({ signal }) =>
      unwrap(
        await api.GET("/api/v1/projects/{project_id}/spec-drafts", {
          params: {
            path: { project_id: projectId },
            query: { state: filter, limit: LIMIT },
          },
          signal,
        }),
      ).items,
  });
}

export function useDraft(id: string, enabled = true) {
  return useQuery({
    queryKey: draftKeys.detail(id),
    enabled: enabled && id !== "",
    queryFn: async ({ signal }) =>
      unwrap(
        await api.GET("/api/v1/spec-drafts/{spec_draft_id}", {
          params: { path: { spec_draft_id: id } },
          signal,
        }),
      ),
  });
}

export function useDraftContent(id: string, enabled: boolean) {
  return useQuery({
    queryKey: draftKeys.content(id),
    enabled,
    retry: false,
    staleTime: Infinity,
    queryFn: async ({ signal }) =>
      unwrap(
        await api.GET("/api/v1/spec-drafts/{spec_draft_id}/content", {
          params: { path: { spec_draft_id: id } },
          signal,
        }),
      ),
  });
}

export function useDraftContentAt(
  id: string,
  path: string | undefined,
  enabled: boolean,
) {
  return useQuery({
    queryKey: draftKeys.content(id, path),
    enabled: enabled && id !== "" && path !== undefined && path !== "",
    retry: false,
    queryFn: async ({ signal }) =>
      unwrap(
        await api.GET("/api/v1/spec-drafts/{spec_draft_id}/content", {
          params: {
            path: { spec_draft_id: id },
            ...(path === undefined ? {} : { query: { path } }),
          },
          signal,
        }),
      ),
  });
}

export function useDraftChanges(id: string, enabled: boolean) {
  return useQuery({
    queryKey: draftKeys.changes(id),
    enabled,
    queryFn: async ({ signal }) =>
      unwrap(
        await api.GET("/api/v1/spec-drafts/{spec_draft_id}/changes", {
          params: { path: { spec_draft_id: id } },
          signal,
        }),
      ),
  });
}

export async function createDraft(
  projectId: string,
  body: CreateSpecDraftBody,
  idempotencyKey: string,
): Promise<SpecDraft> {
  return unwrap(
    await api.POST("/api/v1/projects/{project_id}/spec-drafts", {
      params: {
        path: { project_id: projectId },
        header: { "Idempotency-Key": idempotencyKey },
      },
      body,
    }),
  );
}

export async function retryDraft(
  id: string,
  reason: string,
  note: string | null,
  idempotencyKey: string,
): Promise<void> {
  unwrap(
    await api.POST("/api/v1/spec-drafts/{spec_draft_id}/actions/retry", {
      params: {
        path: { spec_draft_id: id },
        header: { "Idempotency-Key": idempotencyKey },
      },
      body: { reason, note },
    }),
  );
}

export async function cancelDraft(
  id: string,
  reason: string,
  idempotencyKey: string,
): Promise<void> {
  unwrap(
    await api.POST("/api/v1/spec-drafts/{spec_draft_id}/actions/cancel", {
      params: {
        path: { spec_draft_id: id },
        header: { "Idempotency-Key": idempotencyKey },
      },
      body: { reason },
    }),
  );
}

export async function messageDraft(
  id: string,
  text: string,
  idempotencyKey: string,
  attachments?: readonly string[],
): Promise<void> {
  unwrap(
    await api.POST("/api/v1/spec-drafts/{spec_draft_id}/message", {
      params: {
        path: { spec_draft_id: id },
        header: { "Idempotency-Key": idempotencyKey },
      },
      body:
        attachments !== undefined && attachments.length > 0
          ? { text, attachments: [...attachments] }
          : { text },
    }),
  );
}

export async function commitDraft(
  id: string,
  message: string | null,
  idempotencyKey: string,
): Promise<void> {
  unwrap(
    await api.POST("/api/v1/spec-drafts/{spec_draft_id}/commit", {
      params: {
        path: { spec_draft_id: id },
        header: { "Idempotency-Key": idempotencyKey },
      },
      body: { message },
    }),
  );
}

export async function closeDraft(
  id: string,
  idempotencyKey: string,
): Promise<void> {
  unwrap(
    await api.POST("/api/v1/spec-drafts/{spec_draft_id}/close", {
      params: {
        path: { spec_draft_id: id },
        header: { "Idempotency-Key": idempotencyKey },
      },
    }),
  );
}

export async function discardDraft(
  id: string,
  reason: string,
  idempotencyKey: string,
): Promise<void> {
  unwrap(
    await api.POST("/api/v1/spec-drafts/{spec_draft_id}/discard", {
      params: {
        path: { spec_draft_id: id },
        header: { "Idempotency-Key": idempotencyKey },
      },
      body: { reason },
    }),
  );
}
