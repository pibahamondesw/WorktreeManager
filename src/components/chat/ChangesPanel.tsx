import { useEffect, useMemo, useRef, useState } from "react";
import { Button } from "../ui/Button";
import { CheckIcon, ChevronRightIcon, CloseIcon, FileTypeIcon, FolderIcon } from "../ui/Icons";
import {
  byRepository,
  ChangeSet,
  ChatChanges,
  chatReviewedFiles,
  chatSetFileReviewed,
  FileChange,
  reviewKeyOf,
  totals,
} from "../../services/chat";
import { AgentId } from "../../types";
import { joinPath } from "../../platform";
import { changedFilesTree } from "./changedFilesTree";
import { DiffLayout, DiffThreadsUpdate, FileDiffView } from "./FileDiffView";
import { diffCommentCount, diffKeyOf, DiffThread, removeDiffThread } from "./diffComments";
import { readDiffLayout, saveDiffLayout } from "./diffLayoutPreference";
import { useShortcutActions, useShortcutLabels } from "../../shortcuts/runtime";

export type ChangesScope = "conversation" | number;

type ChangesView = "changes" | "branch";

const VIEWS: { view: ChangesView; label: string; title: string }[] = [
  { view: "changes", label: "Changes", title: "What changed in this selection" },
  { view: "branch", label: "Branch", title: "The whole branch diff up to this point" },
];

function changeSetOf(changes: ChatChanges, scope: ChangesScope, view: ChangesView) {
  const turn = scope === "conversation" ? changes.turns.at(-1) : changes.turns[scope];
  if (view === "branch") return turn?.branch ?? null;
  return scope === "conversation" ? changes.conversation : turn?.changes;
}

const STATUS: Record<FileChange["status"], { letter: string; className: string }> = {
  added: { letter: "A", className: "text-success" },
  modified: { letter: "M", className: "text-warning" },
  deleted: { letter: "D", className: "text-danger" },
  renamed: { letter: "R", className: "text-accent-hover" },
};

const fileKey = (file: FileChange) => `${file.folder}\n${file.path}`;

export function LineCounts({ additions, deletions }: { additions: number; deletions: number }) {
  return (
    <span className="shrink-0 whitespace-nowrap font-mono tabular-nums">
      <span className="text-success">+{additions}</span>{" "}
      <span className="text-danger">−{deletions}</span>
    </span>
  );
}

export function ChangeSummaryCard({ changes, onOpen }: { changes: ChangeSet; onOpen: () => void }) {
  const repositories = byRepository(changes.files);
  const count = changes.files.length;
  return (
    <button
      type="button"
      onClick={onOpen}
      className="w-full rounded-lg border border-border bg-bg-secondary/40 px-3 py-1.5 text-left text-xs hover:bg-bg-hover cursor-pointer flex flex-col gap-0.5"
    >
      {repositories.map((repository) => (
        <span key={repository.folder} className="flex items-center gap-2">
          <span className="text-text-muted">±</span>
          <span className="flex-1 min-w-0 truncate text-text-secondary">
            {repositories.length > 1 && (
              <span className="font-medium text-text-primary">{repository.name} · </span>
            )}
            {repository.files.length} {repository.files.length === 1 ? "file" : "files"} changed
          </span>
          <LineCounts {...totals(repository.files)} />
        </span>
      ))}
      <span className="sr-only">
        Review {count === 1 ? "1 changed file" : `${count} changed files`}
      </span>
    </button>
  );
}

function rowIndent(depth: number) {
  return { paddingLeft: `${0.5 + Math.min(depth, 8) * 0.75}rem` };
}

function revealFile(button: HTMLButtonElement | null) {
  button?.scrollIntoView?.({ block: "nearest" });
}

function FileRow({
  depth,
  file,
  selected,
  reviewed,
  onSelect,
}: {
  depth: number;
  file: FileChange;
  selected: boolean;
  reviewed: boolean;
  onSelect: () => void;
}) {
  const slash = file.path.lastIndexOf("/");
  const status = STATUS[file.status];
  return (
    <button
      type="button"
      ref={selected ? revealFile : undefined}
      style={rowIndent(depth)}
      onClick={onSelect}
      aria-current={selected || undefined}
      title={file.previousPath ? `${file.previousPath} → ${file.path}` : file.path}
      className={`w-full flex items-center gap-1.5 pr-3 py-1 text-left text-xs cursor-pointer ${
        selected ? "bg-bg-active text-text-primary" : "text-text-secondary hover:bg-bg-hover"
      }`}
    >
      <span title={file.status} className={`w-3 shrink-0 font-mono ${status.className}`}>
        {status.letter}
      </span>
      <FileTypeIcon path={file.path} className="shrink-0 text-text-muted" />
      <span className={`flex-1 min-w-0 truncate text-text-primary ${reviewed ? "opacity-60" : ""}`}>
        {file.path.slice(slash + 1)}
      </span>
      {reviewed && (
        <span title="Reviewed" className="shrink-0 text-success">
          <CheckIcon />
          <span className="sr-only">Reviewed</span>
        </span>
      )}
      {file.binary ? (
        <span className="text-text-muted">bin</span>
      ) : (
        <LineCounts additions={file.additions} deletions={file.deletions} />
      )}
    </button>
  );
}

function diffKeysOf(changes: ChatChanges) {
  const changeSets = [
    changes.conversation,
    ...changes.turns.flatMap((turn) => [turn.changes, turn.branch]),
  ];
  return new Set(
    changeSets.flatMap((changeSet) =>
      changeSet ? changeSet.files.map((file) => diffKeyOf(changeSet, file)) : []
    )
  );
}

function DetachedThreads({
  threads,
  onThreadsChange,
}: {
  threads: DiffThread[];
  onThreadsChange: DiffThreadsUpdate;
}) {
  return (
    <section
      aria-label="Comments on outdated changes"
      className="shrink-0 max-h-40 overflow-y-auto border-b border-border px-3 py-1.5 text-xs"
    >
      <p className="text-text-muted">These comments no longer match the current changes:</p>
      <ul className="mt-1 flex flex-col gap-1">
        {threads.map((thread) => (
          <li key={thread.id} className="flex items-start gap-2">
            <span className="flex-1 min-w-0 select-text">
              <span className="font-mono text-text-secondary">{thread.location}</span>
              <span className="text-text-primary">
                {" · "}
                {thread.comments.map((comment) => comment.text).join(" · ")}
              </span>
            </span>
            <button
              type="button"
              onClick={() => onThreadsChange((current) => removeDiffThread(current, thread.id))}
              className="text-text-muted hover:text-danger cursor-pointer"
            >
              Discard
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}

function changeOffsets(scroller: HTMLElement) {
  const top = scroller.getBoundingClientRect().top;
  return [...scroller.querySelectorAll("[data-diff-hunk]")].map(
    (hunk) => hunk.getBoundingClientRect().top - top
  );
}

function scrolledToEnd(scroller: HTMLElement) {
  return scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 1;
}

function scopeLabel(index: number, prompt: string | undefined) {
  const text = prompt?.replace(/\s+/g, " ").trim() ?? "";
  return `Turn ${index + 1}${text ? ` · ${text.length > 48 ? `${text.slice(0, 48)}…` : text}` : ""}`;
}

export function ChangesPanel({
  multiRepo,
  taskId,
  agent,
  tab,
  changes,
  prompts,
  scope: initialScope,
  threads,
  onThreadsChange,
  onSendComments,
  onOpenFile,
  covered = false,
  onClose,
}: {
  multiRepo: boolean;
  taskId: string;
  agent: AgentId;
  tab?: string;
  changes: ChatChanges;
  prompts: Record<string, string>;
  scope: ChangesScope;
  threads: DiffThread[];
  onThreadsChange: DiffThreadsUpdate;
  onSendComments: () => Promise<void>;
  onOpenFile: (path: string, line?: number) => void;
  covered?: boolean;
  onClose: () => void;
}) {
  const [scope, setScope] = useState<ChangesScope>(initialScope);
  const [view, setView] = useState<ChangesView>("changes");
  const [layout, setLayoutState] = useState<DiffLayout>(readDiffLayout);
  const [hideFormatting, setHideFormatting] = useState(false);
  const changeSet = changeSetOf(changes, scope, view);
  const files = useMemo(() => changeSet?.files ?? [], [changeSet]);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const { rows, orderedFiles } = useMemo(
    () => changedFilesTree(files, multiRepo),
    [files, multiRepo]
  );
  const selectedRow =
    orderedFiles.find(({ file }) => fileKey(file) === selectedKey) ?? orderedFiles[0];
  const selected = selectedRow?.file;
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());

  function toggleFolder(key: string) {
    setCollapsed((current) => {
      const next = new Set(current);
      if (!next.delete(key)) next.add(key);
      return next;
    });
  }

  const panelRef = useRef<HTMLElement>(null);
  const scrollerRef = useRef<HTMLDivElement>(null);
  const [focused, setFocused] = useState(false);
  const shortcutLabel = useShortcutLabels();
  const commentCount = diffCommentCount(threads);
  const diffKeys = diffKeysOf(changes);
  const detachedThreads = threads.filter((thread) => !diffKeys.has(thread.diffKey));
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [reviewed, setReviewed] = useState<Set<string>>(new Set());
  const [reviewError, setReviewError] = useState<string | null>(null);
  const conversationStart = changes.conversation?.before;

  useEffect(() => {
    let stale = false;
    chatReviewedFiles(taskId, agent, tab)
      .then((keys) => !stale && setReviewed(new Set(keys)))
      .catch(() => {});
    return () => {
      stale = true;
    };
  }, [taskId, agent, tab, conversationStart]);

  const setFileReviewed = async (file: FileChange, value: boolean) => {
    setReviewError(null);
    try {
      setReviewed(new Set(await chatSetFileReviewed(taskId, agent, file, value, tab)));
    } catch (e) {
      setReviewError(String(e));
    }
  };

  const sendComments = async () => {
    setSending(true);
    setSendError(null);
    try {
      await onSendComments();
    } catch (e) {
      setSendError(String(e));
    } finally {
      setSending(false);
    }
  };

  const setLayout = (next: DiffLayout) => {
    setLayoutState(next);
    saveDiffLayout(next);
  };

  const selectFile = (step: 1 | -1) => {
    const index = orderedFiles.indexOf(selectedRow);
    const next = orderedFiles[index + step];
    if (!next) return;
    setCollapsed((current) => {
      const remaining = new Set(current);
      for (const parent of next.parents) remaining.delete(parent);
      return remaining;
    });
    setSelectedKey(fileKey(next.file));
    if (scrollerRef.current) scrollerRef.current.scrollTop = 0;
  };

  const goToChange = (step: 1 | -1) => {
    const scroller = scrollerRef.current;
    if (!scroller) return;
    const offsets = changeOffsets(scroller);
    const target =
      step === 1
        ? scrolledToEnd(scroller)
          ? undefined
          : offsets.find((offset) => offset > 1)
        : offsets.reverse().find((offset) => offset < -1);
    if (target === undefined) selectFile(step);
    else scroller.scrollBy({ top: target });
  };

  useShortcutActions(
    {
      "changes.nextFile": { handler: () => selectFile(1) },
      "changes.previousFile": { handler: () => selectFile(-1) },
      "changes.nextChange": { handler: () => goToChange(1) },
      "changes.previousChange": { handler: () => goToChange(-1) },
      "changes.layout": { handler: () => setLayout(layout === "unified" ? "split" : "unified") },
    },
    focused && !covered
  );

  useEffect(() => panelRef.current?.focus(), []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || covered) return;
      e.preventDefault();
      onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, covered]);

  return (
    <section
      ref={panelRef}
      tabIndex={-1}
      aria-label="Changes"
      onFocus={() => setFocused(true)}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget)) setFocused(false);
      }}
      className="@container absolute inset-0 z-20 flex flex-col bg-bg-primary outline-none"
    >
      <header className="flex flex-wrap items-center gap-2 border-b border-border px-3 py-2 text-xs">
        <h2 className="text-sm font-semibold text-text-primary">Changes</h2>
        <select
          aria-label="Changes scope"
          value={String(scope)}
          onChange={(e) =>
            setScope(e.target.value === "conversation" ? "conversation" : Number(e.target.value))
          }
          className="min-w-0 max-w-full bg-bg-tertiary border border-border rounded-md px-2 py-1 text-xs text-text-primary cursor-pointer"
        >
          <option value="conversation">Whole conversation</option>
          {changes.turns.map((turn, index) => (
            <option key={turn.changes.before + turn.changes.after + index} value={index}>
              {scopeLabel(index, prompts[turn.items[0]])}
            </option>
          ))}
        </select>
        <div
          role="group"
          aria-label="Changes view"
          className="flex rounded-md border border-border"
        >
          {VIEWS.map((option) => (
            <button
              key={option.view}
              type="button"
              title={option.title}
              aria-pressed={view === option.view}
              onClick={() => setView(option.view)}
              className={`px-2 py-0.5 cursor-pointer ${
                view === option.view ? "bg-bg-active text-text-primary" : "text-text-secondary"
              }`}
            >
              {option.label}
            </button>
          ))}
        </div>
        <span className="text-text-muted">
          {files.length} {files.length === 1 ? "file" : "files"}
        </span>
        <LineCounts {...totals(files)} />
        <span className="flex-1" />
        <label className="flex items-center gap-1.5 text-text-secondary cursor-pointer">
          <input
            type="checkbox"
            checked={hideFormatting}
            onChange={(e) => setHideFormatting(e.target.checked)}
          />
          Hide formatting
        </label>
        <div
          role="group"
          aria-label="Diff layout"
          title={`Switch diff layout (${shortcutLabel("changes.layout")})`}
          className="flex rounded-md border border-border"
        >
          {(["unified", "split"] as const).map((option) => (
            <button
              key={option}
              type="button"
              aria-pressed={layout === option}
              onClick={() => setLayout(option)}
              className={`px-2 py-0.5 capitalize cursor-pointer ${
                layout === option ? "bg-bg-active text-text-primary" : "text-text-secondary"
              }`}
            >
              {option}
            </button>
          ))}
        </div>
        {commentCount > 0 && (
          <Button
            onClick={() => void sendComments()}
            loading={sending}
            className="h-7 px-2 text-xs"
          >
            Send {commentCount === 1 ? "1 comment" : `${commentCount} comments`}
          </Button>
        )}
        <Button variant="ghost" onClick={onClose} aria-label="Close changes" className="h-7 px-1.5">
          <CloseIcon size={14} />
        </Button>
      </header>
      {detachedThreads.length > 0 && (
        <DetachedThreads threads={detachedThreads} onThreadsChange={onThreadsChange} />
      )}
      {(sendError || reviewError) && (
        <p
          role="alert"
          className="px-3 py-1.5 border-b border-border text-xs text-danger select-text"
        >
          {sendError ?? reviewError}
        </p>
      )}
      {files.length === 0 ? (
        <p className="p-6 text-sm text-text-muted text-center">No file changes.</p>
      ) : (
        <div className="flex-1 min-h-0 flex flex-col @2xl:flex-row">
          <nav
            aria-label="Changed files"
            className="shrink-0 max-h-48 @2xl:max-h-none @2xl:w-72 overflow-y-auto border-b @2xl:border-b-0 @2xl:border-r border-border py-1"
          >
            {rows.map((row) => {
              if (row.parents.some((key) => collapsed.has(key))) return null;
              const depth = row.parents.length;
              if ("file" in row) {
                const { file } = row;
                return (
                  <FileRow
                    key={fileKey(file)}
                    depth={depth}
                    file={file}
                    selected={file === selected}
                    reviewed={reviewed.has(reviewKeyOf(file))}
                    onSelect={() => setSelectedKey(fileKey(file))}
                  />
                );
              }
              const expanded = !collapsed.has(row.key);
              return (
                <button
                  key={row.key}
                  type="button"
                  aria-expanded={expanded}
                  title={row.path}
                  onClick={() => toggleFolder(row.key)}
                  style={rowIndent(depth)}
                  className="w-full flex items-center gap-1.5 pr-3 py-1 text-left text-xs text-text-secondary hover:bg-bg-hover cursor-pointer"
                >
                  <ChevronRightIcon
                    size={12}
                    className={expanded ? "shrink-0 rotate-90" : "shrink-0"}
                  />
                  <FolderIcon size={12} className="shrink-0 text-text-muted" />
                  <span className="flex-1 truncate font-medium">{row.name}</span>
                  <LineCounts {...row.counts} />
                </button>
              );
            })}
          </nav>
          {selected && changeSet && (
            <div className="flex-1 min-w-0 min-h-0 flex flex-col">
              <div className="shrink-0 flex items-center gap-3 px-3 py-1.5 border-b border-border text-xs">
                <span className="flex-1 min-w-0 font-mono text-text-secondary select-text truncate">
                  {selected.previousPath && `${selected.previousPath} → `}
                  {selected.path}
                </span>
                {selected.status !== "deleted" && (
                  <Button
                    variant="ghost"
                    onClick={() => onOpenFile(joinPath(selected.folder, selected.path))}
                    className="shrink-0 h-6 px-1.5 text-xs"
                  >
                    Open file
                  </Button>
                )}
                <label className="shrink-0 flex items-center gap-1.5 text-text-secondary cursor-pointer">
                  <input
                    type="checkbox"
                    checked={reviewed.has(reviewKeyOf(selected))}
                    onChange={(e) => void setFileReviewed(selected, e.target.checked)}
                  />
                  Reviewed
                </label>
              </div>
              <div ref={scrollerRef} className="flex-1 min-h-0 overflow-auto">
                <FileDiffView
                  taskId={taskId}
                  agent={agent}
                  tab={tab}
                  changes={changeSet}
                  file={selected}
                  layout={layout}
                  hideFormatting={hideFormatting}
                  threads={threads}
                  onThreadsChange={onThreadsChange}
                  onOpenLine={(line) => onOpenFile(joinPath(selected.folder, selected.path), line)}
                />
              </div>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
