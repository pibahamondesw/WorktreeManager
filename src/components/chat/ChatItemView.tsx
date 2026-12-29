import { useChangeCount } from "../../hooks/useChangeCount";
import { lazy, memo, ReactElement, Suspense, useEffect, useMemo, useRef, useState } from "react";
import Markdown, { defaultUrlTransform, Options } from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import { remarkLatexDelimiters } from "./remarkLatexDelimiters";
import { AgentIcon, ChevronDownIcon, CloseIcon, PencilIcon, SteerIcon } from "../ui/Icons";
import { agentPresentation } from "../../services/agents";
import { Button } from "../ui/Button";
import {
  AskedQuestion,
  ChatInfo,
  ChatItem,
  HistoryAction,
  SubagentLaunch,
} from "../../services/chat";
import { useTabChat } from "../../hooks/useTabChat";
import { useTaskConversations } from "./taskConversationContext";
import { MarkdownLink } from "./MarkdownLink";
import { isReferenceUrl, withoutReferenceContext } from "./composerReferences";
import { MarkdownCodeBlock } from "./MarkdownCodeBlock";
import { HistoryMenu } from "./HistoryMenu";
import { SentImages } from "./SentImages";
import { PlanCard, ReferencedDocuments } from "./MarkdownPreviewCard";
import { useMarkdownPreview } from "./markdownPreviewContext";
import { isPlanItem, isWindowsPathLink } from "./markdownDocument";
import { isVisibleStep, SubagentSteps } from "./chatEntries";
import { splitMarkdownBlocks } from "./markdownBlocks";
import { LruCache } from "./lruCache";
import { rehypeCachedHighlight } from "./rehypeCachedHighlight";
import { rehypeHtmlPreview } from "./htmlPreviewPage";
import { rehypeWindowsPathMentions } from "./rehypeWindowsPathMentions";
import { useExpandedDetail } from "./itemDetailContext";
import { formatSize } from "./formatSize";
import {
  currentThought,
  reasoningLabel,
  stepLabel,
  summarizeWork,
  toolCategory,
} from "./toolCategory";
import { ToolCategoryIcon } from "./ToolCategoryIcon";
import { LiveElapsed } from "./LiveElapsed";
import { formatElapsed, useForgetRunWhenStopped } from "./runClock";
import { isFailedStep } from "./toolVisibility";
import { launchesOf } from "./subagentLaunches";

const STATUS_STYLE: Record<string, string> = {
  inProgress: "text-text-muted motion-pulse-steps",
  completed: "text-success",
  failed: "text-danger",
  declined: "text-warning",
  stopped: "text-warning",
  waiting: "text-warning",
};

const STATUS_LABEL: Record<string, string> = {
  inProgress: "running",
  completed: "done",
  failed: "failed",
  declined: "rejected",
  stopped: "stopped",
  waiting: "waiting",
};

const LazyMath = lazy(() => import("./MarkdownMath"));
const REMARK_PLUGINS: Options["remarkPlugins"] = [
  remarkGfm,
  [remarkMath, { singleDollarTextMath: false }],
  remarkLatexDelimiters,
];
const REHYPE_PLUGINS: Options["rehypePlugins"] = [
  rehypeHtmlPreview,
  rehypeCachedHighlight,
  rehypeWindowsPathMentions,
];
const MAX_RENDERED_BLOCKS = 1_000;
const MAX_RENDERED_CHARACTERS = 200_000;

function MarkdownCode({ className, children }: React.ComponentProps<"code">) {
  const classes = className?.split(" ") ?? [];
  const inline = classes.includes("math-inline");
  const display =
    !inline && (classes.includes("language-math") || classes.includes("math-display"));
  if (!display && !inline) return <code className={className}>{children}</code>;

  const source = String(children).trim();
  return (
    <span className={display ? "chat-math-display" : undefined}>
      <Suspense fallback={<span className="chat-math-source">{source}</span>}>
        <LazyMath source={source} display={display} />
      </Suspense>
    </span>
  );
}

const MARKDOWN_COMPONENTS: Options["components"] = {
  a: MarkdownLink,
  code: MarkdownCode,
  pre: MarkdownCodeBlock,
};

const renderedBlocks = new LruCache<ReactElement>(MAX_RENDERED_BLOCKS, MAX_RENDERED_CHARACTERS);

const renderMarkdown = (text: string) =>
  Markdown({
    children: text,
    remarkPlugins: REMARK_PLUGINS,
    rehypePlugins: REHYPE_PLUGINS,
    components: MARKDOWN_COMPONENTS,
    urlTransform: (url, key, node) =>
      key === "href" && node.tagName === "a" && (isWindowsPathLink(url) || isReferenceUrl(url))
        ? url
        : defaultUrlTransform(url),
  });

/** Remembers the block as last shown, so a streaming block isn't cached at every step. */
function useCacheOnUnmount(text: string, rendered: ReactElement) {
  const shown = useRef({ text, rendered });
  useEffect(() => {
    shown.current = { text, rendered };
  }, [text, rendered]);
  useEffect(
    () => () => {
      const { text, rendered } = shown.current;
      renderedBlocks.set(text, rendered, text.length);
    },
    []
  );
}

const MarkdownBlock = memo(function MarkdownBlock({ text }: { text: string }) {
  const rendered = useMemo(() => renderedBlocks.get(text) ?? renderMarkdown(text), [text]);
  useCacheOnUnmount(text, rendered);
  return rendered;
});

export function MarkdownText({
  text,
  className = "chat-text",
}: {
  text: string;
  className?: string;
}) {
  const blocks = useMemo(() => splitMarkdownBlocks(text) ?? [text], [text]);
  return (
    <div
      data-find-text
      className={`chat-markdown ${className} text-text-primary select-text break-words`}
    >
      {blocks.map((block, index) => (
        <MarkdownBlock key={index} text={block} />
      ))}
    </div>
  );
}

export function DiffText({ text }: { text: string }) {
  return (
    <pre className="text-xs font-mono select-text overflow-x-auto whitespace-pre p-2 rounded-md bg-bg-secondary">
      {text.split("\n").map((line, i) => (
        <div
          key={i}
          className={
            line.startsWith("+") && !line.startsWith("+++")
              ? "text-success"
              : line.startsWith("-") && !line.startsWith("---")
                ? "text-danger"
                : line.startsWith("@@")
                  ? "text-accent"
                  : "text-text-secondary"
          }
        >
          {line || " "}
        </div>
      ))}
    </pre>
  );
}

function StatusLabel({ status }: { status?: string }) {
  if (!status) return null;
  return (
    <span className={STATUS_STYLE[status] ?? "text-text-muted"}>
      {STATUS_LABEL[status] ?? status}
    </span>
  );
}

const NO_STEPS: ChatItem[] = [];

function SubagentCard({ item, steps }: { item: ChatItem; steps?: SubagentSteps }) {
  const [open, setOpen] = useState(false);
  const runSteps = (steps?.get(item.id) ?? NO_STEPS).filter(isVisibleStep);
  const running = item.status === "inProgress";
  useForgetRunWhenStopped(item.id, running);
  return (
    <section
      aria-label={`Subagent: ${item.title ?? "Subagent"}`}
      className="rounded-lg border border-border bg-bg-secondary/40 text-xs"
    >
      <button
        type="button"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        className="w-full flex items-center gap-2 px-3 py-1.5 text-left cursor-pointer"
      >
        <span className="text-text-muted">↳</span>
        <span className="flex-1 min-w-0 truncate text-text-secondary select-text">
          <span className="font-medium">Subagent</span> · {item.title ?? "Subagent"}
        </span>
        {runSteps.length > 0 && (
          <span className="text-text-muted">{plural(runSteps.length, "step")}</span>
        )}
        {running && (
          <span className="text-text-muted">
            <LiveElapsed runKey={item.id} />
          </span>
        )}
        <StatusLabel status={item.status} />
        <ChevronDownIcon
          className={`opacity-50 transition-transform ${open ? "rotate-180" : ""}`}
        />
      </button>
      {open && (
        <div className="motion-disclose px-3 pb-2 flex flex-col gap-2">
          {item.detail && (
            <pre className="font-mono text-text-secondary whitespace-pre-wrap select-text max-h-40 overflow-y-auto p-2 rounded-md bg-bg-secondary">
              {item.detail}
            </pre>
          )}
          {runSteps.length > 0 && (
            <div className="flex flex-col gap-2 border-l border-border pl-3 max-h-96 overflow-y-auto">
              {runSteps.map((step) => (
                <ChatItemView key={step.id} item={step} steps={steps} />
              ))}
            </div>
          )}
          {item.text && <MarkdownText text={item.text} />}
        </div>
      )}
    </section>
  );
}

/** How the chat a subagent launch started is doing, while the app runs it. */
function launchStatus(chat: ChatInfo | null): string | undefined {
  if (!chat) return undefined;
  if (chat.waiting) return "waiting";
  if (chat.status.kind === "busy" || chat.status.kind === "starting") return "inProgress";
  return chat.status.kind === "idle" ? "completed" : undefined;
}

/** The reply a launch waited for, from the command's output. */
function launchReply(launch: SubagentLaunch, output?: string): string | null {
  for (const line of (output ?? "").split("\n").reverse()) {
    if (!line.trim().startsWith("{")) continue;
    try {
      const { data } = JSON.parse(line) as { data?: { conversationId?: string; reply?: unknown } };
      if (data?.conversationId !== launch.conversationId) continue;
      const reply = data.reply;
      if (reply === undefined) return null;
      return typeof reply === "string"
        ? reply
        : `\`\`\`json\n${JSON.stringify(reply, null, 2)}\n\`\`\``;
    } catch {
      continue;
    }
  }
  return null;
}

/** A chat another task's agent runs for this one, started by `wtm task chat --subagent`. */
function SubagentLaunchCard({ item, launch }: { item: ChatItem; launch: SubagentLaunch }) {
  const [open, setOpen] = useState(false);
  useExpandedDetail(item.id, open ? "full" : null);
  const conversations = useTaskConversations();
  const chat = useTabChat(launch.taskId, launch.agent, launch.tab);
  const task = conversations?.label(launch.taskId) ?? null;
  const title = launch.name ?? task;
  const reply = open ? launchReply(launch, item.detail) : null;
  const command = item.title ?? item.text;
  return (
    <section
      aria-label={title ? `Subagent: ${title}` : "Subagent"}
      className="rounded-lg border border-border bg-bg-secondary/40 text-xs"
    >
      <div className="flex items-center gap-2 px-3 py-1.5">
        <button
          type="button"
          onClick={() => setOpen(!open)}
          aria-expanded={open}
          className="flex-1 min-w-0 flex items-center gap-2 text-left cursor-pointer"
        >
          <span className="text-text-muted">↳</span>
          <AgentIcon
            agent={launch.agent}
            size={12}
            className={`flex-shrink-0 ${agentPresentation(launch.agent).tone.text}`}
          />
          <span className="flex-1 min-w-0 truncate text-text-secondary select-text">
            <span className="font-medium">Subagent</span>
            {title && ` · ${title}`}
            {task && task !== title && <span className="text-text-muted"> · {task}</span>}
          </span>
          <StatusLabel status={launchStatus(chat)} />
          <ChevronDownIcon
            className={`opacity-50 transition-transform ${open ? "rotate-180" : ""}`}
          />
        </button>
        {conversations && task && (
          <Button
            variant="ghost"
            className="h-6 px-2 text-xs"
            onClick={() => conversations.open(launch)}
          >
            Open conversation
          </Button>
        )}
      </div>
      {open && (
        <div className="motion-disclose px-3 pb-2 flex flex-col gap-2">
          {command && (
            <pre className="font-mono text-text-secondary whitespace-pre-wrap select-text max-h-40 overflow-y-auto p-2 rounded-md bg-bg-secondary">
              {command}
            </pre>
          )}
          {reply && <MarkdownText text={reply} />}
        </div>
      )}
    </section>
  );
}

const MAX_AUTOMATIC_OUTPUT_BYTES = 1024 * 1024;
/** Lower because a diff renders an element per line. */
const MAX_AUTOMATIC_DIFF_BYTES = 128 * 1024;

/** Claude repeats the command above its output, where the row's own label already shows it. */
function withoutRepeatedCommand(item: ChatItem): ChatItem {
  const repeated = `$ ${item.title}`;
  if (item.kind !== "command" || !item.detail?.startsWith(repeated)) return item;
  const rest = item.detail.slice(repeated.length);
  if (rest && !rest.startsWith("\n\n")) return item;
  return { ...item, detail: rest.slice(2) };
}

const quotableCommand = (command: string) => ({
  "data-quote-source": "command",
  "data-quote-command": command,
});

function Activity({ item }: { item: ChatItem }) {
  const [open, setOpen] = useState(false);
  const [full, setFull] = useState(false);
  const running = item.status === "inProgress";
  const automaticLimit =
    item.kind === "fileChange" ? MAX_AUTOMATIC_DIFF_BYTES : MAX_AUTOMATIC_OUTPUT_BYTES;
  const showsAll = full || (!running && (item.detailLength ?? 0) <= automaticLimit);
  useExpandedDetail(item.id, open ? (showsAll ? "full" : "tail") : null);
  const label = item.title ?? item.text;
  const output = withoutRepeatedCommand(item);
  const finishedSilently =
    item.kind === "command" && !running && !output.detail && output.detailLength === undefined;
  const hasOutput = !!item.detail || item.detailLength !== undefined;
  const expandable = hasOutput || item.kind === "command" || (!!item.title && !!item.text);
  return (
    <div
      {...(item.kind === "command" && quotableCommand(label))}
      className="rounded-lg border border-border bg-bg-secondary/40 text-xs"
    >
      <button
        type="button"
        onClick={() => {
          setOpen(!open);
          setFull(false);
        }}
        disabled={!expandable}
        aria-expanded={open}
        className="w-full flex items-center gap-2 px-3 py-1.5 text-left cursor-pointer disabled:cursor-default"
      >
        <ToolCategoryIcon category={toolCategory(item)} />
        <span
          className={`flex-1 min-w-0 font-mono text-text-secondary select-text ${open ? "whitespace-pre-wrap break-words" : "truncate"}`}
        >
          {label}
        </span>
        <StatusLabel status={item.status} />
        {expandable && (
          <ChevronDownIcon
            className={`opacity-50 transition-transform ${open ? "rotate-180" : ""}`}
          />
        )}
      </button>
      {open && (
        <div className="motion-disclose px-3 pb-2 flex flex-col gap-2">
          {item.title && item.text && (
            <pre className="font-mono text-text-secondary whitespace-pre-wrap select-text">
              {item.text}
            </pre>
          )}
          <ActivityOutput item={output} onShowFull={() => setFull(true)} />
          {finishedSilently && <span className="text-text-muted">No output recorded</span>}
        </div>
      )}
    </div>
  );
}

function ActivityOutput({ item, onShowFull }: { item: ChatItem; onShowFull: () => void }) {
  return (
    <>
      {item.detail !== undefined && item.detailLength !== undefined && (
        <div className="flex items-center gap-2 text-text-muted">
          <span>Showing the end of {formatSize(item.detailLength)} of output</span>
          <Button variant="ghost" onClick={onShowFull} className="h-6 px-2 text-xs">
            Show full output
          </Button>
        </div>
      )}
      {item.detail === undefined && item.detailLength !== undefined && (
        <span className="text-text-muted">Loading output…</span>
      )}
      {item.detail &&
        (item.kind === "fileChange" ? (
          <DiffText text={item.detail} />
        ) : (
          <pre className="font-mono text-text-secondary whitespace-pre-wrap select-text max-h-80 overflow-y-auto p-2 rounded-md bg-bg-secondary">
            {item.detail}
          </pre>
        ))}
    </>
  );
}

/** A command the user ran from the composer; its agent reads it with their next message. */
function ShellRow({ item, onStop }: { item: ChatItem; onStop?: (itemId: string) => void }) {
  const [open, setOpen] = useState(true);
  const toggles = useChangeCount(open);
  const [full, setFull] = useState(false);
  useExpandedDetail(item.id, open ? (full ? "full" : "tail") : null);
  const running = item.status === "inProgress";
  const hasOutput = !!item.detail || item.detailLength !== undefined;
  return (
    <section
      {...quotableCommand(item.text)}
      aria-label={`Command you ran: ${item.text}`}
      className="self-end w-[85%] rounded-lg border border-border bg-bg-tertiary/60 text-xs"
    >
      <div className="flex items-center gap-2 px-3 py-1.5">
        <button
          type="button"
          onClick={() => {
            setOpen(!open);
            setFull(false);
          }}
          disabled={!hasOutput}
          aria-expanded={open}
          className="flex-1 min-w-0 flex items-center gap-2 text-left cursor-pointer disabled:cursor-default"
        >
          <span aria-hidden="true" className="font-mono text-text-muted">
            !
          </span>
          <span className="flex-1 min-w-0 truncate font-mono text-text-primary select-text">
            {item.text}
          </span>
          {item.exitCode !== undefined ? (
            <span className={item.exitCode === 0 ? "text-text-muted" : "text-danger"}>
              exit {item.exitCode}
            </span>
          ) : (
            <StatusLabel status={item.status} />
          )}
          {hasOutput && (
            <ChevronDownIcon
              className={`opacity-50 transition-transform ${open ? "rotate-180" : ""}`}
            />
          )}
        </button>
        {running && onStop && (
          <Button variant="ghost" onClick={() => onStop(item.id)} className="h-6 px-2 text-xs">
            Stop command
          </Button>
        )}
      </div>
      {open && hasOutput && (
        <div className={`px-3 pb-2 flex flex-col gap-2 ${toggles > 0 ? "motion-disclose" : ""}`}>
          <ActivityOutput item={item} onShowFull={() => setFull(true)} />
        </div>
      )}
    </section>
  );
}

function QuestionAnswer({ question, status }: { question: AskedQuestion; status?: string }) {
  if (question.answer !== undefined)
    return (
      <p className="border-l-2 border-accent pl-2 text-sm text-text-primary whitespace-pre-wrap select-text">
        {question.answer}
      </p>
    );
  const waiting = status === "inProgress";
  return (
    <p className={`text-xs italic text-text-muted${waiting ? " motion-pulse-steps" : ""}`}>
      {waiting ? "Waiting for an answer…" : "Not answered"}
    </p>
  );
}

function QuestionCard({ item }: { item: ChatItem }) {
  const questions = item.questions ?? [];
  const title = questions.length === 1 ? "Question" : "Questions";
  return (
    <section
      aria-label={title}
      className="rounded-lg border border-border bg-bg-secondary/40 px-3 py-2 flex flex-col gap-3"
    >
      <span className="text-xs font-medium text-text-muted">{title}</span>
      {questions.map((question, index) => (
        <div key={index} className="flex flex-col gap-1">
          <p className="text-xs text-text-secondary select-text [overflow-wrap:anywhere]">
            {question.header && <span className="font-medium">{question.header} · </span>}
            {question.question}
          </p>
          <QuestionAnswer question={question} status={item.status} />
        </div>
      ))}
      {item.text && (
        <p className="text-xs text-text-muted whitespace-pre-wrap select-text">{item.text}</p>
      )}
    </section>
  );
}

function ReasoningText({ text }: { text: string }) {
  return (
    <p className="motion-disclose border-l border-border pl-3 text-xs italic text-text-muted whitespace-pre-wrap select-text">
      {text}
    </p>
  );
}

function Reasoning({ item, initiallyOpen = false }: { item: ChatItem; initiallyOpen?: boolean }) {
  const [open, setOpen] = useState(initiallyOpen);
  const thinking = item.status === "inProgress";
  const label = reasoningLabel([item]);
  if (!isVisibleStep(item)) return null;
  if (!item.text.trim()) {
    return (
      <span
        className={`self-start text-xs text-text-muted${thinking ? " motion-pulse-steps" : ""}`}
      >
        {label}
      </span>
    );
  }
  return (
    <div className="flex flex-col gap-2">
      <button
        type="button"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        className="self-start flex items-center gap-1 text-xs text-text-muted hover:text-text-secondary cursor-pointer"
      >
        <span className={thinking ? "motion-pulse-steps" : undefined}>{label}</span>
        <ChevronDownIcon
          className={`opacity-50 transition-transform ${open ? "rotate-180" : ""}`}
        />
      </button>
      {open && <ReasoningText text={item.text} />}
    </div>
  );
}

const plural = (count: number, word: string) => `${count} ${word}${count === 1 ? "" : "s"}`;

const sameItems = (a: ChatItem[], b: ChatItem[]) =>
  a.length === b.length && a.every((item, index) => item === b[index]);

export const WorkGroup = memo(
  WorkGroupView,
  (prev, next) =>
    prev.running === next.running &&
    prev.runKey === next.runKey &&
    sameItems(prev.items, next.items)
);

/** `runKey` names the group's run, so its clock keeps counting when its first step is hidden. */
function WorkGroupView({
  items,
  runKey,
  running,
}: {
  items: ChatItem[];
  runKey: string;
  running: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [thoughtOpenedAlone, setThoughtOpenedAlone] = useState<string | null>(null);
  useForgetRunWhenStopped(runKey, running);
  const steps = items.filter(isVisibleStep);
  const failed = steps.filter(isFailedStep).length;
  const latest = steps.at(-1);
  if (!latest) return null;
  const onlyThought = steps.length === 1 && latest.kind === "reasoning" ? latest : null;
  const expandable = !onlyThought || !!onlyThought.text.trim();
  const usedTools = steps.some((step) => step.kind !== "reasoning");
  const showsThoughtOnly = running && !open && !usedTools && currentThought(latest) !== null;
  const toggle = () => {
    setThoughtOpenedAlone(!open && onlyThought ? onlyThought.id : null);
    setOpen(!open);
  };
  return (
    <div className="flex flex-col gap-2">
      <button
        type="button"
        onClick={toggle}
        disabled={!expandable}
        aria-expanded={open}
        className="self-start max-w-full flex items-center gap-1 text-left text-xs text-text-muted enabled:hover:text-text-secondary cursor-pointer disabled:cursor-default"
      >
        {!showsThoughtOnly && (
          <span className={`shrink-0${running ? " motion-pulse-steps" : ""}`}>
            {summarizeWork(steps)}
            {failed > 0 && (
              <>
                {" · "}
                <span className="text-danger">{failed} failed</span>
              </>
            )}
          </span>
        )}
        {running && usedTools && " · "}
        {((running && usedTools) || showsThoughtOnly) && (
          <span className={`min-w-0 truncate${showsThoughtOnly ? " motion-pulse-steps" : ""}`}>
            {stepLabel(latest)}
          </span>
        )}
        {running && (
          <>
            <span aria-hidden="true">·</span>
            <LiveElapsed runKey={runKey} />
          </>
        )}
        {expandable && (
          <ChevronDownIcon
            className={`shrink-0 opacity-50 transition-transform ${open ? "rotate-180" : ""}`}
          />
        )}
      </button>
      {open && onlyThought && expandable && <ReasoningText text={onlyThought.text} />}
      {open && !onlyThought && (
        <div className="motion-disclose flex flex-col gap-2 border-l border-border pl-3">
          {steps.map((item) =>
            item.id === thoughtOpenedAlone ? (
              <Reasoning key={item.id} item={item} initiallyOpen />
            ) : (
              <ChatItemView key={item.id} item={item} />
            )
          )}
        </div>
      )}
    </div>
  );
}

/** What can be done with a message waiting for the turn in progress. */
export interface QueuedActions {
  /** Absent when the agent cannot redirect a running turn. */
  steer?: (itemId: string) => void;
  /** Absent while another queued message is being edited. */
  edit?: (itemId: string) => void;
  remove: (itemId: string) => void;
}

const QUEUE_BUTTON =
  "inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-text-secondary hover:bg-bg-hover hover:text-text-primary cursor-pointer";

function MessageQueueState({
  item,
  queue,
  editing,
}: {
  item: ChatItem;
  queue?: QueuedActions;
  editing?: boolean;
}) {
  if (item.status === "steered") {
    return (
      <p
        title="Sent to redirect the turn that was running"
        className="mt-1 text-right text-xs text-text-muted"
      >
        Steered
      </p>
    );
  }
  if (item.status !== "queued") return null;
  if (editing) {
    return (
      <p
        title="Waits while you edit it in the composer"
        className="mt-1 text-right text-xs text-accent"
      >
        Editing
      </p>
    );
  }
  const steer = queue?.steer;
  const edit = queue?.edit;
  return (
    <div className="mt-1 flex items-center justify-end gap-1 text-xs">
      <span className="text-text-muted">Queued</span>
      {steer && (
        <button
          type="button"
          onClick={() => steer(item.id)}
          title="Send it now, redirecting the turn in progress"
          className={QUEUE_BUTTON}
        >
          <SteerIcon />
          Steer
        </button>
      )}
      {edit && (
        <button
          type="button"
          onClick={() => edit(item.id)}
          aria-label="Edit queued message"
          title="Edit queued message"
          className={QUEUE_BUTTON}
        >
          <PencilIcon />
        </button>
      )}
      {queue && (
        <button
          type="button"
          onClick={() => queue.remove(item.id)}
          aria-label="Remove queued message"
          title="Remove queued message"
          className={QUEUE_BUTTON}
        >
          <CloseIcon size={10} />
        </button>
      )}
    </div>
  );
}

const formatCost = (usd: number) => (usd < 0.01 ? "<$0.01" : `$${usd.toFixed(2)}`);

function TurnSummary({ item }: { item: ChatItem }) {
  return (
    <p className="flex gap-1 text-xs text-text-muted select-text">
      {item.durationMs !== undefined && <span>Worked for {formatElapsed(item.durationMs)}</span>}
      {item.durationMs !== undefined && item.costUsd !== undefined && (
        <span aria-hidden="true">·</span>
      )}
      {item.costUsd !== undefined && (
        <span title="Estimated at API list prices">~{formatCost(item.costUsd)}</span>
      )}
    </p>
  );
}

/** Callbacks must be stable so a row only re-renders when its own item changes. */
export const ChatItemView = memo(ChatItemContent);

function ChatItemContent({
  item,
  steps,
  onHistory,
  historyDisabled,
  queue,
  editing,
  onStopShell,
}: {
  item: ChatItem;
  steps?: SubagentSteps;
  onHistory?: (item: ChatItem, action: HistoryAction) => void;
  historyDisabled?: boolean;
  queue?: QueuedActions;
  /** The queued message is open in the composer. */
  editing?: boolean;
  onStopShell?: (itemId: string) => void;
}) {
  const preview = useMarkdownPreview();
  switch (item.kind) {
    case "user": {
      const queued = item.status === "queued";
      return (
        <div className="group relative self-end max-w-[85%]">
          <div
            className={`chat-user-message flex flex-col gap-2 rounded-lg bg-bg-tertiary px-3 py-2${queued ? " opacity-60" : ""}${editing ? " ring-1 ring-accent" : ""}`}
          >
            {item.images?.length ? <SentImages paths={item.images} /> : null}
            {item.text && <MarkdownText text={withoutReferenceContext(item.text)} />}
          </div>
          <MessageQueueState item={item} queue={queue} editing={editing} />
          {onHistory && !queued && (
            <HistoryMenu
              onPick={(action) => onHistory(item, action)}
              disabled={historyDisabled}
              canRewind={!!item.checkpoint}
            />
          )}
        </div>
      );
    }
    case "assistant":
      return (
        <>
          <MarkdownText text={item.text} />
          <ReferencedDocuments text={item.text} />
        </>
      );
    case "reasoning":
      return <Reasoning item={item} />;
    case "error":
      return (
        <p
          role="alert"
          data-find-text
          className="text-sm text-danger whitespace-pre-wrap select-text"
        >
          {item.text}
        </p>
      );
    case "notice":
      if (isPlanItem(item) && preview) return <PlanCard text={item.text} />;
      return (
        <div className="text-xs text-text-muted select-text">
          {item.title && <span className="font-medium">{item.title}: </span>}
          <span data-find-text className="whitespace-pre-wrap">
            {item.text}
          </span>
        </div>
      );
    case "handoff":
      return (
        <div role="separator" aria-label={item.text} className="flex flex-col gap-1 py-2">
          <div className="flex items-center gap-2 text-xs font-medium text-text-secondary">
            <span className="h-px flex-1 bg-border" />
            <span data-find-text className="select-text">
              {item.text}
            </span>
            <span className="h-px flex-1 bg-border" />
          </div>
          {item.detail && (
            <p className="text-center text-[0.6875rem] text-text-muted select-text">
              {item.detail}
            </p>
          )}
        </div>
      );
    case "review":
      return (
        <section
          aria-label={item.title ?? "Review"}
          className="rounded-lg border border-border bg-bg-secondary/40 px-3 py-2 flex flex-col gap-1"
        >
          <span className="text-xs font-medium text-text-muted">{item.title ?? "Review"}</span>
          <MarkdownText text={item.text} />
        </section>
      );
    case "agent":
      return <SubagentCard item={item} steps={steps} />;
    case "question":
      return <QuestionCard item={item} />;
    case "turnSummary":
      return <TurnSummary item={item} />;
    case "shell":
      return <ShellRow item={item} onStop={onStopShell} />;
    case "command": {
      const launches = launchesOf(item);
      if (launches.length === 0) return <Activity item={item} />;
      return (
        <div className="flex flex-col gap-2">
          {launches.map((launch) => (
            <SubagentLaunchCard key={launch.conversationId} item={item} launch={launch} />
          ))}
        </div>
      );
    }
    default:
      return <Activity item={item} />;
  }
}
