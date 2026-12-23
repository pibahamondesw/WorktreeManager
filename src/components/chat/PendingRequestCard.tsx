import { KeyboardEvent, useEffect, useRef, useState } from "react";
import { Button } from "../ui/Button";
import { DiffText, MarkdownText } from "./ChatItemView";
import { ApprovalActions } from "./ApprovalActions";
import { ApprovalDraft, approvalResponse } from "./approval";
import { PlanCard } from "./MarkdownPreviewCard";
import { useMarkdownPreview } from "./markdownPreviewContext";
import { ChatQuestion, ChatResponse, PendingRequest } from "../../services/chat";
import { ElicitationForm } from "./ElicitationForm";

interface PendingRequestCardProps {
  request: PendingRequest;
  /** Identifies the request across mounts, so it draws attention only the first time it shows. */
  announceKey?: string;
  focused?: boolean;
  draft?: ApprovalDraft;
  onDraftChange?: (draft: ApprovalDraft) => void;
  disabled?: boolean;
  onNewConversation?: () => Promise<void>;
  onRespond: (response: ChatResponse) => Promise<void>;
}

const announcedRequests = new Set<string>();

/**
 * The oldest pending request takes focus so it can be answered from the keyboard: number keys
 * pick a decision, Enter approves and Escape rejects.
 */
export function PendingRequestCard({
  request,
  announceKey,
  focused,
  onRespond,
  draft: sharedDraft,
  onDraftChange,
  disabled,
  onNewConversation,
}: PendingRequestCardProps) {
  const [localDraft, setLocalDraft] = useState<ApprovalDraft>({});
  const draft = sharedDraft ?? localDraft;
  const changeDraft = onDraftChange ?? setLocalDraft;
  const [sending, setSending] = useState(false);
  const cardRef = useRef<HTMLElement>(null);
  const preview = useMarkdownPreview();
  const [announcing, setAnnouncing] = useState(
    () => announceKey !== undefined && !announcedRequests.has(announceKey)
  );

  useEffect(() => {
    if (announceKey !== undefined) announcedRequests.add(announceKey);
  }, [announceKey]);

  useEffect(() => {
    if (focused && request.kind === "approval") cardRef.current?.focus();
  }, [focused, request.kind]);

  const onKeyDown = (e: KeyboardEvent) => {
    if (request.kind !== "approval" || sending || disabled || e.target !== e.currentTarget) return;
    const decisions = request.decisions;
    const reject = decisions.find((d) => d.id === "decline" || d.id === "deny");
    const choice = /^[1-9]$/.test(e.key)
      ? decisions[Number(e.key) - 1]
      : e.key === "Enter"
        ? decisions[0]
        : e.key === "Escape"
          ? reject
          : undefined;
    if (!choice) return;
    e.preventDefault();
    e.stopPropagation();
    if (
      choice.id === "allow" &&
      request.editablePlan &&
      !(draft.plan ?? request.detail ?? "").trim()
    )
      return;
    void respond(approvalResponse(request, draft, choice.id));
  };
  const respond = async (response: ChatResponse) => {
    setSending(true);
    try {
      await onRespond(response);
    } finally {
      setSending(false);
    }
  };

  return (
    <section
      ref={cardRef}
      aria-label={request.title}
      tabIndex={request.kind === "approval" ? 0 : undefined}
      onKeyDown={onKeyDown}
      className={`relative min-w-0 rounded-lg border border-warning/40 bg-warning/5 px-3 py-2 flex flex-col gap-2 focus:outline-none focus:border-warning ${
        announcing ? "motion-rise" : ""
      }`}
    >
      {announcing && (
        <span
          aria-hidden="true"
          className="motion-reveal-ring motion-request-ring rounded-lg"
          onAnimationEnd={() => setAnnouncing(false)}
        />
      )}
      <h4 className="text-sm font-medium text-text-primary select-text [overflow-wrap:anywhere]">
        {request.title}
      </h4>
      {request.detail &&
        (request.format === "diff" ? (
          <DiffText text={request.detail} />
        ) : request.format === "markdown" && preview ? (
          <PlanCard text={draft.plan ?? request.detail} requestId={request.id} />
        ) : request.format === "markdown" ? (
          <div className="max-h-96 overflow-y-auto">
            <MarkdownText text={request.detail} />
          </div>
        ) : (
          <pre className="text-xs font-mono text-text-secondary whitespace-pre-wrap [overflow-wrap:anywhere] select-text max-h-60 overflow-y-auto">
            {request.detail}
          </pre>
        ))}
      {request.kind === "approval" && (
        <ApprovalActions
          request={request}
          draft={draft}
          onDraftChange={changeDraft}
          sending={sending || !!disabled}
          onRespond={respond}
          onNewConversation={onNewConversation}
        />
      )}
      {request.kind === "question" && (
        <QuestionForm questions={request.questions} sending={sending} onSubmit={respond} />
      )}
      {request.kind === "elicitation" && (
        <ElicitationForm request={request} disabled={disabled} onRespond={onRespond} />
      )}
      {request.kind === "unsupported" && (
        <div>
          <Button
            variant="secondary"
            className="h-7 px-3 text-xs"
            disabled={sending}
            onClick={() => void respond({})}
          >
            Reject
          </Button>
        </div>
      )}
    </section>
  );
}

function QuestionForm({
  questions,
  sending,
  onSubmit,
}: {
  questions: ChatQuestion[];
  sending: boolean;
  onSubmit: (response: ChatResponse) => Promise<void>;
}) {
  const [answers, setAnswers] = useState<Record<string, string[]>>({});
  const [other, setOther] = useState<Record<string, string>>({});

  const toggle = (question: ChatQuestion, label: string) =>
    setAnswers((previous) => {
      const current = previous[question.id] ?? [];
      const next = question.multiSelect
        ? current.includes(label)
          ? current.filter((l) => l !== label)
          : [...current, label]
        : [label];
      return { ...previous, [question.id]: next };
    });

  const collected = Object.fromEntries(
    questions.map((question) => {
      const typed = other[question.id]?.trim();
      const chosen = answers[question.id] ?? [];
      return [question.id, typed ? [...chosen, typed] : chosen];
    })
  );
  const complete = questions.every((question) => collected[question.id].length > 0);

  return (
    <form
      className="flex flex-col gap-3"
      onSubmit={(e) => {
        e.preventDefault();
        if (complete) void onSubmit({ answers: collected });
      }}
    >
      {questions.map((question) => (
        <fieldset key={question.id} className="flex flex-col gap-1.5">
          <legend className="text-xs text-text-secondary mb-1 select-text">
            {question.header && <span className="font-medium">{question.header} · </span>}
            {question.question}
          </legend>
          <div className="flex flex-wrap gap-1.5">
            {question.options.map((option) => {
              const selected = (answers[question.id] ?? []).includes(option.label);
              return (
                <button
                  key={option.label}
                  type="button"
                  title={option.description}
                  aria-pressed={selected}
                  onClick={() => toggle(question, option.label)}
                  className={`h-7 px-3 rounded-md text-xs border cursor-pointer transition-colors ${
                    selected
                      ? "border-accent bg-accent/15 text-text-primary"
                      : "border-border text-text-secondary hover:bg-bg-hover"
                  }`}
                >
                  {option.label}
                </button>
              );
            })}
          </div>
          {(question.allowOther || question.options.length === 0) && (
            <input
              type={question.secret ? "password" : "text"}
              aria-label={`Answer: ${question.question}`}
              value={other[question.id] ?? ""}
              onChange={(e) =>
                setOther((previous) => ({ ...previous, [question.id]: e.target.value }))
              }
              placeholder={question.options.length ? "Other…" : "Answer"}
              className="h-7 rounded-md bg-bg-secondary border border-border px-2 text-xs text-text-primary focus:outline-none focus:border-accent"
            />
          )}
        </fieldset>
      ))}
      <div>
        <Button type="submit" className="h-7 px-3 text-xs" disabled={!complete || sending}>
          Answer
        </Button>
      </div>
    </form>
  );
}
