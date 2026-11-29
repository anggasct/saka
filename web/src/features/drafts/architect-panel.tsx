import { useQueryClient } from "@tanstack/react-query";
import { type RefObject, useEffect, useId, useRef, useState } from "react";

import { ApiError } from "@/api/client";
import { QUERY_ROOTS } from "@/api/events";
import { useKeyedRun } from "@/api/use-keyed-run";
import { DecisionSection } from "@/features/decisions/decision-section";
import { useFormat } from "@/features/delivery/format";
import { PageError } from "@/features/delivery/page-error";
import { usePendingPermissions } from "@/features/delivery/queries";
import { Section } from "@/features/delivery/section";
import { SessionSection } from "@/features/delivery/session-section";
import { label, record, sha } from "@/features/delivery/text";
import { When } from "@/features/delivery/when";
import { useLocale } from "@/i18n/locale-context";
import { LOCALES, type Locale } from "@/i18n/messages";
import { useT } from "@/i18n/use-t";
import { Badge } from "@/ui/badge";
import { Button } from "@/ui/button";
import { Card } from "@/ui/card";
import { Skeleton } from "@/ui/skeleton";

import {
  CancelDraftDialog,
  ChangesView,
  CloseDraftDialog,
  CommitDraftDialog,
  DiscardDraftDialog,
  MessageForm,
  PathPicker,
  RetryDraftDialog,
  useOperatorExplain,
} from "./conversation";
import { CONTEXT_MAX, IDEA_MAX } from "./draft-dialog";
import { createDraft, type SpecDraft, type SpecDraftChanges } from "./queries";
import { failureText, stateText, stateTone, waitingText } from "./text";

function NewConversationForm({
  projectId,
  files,
  conversations,
  textareaRef,
  onCreated,
  onSelectChat,
}: {
  projectId: string;
  files: readonly string[];
  conversations: readonly SpecDraft[];
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  onCreated: (draft: SpecDraft) => void;
  onSelectChat: (id: string) => void;
}) {
  const t = useT();
  const { locale: uiLocale } = useLocale();
  const queryClient = useQueryClient();
  const explain = useOperatorExplain();
  const [message, setMessage] = useState("");
  const [context, setContext] = useState<readonly string[]>([]);
  const [locale, setLocale] = useState<Locale>(uiLocale);
  const { run, pending, error } = useKeyedRun();
  const messageId = useId();
  const countId = useId();
  const localeId = useId();
  const trimmed = message.trim();
  const tooLong = message.length > IDEA_MAX;
  const blocked = pending || trimmed === "" || tooLong;

  const send = async () => {
    const fingerprint = JSON.stringify([trimmed, context, locale]);
    const holder: { draft: SpecDraft | null } = { draft: null };
    const ok = await run(fingerprint, async (key) => {
      holder.draft = await createDraft(
        projectId,
        {
          idea: trimmed,
          context_paths: [...context],
          locale,
          mode: "session",
          target_kind: "none",
        },
        key,
      );
      await queryClient.invalidateQueries({
        queryKey: [QUERY_ROOTS.specDrafts],
      });
    });
    if (ok && holder.draft !== null) {
      setMessage("");
      setContext([]);
      onCreated(holder.draft);
    }
  };

  return (
    <div className="space-y-4">
      <form
        className="space-y-3"
        onSubmit={(event) => {
          event.preventDefault();
          if (!blocked) {
            void send();
          }
        }}
      >
        <div className="space-y-1">
          <label htmlFor={messageId} className="text-sm font-medium">
            {t("chat.new.label")}
          </label>
          <textarea
            ref={textareaRef}
            id={messageId}
            value={message}
            rows={4}
            placeholder={t("chat.new.placeholder")}
            aria-describedby={countId}
            aria-invalid={tooLong}
            onChange={(event) => {
              setMessage(event.target.value);
            }}
            className="w-full rounded-md border border-border bg-background p-2 text-sm"
          />
          <p id={countId} className="text-xs text-muted-foreground">
            {t("dialog.count", { count: message.length, max: IDEA_MAX })}
          </p>
        </div>
        <PathPicker
          labelText={t("draft.new.context")}
          files={files}
          selected={context}
          max={CONTEXT_MAX}
          onChange={setContext}
        />
        <div className="space-y-1">
          <label htmlFor={localeId} className="text-sm font-medium">
            {t("draft.new.language")}
          </label>
          <select
            id={localeId}
            value={locale}
            onChange={(event) => {
              const next = event.target.value;
              if (next === "en" || next === "id") {
                setLocale(next);
              }
            }}
            className="block min-h-11 w-full rounded-md border border-border bg-background px-2 text-sm"
          >
            {LOCALES.map((code) => (
              <option key={code} value={code}>
                {label(t, "language", code)}
              </option>
            ))}
          </select>
        </div>
        {error !== null && (
          <p role="alert" className="text-sm text-danger-foreground">
            {explain(error) ?? t("chat.new.failed")}
          </p>
        )}
        <Button type="submit" disabled={blocked}>
          {t("chat.new.send")}
        </Button>
      </form>
      {conversations.length > 0 && (
        <Section title={t("chat.active.title")}>
          <ul className="space-y-2">
            {conversations.map((item) => (
              <li key={item.id}>
                <button
                  type="button"
                  onClick={() => {
                    onSelectChat(item.id);
                  }}
                  className="flex min-h-11 w-full flex-wrap items-center justify-between gap-2 rounded-md border border-border bg-background px-3 py-2 text-left text-sm hover:bg-muted focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
                >
                  <span className="font-medium">
                    <When iso={item.updated_at} />
                  </span>
                  <Badge tone={stateTone(item.state)}>
                    {stateText(t, item.state)}
                  </Badge>
                </button>
              </li>
            ))}
          </ul>
        </Section>
      )}
    </div>
  );
}

function ActiveConversation({
  draft,
  projectName,
  files,
  openPath,
  changes,
  changesLoading,
  changesError,
  textareaRef,
  onOpenFile,
  onNewChat,
}: {
  draft: SpecDraft;
  projectName: string | undefined;
  files: readonly string[];
  openPath: string | undefined;
  changes: SpecDraftChanges | undefined;
  changesLoading: boolean;
  changesError: boolean;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  onOpenFile: (path: string) => void;
  onNewChat: () => void;
}) {
  const t = useT();
  const format = useFormat();
  const pendingPermissions = usePendingPermissions();
  const sessionId = draft.session?.id;
  const permissions = (pendingPermissions.data ?? []).filter(
    (p) => sessionId !== undefined && p.session_id === sessionId,
  );
  const actions = draft.available_actions;
  const canCommit = actions.includes("commit");
  const canClose = actions.includes("close");
  const canDiscard = actions.includes("discard");
  const canCancel = actions.includes("cancel");
  const canRetry = actions.includes("retry");
  const canMessage = actions.includes("message");
  const specs = draft.specs;
  const firstSpec = specs[0];
  const problems = draft.register_problems;
  const idleExpiresAt = draft.idle_expires_at;

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Badge tone={stateTone(draft.state)}>{stateText(t, draft.state)}</Badge>
        {idleExpiresAt !== null && idleExpiresAt !== undefined && (
          <p className="text-xs text-muted-foreground">
            {t("chat.idleExpires")} <When iso={idleExpiresAt} />
          </p>
        )}
      </div>

      {draft.idea !== null && draft.idea !== undefined && draft.idea !== "" && (
        <details>
          <summary className="inline-flex min-h-11 cursor-pointer items-center text-sm font-medium">
            {t("chat.openingMessage")}
          </summary>
          <p className="rounded bg-muted p-2 text-sm break-words whitespace-pre-wrap">
            {draft.idea}
          </p>
        </details>
      )}

      {(draft.state === "queued" || draft.state === "preparing") && (
        <Card className="space-y-2 p-3">
          <p className="text-sm font-medium">{t("chat.state.preparing")}</p>
          {draft.waiting_on.length > 0 && (
            <ul className="space-y-1 text-sm text-muted-foreground">
              {draft.waiting_on.map((item) => (
                <li key={item.kind}>
                  {waitingText(t, item, format.relative, format.percent)}
                </li>
              ))}
            </ul>
          )}
          {canCancel && (
            <div className="flex flex-wrap gap-2">
              <CancelDraftDialog draft={draft} />
            </div>
          )}
        </Card>
      )}

      {draft.state === "drafting" && (
        <Card className="space-y-2 p-3">
          <p className="text-sm font-medium">{t("chat.state.drafting")}</p>
          {canCancel && (
            <div className="flex flex-wrap gap-2">
              <CancelDraftDialog draft={draft} />
            </div>
          )}
        </Card>
      )}

      {draft.state === "committing" && (
        <Card className="p-3">
          <p className="text-sm font-medium">{t("chat.state.committing")}</p>
        </Card>
      )}

      {draft.state === "awaiting_operator" && (
        <>
          <DecisionSection run={{ kind: "spec_draft", id: draft.id }} />
          <Section title={t("draft.changes.title")}>
            {changesLoading ? (
              <Skeleton className="h-12" />
            ) : changesError || changes === undefined ? (
              <p role="alert" className="text-sm text-danger-foreground">
                {t("draft.changes.failed")}
              </p>
            ) : (
              <ChangesView
                changes={changes}
                openPath={openPath}
                onOpenFile={onOpenFile}
              />
            )}
          </Section>
          <div className="flex flex-wrap gap-2">
            {canCommit && <CommitDraftDialog draft={draft} />}
            {canClose && <CloseDraftDialog draft={draft} />}
            {canDiscard && <DiscardDraftDialog draft={draft} />}
          </div>
          {canMessage && (
            <Section title={t("draft.message.title")}>
              <MessageForm
                draft={draft}
                files={files}
                textareaRef={textareaRef}
              />
            </Section>
          )}
        </>
      )}

      {draft.state === "succeeded" && (
        <Card className="space-y-3 p-3">
          {draft.commit !== null && draft.commit !== undefined ? (
            <>
              <h3 className="font-semibold">{t("chat.succeeded.title")}</h3>
              <p className="text-sm">
                {t("chat.succeeded.body", { commit: sha(draft.commit) })}
              </p>
              {specs.length > 0 && (
                <div className="space-y-1">
                  <p className="text-xs font-medium text-muted-foreground">
                    {t("chat.succeeded.specs")}
                  </p>
                  <ul className="space-y-1">
                    {specs.map((spec) => (
                      <li key={spec.spec_id}>
                        <button
                          type="button"
                          onClick={() => {
                            onOpenFile(spec.path);
                          }}
                          className="inline-flex min-h-11 items-center font-mono text-sm text-primary underline underline-offset-4"
                        >
                          {spec.path}
                        </button>
                      </li>
                    ))}
                  </ul>
                </div>
              )}
              {problems.length > 0 && (
                <div
                  role="alert"
                  className="space-y-1 rounded border border-attention p-2 text-xs"
                >
                  <p className="font-medium">{t("chat.succeeded.problems")}</p>
                  <ul className="space-y-1">
                    {problems.map((problem) => (
                      <li key={`${problem.path}-${problem.code}`}>
                        {t("chat.succeeded.problemItem", {
                          path: problem.path,
                          code: problem.code,
                        })}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </>
          ) : (
            <>
              <h3 className="font-semibold">{t("chat.closed.title")}</h3>
              <p className="text-sm text-muted-foreground">
                {t("chat.closed.body")}
              </p>
            </>
          )}
          <div className="flex flex-wrap gap-2">
            {firstSpec !== undefined && (
              <Button
                onClick={() => {
                  onOpenFile(firstSpec.path);
                }}
              >
                {t("draft.openFile")}
              </Button>
            )}
            <Button variant="outline" onClick={onNewChat}>
              {t("chat.new.startAnother")}
            </Button>
          </div>
        </Card>
      )}

      {draft.state === "failed" && (
        <Card role="alert" className="space-y-3 border-danger p-3">
          <h3 className="font-semibold">{t("chat.failed.title")}</h3>
          {draft.failure !== null && draft.failure !== undefined && (
            <p className="text-sm break-words">
              {failureText(
                t,
                draft.failure.code,
                record(draft.failure.params),
                format.relative,
              )}
            </p>
          )}
          <div className="flex flex-wrap gap-2">
            {draft.primary_action === "retry" && (
              <RetryDraftDialog draft={draft} primary />
            )}
            {canRetry && draft.primary_action !== "retry" && (
              <RetryDraftDialog draft={draft} primary={false} />
            )}
            {canDiscard && <DiscardDraftDialog draft={draft} />}
            {!canDiscard && canCancel && <CancelDraftDialog draft={draft} />}
            <Button variant="outline" onClick={onNewChat}>
              {t("chat.new.startAnother")}
            </Button>
          </div>
        </Card>
      )}

      {draft.state === "cancelled" && (
        <Card className="space-y-3 p-3">
          <h3 className="font-semibold">{t("chat.cancelled.title")}</h3>
          <p className="text-sm text-muted-foreground">
            {draft.attempt?.reason !== null &&
            draft.attempt?.reason !== undefined &&
            draft.attempt.reason !== ""
              ? t("chat.cancelled.withReason", { reason: draft.attempt.reason })
              : t("chat.cancelled.body")}
          </p>
          <Button variant="outline" onClick={onNewChat}>
            {t("chat.new.startAnother")}
          </Button>
        </Card>
      )}

      {draft.attempt !== null && draft.attempt !== undefined && (
        <SessionSection
          owner={{ kind: "spec_draft", id: draft.id }}
          attemptId={draft.attempt.id}
          title={t("draft.session.title")}
          empty={t("draft.session.none")}
          project={projectName}
          permissions={permissions}
        />
      )}
    </div>
  );
}

export function ArchitectPanel({
  projectId,
  projectName,
  files,
  openPath,
  chatId,
  conversations,
  draft,
  draftLoading,
  draftError,
  onRetryDraft,
  changes,
  changesLoading,
  changesError,
  focusNonce,
  onSelectChat,
  onOpenFile,
  onClosePanel,
}: {
  projectId: string;
  projectName: string | undefined;
  files: readonly string[];
  openPath: string | undefined;
  chatId: string | null;
  conversations: readonly SpecDraft[];
  draft: SpecDraft | undefined;
  draftLoading: boolean;
  draftError: unknown;
  onRetryDraft: () => void;
  changes: SpecDraftChanges | undefined;
  changesLoading: boolean;
  changesError: boolean;
  focusNonce: number;
  onSelectChat: (id: string | null) => void;
  onOpenFile: (path: string) => void;
  onClosePanel: () => void;
}) {
  const t = useT();
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const lastFocused = useRef(0);

  useEffect(() => {
    if (focusNonce > lastFocused.current) {
      lastFocused.current = focusNonce;
      textareaRef.current?.focus();
    }
  }, [focusNonce, chatId, draft?.state]);

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border pb-2">
        <h2 className="text-sm font-semibold">{t("chat.title")}</h2>
        <div className="flex items-center gap-1">
          {chatId !== null && (
            <Button
              variant="outline"
              onClick={() => {
                onSelectChat(null);
              }}
            >
              {t("chat.new.button")}
            </Button>
          )}
          <Button
            variant="outline"
            aria-label={t("chat.panel.close")}
            onClick={onClosePanel}
          >
            {t("chat.panel.closeLabel")}
          </Button>
        </div>
      </div>

      {chatId === null ? (
        <NewConversationForm
          projectId={projectId}
          files={files}
          conversations={conversations}
          textareaRef={textareaRef}
          onCreated={(created) => {
            onSelectChat(created.id);
          }}
          onSelectChat={(id) => {
            onSelectChat(id);
          }}
        />
      ) : draftLoading ? (
        <div role="status" aria-busy="true" aria-label={t("draft.loading")}>
          <Skeleton className="h-40" />
        </div>
      ) : draftError !== null ? (
        draftError instanceof ApiError && draftError.status === 404 ? (
          <Card className="space-y-3 p-3">
            <p className="text-sm font-medium">{t("chat.notFound")}</p>
            <Button
              variant="outline"
              onClick={() => {
                onSelectChat(null);
              }}
            >
              {t("chat.new.startAnother")}
            </Button>
          </Card>
        ) : (
          <PageError
            title="draft.error.title"
            error={draftError}
            onRetry={onRetryDraft}
          />
        )
      ) : draft !== undefined ? (
        <ActiveConversation
          draft={draft}
          projectName={projectName}
          files={files}
          openPath={openPath}
          changes={changes}
          changesLoading={changesLoading}
          changesError={changesError}
          textareaRef={textareaRef}
          onOpenFile={onOpenFile}
          onNewChat={() => {
            onSelectChat(null);
          }}
        />
      ) : null}
    </div>
  );
}
