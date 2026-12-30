import {
  LinearError,
  LinearErrorType,
  LinearGraphQLClient,
  RatelimitedLinearError,
} from "@linear/sdk";

/** The classes of `ServiceFailure` in the Rust base crate a Linear request can end in. */
export type LinearFailure =
  | "unauthenticated"
  | "no_access"
  | "rate_limited"
  | "transient"
  | "other";

interface LinearFailureDetails {
  service: "linear";
  failure: LinearFailure;
  retryAfterMs?: number;
}

/** No usable answer came back: the network, a timeout or a body cut short. */
export class UnreachableError extends Error {}

function unreachable(error: unknown): UnreachableError {
  if (error instanceof UnreachableError) return error;
  const cause = error instanceof Error ? error.message : String(error);
  return new UnreachableError(`Linear could not be reached: ${cause}`);
}

/** The SDK's errors carry Linear's response; anything else failed on the way. */
function carriesResponse(error: unknown): boolean {
  return error instanceof LinearError || (error instanceof Error && "response" in error);
}

export class ReachableLinearClient extends LinearGraphQLClient {
  override rawRequest: LinearGraphQLClient["rawRequest"] = (...request) =>
    reaching(super.rawRequest(...request));

  override request: LinearGraphQLClient["request"] = (...request) =>
    reaching(super.request(...request));
}

function reaching<T>(answer: Promise<T>): Promise<T> {
  return answer.catch((error: unknown) => {
    throw carriesResponse(error) ? error : unreachable(error);
  });
}

const FAILURES: Partial<Record<LinearErrorType, LinearFailure>> = {
  [LinearErrorType.Ratelimited]: "rate_limited",
  [LinearErrorType.Forbidden]: "no_access",
  [LinearErrorType.FeatureNotAccessible]: "no_access",
  [LinearErrorType.NetworkError]: "transient",
  [LinearErrorType.InternalError]: "transient",
  [LinearErrorType.LockTimeout]: "transient",
};

function failureOf(error: LinearError): LinearFailure {
  const status = error.status ?? 0;
  if (error.raw instanceof UnreachableError || status >= 500) return "transient";
  if (status === 401 || error.errors?.[0]?.type === LinearErrorType.AuthenticationError)
    return "unauthenticated";
  return (error.type && FAILURES[error.type]) || "other";
}

/** What kind of failure Linear's answer, or its absence, is; undefined when it is not Linear's. */
export function linearFailureOf(error: unknown): LinearFailureDetails | undefined {
  if (error instanceof UnreachableError) return { service: "linear", failure: "transient" };
  if (!(error instanceof LinearError)) return undefined;
  const failure = failureOf(error);
  const retryAfter = error instanceof RatelimitedLinearError ? error.retryAfter : undefined;
  return {
    service: "linear",
    failure,
    ...(retryAfter !== undefined ? { retryAfterMs: retryAfter * 1000 } : {}),
  };
}

/** Whether Linear cannot be used for now, whatever was asked of it. */
export function isLinearOut(error: unknown): boolean {
  const failure = linearFailureOf(error)?.failure;
  return failure === "transient" || failure === "rate_limited" || failure === "unauthenticated";
}
