import { useState } from "react";
import {
  TAG_SOURCE_MODES,
  TagSourceFilter,
  TagSourceMode,
  TaskTagSettings,
  saveTaskTagSettings,
  tagPattern,
  useTaskTagSettings,
} from "../../services/taskTags";

const SOURCES: { id: keyof TaskTagSettings; label: string }[] = [
  { id: "linear", label: "Linear issue labels" },
  { id: "github", label: "Pull request labels" },
];

export function TaskTagsSettings() {
  const settings = useTaskTagSettings();
  return (
    <div className="px-6 pt-4 space-y-2">
      {SOURCES.map((source) => (
        <TagSourceSetting
          key={source.id}
          label={source.label}
          filter={settings[source.id]}
          onChange={(filter) => saveTaskTagSettings({ ...settings, [source.id]: filter })}
        />
      ))}
      <p className="text-xs text-text-muted">
        Shown in the task list next to the Linear issue and next to each pull request. Matching uses
        a case-insensitive regular expression.
      </p>
    </div>
  );
}

function TagSourceSetting({
  label,
  filter,
  onChange,
}: {
  label: string;
  filter: TagSourceFilter;
  onChange: (filter: TagSourceFilter) => void;
}) {
  const [draft, setDraft] = useState(filter.pattern);
  const invalid = filter.mode === "matching" && tagPattern(draft) === null;
  return (
    <div className="space-y-1">
      <div className="flex items-center gap-2 text-sm text-text-primary">
        <label className="flex items-center gap-2 flex-1">
          {label}
          <select
            value={filter.mode}
            onChange={(event) => onChange({ ...filter, mode: event.target.value as TagSourceMode })}
            className="ml-auto bg-bg-tertiary border border-border rounded-md px-2 py-1 text-xs text-text-primary cursor-pointer"
          >
            {TAG_SOURCE_MODES.map((mode) => (
              <option key={mode.id} value={mode.id}>
                {mode.label}
              </option>
            ))}
          </select>
        </label>
        {filter.mode === "matching" && (
          <input
            aria-label={`${label} pattern`}
            value={draft}
            placeholder="^risk:"
            spellCheck={false}
            onChange={(event) => setDraft(event.target.value)}
            onBlur={() => draft !== filter.pattern && onChange({ ...filter, pattern: draft })}
            className="w-40 rounded-md border border-border bg-bg-tertiary px-2 py-0.5 text-xs font-mono text-text-primary outline-none focus:border-accent"
          />
        )}
      </div>
      {invalid && <p className="text-xs text-danger">Invalid regular expression</p>}
    </div>
  );
}
