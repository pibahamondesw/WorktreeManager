import { ReactNode, useState } from "react";
import { Switch } from "../ui/Switch";

function parseCount(value: string) {
  const count = Number(value);
  return Number.isSafeInteger(count) && count > 0 ? count : null;
}

export function CountRuleSetting({
  count,
  defaultCount,
  onChange,
  label,
  countLabel,
  suffix,
  spacing = "pt-4",
  children,
}: {
  count: number | null;
  defaultCount: number;
  onChange: (count: number | null) => void;
  label: string;
  countLabel: string;
  suffix: string;
  spacing?: string;
  children: ReactNode;
}) {
  const [draft, setDraft] = useState(String(count ?? defaultCount));
  const enabled = count !== null;

  const commitDraft = () => {
    const parsed = parseCount(draft);
    if (parsed === null) setDraft(String(count ?? defaultCount));
    else if (parsed !== count) onChange(parsed);
  };

  return (
    <div className={`px-6 space-y-1 ${spacing}`}>
      <div className="flex items-center gap-2 text-sm text-text-primary">
        <label className="flex items-center gap-2 cursor-pointer">
          <Switch
            checked={enabled}
            onChange={(on) => onChange(on ? (parseCount(draft) ?? defaultCount) : null)}
          />
          {label}
        </label>
        <input
          type="number"
          min={1}
          aria-label={countLabel}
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
