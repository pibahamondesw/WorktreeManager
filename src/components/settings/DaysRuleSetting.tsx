import { ReactNode, useState } from "react";

function parseDays(value: string) {
  const days = Number(value);
  return Number.isSafeInteger(days) && days > 0 ? days : null;
}

export function DaysRuleSetting({
  days,
  defaultDays,
  onChange,
  label,
  daysLabel,
  suffix,
  children,
}: {
  days: number | null;
  defaultDays: number;
  onChange: (days: number | null) => void;
  label: string;
  daysLabel: string;
  suffix: string;
  children: ReactNode;
}) {
  const [draft, setDraft] = useState(String(days ?? defaultDays));
  const enabled = days !== null;

  const commitDraft = () => {
    const parsed = parseDays(draft);
    if (parsed === null) setDraft(String(days ?? defaultDays));
    else if (parsed !== days) onChange(parsed);
  };

  return (
    <div className="px-6 pt-4 space-y-1">
      <div className="flex items-center gap-2 text-sm text-text-primary">
        <label className="flex items-center gap-2 cursor-pointer">
          <input
            type="checkbox"
            checked={enabled}
            onChange={(event) =>
              onChange(event.target.checked ? (parseDays(draft) ?? defaultDays) : null)
            }
          />
          {label}
        </label>
        <input
          type="number"
          min={1}
          aria-label={daysLabel}
          value={draft}
          disabled={!enabled}
          onChange={(event) => setDraft(event.target.value)}
          onBlur={commitDraft}
          className="w-16 rounded-md border border-border bg-bg-tertiary px-2 py-0.5 text-sm text-text-primary outline-none focus:border-accent disabled:opacity-50"
        />
        {suffix}
      </div>
      <p className="text-xs text-text-muted">{children}</p>
    </div>
  );
}
