//! Why a `gh` call failed, read from its exit code and what it printed to stderr.

use std::fmt;

use crate::process::tail;
use crate::redact::redact;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GithubFailure {
    NotInstalled,
    Unauthenticated,
    NoAccess,
    RateLimited,
    /// The network, a timeout or GitHub's own servers: the same call may work later.
    Transient,
    Other,
}

/// What a shell exits with when it does not find the program.
const COMMAND_NOT_FOUND: i32 = 127;
/// What `gh` exits with when no account is signed in.
const GH_NOT_SIGNED_IN: i32 = 4;

/// In the order they are looked for: `gh auth status` reports an unreachable GitHub as an invalid
/// token, and GitHub answers rate limits with the status of a denied access.
const SIGNS: [(GithubFailure, &[&str]); 4] = [
    (
        GithubFailure::RateLimited,
        &[
            "rate limit",
            "http 429",
            "submitted too quickly",
            "abuse detection",
        ],
    ),
    (
        GithubFailure::Transient,
        &[
            "http 5",
            "status code: 5",
            "error connecting to",
            "get \"https://",
            "post \"https://",
            "patch \"https://",
            "stream error",
            "operation timed out",
            "broken pipe",
            "dial tcp",
            "could not resolve host",
            "no such host",
            "connection refused",
            "connection reset",
            "network is unreachable",
            "i/o timeout",
            "tls handshake timeout",
            "context deadline exceeded",
            "timeout trying to log in",
            "unexpected eof",
            "something went wrong while executing your query",
        ],
    ),
    (
        GithubFailure::Unauthenticated,
        &[
            "http 401",
            "bad credentials",
            "not logged in",
            "failed to log in",
        ],
    ),
    (
        GithubFailure::NoAccess,
        &[
            "http 403",
            "http 404",
            "could not resolve to a",
            "not accessible by",
            "saml enforcement",
            "must have push access",
            "does not have the correct permissions",
        ],
    ),
];

impl GithubFailure {
    fn of(exit_code: Option<i32>, stderr: &str) -> Self {
        match exit_code {
            Some(COMMAND_NOT_FOUND) => return Self::NotInstalled,
            Some(GH_NOT_SIGNED_IN) => return Self::Unauthenticated,
            _ => {}
        }
        let stderr = stderr.to_lowercase();
        SIGNS
            .iter()
            .find(|(_, signs)| signs.iter().any(|sign| stderr.contains(sign)))
            .map_or(Self::Other, |(failure, _)| *failure)
    }

    fn summary(self) -> &'static str {
        match self {
            Self::NotInstalled => "GitHub CLI (gh) is not installed or not on your PATH",
            Self::Unauthenticated => {
                "GitHub CLI is not signed in. Run gh auth login --hostname github.com"
            }
            Self::NoAccess => "GitHub could not find it or your account has no access to it",
            Self::RateLimited => "GitHub's rate limit was reached. Try again later",
            Self::Transient => "GitHub could not be reached or is failing. Try again later",
            Self::Other => "GitHub command failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubError {
    pub failure: GithubFailure,
    message: String,
}

impl GithubError {
    pub fn from_exit(exit_code: Option<i32>, stderr: &str) -> Self {
        let failure = GithubFailure::of(exit_code, stderr);
        let detail = redact(stderr.trim());
        let detail = tail(detail.strip_prefix("gh: ").unwrap_or(&detail));
        let message = match failure {
            GithubFailure::NotInstalled => failure.summary().to_string(),
            _ if detail.is_empty() => failure.summary().to_string(),
            _ => format!("{}: {detail}", failure.summary()),
        };
        Self { failure, message }
    }

    /// A `gh` that gave no exit code. Started without a shell, it fails to start, rather than
    /// exiting 127, when it is missing.
    pub fn from_run(error: &std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => Self::from_exit(Some(COMMAND_NOT_FOUND), ""),
            std::io::ErrorKind::TimedOut => Self::timed_out(),
            _ => error.to_string().into(),
        }
    }

    pub fn timed_out() -> Self {
        Self {
            failure: GithubFailure::Transient,
            message: "GitHub command timed out".into(),
        }
    }

    /// A failure that may be GitHub's own, told by something other than `gh`, such as `git`.
    pub fn transient(message: String) -> Self {
        Self {
            failure: GithubFailure::Transient,
            message,
        }
    }

    /// Names the command that failed ahead of the cause.
    pub fn during(self, command: &str) -> Self {
        Self {
            message: format!("{command}: {}", self.message),
            ..self
        }
    }
}

impl fmt::Display for GithubError {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// A failure that did not come from `gh`, such as an answer the app cannot read.
impl From<String> for GithubError {
    fn from(message: String) -> Self {
        Self {
            failure: GithubFailure::Other,
            message,
        }
    }
}

impl From<&str> for GithubError {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl From<GithubError> for String {
    fn from(error: GithubError) -> Self {
        error.message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(stderr: &str) -> GithubFailure {
        GithubError::from_exit(Some(1), stderr).failure
    }

    #[test]
    fn a_gh_that_cannot_start_is_missing_only_when_not_found() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(
            GithubError::from_run(&missing).failure,
            GithubFailure::NotInstalled
        );
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(GithubError::from_run(&denied).failure, GithubFailure::Other);
    }

    #[test]
    fn a_missing_gh_is_not_installed() {
        let error = GithubError::from_exit(Some(127), "zsh:1: command not found: gh");
        assert_eq!(error.failure, GithubFailure::NotInstalled);
        assert_eq!(
            error.to_string(),
            "GitHub CLI (gh) is not installed or not on your PATH"
        );
    }

    #[test]
    fn missing_and_rejected_sessions_are_unauthenticated() {
        assert_eq!(
            GithubError::from_exit(Some(4), "").to_string(),
            "GitHub CLI is not signed in. Run gh auth login --hostname github.com"
        );
        for stderr in [
            "gh: Bad credentials (HTTP 401)",
            "You are not logged into any GitHub hosts. To log in, run: gh auth login",
            "github.com\n  X Failed to log in to github.com using token (GH_TOKEN)\n  - Error: non-200 OK status code: 401 Unauthorized",
        ] {
            assert_eq!(failure(stderr), GithubFailure::Unauthenticated, "{stderr}");
        }
    }

    #[test]
    fn missing_or_forbidden_resources_are_no_access() {
        for stderr in [
            "gh: Could not resolve to a Repository with the name 'org/repo'.",
            "gh: Not Found (HTTP 404)",
            "gh: Resource not accessible by integration (HTTP 403)",
            "GraphQL: Resource protected by organization SAML enforcement.",
        ] {
            assert_eq!(failure(stderr), GithubFailure::NoAccess, "{stderr}");
        }
    }

    #[test]
    fn primary_and_secondary_limits_are_rate_limited() {
        for stderr in [
            "gh: API rate limit exceeded for user ID 1. (HTTP 403)",
            "gh: You have exceeded a secondary rate limit. (HTTP 403)",
            "GraphQL: was submitted too quickly (createPullRequest)",
        ] {
            assert_eq!(failure(stderr), GithubFailure::RateLimited, "{stderr}");
        }
    }

    #[test]
    fn network_and_server_failures_are_transient() {
        for stderr in [
            "gh: HTTP 503",
            "gh: Bad Gateway (HTTP 502)",
            "error connecting to api.github.com\ncheck your internet connection",
            "Post \"https://api.github.com/graphql\": dial tcp: lookup api.github.com: no such host",
            "Post \"https://api.github.com/graphql\": EOF",
            "github.com\n  X Failed to log in to github.com account ada (keyring)\n  - Error: Get \"https://api.github.com/\": EOF",
            "github.com\n  X Failed to log in to github.com account ada (keyring)\n  - The token in keyring is invalid.\n  - Error: Get \"https://api.github.com/\": dial tcp 127.0.0.1:1: connect: connection refused",
        ] {
            assert_eq!(failure(stderr), GithubFailure::Transient, "{stderr}");
        }
        assert_eq!(GithubError::timed_out().failure, GithubFailure::Transient);
    }

    #[test]
    fn unknown_failures_keep_what_gh_said_after_the_command() {
        let error =
            GithubError::from_exit(Some(1), "gh: No commits between main and fix-timeout\n")
                .during("gh pr create");
        assert_eq!(error.failure, GithubFailure::Other);
        assert_eq!(
            String::from(error),
            "gh pr create: GitHub command failed: No commits between main and fix-timeout"
        );
    }

    #[test]
    fn a_repository_outside_github_is_not_a_missing_session() {
        let stderr = "none of the git remotes configured for this repository point to a known GitHub host. To tell gh about a new GitHub host, please use `gh auth login`";
        assert_eq!(failure(stderr), GithubFailure::Other);
    }

    #[test]
    fn credentials_gh_prints_never_reach_the_message() {
        let error = GithubError::from_exit(Some(1), "gh: token ghp_secret123 (HTTP 401)");
        assert_eq!(
            error.to_string(),
            "GitHub CLI is not signed in. Run gh auth login --hostname github.com: token <redacted> (HTTP 401)"
        );
    }
}
