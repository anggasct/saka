import { useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";

import { ApiError } from "@/api/client";
import { fieldParams } from "@/features/delivery/action-dialog";
import { errorText } from "@/features/delivery/text";
import { useT } from "@/i18n/use-t";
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

import { invalidateUsers, newIdempotencyKey, updateUser } from "./queries";
import type { InstanceRole, User } from "./queries";

const SELECT_CLASS =
  "min-h-11 w-full rounded-md border border-input bg-background px-3 py-2 text-sm";

export function EditUserDialog({ user }: { user: User }) {
  const t = useT();
  const client = useQueryClient();
  const nameId = useId();
  const roleId = useId();
  const [open, setOpen] = useState(false);
  const [displayName, setDisplayName] = useState(user.display_name);
  const [role, setRole] = useState<InstanceRole>(user.instance_role);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    setPending(true);
    setError(null);
    try {
      await updateUser(
        user.id,
        {
          display_name: displayName.trim(),
          instance_role: role,
        },
        newIdempotencyKey(),
      );
      await invalidateUsers(client);
      setOpen(false);
    } catch (caught) {
      setError(
        caught instanceof ApiError
          ? errorText(t, caught.code, fieldParams(caught.params))
          : t("users.edit.failed"),
      );
    }
    setPending(false);
  };

  const ready = displayName.trim() !== "" && !pending;

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (next) {
          setDisplayName(user.display_name);
          setRole(user.instance_role);
          setError(null);
        }
      }}
    >
      <DialogTrigger asChild>
        <Button variant="outline">
          {t("users.edit.trigger", { handle: user.handle })}
        </Button>
      </DialogTrigger>
      <DialogContent>
        <DialogTitle>
          {t("users.edit.title", { handle: user.handle })}
        </DialogTitle>
        <DialogDescription>{t("users.edit.description")}</DialogDescription>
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
              className={SELECT_CLASS}
            >
              <option value="member">{t("users.role.member")}</option>
              <option value="owner">{t("users.role.owner")}</option>
            </select>
          </div>
          {error !== null && (
            <p role="alert" className="text-sm text-danger-foreground">
              {error}
            </p>
          )}
          <div className="flex flex-wrap justify-end gap-2">
            <DialogClose asChild>
              <Button type="button" variant="outline">
                {t("users.edit.cancel")}
              </Button>
            </DialogClose>
            <Button type="submit" disabled={!ready}>
              {pending ? t("users.edit.pending") : t("users.edit.submit")}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
