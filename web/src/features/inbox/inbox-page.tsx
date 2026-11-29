import { useState } from "react";

import { useAuthMe } from "@/features/auth/queries";
import { PageError } from "@/features/delivery/page-error";
import { useUsers } from "@/features/users/queries";
import { useT } from "@/i18n/use-t";
import { Card } from "@/ui/card";
import { Skeleton } from "@/ui/skeleton";

import { InboxCard } from "./inbox-card";
import { useInbox, useInboxSummary } from "./queries";

function Empty() {
  const t = useT();
  const summary = useInboxSummary();
  return (
    <Card className="space-y-3 p-4">
      <h2 className="font-semibold">{t("inbox.empty.title")}</h2>
      <p className="text-sm text-muted-foreground">{t("inbox.empty.body")}</p>
      {summary.data !== undefined && (
        <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1 text-sm">
          <dt className="font-medium">{t("inbox.empty.running")}</dt>
          <dd className="tabular-nums">{summary.data.running}</dd>
          <dt className="font-medium">{t("inbox.empty.merged")}</dt>
          <dd className="tabular-nums">{summary.data.merged_today}</dd>
        </dl>
      )}
    </Card>
  );
}

export function InboxPage({ focus }: { focus?: string }) {
  const t = useT();
  const [assignedToMe, setAssignedToMe] = useState(false);
  const inbox = useInbox(assignedToMe);
  const me = useAuthMe();
  const users = useUsers(me.data !== null && me.data !== undefined);
  const items = inbox.data ?? [];
  const isOwner = me.data?.user.instance_role === "owner";
  const architectProjects = new Set(
    (me.data?.projects ?? [])
      .filter((p) => p.role === "architect")
      .map((p) => p.project_id),
  );
  const people = users.data ?? [];
  return (
    <div className="mx-auto w-full max-w-4xl space-y-4 p-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-baseline gap-3">
          <h1 className="text-2xl font-semibold">{t("inbox.title")}</h1>
          {items.length > 0 && (
            <p className="text-sm text-muted-foreground">
              {t("inbox.summary", { count: items.length })}
            </p>
          )}
        </div>
        <label className="flex min-h-11 items-center gap-2 text-sm">
          <input
            type="checkbox"
            checked={assignedToMe}
            className="size-5"
            onChange={(event) => {
              setAssignedToMe(event.target.checked);
            }}
          />
          <span>{t("inbox.filter.assignedToMe")}</span>
        </label>
      </div>
      {focus !== undefined &&
        !inbox.isPending &&
        inbox.error === null &&
        !items.some((item) => item.id === focus) && (
          <p role="status" className="text-sm text-muted-foreground">
            {t("inbox.gone")}
          </p>
        )}
      {inbox.error !== null ? (
        <PageError
          title="inbox.error.title"
          error={inbox.error}
          onRetry={() => {
            void inbox.refetch();
          }}
        />
      ) : inbox.isPending ? (
        <div
          aria-busy="true"
          aria-label={t("inbox.loading")}
          role="status"
          className="space-y-3"
        >
          <Skeleton className="h-24" />
          <Skeleton className="h-24" />
        </div>
      ) : items.length === 0 ? (
        <Empty />
      ) : (
        <ul className="space-y-3">
          {items.map((item) => (
            <li key={item.id}>
              <InboxCard
                item={item}
                focused={item.id === focus}
                canAssign={isOwner || architectProjects.has(item.project_id)}
                users={people}
              />
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
