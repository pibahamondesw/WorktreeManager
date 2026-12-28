import { KeyboardEvent, useEffect, useState } from "react";
import {
  AutomationSummary,
  AutomationVariable,
  listAutomationVariables,
  provenance,
  setAutomationVariable,
} from "../../services/automations";
import { Button } from "../ui/Button";

interface AutomationVariablesProps {
  summary: AutomationSummary;
  onChanged: () => void;
}

/** Values the definition lets the owner change for new runs without editing it. */
export function AutomationVariables({ summary, onChanged }: AutomationVariablesProps) {
  const { name } = summary.entry;
  const [variables, setVariables] = useState<AutomationVariable[] | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let current = true;
    listAutomationVariables(name).then(
      (loaded) => current && setVariables(loaded),
      (reason) => current && setError(String(reason))
    );
    return () => {
      current = false;
    };
  }, [name, summary]);

  const set = async (variable: string, value: string | null) => {
    setBusy(variable);
    setError(null);
    try {
      setVariables(await setAutomationVariable(name, variable, value));
      onChanged();
      return true;
    } catch (reason) {
      setError(String(reason));
      return false;
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="space-y-3 text-xs">
      <p className="text-text-muted">
        Changes apply to new runs; runs in progress keep the values they started with.
      </p>
      <ul aria-label="Variables" className="space-y-2">
        {variables?.map((variable) => (
          <li key={variable.name} className="space-y-1 rounded-md border border-border p-3">
            <VariableField
              variable={variable}
              busy={busy === variable.name}
              disabled={busy !== null}
              onSet={(value) => set(variable.name, value)}
            />
          </li>
        ))}
      </ul>
      {error && (
        <p role="alert" className="text-danger break-words select-text">
          {error}
        </p>
      )}
    </div>
  );
}

interface VariableFieldProps {
  variable: AutomationVariable;
  busy: boolean;
  disabled: boolean;
  onSet: (value: string | null) => Promise<boolean>;
}

function VariableField({ variable, busy, disabled, onSet }: VariableFieldProps) {
  const { changed } = variable;
  const [draft, setDraft] = useState<string | null>(null);
  const current = String(variable.value);
  const shown = draft ?? current;
  const edited = shown !== current && !(variable.type === "integer" && shown.trim() === "");
  const choices = variable.type === "boolean" ? ["true", "false"] : variable.options;
  const id = `automation-variable-${variable.name}`;

  const apply = async () => {
    if (edited && (await onSet(shown))) setDraft(null);
  };
  const reset = async () => {
    if (await onSet(null)) setDraft(null);
  };

  const discardOnEscape = (event: KeyboardEvent) => {
    if (event.key !== "Escape" || draft === null) return;
    event.stopPropagation();
    setDraft(null);
  };

  const field = {
    id,
    value: shown,
    disabled,
    className:
      "rounded-md border border-border bg-bg-tertiary px-2 py-1 text-text-primary outline-none focus:border-accent",
  };

  return (
    <>
      <div className="flex items-center gap-2">
        <label className="font-mono text-text-primary" htmlFor={id}>
          {variable.name}
        </label>
        {choices.length > 0 ? (
          <select {...field} onChange={(event) => setDraft(event.target.value)}>
            {choices.map((choice) => (
              <option key={choice} value={choice}>
                {choice || "(empty)"}
              </option>
            ))}
          </select>
        ) : variable.type === "string" ? (
          <textarea
            {...field}
            className={`${field.className} min-w-0 flex-1`}
            rows={Math.min(shown.split("\n").length, 8)}
            title="Cmd+Enter to set"
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                event.preventDefault();
                void apply();
              }
              discardOnEscape(event);
            }}
          />
        ) : (
          <input
            {...field}
            type="number"
            min={variable.min ?? undefined}
            max={variable.max ?? undefined}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void apply();
              discardOnEscape(event);
            }}
          />
        )}
        {edited && (
          <Button
            variant="secondary"
            className="h-6 px-2 text-xs"
            loading={busy}
            disabled={disabled}
            onClick={() => void apply()}
          >
            Set
          </Button>
        )}
        {changed && !edited && (
          <Button
            variant="ghost"
            className="h-6 px-2 text-xs"
            loading={busy}
            disabled={disabled}
            title="Go back to the definition's value"
            onClick={() => void reset()}
          >
            Reset
          </Button>
        )}
      </div>
      {variable.description && (
        <p className="text-text-secondary select-text">{variable.description}</p>
      )}
      <p className="text-text-muted break-words select-text">
        Default {String(variable.default) || "(empty)"}
        {variable.limits.length > 0 && ` · used in ${variable.limits.join(", ")}`}
      </p>
      {changed && (
        <p className="text-text-muted break-words select-text">
          Set {provenance(changed)}
          {changed.value !== variable.value &&
            `, but the definition no longer accepts ${String(changed.value) || "(empty)"}`}
        </p>
      )}
    </>
  );
}
