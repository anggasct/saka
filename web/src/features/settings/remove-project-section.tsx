import { useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useId, useState } from "react";

import { ApiError } from "@/api/client";
import { QUERY_ROOTS } from "@/api/events";
import { useKeyedRun } from "@/api/use-keyed-run";
import { useFormat } from "@/features/delivery/format";
import { label } from "@/features/delivery/text";
import { useT } from "@/i18n/use-t";
import { Badge } from "@/ui/badge";
import { Button } from "@/ui/button";
import { Card } from "@/ui/card";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@/ui/dialog";
import { Textarea } from "@/ui/textarea";

import { invalidate, removeProject } from "./queries";
import type { Project } from "./queries";
import {
  activeProjectDrafts,
  activeProjectTasks,
  settingsErrorText,
} from "./text";

function ActiveWorkDetails({ params }: { params: Record<string, unknown> }) {
  const t = useT();
  const tasks = activeProjectTasks(params);
  const drafts = activeProjectDrafts(params);
  return (
    <div className="space-y-2 text-sm">
      {tasks.length > 0 && (
        <div className="space-y-1">
          <p className="font-medium">
            {t("settings.remove.activeTasksHeading")}
          </p>
          <ul className="list-disc space-y-1 pl-5">
            {tasks.map((task) => (
              <li key={task.id} className="flex flex-wrap gap-x-2">
                <Link
                  to="/delivery/tasks/$workItemId"
                  params={{ workItemId: task.id }}
                  className="text-primary underline underline-offset-4"
                >
                  {task.key}
                </Link>
                <span>{label(t, "task.state", task.state)}</span>
              </li>
            ))}
          </ul>
        </div>
      )}
      {drafts.length > 0 && (
        <div className="space-y-1">
          <p className="font-medium">
            {t("settings.remove.activeDraftsHeading")}
          </p>
          <ul className="list-disc space-y-1 pl-5">
            {drafts.map((draft) => (
              <li key={draft.id} className="flex flex-wrap gap-x-2">
                <span>
                  {draft.path === ""
                    ? t("settings.remove.conversationLabel")
                    : draft.path}
                </span>
                <span>{label(t, "draft.state", draft.state)}</span>
              </li>
            ))}
          </ul>
        </div>
      )}
      <p className="text-muted-foreground">{t("settings.remove.activeHint")}</p>
    </div>
  );
}

function RemoveProjectForm({
  project,
  onClose,
}: {
  project: Project;
  onClose: () => void;
}) {
  const t = useT();
  const client = useQueryClient();
  const action = useKeyedRun();
  const [reason, setReason] = useState("");
  const [cancelTasks, setCancelTasks] = useState(false);
  const reasonId = useId();
  const trimmed = reason.trim();
  const blocked =
    action.pending || trimmed.length === 0 || trimmed.length > 500;
  const activeWorkError =
    action.error instanceof ApiError &&
    action.error.code === "project_has_active_tasks"
      ? action.error
      : null;

  const submit = async () => {
    const fingerprint = `${trimmed}\u0000${cancelTasks ? "1" : "0"}`;
    const done = await action.run(fingerprint, async (key) => {
      await removeProject(project.id, trimmed, cancelTasks, key);
      await invalidate(client, QUERY_ROOTS.projects);
      await invalidate(client, QUERY_ROOTS.inbox);
    });
    if (done) {
      onClose();
    }
  };

  return (
    <form
      className="space-y-3"
      onSubmit={(event) => {
        event.preventDefault();
        if (!blocked) {
          void submit();
        }
      }}
    >
      <div className="space-y-1">
        <label htmlFor={reasonId} className="text-sm font-medium">
          {t("settings.remove.reasonLabel")}
        </label>
        <Textarea
          id={reasonId}
          value={reason}
          rows={3}
          maxLength={500}
          placeholder={t("settings.remove.reasonPlaceholder")}
          onChange={(event) => {
            setReason(event.target.value);
          }}
        />
      </div>
      <label className="flex min-h-11 items-center gap-2 text-sm">
        <input
          type="checkbox"
          checked={cancelTasks}
          className="size-5"
          onChange={(event) => {
            setCancelTasks(event.target.checked);
          }}
        />
        <span>{t("settings.remove.cancelTasksLabel")}</span>
      </label>
      {action.error !== null && (
        <div
          role="alert"
          className="space-y-2 rounded-md border border-border bg-muted p-3"
        >
          <p className="text-sm text-danger-foreground">
            {action.error instanceof ApiError
              ? settingsErrorText(t, action.error.code, action.error.params)
              : settingsErrorText(t, "network_error")}
          </p>
          {activeWorkError !== null && (
            <ActiveWorkDetails params={activeWorkError.params} />
          )}
        </div>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <DialogClose asChild>
          <Button type="button" variant="outline">
            {t("dialog.cancel")}
          </Button>
        </DialogClose>
        <Button type="submit" disabled={blocked}>
          {action.pending
            ? t("settings.remove.submitting")
            : t("settings.remove.confirm")}
        </Button>
      </div>
    </form>
  );
}

export function RemovedProjectBanner({ project }: { project: Project }) {
  const t = useT();
  const format = useFormat();
  return (
    <Card role="status" className="space-y-2 border-border p-4">
      <div className="flex flex-wrap items-center gap-2">
        <Badge tone="attention">{t("settings.projects.removedBadge")}</Badge>
        <h2 className="font-semibold">{t("settings.removed.bannerTitle")}</h2>
      </div>
      <p className="text-sm text-muted-foreground">
        {t("settings.removed.bannerBody")}
      </p>
      {project.removed_reason != null && (
        <p className="text-sm">
          {t("settings.removed.reason", { reason: project.removed_reason })}
        </p>
      )}
      {project.removed_at != null && (
        <p className="text-xs text-muted-foreground">
          <time dateTime={project.removed_at}>
            {t("settings.removed.removedAt", {
              at: format.absolute(project.removed_at),
            })}
          </time>
        </p>
      )}
      <Link
        to="/settings"
        className="inline-flex min-h-11 items-center text-sm font-medium text-primary underline underline-offset-4"
      >
        {t("settings.notFound.back")}
      </Link>
    </Card>
  );
}

export function RemoveProjectSection({ project }: { project: Project }) {
  const t = useT();
  const [open, setOpen] = useState(false);

  return (
    <Card className="space-y-3 p-4">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="space-y-1">
          <h2 className="font-semibold">{t("settings.remove.title")}</h2>
          <p className="text-sm text-muted-foreground">
            {t("settings.remove.description")}
          </p>
        </div>
        <Dialog open={open} onOpenChange={setOpen}>
          <DialogTrigger asChild>
            <Button type="button" variant="outline">
              {t("settings.remove.button")}
            </Button>
          </DialogTrigger>
          <DialogContent>
            <DialogTitle>
              {t("settings.remove.dialogTitle", { name: project.name })}
            </DialogTitle>
            <DialogDescription>
              {t("settings.remove.dialogDescription")}
            </DialogDescription>
            {open && (
              <RemoveProjectForm
                project={project}
                onClose={() => {
                  setOpen(false);
                }}
              />
            )}
          </DialogContent>
        </Dialog>
      </div>
    </Card>
  );
}
