use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::process::output_within;
use crate::service::ServiceError;

mod checks;
mod error;
mod launch;

pub use checks::{current_checks, Check, CheckContext, CheckState, CHECK_CONTEXT_FIELDS};
pub use launch::run_gh_launch;

pub fn repo_alias(index: usize) -> String {
    format!("repo{index}")
}

fn has_partial_data(output: &[u8]) -> bool {
    serde_json::from_slice::<Value>(output).is_ok_and(|value| {
        value["data"]["repository"].is_object() || value["data"].get(repo_alias(0)).is_some()
    })
}

pub fn run_process(
    command: &mut Command,
    input: &[u8],
    timeout: Duration,
    allow_partial: bool,
) -> Result<Vec<u8>, ServiceError> {
    let output = output_within(command, input, timeout)
        .map_err(|error| ServiceError::from_gh_run(&error))?;
    if output.status.success() || (allow_partial && has_partial_data(&output.stdout)) {
        return Ok(output.stdout);
    }
    Err(ServiceError::from_gh_exit(
        output.status.code(),
        &String::from_utf8_lossy(&output.stderr),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::ServiceFailure;

    #[test]
    fn a_batch_of_only_inaccessible_repositories_is_an_answer() {
        assert!(has_partial_data(br#"{"data":{"repo0":null}}"#));
        assert!(!has_partial_data(br#"{"data":{"repository":null}}"#));
        assert!(!has_partial_data(b"bad"));
    }

    #[test]
    fn process_times_out_and_reports_failures() {
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "sleep 10"]);
        assert_eq!(
            run_process(&mut slow, &[], Duration::from_millis(30), false).unwrap_err(),
            ServiceError::gh_timed_out()
        );
        let mut failed = Command::new("/bin/sh");
        failed.args(["-c", "echo 'gh: HTTP 502' >&2; exit 1"]);
        let error = run_process(&mut failed, &[], Duration::from_secs(5), false).unwrap_err();
        assert_eq!(error.failure, ServiceFailure::Transient);
    }
    #[test]
    fn process_preserves_graphql_data_on_nonzero_exit_and_passes_stdin() {
        let payload = br#"{"data":{"repository":{"pr1":null}},"errors":[{"message":"missing"}]}"#;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "cat; exit 1"]);
        assert_eq!(
            run_process(&mut command, payload, Duration::from_secs(5), true).unwrap(),
            payload
        );
    }
}
