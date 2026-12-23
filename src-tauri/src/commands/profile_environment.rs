//! The environment the user's profiles build, read once through the login shell and reused by
//! programs the app runs many times a minute, like `gh`. Sourcing the profiles is most of what a
//! launch costs. The values can hold secrets, so they live only in memory and are never logged.

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::github::run_process;
use super::login_shell::{LoginShell, RECHECK_AFTER};

const MARKER: &str = "WTM_PROFILE_ENVIRONMENT";

/// A profile that hangs, say waiting on a password manager, must not hold every `gh` call back.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Profiles and zsh's own login files may print, so the variables start after a marker.
#[cfg(unix)]
const DUMP: &str = r#"printf '\0%s\0' "$1"; env -0"#;

/// Git Bash converts POSIX paths only for the native programs it starts, so a native program
/// prints the variables `gh` would receive.
#[cfg(windows)]
const DUMP: &str = r#"printf '\0%s\0' "$1"
exec powershell.exe -NoProfile -NonInteractive -Command '[Console]::OutputEncoding = [Text.Encoding]::UTF8; Get-ChildItem env: | ForEach-Object { [Console]::Out.Write($_.Name + "=" + $_.Value + [char]0) }'"#;

/// Variables the shell sets about itself, not about the user.
const SHELL_OWN: [&str; 4] = ["PWD", "OLDPWD", "SHLVL", "_"];

pub(crate) type Variables = BTreeMap<String, String>;

pub(crate) struct ProfileEnvironment {
    variables: Option<Variables>,
    read_at: Instant,
}

impl ProfileEnvironment {
    /// `None` when the environment could not be read, so launches go through the login shell.
    pub fn variables(&self) -> Option<&Variables> {
        self.variables.as_ref()
    }
}

type Reader = Box<dyn Fn() -> Option<Variables> + Send + Sync>;

pub(crate) struct ProfileEnvironments {
    read: Reader,
    recheck_after: Duration,
    current: Mutex<Option<Arc<ProfileEnvironment>>>,
}

impl ProfileEnvironments {
    pub fn new(read: Reader, recheck_after: Duration) -> Self {
        Self {
            read,
            recheck_after,
            current: Mutex::new(None),
        }
    }

    /// Concurrent callers wait for a single read. One that failed is read again only after a while.
    pub fn current(&self) -> Arc<ProfileEnvironment> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        match current.as_ref() {
            Some(environment) if environment.variables.is_some() || !self.is_stale(environment) => {
                environment.clone()
            }
            _ => self.read_into(&mut current),
        }
    }

    /// A newer environment for a call that failed in `failed`, or `None` when `failed` was read
    /// too recently to read it again, so a persistent failure doesn't source the profiles on
    /// every call.
    pub fn reread_after_failure(
        &self,
        failed: &Arc<ProfileEnvironment>,
    ) -> Option<Arc<ProfileEnvironment>> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        match current.as_ref() {
            Some(newer) if !Arc::ptr_eq(newer, failed) => Some(newer.clone()),
            Some(_) if !self.is_stale(failed) => None,
            _ => Some(self.read_into(&mut current)),
        }
    }

    pub fn forget(&self) {
        *self.current.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn is_stale(&self, environment: &ProfileEnvironment) -> bool {
        environment.read_at.elapsed() >= self.recheck_after
    }

    fn read_into(&self, current: &mut Option<Arc<ProfileEnvironment>>) -> Arc<ProfileEnvironment> {
        let environment = Arc::new(ProfileEnvironment {
            variables: (self.read)(),
            read_at: Instant::now(),
        });
        *current = Some(environment.clone());
        environment
    }
}

pub(crate) fn profile_environments() -> &'static ProfileEnvironments {
    static ENVIRONMENTS: OnceLock<ProfileEnvironments> = OnceLock::new();
    ENVIRONMENTS.get_or_init(|| {
        ProfileEnvironments::new(
            Box::new(|| read_variables(dump_launch().command(), READ_TIMEOUT)),
            RECHECK_AFTER,
        )
    })
}

pub(crate) fn dump_launch() -> LoginShell {
    LoginShell::script(DUMP).args([MARKER])
}

pub(crate) fn read_variables(mut command: Command, timeout: Duration) -> Option<Variables> {
    let stdout = run_process(&mut command, &[], timeout, false).ok()?;
    parse_variables(&String::from_utf8_lossy(&stdout))
}

fn parse_variables(stdout: &str) -> Option<Variables> {
    let (_, entries) = stdout.split_once(&format!("\0{MARKER}\0"))?;
    let variables: Variables = entries
        .split('\0')
        .filter_map(|entry| entry.split_once('='))
        .filter(|(name, _)| !name.is_empty() && !SHELL_OWN.contains(name))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    variables.contains_key("PATH").then_some(variables)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn counting(
        reads: &'static AtomicUsize,
        variables: Option<Variables>,
        recheck_after: Duration,
    ) -> ProfileEnvironments {
        ProfileEnvironments::new(
            Box::new(move || {
                reads.fetch_add(1, Ordering::SeqCst);
                variables.clone()
            }),
            recheck_after,
        )
    }

    fn path_only() -> Option<Variables> {
        Some(Variables::from([("PATH".into(), "/bin".into())]))
    }

    #[test]
    fn variables_follow_the_marker_and_leave_out_the_shell_own() {
        let stdout = "noise\0=x\0\0WTM_PROFILE_ENVIRONMENT\0PATH=/bin:/usr/bin\0TOKEN=a=b\0multi=one\ntwo\0PWD=/\0SHLVL=1\0_=/usr/bin/env\0PATH=/override\0";
        let variables = parse_variables(stdout).unwrap();
        assert_eq!(
            variables,
            Variables::from([
                ("PATH".into(), "/override".into()),
                ("TOKEN".into(), "a=b".into()),
                ("multi".into(), "one\ntwo".into()),
            ])
        );
    }

    #[test]
    fn output_without_the_marker_or_a_path_is_unreadable() {
        assert_eq!(parse_variables("PATH=/bin\0"), None);
        assert_eq!(parse_variables("\0WTM_PROFILE_ENVIRONMENT\0HOME=/\0"), None);
    }

    #[test]
    fn a_failed_read_is_unreadable() {
        let timeout = Duration::from_secs(30);
        assert_eq!(read_variables(Command::new("false"), timeout), None);
        assert_eq!(
            read_variables(Command::new("/nonexistent/wtm-shell"), timeout),
            None
        );
    }

    #[test]
    fn a_hanging_read_gives_up_at_the_timeout() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 30"]);
        let started = Instant::now();
        assert_eq!(read_variables(command, Duration::from_millis(100)), None);
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn concurrent_callers_share_one_read() {
        static READS: AtomicUsize = AtomicUsize::new(0);
        let environments = counting(&READS, path_only(), Duration::from_secs(3600));
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| environments.current());
            }
        });
        assert_eq!(READS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_recent_environment_is_not_read_again_after_a_failure() {
        static READS: AtomicUsize = AtomicUsize::new(0);
        let environments = counting(&READS, path_only(), Duration::from_secs(3600));
        let failed = environments.current();
        assert!(environments.reread_after_failure(&failed).is_none());
        assert_eq!(READS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn concurrent_failures_reuse_the_environment_read_for_the_first() {
        static READS: AtomicUsize = AtomicUsize::new(0);
        let environments = counting(&READS, path_only(), Duration::ZERO);
        let failed = environments.current();
        let fresh = environments.reread_after_failure(&failed).unwrap();
        let again = environments.reread_after_failure(&failed).unwrap();
        assert!(Arc::ptr_eq(&fresh, &again));
        assert_eq!(READS.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_unreadable_environment_is_retried_only_after_a_while() {
        static READS: AtomicUsize = AtomicUsize::new(0);
        let environments = counting(&READS, None, Duration::from_secs(3600));
        assert!(environments.current().variables().is_none());
        environments.current();
        assert_eq!(READS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn forgetting_reads_the_environment_again() {
        static READS: AtomicUsize = AtomicUsize::new(0);
        let environments = counting(&READS, path_only(), Duration::from_secs(3600));
        let before = environments.current();
        environments.forget();
        assert!(environments.reread_after_failure(&before).is_some());
        assert_eq!(READS.load(Ordering::SeqCst), 2);
    }
}
