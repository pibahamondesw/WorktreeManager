import { KeyboardEvent, ReactNode, useEffect, useRef, useState } from "react";
import { ChevronLeftIcon, ChevronRightIcon } from "./Icons";

const DAYS_IN_GRID = 42;
const DAY_OFFSET_BY_KEY: Record<string, number> = {
  ArrowLeft: -1,
  ArrowRight: 1,
  ArrowUp: -7,
  ArrowDown: 7,
};

const monthLabel = new Intl.DateTimeFormat("en-US", { month: "long", year: "numeric" });
const dayLabel = new Intl.DateTimeFormat("en-US", { dateStyle: "full" });
const weekdayLabels = Array.from({ length: 7 }, (_, weekday) =>
  new Intl.DateTimeFormat("en-US", { weekday: "narrow" }).format(new Date(2026, 1, weekday + 1))
);

function addDays(date: Date, days: number) {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate() + days);
}

function firstOfMonth(date: Date, monthsAhead = 0) {
  return new Date(date.getFullYear(), date.getMonth() + monthsAhead, 1);
}

function sameDay(a: Date, b: Date) {
  return a.toDateString() === b.toDateString();
}

function sameMonth(a: Date, b: Date) {
  return a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth();
}

function gridDays(month: Date) {
  const gridStart = addDays(month, -month.getDay());
  return Array.from({ length: DAYS_IN_GRID }, (_, index) => addDays(gridStart, index));
}

function dayClassName({
  selected,
  inMonth,
  today,
}: {
  selected: boolean;
  inMonth: boolean;
  today: boolean;
}) {
  if (selected) return "bg-accent text-white font-semibold";
  const tone = inMonth ? "text-text-primary" : "text-text-muted/60";
  const todayRing = today ? "ring-1 ring-inset ring-border" : "";
  return `${tone} ${todayRing} hover:bg-bg-hover disabled:text-text-muted/40 disabled:hover:bg-transparent disabled:cursor-default`;
}

export function Calendar({
  value,
  min,
  onChange,
  label,
  autoFocus,
}: {
  value: Date;
  min: Date;
  onChange: (date: Date) => void;
  label: string;
  autoFocus?: boolean;
}) {
  const [visibleMonth, setVisibleMonth] = useState(() => firstOfMonth(value));
  const selectedRef = useRef<HTMLButtonElement>(null);
  const focusSelected = useRef(autoFocus ?? false);

  useEffect(() => {
    setVisibleMonth((month) => (sameMonth(month, value) ? month : firstOfMonth(value)));
  }, [value]);

  useEffect(() => {
    if (!focusSelected.current || !selectedRef.current) return;
    selectedRef.current.focus();
    focusSelected.current = false;
  }, [value, visibleMonth]);

  const select = (date: Date) => {
    if (date < min) return;
    onChange(date);
  };

  const moveSelection = (event: KeyboardEvent) => {
    const offset = DAY_OFFSET_BY_KEY[event.key];
    if (offset === undefined) return;
    event.preventDefault();
    focusSelected.current = true;
    select(addDays(value, offset));
  };

  const today = new Date();
  const canShowPreviousMonth = firstOfMonth(visibleMonth) > firstOfMonth(min);

  return (
    <div className="flex flex-col gap-2" role="group" aria-label={label}>
      <div className="flex items-center justify-between px-1">
        <span className="text-sm font-medium text-text-primary" aria-live="polite">
          {monthLabel.format(visibleMonth)}
        </span>
        <div className="flex gap-1">
          <MonthButton
            label="Show previous month"
            disabled={!canShowPreviousMonth}
            onClick={() => setVisibleMonth(firstOfMonth(visibleMonth, -1))}
          >
            <ChevronLeftIcon />
          </MonthButton>
          <MonthButton
            label="Show next month"
            onClick={() => setVisibleMonth(firstOfMonth(visibleMonth, 1))}
          >
            <ChevronRightIcon />
          </MonthButton>
        </div>
      </div>
      <div className="grid grid-cols-7 gap-1 text-center" onKeyDown={moveSelection}>
        {weekdayLabels.map((weekday, index) => (
          <span key={index} aria-hidden className="py-1 text-xs text-text-muted">
            {weekday}
          </span>
        ))}
        {gridDays(visibleMonth).map((day) => {
          const selected = sameDay(day, value);
          return (
            <button
              key={day.toDateString()}
              ref={selected ? selectedRef : undefined}
              type="button"
              tabIndex={selected ? 0 : -1}
              aria-label={dayLabel.format(day)}
              aria-pressed={selected}
              disabled={day < min}
              onClick={() => select(day)}
              className={`h-8 rounded-md text-sm tabular-nums transition-colors cursor-pointer outline-none focus-visible:ring-2 focus-visible:ring-accent ${dayClassName(
                { selected, inMonth: sameMonth(day, visibleMonth), today: sameDay(day, today) }
              )}`}
            >
              {day.getDate()}
            </button>
          );
        })}
      </div>
    </div>
  );
}

function MonthButton({
  label,
  disabled,
  onClick,
  children,
}: {
  label: string;
  disabled?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      disabled={disabled}
      onClick={onClick}
      className="flex size-7 items-center justify-center rounded-md text-text-secondary transition-colors cursor-pointer hover:bg-bg-hover hover:text-text-primary disabled:opacity-30 disabled:hover:bg-transparent disabled:cursor-default"
    >
      {children}
    </button>
  );
}
