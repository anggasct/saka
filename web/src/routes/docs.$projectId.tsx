import { createFileRoute } from "@tanstack/react-router";

import { DocsPage } from "@/features/docs/docs-page";

type DocsSearch = { path?: string; draft?: string; chat?: string };

function nonEmpty(value: unknown): string | undefined {
  return typeof value === "string" && value !== "" ? value : undefined;
}

export const Route = createFileRoute("/docs/$projectId")({
  validateSearch: (search: Record<string, unknown>): DocsSearch => {
    const path = nonEmpty(search.path);
    const draft = nonEmpty(search.draft);
    const chat = nonEmpty(search.chat);
    return {
      ...(path === undefined ? {} : { path }),
      ...(path === undefined || draft === undefined ? {} : { draft }),
      ...(chat === undefined ? {} : { chat }),
    };
  },
  component: DocsRoute,
});

function DocsRoute() {
  const { projectId } = Route.useParams();
  const { path, draft, chat } = Route.useSearch();
  return (
    <DocsPage
      key={projectId}
      projectId={projectId}
      path={path}
      draftId={draft}
      chat={chat}
    />
  );
}
