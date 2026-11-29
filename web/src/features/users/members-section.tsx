import { useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";

import { ApiError } from "@/api/client";
import { useAuthMe } from "@/features/auth/queries";
import { ActionDialog } from "@/features/delivery/action-dialog";
import { PageError } from "@/features/delivery/page-error";
import { Section } from "@/features/delivery/section";
import { errorText } from "@/features/delivery/text";
import { useT } from "@/i18n/use-t";
import { Badge } from "@/ui/badge";
import { Button } from "@/ui/button";
import { Skeleton } from "@/ui/skeleton";

import {
  invalidateMembers,
  newIdempotencyKey,
  removeProjectMember,
  setProjectMember,
  useProjectMembers,
  useUsers,
} from "./queries";
import type { ProjectMember, ProjectRole } from "./queries";

const SELECT_CLASS =
  "min-h-11 rounded-md border border-input bg-background px-3 py-2 text-sm";

function roleLabel(t: ReturnType<typeof useT>, role: ProjectRole): string {
  if (role === "architect") {
    return t("settings.members.role.architect");
  }
  if (role === "developer") {
    return t("settings.members.role.developer");
  }
  return t("settings.members.role.viewer");
}

function MemberRow({
  projectId,
  member,
  canManage,
  onError,
}: {
  projectId: string;
  member: ProjectMember;
  canManage: boolean;
  onError: (msg: string | null) => void;
}) {
  const t = useT();
  const client = useQueryClient();
  const selectId = useId();
  const [pending, setPending] = useState(false);
  const disabled =
    member.disabled_at !== null && member.disabled_at !== undefined;

  const changeRole = async (next: ProjectRole) => {
    setPending(true);
    onError(null);
    try {
      await setProjectMember(
        projectId,
        member.user_id,
        next,
        newIdempotencyKey(),
      );
      await invalidateMembers(client, projectId);
    } catch (caught) {
      onError(
        caught instanceof ApiError
          ? errorText(t, caught.code, caught.params)
          : t("settings.members.updateFailed"),
      );
    }
    setPending(false);
  };

  return (
    <li className="flex flex-wrap items-center justify-between gap-3 py-3">
      <div className="min-w-0 space-y-1">
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-medium break-words">{member.display_name}</span>
          <span className="font-mono text-xs text-muted-foreground break-all">
            {t("users.handle", { handle: member.handle })}
          </span>
          {!canManage && (
            <Badge tone="neutral">{roleLabel(t, member.role)}</Badge>
          )}
          {disabled && (
            <Badge tone="attention">{t("users.status.disabled")}</Badge>
          )}
        </div>
      </div>
      {canManage && (
        <div className="flex flex-wrap items-center gap-2">
          <label htmlFor={selectId} className="sr-only">
            {t("settings.members.roleSelect", { handle: member.handle })}
          </label>
          <select
            id={selectId}
            value={member.role}
            disabled={pending}
            onChange={(event) => {
              void changeRole(event.target.value as ProjectRole);
            }}
            className={SELECT_CLASS}
          >
            <option value="architect">
              {t("settings.members.role.architect")}
            </option>
            <option value="developer">
              {t("settings.members.role.developer")}
            </option>
            <option value="viewer">{t("settings.members.role.viewer")}</option>
          </select>
          <ActionDialog
            trigger={t("settings.members.removeTrigger", {
              handle: member.handle,
            })}
            title={t("settings.members.removeTitle", {
              handle: member.handle,
            })}
            description={t("settings.members.removeDescription")}
            submit={t("settings.members.removeSubmit")}
            onSubmit={async (_reason, key) => {
              await removeProjectMember(projectId, member.user_id, key);
              await invalidateMembers(client, projectId);
            }}
          />
        </div>
      )}
    </li>
  );
}

export function MembersSection({ projectId }: { projectId: string }) {
  const t = useT();
  const client = useQueryClient();
  const me = useAuthMe();
  const members = useProjectMembers(projectId);
  const canManage = me.data?.user.instance_role === "owner";
  const users = useUsers(canManage);
  const userSelectId = useId();
  const roleSelectId = useId();
  const [selectedUserId, setSelectedUserId] = useState("");
  const [selectedRole, setSelectedRole] = useState<ProjectRole>("developer");
  const [adding, setAdding] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (members.data === null) {
    return null;
  }

  const list = members.data ?? [];
  const memberIds = new Set(list.map((m) => m.user_id));
  const candidates = (users.data ?? []).filter(
    (u) =>
      !memberIds.has(u.id) &&
      (u.disabled_at === null || u.disabled_at === undefined),
  );
  const chosenUser = candidates.some((u) => u.id === selectedUserId)
    ? selectedUserId
    : (candidates[0]?.id ?? "");

  const add = async () => {
    if (chosenUser === "") {
      return;
    }
    setAdding(true);
    setError(null);
    try {
      await setProjectMember(
        projectId,
        chosenUser,
        selectedRole,
        newIdempotencyKey(),
      );
      setSelectedUserId("");
      await invalidateMembers(client, projectId);
    } catch (caught) {
      setError(
        caught instanceof ApiError
          ? errorText(t, caught.code, caught.params)
          : t("settings.members.updateFailed"),
      );
    }
    setAdding(false);
  };

  return (
    <Section title={t("settings.members.title")}>
      {members.error !== null ? (
        <PageError
          title="settings.members.error"
          error={members.error}
          onRetry={() => {
            void members.refetch();
          }}
        />
      ) : members.isPending ? (
        <div
          role="status"
          aria-busy="true"
          aria-label={t("settings.members.loading")}
        >
          <Skeleton className="h-16" />
        </div>
      ) : (
        <>
          {list.length === 0 ? (
            <p className="text-sm text-muted-foreground">
              {t("settings.members.empty")}
            </p>
          ) : (
            <ul className="divide-y divide-border">
              {list.map((member) => (
                <MemberRow
                  key={member.user_id}
                  projectId={projectId}
                  member={member}
                  canManage={canManage}
                  onError={setError}
                />
              ))}
            </ul>
          )}
          {canManage &&
            !users.isPending &&
            (candidates.length === 0 ? (
              <p className="text-sm text-muted-foreground">
                {t("settings.members.addEmpty")}
              </p>
            ) : (
              <form
                className="flex flex-wrap items-end gap-2 pt-2"
                onSubmit={(event) => {
                  event.preventDefault();
                  if (!adding && chosenUser !== "") {
                    void add();
                  }
                }}
              >
                <div className="space-y-1">
                  <label
                    htmlFor={userSelectId}
                    className="block text-sm font-medium"
                  >
                    {t("settings.members.addUser")}
                  </label>
                  <select
                    id={userSelectId}
                    value={chosenUser}
                    onChange={(event) => {
                      setSelectedUserId(event.target.value);
                    }}
                    className={SELECT_CLASS}
                  >
                    {candidates.map((u) => (
                      <option key={u.id} value={u.id}>
                        {t("users.personOption", {
                          name: u.display_name,
                          handle: u.handle,
                        })}
                      </option>
                    ))}
                  </select>
                </div>
                <div className="space-y-1">
                  <label
                    htmlFor={roleSelectId}
                    className="block text-sm font-medium"
                  >
                    {t("settings.members.addRole")}
                  </label>
                  <select
                    id={roleSelectId}
                    value={selectedRole}
                    onChange={(event) => {
                      setSelectedRole(event.target.value as ProjectRole);
                    }}
                    className={SELECT_CLASS}
                  >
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
                </div>
                <Button type="submit" disabled={adding || chosenUser === ""}>
                  {adding
                    ? t("settings.members.addPending")
                    : t("settings.members.addSubmit")}
                </Button>
              </form>
            ))}
          {error !== null && (
            <p role="alert" className="text-sm text-danger-foreground">
              {error}
            </p>
          )}
        </>
      )}
    </Section>
  );
}
