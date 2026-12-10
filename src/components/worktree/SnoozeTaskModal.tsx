import { FormEvent, useState } from "react";
import { Modal } from "../ui/Modal";
import { Button } from "../ui/Button";
import { Calendar } from "../ui/Calendar";
import { startOfLocalDay } from "../../utils";

const summaryLabel = new Intl.DateTimeFormat("en-US", {
  weekday: "long",
  month: "long",
  day: "numeric",
});

function nextMonday(tomorrow: Date) {
  const daysUntilMonday = (8 - tomorrow.getDay()) % 7 || 7;
  return addDays(tomorrow, daysUntilMonday);
}

function addDays(date: Date, days: number) {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate() + days);
}

function sameDayNextMonth(today: Date) {
  const lastDayOfNextMonth = new Date(today.getFullYear(), today.getMonth() + 2, 0).getDate();
  return new Date(
    today.getFullYear(),
    today.getMonth() + 1,
    Math.min(today.getDate(), lastDayOfNextMonth)
  );
}

function snoozePresets(tomorrow: Date) {
  const today = addDays(tomorrow, -1);
  return [
    { label: "Tomorrow", date: tomorrow },
    { label: "Next week", date: addDays(today, 7) },
    { label: "Next Monday", date: nextMonday(tomorrow) },
    { label: "Next month", date: sameDayNextMonth(today) },
  ];
}

export function SnoozeTaskModal({
  onSnooze,
  onClose,
}: {
  onSnooze: (until: string) => Promise<void>;
  onClose: () => void;
}) {
  const [earliest] = useState(() => startOfLocalDay(Date.now(), 1));
  const [until, setUntil] = useState(earliest);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const close = () => {
    if (!saving) onClose();
  };

  const snooze = async (event: FormEvent) => {
    event.preventDefault();
    if (saving || until.getTime() <= Date.now()) return;
    setSaving(true);
    setError(null);
    try {
      await onSnooze(until.toISOString());
      onClose();
    } catch (error) {
      setError(String(error));
      setSaving(false);
    }
  };

  return (
    <Modal open onClose={close} title="Snooze task">
      <form onSubmit={(event) => void snooze(event)}>
        <div className="flex flex-col gap-5 px-6 py-5">
          <div className="grid grid-cols-4 gap-2">
            {snoozePresets(earliest).map((preset) => {
              const selected = preset.date.getTime() === until.getTime();
              return (
                <button
                  key={preset.label}
                  type="button"
                  aria-pressed={selected}
                  onClick={() => setUntil(preset.date)}
                  className={`rounded-lg border px-2 py-1.5 text-xs font-medium transition-colors cursor-pointer ${
                    selected
                      ? "border-accent bg-accent/15 text-accent"
                      : "border-border text-text-secondary hover:bg-bg-hover hover:text-text-primary"
                  }`}
                >
                  {preset.label}
                </button>
              );
            })}
          </div>
          <Calendar
            label="Snooze until"
            value={until}
            min={earliest}
            onChange={setUntil}
            autoFocus
          />
          {error && <p className="text-xs text-danger select-text">{error}</p>}
        </div>
        <div className="flex items-center justify-between gap-3 border-t border-border px-6 py-4">
          <p className="text-sm text-text-secondary">
            Until <span className="text-text-primary">{summaryLabel.format(until)}</span>
          </p>
          <div className="flex gap-2">
            <Button variant="ghost" type="button" onClick={close} disabled={saving}>
              Cancel
            </Button>
            <Button type="submit" loading={saving}>
              Snooze
            </Button>
          </div>
        </div>
      </form>
    </Modal>
  );
}
