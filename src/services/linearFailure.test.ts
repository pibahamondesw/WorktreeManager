import { afterEach, expect, it, vi } from "vitest";
import { LinearService, validateLinearToken } from "./linear";
import { linearFailureOf } from "./linearFailure";

function answering(status: number, body: unknown, headers: Record<string, string> = {}) {
  const json = typeof body !== "string";
  vi.stubGlobal("fetch", () =>
    Promise.resolve(
      new Response(json ? JSON.stringify(body) : body, {
        status,
        headers: { "Content-Type": json ? "application/json" : "text/html", ...headers },
      })
    )
  );
}

function typed(type: string) {
  return { errors: [{ message: "No", extensions: { type } }] };
}

const linear = new LinearService("test-key");
const raw = () => linear.moveMarkedIssue("m:1", "Done");
const throughSdk = () => linear.updateIssueTitle("issue", "Title");

async function failureOf(request: () => Promise<unknown>) {
  return linearFailureOf(await request().catch((error: unknown) => error));
}

afterEach(() => vi.unstubAllGlobals());

it.each([
  [401, typed("authentication error"), "unauthenticated"],
  [400, typed("authentication error"), "unauthenticated"],
  [403, typed("forbidden"), "no_access"],
  [200, typed("internal error"), "transient"],
  [502, "<html>Bad gateway</html>", "transient"],
  [400, typed("invalid input"), "other"],
  [400, "<html>Bad request</html>", "other"],
])("tells the kind of a %s answer, raw or through the SDK", async (status, body, failure) => {
  answering(status, body);
  const expected = { service: "linear", failure };
  expect(await failureOf(raw)).toEqual(expected);
  expect(await failureOf(throughSdk)).toEqual(expected);
});

it("keeps how long Linear asks to wait", async () => {
  answering(429, typed("ratelimited"), { "Retry-After": "30" });
  const expected = { service: "linear", failure: "rate_limited", retryAfterMs: 30_000 };
  expect(await failureOf(raw)).toEqual(expected);
  expect(await failureOf(throughSdk)).toEqual(expected);
});

it.each([new TypeError("Load failed"), "offline"])(
  "tells a request that never reached Linear: %s",
  async (cause) => {
    vi.stubGlobal("fetch", () => Promise.reject(cause));
    const expected = { service: "linear", failure: "transient" };
    expect(await failureOf(raw)).toEqual(expected);
    expect(await failureOf(throughSdk)).toEqual(expected);
    await expect(raw()).rejects.toThrow("Linear could not be reached: ");
  }
);

it("leaves the app's own errors unclassified", () => {
  expect(linearFailureOf(new Error("Linear state Shipped not found"))).toBeUndefined();
});

it("says why a key could not be validated", async () => {
  answering(401, typed("authentication error"));
  expect(await validateLinearToken("key")).toMatchObject({
    valid: false,
    failure: "unauthenticated",
  });
  vi.stubGlobal("fetch", () => Promise.reject(new TypeError("Load failed")));
  expect(await validateLinearToken("key")).toMatchObject({ valid: false, failure: "transient" });
});
