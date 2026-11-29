import { Link, Navigate } from "@tanstack/react-router";
import { useState } from "react";

import { useAuthMe } from "@/features/auth/queries";
import { PageError } from "@/features/delivery/page-error";
import { useProjects } from "@/features/delivery/queries";
import { useT } from "@/i18n/use-t";
import { Badge } from "@/ui/badge";
import { Card } from "@/ui/card";
import { Skeleton } from "@/ui/skeleton";

const INIT_COMMAND = "saka init";

export function SettingsIndexPage() {
  const t = useT();
  const [showRemoved, setShowRemoved] = useState(false);
  const me = useAuthMe();
  const projects = useProjects(showRemoved);
  const items = projects.data ?? [];
  const only = !showRemoved && items.length === 1 ? items[0] : undefined;
  if (only !== undefined) {
    return (
      <Navigate
        to="/settings/$projectId"
        params={{ projectId: only.id }}
        replace
      />
    );
  }
  const isOwner = me.data?.user.instance_role === "owner";
  return (
    <div className="mx-auto w-full max-w-4xl space-y-4 p-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="text-2xl font-semibold">{t("settings.title")}</h1>
        <div className="flex flex-wrap items-center gap-3">
          {isOwner && (
            <Link
              to="/settings/users"
              className="inline-flex min-h-11 items-center text-sm font-medium text-primary underline underline-offset-4"
            >
              {t("settings.users.link")}
            </Link>
          )}
          <label className="flex min-h-11 items-center gap-2 text-sm">
            <input
              type="checkbox"
              checked={showRemoved}
              className="size-5"
              onChange={(event) => {
                setShowRemoved(event.target.checked);
              }}
            />
            <span>{t("settings.projects.showRemoved")}</span>
          </label>
        </div>
      </div>
      {projects.error !== null ? (
        <PageError
          title="settings.error.title"
          error={projects.error}
          onRetry={() => void projects.refetch()}
        />
      ) : projects.isPending ? (
        <div role="status" aria-busy="true" aria-label={t("settings.loading")}>
          <Skeleton className="h-24" />
        </div>
      ) : items.length === 0 ? (
        <Card className="space-y-3 p-4">
          <h2 className="font-semibold">{t("settings.empty.title")}</h2>
          <p className="text-sm text-muted-foreground">
            {t("settings.empty.body")}
          </p>
          <code className="block overflow-x-auto rounded bg-muted p-2 text-sm">
            {INIT_COMMAND}
          </code>
        </Card>
      ) : (
        <section aria-labelledby="settings-projects" className="space-y-2">
          <h2 id="settings-projects" className="font-semibold">
            {t("settings.projects.title")}
          </h2>
          <ul className="space-y-2">
            {items.map((p) => (
              <li key={p.id}>
                <Link
                  to="/settings/$projectId"
                  params={{ projectId: p.id }}
                  className="block min-h-11 rounded-lg border border-border p-3 hover:bg-muted"
                >
                  <span className="flex flex-wrap items-center gap-2 font-medium">
                    <span>{p.name}</span>
                    {p.status === "removed" && (
                      <Badge tone="attention">
                        {t("settings.projects.removedBadge")}
                      </Badge>
                    )}
                  </span>
                  <span className="block text-sm break-words text-muted-foreground">
                    {t("settings.projects.folder", {
                      repo: p.workspace.full_name,
                      path: p.workspace.project_path,
                    })}
                  </span>
                </Link>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
