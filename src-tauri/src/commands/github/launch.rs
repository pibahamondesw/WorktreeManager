//! Runs `gh` in the environment the profiles built, read once, instead of sourcing them in a
//! login shell on every call.

use std::process::Command;

use super::{GithubError, GithubFailure};
use crate::commands::login_shell::LoginShell;
use crate::commands::profile_environment::{profile_environments, ProfileEnvironments};

/// `run` starts the prepared command and reads its result. A `gh` that is missing or signed out
/// may only need a newer environment, so the environment is read again and the call retried once.
pub(crate) fn run_gh_launch<T>(
    launch: &LoginShell,
    run: impl Fn(&mut Command) -> Result<T, GithubError>,
) -> Result<T, GithubError> {
    run_gh_launch_in(profile_environments(), launch, run)
}

fn run_gh_launch_in<T>(
    environments: &ProfileEnvironments,
    launch: &LoginShell,
    run: impl Fn(&mut Command) -> Result<T, GithubError>,
) -> Result<T, GithubError> {
    let environment = environments.current();
    match run(&mut launch.command_in(&environment)) {
        Err(error) if newer_environment_may_fix(&error) => {
            match environments.reread_after_failure(&environment) {
                Some(newer) => run(&mut launch.command_in(&newer)),
                None => Err(error),
            }
        }
        result => result,
    }
}

/// Neither failure reaches GitHub with a valid session, so the failed call changed nothing a
/// retry could repeat.
fn newer_environment_may_fix(error: &GithubError) -> bool {
    matches!(
        error.failure,
        GithubFailure::NotInstalled | GithubFailure::Unauthenticated
    )
}

#[cfg(test)]
mod tests;
