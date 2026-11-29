import { useQueryClient } from "@tanstack/react-query";

import { useAuthMe } from "@/features/auth/queries";
import { ActionDialog } from "@/features/delivery/action-dialog";
import { PageError } from "@/features/delivery/page-error";
import { Section } from "@/features/delivery/section";
import { useT } from "@/i18n/use-t";
import { Badge } from "@/ui/badge";
import { Skeleton } from "@/ui/skeleton";

import { EditUserDialog } from "./edit-user-dialog";
import { InviteDialog } from "./invite-dialog";
import { disableUser, enableUser, invalidateUsers, useUsers } from "./queries";
import type { User } from "./queries";

function UserRow({ user, canManage }: { user: User; canManage: boolean }) {
  const t = useT();
  const client = useQueryClient();
  const disabled = user.disabled_at !== null && user.disabled_at !== undefined;
  return (
    <li className="flex flex-wrap items-center justify-between gap-3 py-3">
      <div className="min-w-0 space-y-1">
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-medium break-words">{user.display_name}</span>
          <span className="font-mono text-xs text-muted-foreground break-all">
            {t("users.handle", { handle: user.handle })}
          </span>
          <Badge tone={user.instance_role === "owner" ? "progress" : "neutral"}>
            {user.instance_role === "owner"
              ? t("users.role.owner")
              : t("users.role.member")}
          </Badge>
          <Badge tone={disabled ? "attention" : "success"}>
            {disabled ? t("users.status.disabled") : t("users.status.active")}
          </Badge>
        </div>
      </div>
      {canManage && (
        <div className="flex flex-wrap items-center gap-2">
          <EditUserDialog user={user} />
          {disabled ? (
            <ActionDialog
              trigger={t("users.enable.trigger", { handle: user.handle })}
              title={t("users.enable.title", { handle: user.handle })}
              description={t("users.enable.description")}
              submit={t("users.enable.submit")}
              onSubmit={async (_reason, key) => {
                await enableUser(user.id, key);
                await invalidateUsers(client);
              }}
            />
          ) : (
            <ActionDialog
              trigger={t("users.disable.trigger", { handle: user.handle })}
              title={t("users.disable.title", { handle: user.handle })}
              description={t("users.disable.description")}
              submit={t("users.disable.submit")}
              onSubmit={async (_reason, key) => {
                await disableUser(user.id, key);
                await invalidateUsers(client);
              }}
            />
          )}
        </div>
      )}
    </li>
  );
}

export function UsersPage() {
  const t = useT();
  const me = useAuthMe();
  const users = useUsers();
  const canManage = me.data?.user.instance_role === "owner";
  const items = users.data ?? [];

  return (
    <div className="mx-auto w-full max-w-4xl space-y-4 p-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="text-2xl font-semibold">{t("users.title")}</h1>
        {canManage && <InviteDialog />}
      </div>
      {users.error !== null ? (
        <PageError
          title="users.error.title"
          error={users.error}
          onRetry={() => {
            void users.refetch();
          }}
        />
      ) : users.isPending ? (
        <div
          role="status"
          aria-busy="true"
          aria-label={t("users.loading")}
          className="space-y-2"
        >
          <Skeleton className="h-20" />
          <Skeleton className="h-20" />
        </div>
      ) : (
        <Section title={t("users.section.list")}>
          {items.length === 0 ? (
            <p className="text-sm text-muted-foreground">{t("users.empty")}</p>
          ) : (
            <ul className="divide-y divide-border">
              {items.map((user) => (
                <UserRow key={user.id} user={user} canManage={canManage} />
              ))}
            </ul>
          )}
        </Section>
      )}
    </div>
  );
}
