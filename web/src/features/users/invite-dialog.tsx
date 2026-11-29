import { useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";

import { ApiError } from "@/api/client";
import { fieldParams } from "@/features/delivery/action-dialog";
import { useFormat } from "@/features/delivery/format";
import { useProjects } from "@/features/delivery/queries";
import { errorText } from "@/features/delivery/text";
import { useT } from "@/i18n/use-t";
import { platform } from "@/platform";
import { Button } from "@/ui/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@/ui/dialog";
import { Input } from "@/ui/input";

import { createInvite, invalidateUsers, newIdempotencyKey } from "./queries";
import type {
  InstanceRole,
  InviteCreated,
  ProjectMembershipRef,
  ProjectRole,
} from "./queries";

type Copy = "idle" | "copied" | "failed";
type ProjectSelection = ProjectRole | "";

const SELECT_CLASS =
  "min-h-11 rounded-md border border-input bg-background px-3 py-2 text-sm";

export function InviteDialog() {
  const t = useT();
  const format = useFormat();
  const client = useQueryClient();
  const projects = useProjects();
  const handleId = useId();
  const handleHintId = useId();
  const nameId = useId();
  const roleId = useId();
  const [open, setOpen] = useState(false);
  const [handle, setHandle] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [role, setRole] = useState<InstanceRole>("member");
  const [projectRoles, setProjectRoles] = useState<
    Record<string, ProjectSelection>
  >({});
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [issued, setIssued] = useState<InviteCreated | null>(null);
  const [copy, setCopy] = useState<Copy>("idle");

  const reset = () => {
    setHandle("");
    setDisplayName("");
    setRole("member");
    setProjectRoles({});
    setError(null);
    setIssued(null);
    setCopy("idle");
  };

  const submit = async () => {
    setPending(true);
    setError(null);
    const chosen: ProjectMembershipRef[] = Object.entries(projectRoles)
      .filter((entry): entry is [string, ProjectRole] => entry[1] !== "")
      .map(([project_id, project_role]) => ({
        project_id,
        role: project_role,
      }));
    try {
      const created = await createInvite(
        {
          handle: handle.trim().toLowerCase(),
          display_name: displayName.trim() || handle.trim(),
          instance_role: role,
          projects: role === "owner" ? [] : chosen,
        },
        newIdempotencyKey(),
      );
      setIssued(created);
      setCopy("idle");
      await invalidateUsers(client);
    } catch (caught) {
      setError(
        caught instanceof ApiError
          ? errorText(t, caught.code, fieldParams(caught.params))
          : t("users.invite.failed"),
      );
    }
    setPending(false);
  };

  const copyCode = async () => {
    setCopy(
      (await platform.copyText(issued?.code ?? "")) ? "copied" : "failed",
    );
  };

  const ready = handle.trim() !== "" && !pending;
  const projectItems = projects.data ?? [];

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) {
          reset();
        }
      }}
    >
      <DialogTrigger asChild>
        <Button>{t("users.invite.trigger")}</Button>
      </DialogTrigger>
      <DialogContent>
        {issued !== null ? (
          <>
            <DialogTitle>
              {t("users.invite.codeTitle", { handle: issued.handle })}
            </DialogTitle>
            <DialogDescription>
              {t("users.invite.codeDescription", { name: issued.display_name })}
            </DialogDescription>
            <p className="font-mono text-2xl tracking-widest select-all">
              {issued.code}
            </p>
            <p className="text-sm">{t("auth.pairing.shown")}</p>
            <p className="text-sm text-muted-foreground">
              {t("auth.pairing.expires", {
                time: format.relative(issued.expires_at),
              })}
            </p>
            <p role="status" className="text-sm">
              {copy === "copied"
                ? t("auth.pairing.copied")
                : copy === "failed"
                  ? t("auth.pairing.copyFailed")
                  : ""}
            </p>
            <div className="flex flex-wrap justify-end gap-2">
              <Button
                variant="outline"
                onClick={() => {
                  void copyCode();
                }}
              >
                {t("auth.pairing.copy")}
              </Button>
              <DialogClose asChild>
                <Button>{t("auth.pairing.close")}</Button>
              </DialogClose>
            </div>
          </>
        ) : (
          <>
            <DialogTitle>{t("users.invite.title")}</DialogTitle>
            <DialogDescription>
              {t("users.invite.description")}
            </DialogDescription>
            <form
              className="space-y-3"
              onSubmit={(event) => {
                event.preventDefault();
                if (ready) {
                  void submit();
                }
              }}
            >
              <div className="space-y-1">
                <label htmlFor={handleId} className="text-sm font-medium">
                  {t("users.invite.handle")}
                </label>
                <Input
                  id={handleId}
                  value={handle}
                  onChange={(event) => {
                    setHandle(event.target.value);
                  }}
                  autoComplete="off"
                  autoCapitalize="none"
                  spellCheck={false}
                  maxLength={64}
                  aria-describedby={handleHintId}
                />
                <p id={handleHintId} className="text-xs text-muted-foreground">
                  {t("users.invite.handleHint")}
                </p>
              </div>
              <div className="space-y-1">
                <label htmlFor={nameId} className="text-sm font-medium">
                  {t("users.invite.displayName")}
                </label>
                <Input
                  id={nameId}
                  value={displayName}
                  onChange={(event) => {
                    setDisplayName(event.target.value);
                  }}
                  autoComplete="off"
                  maxLength={120}
                />
              </div>
              <div className="space-y-1">
                <label htmlFor={roleId} className="block text-sm font-medium">
                  {t("users.invite.role")}
                </label>
                <select
                  id={roleId}
                  value={role}
                  onChange={(event) => {
                    setRole(event.target.value as InstanceRole);
                  }}
                  className={`${SELECT_CLASS} w-full`}
                >
                  <option value="member">{t("users.role.member")}</option>
                  <option value="owner">{t("users.role.owner")}</option>
                </select>
              </div>
              {role === "member" && projectItems.length > 0 && (
                <fieldset className="space-y-2">
                  <legend className="text-sm font-medium">
                    {t("users.invite.projects")}
                  </legend>
                  <ul className="space-y-2">
                    {projectItems.map((proj) => {
                      const selectId = `${handleId}-proj-${proj.id}`;
                      return (
                        <li
                          key={proj.id}
                          className="flex flex-wrap items-center justify-between gap-2"
                        >
                          <label
                            htmlFor={selectId}
                            className="min-w-0 text-sm break-words"
                          >
                            {proj.name}
                          </label>
                          <select
                            id={selectId}
                            value={projectRoles[proj.id] ?? ""}
                            onChange={(event) => {
                              const next = event.target
                                .value as ProjectSelection;
                              setProjectRoles((prev) => ({
                                ...prev,
                                [proj.id]: next,
                              }));
                            }}
                            className={SELECT_CLASS}
                          >
                            <option value="">
                              {t("users.invite.projectNone")}
                            </option>
                            <option value="architect">
                              {t("settings.members.role.architect")}
                            </option>
                            <option value="developer">
                              {t("settings.members.role.developer")}
                            </option>
                            <option value="viewer">
                              {t("settings.members.role.viewer")}
                            </option>
                          </select>
                        </li>
                      );
                    })}
                  </ul>
                </fieldset>
              )}
              {error !== null && (
                <p role="alert" className="text-sm text-danger-foreground">
                  {error}
                </p>
              )}
              <div className="flex flex-wrap justify-end gap-2">
                <DialogClose asChild>
                  <Button type="button" variant="outline">
                    {t("users.invite.cancel")}
                  </Button>
                </DialogClose>
                <Button type="submit" disabled={!ready}>
                  {pending
                    ? t("users.invite.pending")
                    : t("users.invite.submit")}
                </Button>
              </div>
            </form>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
