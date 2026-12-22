import { expect, it } from "vitest";
import { snoozeInstant } from "./snooze";

const now = new Date(2030, 0, 30, 15).getTime();
const local = (...parts: [number, number, number, number?]) => new Date(...parts).toISOString();

it.each([
  ["tomorrow", local(2030, 0, 31)],
  ["next-week", local(2030, 1, 6)],
  ["2030-02-28", local(2030, 1, 28)],
  ["2030-01-31T09:00", local(2030, 0, 31, 9)],
  ["2030-02-10T09:00:00Z", "2030-02-10T09:00:00.000Z"],
])("reads %s", (value, until) => {
  expect(snoozeInstant(value, now)).toBe(until);
});

it.each(["2030-01-30", "2030-02-30", "2030-13-01", "2030-02-10T99:00", "2031", "soon", "toString"])(
  "rejects %s",
  (value) => {
    expect(snoozeInstant(value, now)).toBeNull();
  }
);
