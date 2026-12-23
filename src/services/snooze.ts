import { startOfLocalDay } from "../utils";

const PRESET_DAYS: Record<string, number> = { tomorrow: 1, "next-week": 7 };
const LOCAL_DATE = /^(\d{4})-(\d{2})-(\d{2})$/;
const DATE_TIME = /^\d{4}-\d{2}-\d{2}T\d/;

function startOfDate(year: number, month: number, day: number): Date | null {
  const date = new Date(year, month - 1, day);
  return date.getMonth() === month - 1 && date.getDate() === day ? date : null;
}

function parseSnooze(value: string, now: number): Date | null {
  if (Object.hasOwn(PRESET_DAYS, value)) return startOfLocalDay(now, PRESET_DAYS[value]);
  const date = LOCAL_DATE.exec(value);
  if (date) return startOfDate(Number(date[1]), Number(date[2]), Number(date[3]));
  return DATE_TIME.test(value) ? new Date(value) : null;
}

/** The future instant a written snooze ends at, dates being local days; null when invalid. */
export function snoozeInstant(value: string, now: number): string | null {
  const until = parseSnooze(value, now);
  return until && until.getTime() > now ? until.toISOString() : null;
}

export function snoozeDateLabel(until: string) {
  return new Date(until).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}
