import { useEffect, useState } from "react";
import { CheckIcon, ChevronDownIcon, PendingStepIcon, CurrentStepIcon } from "../ui/Icons";
import { leaveAboveComposer } from "../../motion";
import { TodoItem } from "../../services/chat";

const COMPLETE_MS = 1500;

function StepIcon({ status }: { status: TodoItem["status"] }) {
  if (status === "completed") return <CheckIcon className="motion-pop" />;
  if (status === "inProgress") return <CurrentStepIcon className="text-accent" />;
  return <PendingStepIcon />;
}

const TEXT: Record<TodoItem["status"], string> = {
  pending: "text-text-secondary",
  inProgress: "text-text-primary",
  completed: "text-text-muted line-through",
};

/** The agent's current plan, pinned above the composer until shortly after its last step ends. */
export function TodoPanel({ todos }: { todos: TodoItem[] }) {
  const [open, setOpen] = useState(true);
  const done = todos.filter((todo) => todo.status === "completed").length;
  const unfinished = done < todos.length;
  const [closing, setClosing] = useState(false);
  const [wasUnfinished, setWasUnfinished] = useState(unfinished);
  if (wasUnfinished !== unfinished) {
    setWasUnfinished(unfinished);
    setClosing(!unfinished && todos.length > 0);
  }

  useEffect(() => {
    if (!closing) return;
    const timer = setTimeout(() => setClosing(false), COMPLETE_MS);
    return () => clearTimeout(timer);
  }, [closing]);

  if (todos.length === 0 || (!unfinished && !closing)) return null;
  const current = todos.find((todo) => todo.status === "inProgress");
  return (
    <section
      ref={leaveAboveComposer}
      aria-label="Plan"
      className="max-w-3xl mx-auto mb-2 rounded-lg border border-border bg-bg-secondary/60 text-xs"
    >
      <button
        type="button"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        className="w-full flex items-center gap-2 px-3 py-1.5 cursor-pointer"
      >
        <span className="font-medium text-text-secondary">
          {unfinished ? `Plan ${done}/${todos.length}` : "Plan complete"}
        </span>
        {!open && current && (
          <span className="flex-1 min-w-0 truncate text-left text-text-muted">{current.text}</span>
        )}
        <ChevronDownIcon
          className={`ml-auto opacity-50 transition-transform ${open ? "rotate-180" : ""}`}
        />
      </button>
      <div
        aria-hidden="true"
        className="mx-3 mb-1.5 h-0.5 rounded-full bg-bg-hover overflow-hidden"
      >
        <div
          className="h-full origin-left rounded-full bg-accent transition-transform duration-[240ms] ease-enter motion-reduce:transition-none"
          style={{ transform: `scaleX(${done / todos.length})` }}
        />
      </div>
      {open && (
        <ol className="px-3 pb-2 flex flex-col gap-0.5 motion-disclose">
          {todos.map((todo, index) => (
            <li key={index} className={`flex gap-2 select-text ${TEXT[todo.status]}`}>
              <span aria-hidden className="flex h-4 flex-shrink-0 items-center">
                <StepIcon status={todo.status} />
              </span>
              <span>{todo.text}</span>
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}
