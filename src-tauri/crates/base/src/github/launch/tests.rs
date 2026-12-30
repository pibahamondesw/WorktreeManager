use crate::test_support::write_executable;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::*;
use crate::profile_environment::{dump_launch, read_variables};

const GH: &str = "wtm-fake-gh";

/// A home whose profiles count how often they are sourced, put `~/bin` and, once it exists,
/// `~/later` on the `PATH`, export `GH_TOKEN` from `~/token`, and print noise on every channel.
struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("wtm-gh-launch-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("work dir")).unwrap();
        fs::write(root.join(".zlogin"), "echo login-noise\n").unwrap();
        fs::write(
            root.join(".zshrc"),
            "echo profile-noise\necho profile-error >&2\necho read >> \"$HOME/reads\"\nexport PATH=\"$HOME/bin:$PATH\"\n[ -d \"$HOME/later\" ] && export PATH=\"$HOME/later:$PATH\"\n[ -f \"$HOME/token\" ] && export GH_TOKEN=\"$(cat \"$HOME/token\")\"\n",
        )
        .unwrap();
        let home = Self(fs::canonicalize(root).unwrap());
        home.install_gh("bin");
        home
    }

    fn install_gh(&self, dir: &str) {
        fs::create_dir_all(self.0.join(dir)).unwrap();
        let gh = self.0.join(dir).join(GH);
        write_executable(&gh, "#!/bin/sh\necho call >> \"$HOME/calls\"\n[ \"$1\" = fail ] && { echo 'gh: Validation Failed (HTTP 422)' >&2; exit 1; }\n[ \"$GH_TOKEN\" = valid ] || { echo 'gh: Bad credentials (HTTP 401)' >&2; exit 1; }\nprintf '%s|%s' \"$PWD\" \"$FROM_CALLER\"\n");
    }

    fn sign_in(&self, token: &str) {
        fs::write(self.0.join("token"), token).unwrap();
    }

    fn environments(&self, recheck_after: Duration) -> ProfileEnvironments {
        let home = self.0.clone();
        ProfileEnvironments::new(
            Box::new(move || {
                let mut command = dump_launch().command();
                command.env("HOME", &home).env_remove("ZDOTDIR");
                read_variables(command, Duration::from_secs(30))
            }),
            recheck_after,
        )
    }

    fn count(&self, file: &str) -> usize {
        fs::read_to_string(self.0.join(file)).map_or(0, |lines| lines.lines().count())
    }

    fn work_dir(&self) -> PathBuf {
        self.0.join("work dir")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn call(environments: &ProfileEnvironments, launch: &LoginShell) -> Result<String, ServiceError> {
    run_gh_launch_in(environments, launch, |command| {
        let output = command
            .output()
            .map_err(|error| ServiceError::from_gh_run(&error))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ServiceError::from_gh_exit(output.status.code(), &stderr));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    })
}

fn gh(dir: &Path) -> LoginShell {
    LoginShell::program(GH, ["api"])
        .current_dir(dir)
        .env("FROM_CALLER", "kept")
}

#[test]
fn concurrent_calls_source_the_profiles_once_and_keep_their_directory_and_environment() {
    let home = Home::new("concurrent");
    home.sign_in("valid");
    let environments = home.environments(Duration::from_secs(3600));
    let expected = format!("{}|kept", home.work_dir().display());
    std::thread::scope(|scope| {
        let calls: Vec<_> = (0..6)
            .map(|_| scope.spawn(|| call(&environments, &gh(&home.work_dir()))))
            .collect();
        for result in calls {
            assert_eq!(result.join().unwrap().as_deref(), Ok(expected.as_str()));
        }
    });
    assert_eq!(home.count("reads"), 1);
}

#[test]
fn a_renewed_credential_is_read_again_and_the_call_retried_once() {
    let home = Home::new("renewed");
    home.sign_in("expired");
    let environments = home.environments(Duration::ZERO);
    let error = call(&environments, &gh(&home.work_dir())).unwrap_err();
    assert_eq!(error.failure, ServiceFailure::Unauthenticated);
    assert_eq!((home.count("reads"), home.count("calls")), (2, 2));

    home.sign_in("valid");
    assert!(call(&environments, &gh(&home.work_dir())).is_ok());
    assert_eq!((home.count("reads"), home.count("calls")), (3, 4));
}

#[test]
fn a_persistent_failure_does_not_source_the_profiles_on_every_call() {
    let home = Home::new("persistent");
    home.sign_in("expired");
    let environments = home.environments(Duration::from_secs(3600));
    for _ in 0..3 {
        assert!(call(&environments, &gh(&home.work_dir())).is_err());
    }
    assert_eq!((home.count("reads"), home.count("calls")), (1, 3));
}

#[test]
fn a_newly_installed_gh_is_found_by_reading_the_environment_again() {
    let home = Home::new("installed");
    home.sign_in("valid");
    let environments = home.environments(Duration::ZERO);
    let launch = LoginShell::program("wtm-later-gh", ["api"]);
    let error = call(&environments, &launch).unwrap_err();
    assert_eq!(error.failure, ServiceFailure::NotInstalled);

    home.install_gh("later");
    fs::rename(
        home.0.join("later").join(GH),
        home.0.join("later/wtm-later-gh"),
    )
    .unwrap();
    assert!(call(&environments, &launch).is_ok());
    assert_eq!(home.count("reads"), 3);
}

#[test]
fn other_failures_are_not_retried_so_writes_never_repeat() {
    let home = Home::new("write");
    home.sign_in("valid");
    let environments = home.environments(Duration::ZERO);
    let launch = LoginShell::program(GH, ["fail"]);
    let error = call(&environments, &launch).unwrap_err();
    assert_eq!(error.failure, ServiceFailure::Other);
    assert_eq!((home.count("reads"), home.count("calls")), (1, 1));
}

#[test]
fn a_launch_runs_in_the_environment_read_once_for_the_process() {
    let result = run_gh_launch(&LoginShell::program("/usr/bin/true", ["api"]), |command| {
        Ok(command.status().unwrap().success())
    });
    assert!(matches!(result, Ok(true)));
}
