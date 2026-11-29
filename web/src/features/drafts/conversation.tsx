import { useQueryClient } from "@tanstack/react-query";
import { type RefObject, useId, useState } from "react";

import { ApiError } from "@/api/client";
import { QUERY_ROOTS } from "@/api/events";
import { useKeyedRun } from "@/api/use-keyed-run";
import { ActionDialog } from "@/features/delivery/action-dialog";
import { codeOf } from "@/features/delivery/page-error";
import { Section } from "@/features/delivery/section";
import { label, record, text } from "@/features/delivery/text";
import { useT } from "@/i18n/use-t";
import { Button } from "@/ui/button";
import { Card } from "@/ui/card";
import { Input } from "@/ui/input";
import { Skeleton } from "@/ui/skeleton";
import { lintMessage } from "@/wasm/diagnostics";
import type { LintIssue } from "@/wasm/spec-tools";

import {
  cancelDraft,
  closeDraft,
  commitDraft,
  discardDraft,
  messageDraft,
  retryDraft,
  useDraftChanges,
  type SpecDraft,
  type SpecDraftChanges,
} from "./queries";

export const MESSAGE_MAX = 4000;
export const COMMIT_MESSAGE_MAX = 200;
export const ATTACHMENTS_MAX = 8;
const RETRY_NOTE_MAX = 4000;
const RELOAD_ON = [
  "invalid_state",
  "draft_not_waiting",
  "draft_decision_open",
  "draft_lint_failed",
  "draft_has_changes",
  "draft_not_a_conversation",
  "retry_limit_reached",
];

function pathsOf(value: unknown): string {
  return Array.isArray(value) ? value.map(text).join(", ") : text(value);
}

export function useAfterOperatorAction() {
  const queryClient = useQueryClient();
  const refresh = () =>
    Promise.all([
      queryClient.invalidateQueries({ queryKey: [QUERY_ROOTS.specDrafts] }),
      queryClient.invalidateQueries({ queryKey: [QUERY_ROOTS.sessions] }),
      queryClient.invalidateQueries({ queryKey: [QUERY_ROOTS.docs] }),
      queryClient.invalidateQueries({ queryKey: [QUERY_ROOTS.specs] }),
    ]);
  return async (action: () => Promise<void>) => {
    try {
      await action();
    } catch (e) {
      if (RELOAD_ON.includes(codeOf(e))) {
        await refresh();
      }
      throw e;
    }
    await refresh();
  };
}

export function useOperatorExplain() {
  const t = useT();
  return (error: unknown): string | null => {
    if (!(error instanceof ApiError)) {
      return null;
    }
    switch (error.code) {
      case "draft_not_waiting":
      case "draft_lint_failed":
      case "draft_decision_open":
      case "draft_no_changes":
      case "draft_not_a_conversation":
      case "invalid_state":
        return t(`draft.error.${error.code}`);
      case "draft_base_moved":
        return t("draft.error.draft_base_moved", {
          paths: pathsOf(error.params.paths),
        });
      case "draft_has_changes":
        return t("draft.error.draft_has_changes", {
          paths: pathsOf(error.params.paths),
        });
      case "architect_conversations_full":
        return t("draft.error.architect_conversations_full", {
          limit: Number(error.params.limit) || 0,
        });
      case "retry_limit_reached":
        return t("draft.error.retry_limit_reached", {
          limit: Number(error.params.limit) || 0,
        });
      default:
        return null;
    }
  };
}

export function PathPicker({
  labelText,
  files,
  selected,
  max,
  onChange,
}: {
  labelText: string;
  files: readonly string[];
  selected: readonly string[];
  max: number;
  onChange: (next: readonly string[]) => void;
}) {
  const t = useT();
  const [custom, setCustom] = useState("");
  const inputId = useId();
  const markdown = files.filter((f) => {
    const lower = f.toLowerCase();
    return lower.endsWith(".md") || lower.endsWith(".markdown");
  });
  const toggle = (path: string) => {
    if (selected.includes(path)) {
      onChange(selected.filter((p) => p !== path));
    } else if (selected.length < max) {
      onChange([...selected, path]);
    }
  };
  const addCustom = () => {
    const trimmed = custom.trim();
    if (
      trimmed === "" ||
      selected.includes(trimmed) ||
      selected.length >= max
    ) {
      return;
    }
    onChange([...selected, trimmed]);
    setCustom("");
  };
  return (
    <details className="rounded-md border border-border p-2">
      <summary className="flex min-h-11 cursor-pointer items-center justify-between text-sm font-medium">
        <span>{labelText}</span>
        <span className="text-xs text-muted-foreground">
          {t("draft.new.contextCount", { count: selected.length, max })}
        </span>
      </summary>
      <div className="mt-2 space-y-2">
        {selected.length > 0 && (
          <ul className="flex flex-wrap gap-1.5">
            {selected.map((path) => (
              <li
                key={path}
                className="inline-flex items-center gap-1 rounded border border-border bg-muted px-2 py-1 text-xs"
              >
                <code className="break-all">{path}</code>
                <button
                  type="button"
                  aria-label={t("chat.path.remove", { path })}
                  onClick={() => {
                    onChange(selected.filter((p) => p !== path));
                  }}
                  className="inline-flex min-h-11 min-w-11 items-center justify-center rounded px-1 text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
                >
                  {t("chat.path.removeGlyph")}
                </button>
              </li>
            ))}
          </ul>
        )}
        <div className="flex gap-2">
          <label htmlFor={inputId} className="sr-only">
            {t("chat.path.customLabel")}
          </label>
          <Input
            id={inputId}
            value={custom}
            placeholder={t("chat.path.placeholder")}
            onChange={(event) => {
              setCustom(event.target.value);
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter") {
                event.preventDefault();
                addCustom();
              }
            }}
          />
          <Button
            type="button"
            variant="outline"
            disabled={
              custom.trim() === "" ||
              selected.includes(custom.trim()) ||
              selected.length >= max
            }
            onClick={addCustom}
          >
            {t("chat.path.add")}
          </Button>
        </div>
        {markdown.length > 0 && (
          <ul className="max-h-36 space-y-1 overflow-y-auto text-xs">
            {markdown.map((path) => {
              const checked = selected.includes(path);
              const disabled = !checked && selected.length >= max;
              return (
                <li key={path}>
                  <label className="flex min-h-9 cursor-pointer items-center gap-2">
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={disabled}
                      onChange={() => {
                        toggle(path);
                      }}
                    />
                    <code className="break-all">{path}</code>
                  </label>
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </details>
  );
}

export function MessageForm({
  draft,
  files,
  textareaRef,
}: {
  draft: SpecDraft;
  files?: readonly string[];
  textareaRef?: RefObject<HTMLTextAreaElement | null>;
}) {
  const t = useT();
  const after = useAfterOperatorAction();
  const explain = useOperatorExplain();
  const [value, setValue] = useState("");
  const [attachments, setAttachments] = useState<readonly string[]>([]);
  const { run, pending, error } = useKeyedRun();
  const fieldId = useId();
  const countId = useId();
  const trimmed = value.trim();
  const tooLong = value.length > MESSAGE_MAX;
  const blocked = pending || trimmed === "" || tooLong;

  const send = async () => {
    const fingerprint = JSON.stringify([trimmed, attachments]);
    const sent = await run(fingerprint, async (key) => {
      await after(() => messageDraft(draft.id, trimmed, key, attachments));
    });
    if (sent) {
      setValue("");
      setAttachments([]);
    }
  };

  return (
    <form
      className="space-y-2"
      onSubmit={(event) => {
        event.preventDefault();
        if (!blocked) {
          void send();
        }
      }}
    >
      <label htmlFor={fieldId} className="text-sm font-medium">
        {t("draft.message.label")}
      </label>
      <textarea
        ref={textareaRef}
        id={fieldId}
        value={value}
        rows={4}
        aria-describedby={countId}
        aria-invalid={tooLong}
        onChange={(event) => {
          setValue(event.target.value);
        }}
        className="w-full rounded-md border border-border bg-background p-2 text-sm"
      />
      <p id={countId} className="text-xs text-muted-foreground">
        {t("dialog.count", { count: value.length, max: MESSAGE_MAX })}
      </p>
      {files !== undefined && (
        <PathPicker
          labelText={t("chat.attach.label")}
          files={files}
          selected={attachments}
          max={ATTACHMENTS_MAX}
          onChange={setAttachments}
        />
      )}
      {error !== null && (
        <p role="alert" className="text-sm text-danger-foreground">
          {explain(error) ?? t("draft.message.failed")}
        </p>
      )}
      <Button type="submit" disabled={blocked}>
        {t("draft.message.send")}
      </Button>
    </form>
  );
}

export function CommitDraftDialog({ draft }: { draft: SpecDraft }) {
  const t = useT();
  const after = useAfterOperatorAction();
  const explain = useOperatorExplain();
  return (
    <ActionDialog
      trigger={t("draft.commit.trigger")}
      triggerVariant="default"
      title={t("draft.commit.title")}
      description={
        draft.target_kind === "none"
          ? t("chat.commit.description")
          : t("draft.commit.description")
      }
      note={{ label: t("draft.commit.message"), max: COMMIT_MESSAGE_MAX }}
      submit={t("draft.commit.submit")}
      explain={explain}
      onSubmit={(_, key, note) => after(() => commitDraft(draft.id, note, key))}
    />
  );
}

export function CloseDraftDialog({ draft }: { draft: SpecDraft }) {
  const t = useT();
  const after = useAfterOperatorAction();
  const explain = useOperatorExplain();
  return (
    <ActionDialog
      trigger={t("draft.close.trigger")}
      title={t("draft.close.title")}
      description={t("draft.close.description")}
      submit={t("draft.close.submit")}
      explain={explain}
      onSubmit={(_, key) => after(() => closeDraft(draft.id, key))}
    />
  );
}

export function DiscardDraftDialog({ draft }: { draft: SpecDraft }) {
  const t = useT();
  const after = useAfterOperatorAction();
  const explain = useOperatorExplain();
  return (
    <ActionDialog
      trigger={t("draft.discard.trigger")}
      title={t("draft.discard.title")}
      description={t("draft.discard.description")}
      reason={{ label: t("dialog.reason"), required: true }}
      submit={t("draft.discard.submit")}
      explain={explain}
      onSubmit={(reason, key) =>
        after(() => discardDraft(draft.id, reason ?? "", key))
      }
    />
  );
}

export function CancelDraftDialog({ draft }: { draft: SpecDraft }) {
  const t = useT();
  const after = useAfterOperatorAction();
  const explain = useOperatorExplain();
  return (
    <ActionDialog
      trigger={t("draft.cancel.trigger")}
      title={t("draft.cancel.title")}
      description={t("draft.cancel.description")}
      reason={{ label: t("dialog.reason"), required: true }}
      submit={t("draft.cancel.submit")}
      explain={explain}
      onSubmit={(reason, key) =>
        after(() => cancelDraft(draft.id, reason ?? "", key))
      }
    />
  );
}

export function RetryDraftDialog({
  draft,
  primary,
}: {
  draft: SpecDraft;
  primary: boolean;
}) {
  const t = useT();
  const after = useAfterOperatorAction();
  const explain = useOperatorExplain();
  return (
    <ActionDialog
      trigger={t("draft.retry.trigger")}
      triggerVariant={primary ? "default" : "outline"}
      title={t("draft.retry.title")}
      description={t("draft.retry.description")}
      reason={{ label: t("dialog.reason"), required: true }}
      note={{ label: t("draft.retry.note"), max: RETRY_NOTE_MAX }}
      submit={t("draft.retry.submit")}
      explain={explain}
      onSubmit={(reason, key, note) =>
        after(() => retryDraft(draft.id, reason ?? "", note, key))
      }
    />
  );
}

export function WaitingCard({ draft }: { draft: SpecDraft }) {
  const t = useT();
  const actions = draft.available_actions;
  return (
    <Card className="space-y-3 p-4">
      <h2 className="font-semibold">{t("draft.waiting.title")}</h2>
      <p className="text-sm">{t("draft.stateBody.awaiting_operator")}</p>
      {!actions.includes("commit") && !actions.includes("close") && (
        <p className="text-sm text-muted-foreground">
          {t("draft.commit.blocked")}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        {actions.includes("commit") && <CommitDraftDialog draft={draft} />}
        {actions.includes("close") && <CloseDraftDialog draft={draft} />}
        {actions.includes("discard") && <DiscardDraftDialog draft={draft} />}
      </div>
    </Card>
  );
}

export function ChangesView({
  changes,
  openPath,
  onOpenFile,
}: {
  changes: SpecDraftChanges;
  openPath?: string | undefined;
  onOpenFile?: (path: string) => void;
}) {
  const t = useT();
  return (
    <div className="space-y-2">
      <p className="text-sm font-medium">
        {changes.lint.passed
          ? t("draft.changes.lintPassed")
          : t("draft.changes.lintFailed", {
              count: changes.lint.findings.length,
            })}
      </p>
      {!changes.lint.passed && changes.lint.findings.length > 0 && (
        <ul className="divide-y divide-border rounded border border-danger p-2 text-xs">
          {changes.lint.findings.map((finding, index) => {
            const issue: LintIssue = {
              code: finding.code,
              line: finding.line,
              severity: finding.severity === "warning" ? "warning" : "error",
              params: record(finding.params),
            };
            const file = finding.path;
            return (
              <li
                key={`${file ?? ""}-${finding.code}-${String(finding.line)}-${String(index)}`}
                className="flex flex-wrap gap-x-2 py-1"
              >
                {file !== null && file !== undefined && (
                  <code className="font-medium break-all">{file}</code>
                )}
                <span className="font-mono text-muted-foreground">
                  {t("draft.lint.line", { line: finding.line })}
                </span>
                <span className="min-w-0 flex-1 break-words">
                  {lintMessage(issue, t)}
                </span>
              </li>
            );
          })}
        </ul>
      )}
      {changes.files.length === 0 ? (
        <p className="text-sm text-muted-foreground">
          {t("draft.changes.none")}
        </p>
      ) : (
        <ul className="space-y-2">
          {changes.files.map((file) => (
            <li key={file.path} className="space-y-1">
              <div className="flex flex-wrap items-center justify-between gap-2">
                {onOpenFile !== undefined ? (
                  <button
                    type="button"
                    aria-current={openPath === file.path ? "page" : undefined}
                    onClick={() => {
                      onOpenFile(file.path);
                    }}
                    className="inline-flex min-h-11 items-center gap-2 text-left text-sm text-primary underline underline-offset-4 aria-[current=page]:font-semibold"
                  >
                    <span>{label(t, "draft.changes", file.status)}</span>
                    <code className="break-all">{file.path}</code>
                  </button>
                ) : null}
              </div>
              <details className="rounded border border-border">
                <summary className="flex min-h-11 cursor-pointer flex-wrap items-center gap-x-2 px-2 text-sm">
                  <span className="font-medium">
                    {onOpenFile === undefined
                      ? label(t, "draft.changes", file.status)
                      : t("chat.changes.diffSummary")}
                  </span>
                  {onOpenFile === undefined && (
                    <code className="break-all">{file.path}</code>
                  )}
                </summary>
                <pre
                  aria-label={t("draft.changes.diff", {
                    path: file.path,
                  })}
                  className="bg-muted p-2 text-xs break-words whitespace-pre-wrap"
                >
                  {file.diff}
                </pre>
                {file.truncated && (
                  <p className="p-2 text-xs text-muted-foreground">
                    {t("draft.changes.truncated")}
                  </p>
                )}
              </details>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function ConversationSection({ draft }: { draft: SpecDraft }) {
  const t = useT();
  const changes = useDraftChanges(draft.id, draft.state !== "queued");
  const canMessage = draft.available_actions.includes("message");
  return (
    <>
      <Section title={t("draft.changes.title")}>
        {changes.isPending ? (
          <Skeleton className="h-12" />
        ) : changes.isError ? (
          <p role="alert" className="text-sm text-danger-foreground">
            {t("draft.changes.failed")}
          </p>
        ) : (
          <ChangesView changes={changes.data} />
        )}
      </Section>
      {canMessage && (
        <Section title={t("draft.message.title")}>
          <MessageForm draft={draft} />
        </Section>
      )}
    </>
  );
}
