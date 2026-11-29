import { useNavigate } from "@tanstack/react-router";
import { useEffect, useMemo, useRef, useState } from "react";

import { ApiError } from "@/api/client";
import { addedLinesFromDiff } from "@/editor/diff-lines";
import { PageError } from "@/features/delivery/page-error";
import { useProjects } from "@/features/delivery/queries";
import { ArchitectPanel } from "@/features/drafts/architect-panel";
import { DraftDialog } from "@/features/drafts/draft-dialog";
import { DraftsLink } from "@/features/drafts/drafts-link";
import {
  useDraft,
  useDraftChanges,
  useDraftContent,
  useDraftContentAt,
  useProjectDrafts,
} from "@/features/drafts/queries";
import { isActive } from "@/features/drafts/text";
import { useNarrow } from "@/features/nav/use-narrow";
import { QuickDialog } from "@/features/quick/quick-dialog";
import { useT } from "@/i18n/use-t";
import { platform } from "@/platform";
import { Button } from "@/ui/button";
import { Card } from "@/ui/card";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
} from "@/ui/dialog";
import { Skeleton } from "@/ui/skeleton";

import { FileTree } from "./file-tree";
import { type ChatPreview, FileView } from "./file-view";
import { NewFileDialog } from "./new-file-dialog";
import { useDocTree } from "./queries";

type DraftBuffer =
  | { kind: "none" }
  | { kind: "loading" }
  | { kind: "exists" }
  | { kind: "missing" }
  | { kind: "error"; error: unknown };

const CHAT_NEW = "new";

export function DocsPage({
  projectId,
  path,
  draftId,
  chat,
}: {
  projectId: string;
  path: string | undefined;
  draftId?: string | undefined;
  chat?: string | undefined;
}) {
  const t = useT();
  const navigate = useNavigate();
  const narrow = useNarrow();
  const projects = useProjects();
  const tree = useDocTree(projectId);
  const activeDrafts = useProjectDrafts(projectId, "active");
  const [buffers, setBuffers] = useState<Record<string, string>>({});
  const [loadedDrafts, setLoadedDrafts] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const [filesOpen, setFilesOpen] = useState(false);
  const [shownPath, setShownPath] = useState(path);
  const [focusNonce, setFocusNonce] = useState(0);
  const askButtonRef = useRef<HTMLButtonElement | null>(null);

  if (shownPath !== path) {
    setShownPath(path);
    setFilesOpen(false);
  }

  const chatOpen = chat !== undefined;
  const activeChatId = chat !== undefined && chat !== CHAT_NEW ? chat : null;

  const conversations = useMemo(
    () =>
      (activeDrafts.data ?? []).filter(
        (d) => d.target_kind === "none" && isActive(d),
      ),
    [activeDrafts.data],
  );

  const chatDraft = useDraft(activeChatId ?? "", activeChatId !== null);
  const chatChanges = useDraftChanges(
    activeChatId ?? "",
    activeChatId !== null &&
      chatDraft.data !== undefined &&
      chatDraft.data.state !== "queued",
  );
  const chatIsLive = chatDraft.data !== undefined && isActive(chatDraft.data);
  const changedFile =
    chatIsLive && path !== undefined
      ? chatChanges.data?.files.find((f) => f.path === path)
      : undefined;
  const chatContent = useDraftContentAt(
    activeChatId ?? "",
    path,
    changedFile !== undefined,
  );
  const addedLines = useMemo(
    () =>
      changedFile === undefined ? [] : addedLinesFromDiff(changedFile.diff),
    [changedFile],
  );
  const chatPreview: ChatPreview | undefined =
    changedFile === undefined
      ? undefined
      : {
          content: chatContent.data?.content,
          loading: chatContent.isPending,
          error: chatContent.error,
          addedLines,
          onRetry: () => {
            void chatContent.refetch();
          },
        };

  const updateChat = (next: string | undefined) => {
    void navigate({
      to: "/docs/$projectId",
      params: { projectId },
      search: {
        ...(path === undefined ? {} : { path }),
        ...(path !== undefined && draftId !== undefined
          ? { draft: draftId }
          : {}),
        ...(next === undefined ? {} : { chat: next }),
      },
    });
  };

  const toggleChat = () => {
    if (chatOpen) {
      updateChat(undefined);
      askButtonRef.current?.focus();
    } else {
      updateChat(CHAT_NEW);
      setFocusNonce((n) => n + 1);
    }
  };

  const toggleRef = useRef(toggleChat);
  useEffect(() => {
    toggleRef.current = toggleChat;
  });

  useEffect(() => {
    return platform.onShortcut("j", () => {
      toggleRef.current();
    });
  }, []);

  const project = projects.data?.find((p) => p.id === projectId);
  const projectPath =
    tree.data?.project_path ?? project?.workspace.project_path;
  const branch = tree.data?.base_branch ?? project?.workspace.base_branch ?? "";
  const existing = useMemo(
    () =>
      new Set([
        ...(tree.data?.files ?? []).map((f) => f.path),
        ...Object.keys(buffers),
      ]),
    [tree.data, buffers],
  );
  const files = useMemo(
    () => (tree.data?.files ?? []).map((f) => f.path),
    [tree.data],
  );

  const draftKey =
    draftId === undefined || path === undefined ? null : `${draftId}\n${path}`;
  const inTree = path !== undefined && files.includes(path);
  const wantsDraft =
    draftKey !== null &&
    tree.data !== undefined &&
    !inTree &&
    !loadedDrafts.has(draftKey) &&
    path !== undefined &&
    !(path in buffers);
  const draftContent = useDraftContent(draftId ?? "", wantsDraft);
  if (wantsDraft && draftContent.data?.path === path) {
    const content = draftContent.data.content;
    setLoadedDrafts((current) => new Set([...current, draftKey]));
    setBuffers((current) => ({ ...current, [path]: content }));
  }
  const draftBuffer: DraftBuffer = (() => {
    if (
      draftKey === null ||
      loadedDrafts.has(draftKey) ||
      (path !== undefined && path in buffers)
    ) {
      return { kind: "none" };
    }
    if (tree.data === undefined) {
      return tree.error === null ? { kind: "loading" } : { kind: "none" };
    }
    if (inTree) {
      return { kind: "exists" };
    }
    if (!wantsDraft) {
      return { kind: "none" };
    }
    if (draftContent.error !== null) {
      return draftContent.error instanceof ApiError &&
        draftContent.error.status === 404
        ? { kind: "missing" }
        : { kind: "error", error: draftContent.error };
    }
    return draftContent.data !== undefined && draftContent.data.path !== path
      ? { kind: "missing" }
      : { kind: "loading" };
  })();

  const create = (newPath: string, content: string) => {
    setBuffers((current) => ({ ...current, [newPath]: content }));
    void navigate({
      to: "/docs/$projectId",
      params: { projectId },
      search: {
        path: newPath,
        ...(chat === undefined ? {} : { chat }),
      },
    });
  };

  const openFile = (filePath: string) => {
    void navigate({
      to: "/docs/$projectId",
      params: { projectId },
      search: {
        path: filePath,
        ...(chat === undefined ? {} : { chat }),
      },
    });
  };

  const saved = (savedPath: string) => {
    setBuffers((current) => {
      if (!(savedPath in current)) {
        return current;
      }
      return Object.fromEntries(
        Object.entries(current).filter(([key]) => key !== savedPath),
      );
    });
  };

  const askLabel =
    conversations.length > 0
      ? t("chat.askCount", { count: conversations.length })
      : t("chat.ask");

  const askButton = (
    <Button
      ref={askButtonRef}
      variant={chatOpen ? "default" : "outline"}
      aria-expanded={chatOpen}
      aria-controls="architect-panel"
      onClick={toggleChat}
    >
      {askLabel}
    </Button>
  );

  const panel = (
    <ArchitectPanel
      projectId={projectId}
      projectName={project?.name}
      files={files}
      openPath={path}
      chatId={activeChatId}
      conversations={conversations}
      draft={chatDraft.data}
      draftLoading={chatDraft.isPending}
      draftError={chatDraft.error}
      onRetryDraft={() => {
        void chatDraft.refetch();
      }}
      changes={chatChanges.data}
      changesLoading={chatChanges.isPending}
      changesError={chatChanges.isError}
      focusNonce={focusNonce}
      onSelectChat={(id) => {
        updateChat(id ?? CHAT_NEW);
      }}
      onOpenFile={openFile}
      onClosePanel={() => {
        updateChat(undefined);
        askButtonRef.current?.focus();
      }}
    />
  );

  const treePanel = (
    <nav aria-labelledby="docs-files" className="space-y-3">
      <h2 id="docs-files" className="text-sm font-semibold">
        {t("docs.tree.title")}
      </h2>
      {projectPath !== undefined && (
        <div className="flex flex-wrap gap-2">
          <NewFileDialog
            kind="file"
            projectPath={projectPath}
            branch={branch}
            existing={existing}
            onCreate={create}
          />
          <NewFileDialog
            kind="spec"
            projectPath={projectPath}
            branch={branch}
            existing={existing}
            onCreate={create}
          />
          <DraftDialog
            projectId={projectId}
            projectPath={projectPath}
            branch={branch}
            files={files}
            existing={existing}
          />
          {project !== undefined && <QuickDialog project={project} />}
          <DraftsLink projectId={projectId} />
        </div>
      )}
      {tree.error !== null ? (
        <PageError
          title="docs.tree.error"
          error={tree.error}
          onRetry={() => void tree.refetch()}
        />
      ) : tree.isPending ? (
        <div role="status" aria-busy="true" aria-label={t("docs.tree.loading")}>
          <Skeleton className="h-40" />
        </div>
      ) : (
        <FileTree
          key={path ?? ""}
          projectId={projectId}
          tree={tree.data}
          openPath={path}
          chat={chat}
        />
      )}
    </nav>
  );

  const showSidePanel = chatOpen && !narrow;

  return (
    <div className="mx-auto w-full max-w-7xl p-4">
      <h1 className="sr-only">{t("docs.title")}</h1>
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <div className="lg:hidden">
          <Button
            variant="outline"
            aria-expanded={filesOpen}
            aria-controls="docs-tree"
            onClick={() => {
              setFilesOpen((v) => !v);
            }}
          >
            {t("docs.tree.title")}
          </Button>
        </div>
        <div className="ml-auto">{askButton}</div>
      </div>
      <div
        className={
          showSidePanel
            ? "grid grid-cols-1 gap-4 lg:grid-cols-[15rem_minmax(0,1fr)_24rem]"
            : "grid grid-cols-1 gap-4 lg:grid-cols-[16rem_minmax(0,1fr)_18rem]"
        }
      >
        <div
          id="docs-tree"
          className={filesOpen ? "min-w-0" : "hidden min-w-0 lg:block"}
        >
          {treePanel}
        </div>
        {path === undefined ? (
          <>
            <Card className="space-y-2 p-4">
              <h2 className="font-semibold">{t("docs.file.choose")}</h2>
              <p className="text-sm text-muted-foreground">
                {t("docs.file.chooseBody")}
              </p>
            </Card>
            {!showSidePanel && <div />}
          </>
        ) : draftBuffer.kind === "loading" ? (
          <>
            <div
              role="status"
              aria-busy="true"
              aria-label={t("docs.file.loading")}
              className="min-w-0"
            >
              <Skeleton className="h-64" />
            </div>
            {!showSidePanel && <div />}
          </>
        ) : draftBuffer.kind === "missing" || draftBuffer.kind === "error" ? (
          <>
            <div className="min-w-0">
              {draftBuffer.kind === "missing" ? (
                <Card className="space-y-2 p-4">
                  <h2 className="font-semibold">
                    {t("docs.fromDraft.missing")}
                  </h2>
                  <p className="text-sm text-muted-foreground">
                    {t("docs.fromDraft.missingBody", { path })}
                  </p>
                </Card>
              ) : (
                <PageError
                  title="docs.fromDraft.error"
                  error={draftBuffer.error}
                  onRetry={() => void draftContent.refetch()}
                />
              )}
            </div>
            {!showSidePanel && <div />}
          </>
        ) : (
          <FileView
            key={path}
            projectId={projectId}
            path={path}
            branch={branch}
            buffer={buffers[path]}
            notice={
              draftBuffer.kind === "exists"
                ? t("docs.fromDraft.exists")
                : undefined
            }
            chatPreview={chatPreview}
            compactAside={showSidePanel}
            onSaved={saved}
          />
        )}
        {showSidePanel && (
          <aside
            id="architect-panel"
            aria-label={t("chat.title")}
            className="min-w-0 border-t border-border pt-4 lg:border-t-0 lg:border-l lg:pt-0 lg:pl-4"
          >
            {panel}
          </aside>
        )}
      </div>
      {chatOpen && narrow && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) {
              updateChat(undefined);
              askButtonRef.current?.focus();
            }
          }}
        >
          <DialogContent id="architect-panel">
            <DialogTitle className="sr-only">{t("chat.title")}</DialogTitle>
            <DialogDescription className="sr-only">
              {t("chat.description")}
            </DialogDescription>
            {panel}
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}
