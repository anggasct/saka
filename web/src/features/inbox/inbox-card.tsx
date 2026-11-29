import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useRef, useState } from "react";

import { ApiError } from "@/api/client";
import { DecisionForm } from "@/features/decisions/decision-form";
import { optionsOf } from "@/features/decisions/text";
import { useFormat } from "@/features/delivery/format";
import { errorText, label, record, text } from "@/features/delivery/text";
import { When } from "@/features/delivery/when";
import { useProjectMembers } from "@/features/users/queries";
import type { User } from "@/features/users/queries";
import { useT } from "@/i18n/use-t";
import { Badge } from "@/ui/badge";
import { cn } from "@/ui/cn";

import { Primary, Secondary } from "./inbox-action";
import { assignItem, invalidateInbox, newIdempotencyKey } from "./queries";
import type { InboxItem } from "./queries";
import { heading, issueOf, kindTone, sentence } from "./text";

const ASSIGN_SELECT_CLASS =
  "min-h-11 max-w-full rounded-md border border-input bg-background px-2 py-1 text-sm";

function AssignControl({
  item,
  title,
  owners,
}: {
  item: InboxItem;
  title: string;
  owners: readonly User[];
}) {
  const t = useT();
  const client = useQueryClient();
  const selectId = useId();
  const members = useProjectMembers(item.project_id);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (members.data === null || members.data === undefined) {
    return null;
  }

  const options = new Map<string, { handle: string; displayName: string }>();
  for (const m of members.data) {
    if (m.disabled_at === null || m.disabled_at === undefined) {
      options.set(m.user_id, { handle: m.handle, displayName: m.display_name });
    }
  }
  for (const owner of owners) {
    if (
      owner.instance_role === "owner" &&
      (owner.disabled_at === null || owner.disabled_at === undefined) &&
      !options.has(owner.id)
    ) {
      options.set(owner.id, {
        handle: owner.handle,
        displayName: owner.display_name,
      });
    }
  }

  if (options.size === 0 && (item.assignee_user_id ?? null) === null) {
    return null;
  }

  const assign = async (next: string) => {
    setPending(true);
    setError(null);
    try {
      await assignItem(item.id, next === "" ? null : next, newIdempotencyKey());
      await invalidateInbox(client);
    } catch (caught) {
      setError(
        caught instanceof ApiError
          ? errorText(t, caught.code, caught.params)
          : t("inbox.assignee.failed"),
      );
    }
    setPending(false);
  };

  return (
    <div className="flex flex-wrap items-center gap-2">
      <label htmlFor={selectId} className="sr-only">
        {t("inbox.assignee.label", { title })}
      </label>
      <select
        id={selectId}
        value={item.assignee_user_id ?? ""}
        disabled={pending}
        onChange={(event) => {
          void assign(event.target.value);
        }}
        className={ASSIGN_SELECT_CLASS}
      >
        <option value="">{t("inbox.assignee.unassigned")}</option>
        {[...options.entries()].map(([id, person]) => (
          <option key={id} value={id}>
            {t("users.personOption", {
              name: person.displayName,
              handle: person.handle,
            })}
          </option>
        ))}
      </select>
      {error !== null && (
        <p role="alert" className="text-xs text-danger-foreground">
          {error}
        </p>
      )}
    </div>
  );
}

export function InboxCard({
  item,
  focused = false,
  canAssign = false,
  users = [],
}: {
  item: InboxItem;
  focused?: boolean;
  canAssign?: boolean;
  users?: readonly User[];
}) {
  const t = useT();
  const format = useFormat();
  const titleId = useId();
  const ref = useRef<HTMLElement>(null);
  useEffect(() => {
    if (focused) {
      ref.current?.focus();
    }
  }, [focused]);
  const title = heading(t, item);
  const params = record(item.params);
  const summary = text(params.summary);
  const issue = issueOf(params);
  const decision = item.subject === "decision";
  const context = text(params.context);
  const assigneeId = item.assignee_user_id ?? null;
  const assignee =
    assigneeId === null ? undefined : users.find((u) => u.id === assigneeId);
  return (
    <article
      ref={ref}
      tabIndex={focused ? -1 : undefined}
      aria-labelledby={titleId}
      className={cn(
        "space-y-2 rounded-md border border-attention bg-card p-3 text-sm",
        focused && "ring-2 ring-ring",
      )}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <Badge tone={kindTone(item.kind)}>
            {label(t, "inbox.kind", item.kind)}
          </Badge>
          <span className="break-words text-muted-foreground">
            {item.project_name}
          </span>
          {assigneeId !== null && (
            <Badge tone="progress">
              {t("inbox.assignee.badge", {
                name: assignee?.display_name ?? assigneeId.slice(0, 8),
              })}
            </Badge>
          )}
        </div>
        <span className="text-xs text-muted-foreground">
          <When iso={item.opened_at} />
        </span>
      </div>
      <h2 id={titleId} className="font-semibold break-words">
        {title}
      </h2>
      <p className="break-words">{sentence(t, item, format.relative)}</p>
      {issue !== null && item.subject === "spec" && (
        <a
          className="inline-flex min-h-11 items-center text-sm font-medium break-words text-primary underline underline-offset-4"
          href={issue.url}
          rel="noreferrer"
          target="_blank"
        >
          {t("inbox.fromTracker", { key: issue.key })}
        </a>
      )}
      {decision && context !== "" && (
        <p className="break-words whitespace-pre-wrap text-muted-foreground">
          {context}
        </p>
      )}
      {decision && (
        <DecisionForm
          id={text(record(item.action.params).decision_request_id)}
          options={optionsOf(params.options)}
        />
      )}
      {item.subject === "permission" && summary !== "" && (
        <pre className="rounded bg-muted p-2 text-xs break-words whitespace-pre-wrap">
          {summary}
        </pre>
      )}
      <div className="flex flex-wrap items-center gap-2">
        {!decision && <Primary item={item} />}
        <Secondary item={item} />
        {canAssign && (
          <AssignControl item={item} title={title} owners={users} />
        )}
      </div>
    </article>
  );
}
