use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::process::OwnedProcess;

mod error;
mod launch;

pub use error::{GithubError, GithubFailure};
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
) -> Result<Vec<u8>, GithubError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process =
        OwnedProcess::try_spawn(command).map_err(|error| GithubError::from_spawn(&error))?;
    let stdout = read_all(process.child_mut().stdout.take().unwrap());
    let stderr = read_all(process.child_mut().stderr.take().unwrap());
    let mut stdin = process.child_mut().stdin.take().unwrap();
    let payload = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&payload));
    let deadline = Instant::now() + timeout;
    let exit = loop {
        match process.poll()? {
            Some(code) => break Ok(code),
            None if Instant::now() >= deadline => break Err(GithubError::timed_out()),
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    process.terminate();
    let _ = writer.join();
    let output = stdout
        .join()
        .map_err(|_| "Could not read GitHub response")?
        .map_err(|_| "Could not read GitHub response")?;
    let printed = stderr.join().ok().and_then(Result::ok).unwrap_or_default();
    match exit? {
        Some(0) => Ok(output),
        _ if allow_partial && has_partial_data(&output) => Ok(output),
        code => Err(GithubError::from_exit(
            code,
            &String::from_utf8_lossy(&printed),
        )),
    }
}

fn read_all(mut stream: impl Read + Send + 'static) -> JoinHandle<std::io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).map(|_| bytes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
            GithubError::timed_out()
        );
        let mut failed = Command::new("/bin/sh");
        failed.args(["-c", "echo 'gh: HTTP 502' >&2; exit 1"]);
        let error = run_process(&mut failed, &[], Duration::from_secs(5), false).unwrap_err();
        assert_eq!(error.failure, GithubFailure::Transient);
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
