//! Why a `gh` call failed, read from its exit code and what it printed to stderr.

use crate::process::tail;
use crate::redact::redact;
use crate::service::{Service, ServiceError, ServiceFailure};

/// What a shell exits with when it does not find the program.
const COMMAND_NOT_FOUND: i32 = 127;
/// What `gh` exits with when no account is signed in.
const GH_NOT_SIGNED_IN: i32 = 4;

/// In the order they are looked for: `gh auth status` reports an unreachable GitHub as an invalid
/// token, and GitHub answers rate limits with the status of a denied access.
const SIGNS: [(ServiceFailure, &[&str]); 4] = [
    (
        ServiceFailure::RateLimited,
        &[
            "rate limit",
            "http 429",
            "submitted too quickly",
            "abuse detection",
        ],
    ),
    (
        ServiceFailure::Transient,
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
        ServiceFailure::Unauthenticated,
        &[
            "http 401",
            "bad credentials",
            "not logged in",
            "failed to log in",
        ],
    ),
    (
        ServiceFailure::NoAccess,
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

fn failure_of(exit_code: Option<i32>, stderr: &str) -> ServiceFailure {
    match exit_code {
        Some(COMMAND_NOT_FOUND) => return ServiceFailure::NotInstalled,
        Some(GH_NOT_SIGNED_IN) => return ServiceFailure::Unauthenticated,
        _ => {}
    }
    let stderr = stderr.to_lowercase();
    SIGNS
        .iter()
        .find(|(_, signs)| signs.iter().any(|sign| stderr.contains(sign)))
        .map_or(ServiceFailure::Other, |(failure, _)| *failure)
}

fn summary(failure: ServiceFailure) -> &'static str {
    match failure {
        ServiceFailure::NotInstalled => "GitHub CLI (gh) is not installed or not on your PATH",
        ServiceFailure::Unauthenticated => {
            "GitHub CLI is not signed in. Run gh auth login --hostname github.com"
        }
        ServiceFailure::NoAccess => "GitHub could not find it or your account has no access to it",
        ServiceFailure::RateLimited => "GitHub's rate limit was reached. Try again later",
        ServiceFailure::Transient => "GitHub could not be reached or is failing. Try again later",
        ServiceFailure::Other => "GitHub command failed",
    }
}

impl ServiceError {
    pub fn from_gh_exit(exit_code: Option<i32>, stderr: &str) -> Self {
        let failure = failure_of(exit_code, stderr);
        let detail = redact(stderr.trim());
        let detail = tail(detail.strip_prefix("gh: ").unwrap_or(&detail));
        let message = match failure {
            ServiceFailure::NotInstalled => summary(failure).to_string(),
            _ if detail.is_empty() => summary(failure).to_string(),
            _ => format!("{}: {detail}", summary(failure)),
        };
        Self::new(Service::Github, failure, message)
    }

    /// A `gh` that gave no exit code. Started without a shell, it fails to start, rather than
    /// exiting 127, when it is missing.
    pub fn from_gh_run(error: &std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => Self::from_gh_exit(Some(COMMAND_NOT_FOUND), ""),
            std::io::ErrorKind::TimedOut => Self::gh_timed_out(),
            _ => Self::new(Service::Github, ServiceFailure::Other, error.to_string()),
        }
    }

    pub fn gh_timed_out() -> Self {
        Self::unreachable(Service::Github, "GitHub command timed out".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(stderr: &str) -> ServiceFailure {
        ServiceError::from_gh_exit(Some(1), stderr).failure
    }

    #[test]
    fn a_gh_that_cannot_start_is_missing_only_when_not_found() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(
            ServiceError::from_gh_run(&missing).failure,
            ServiceFailure::NotInstalled
        );
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            ServiceError::from_gh_run(&denied).failure,
            ServiceFailure::Other
        );
    }

    #[test]
    fn a_missing_gh_is_not_installed() {
        let error = ServiceError::from_gh_exit(Some(127), "zsh:1: command not found: gh");
        assert_eq!(error.failure, ServiceFailure::NotInstalled);
        assert_eq!(
            error.to_string(),
            "GitHub CLI (gh) is not installed or not on your PATH"
        );
    }

    #[test]
    fn missing_and_rejected_sessions_are_unauthenticated() {
        assert_eq!(
            ServiceError::from_gh_exit(Some(4), "").to_string(),
            "GitHub CLI is not signed in. Run gh auth login --hostname github.com"
        );
        for stderr in [
            "gh: Bad credentials (HTTP 401)",
            "You are not logged into any GitHub hosts. To log in, run: gh auth login",
            "github.com\n  X Failed to log in to github.com using token (GH_TOKEN)\n  - Error: non-200 OK status code: 401 Unauthorized",
        ] {
            assert_eq!(failure(stderr), ServiceFailure::Unauthenticated, "{stderr}");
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
            assert_eq!(failure(stderr), ServiceFailure::NoAccess, "{stderr}");
        }
    }

    #[test]
    fn primary_and_secondary_limits_are_rate_limited() {
        for stderr in [
            "gh: API rate limit exceeded for user ID 1. (HTTP 403)",
            "gh: You have exceeded a secondary rate limit. (HTTP 403)",
            "GraphQL: was submitted too quickly (createPullRequest)",
        ] {
            assert_eq!(failure(stderr), ServiceFailure::RateLimited, "{stderr}");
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
            assert_eq!(failure(stderr), ServiceFailure::Transient, "{stderr}");
        }
        assert_eq!(
            ServiceError::gh_timed_out().failure,
            ServiceFailure::Transient
        );
    }

    #[test]
    fn unknown_failures_keep_what_gh_said_after_the_command() {
        let error =
            ServiceError::from_gh_exit(Some(1), "gh: No commits between main and fix-timeout\n")
                .during("gh pr create");
        assert_eq!(error.failure, ServiceFailure::Other);
        assert_eq!(
            String::from(error),
            "gh pr create: GitHub command failed: No commits between main and fix-timeout"
        );
    }

    #[test]
    fn a_repository_outside_github_is_not_a_missing_session() {
        let stderr = "none of the git remotes configured for this repository point to a known GitHub host. To tell gh about a new GitHub host, please use `gh auth login`";
        assert_eq!(failure(stderr), ServiceFailure::Other);
    }

    #[test]
    fn credentials_gh_prints_never_reach_the_message() {
        let error = ServiceError::from_gh_exit(Some(1), "gh: token ghp_secret123 (HTTP 401)");
        assert_eq!(
            error.to_string(),
            "GitHub CLI is not signed in. Run gh auth login --hostname github.com: token <redacted> (HTTP 401)"
        );
    }
}
