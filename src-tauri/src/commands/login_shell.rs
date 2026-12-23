//! The one way WorktreeManager starts a process through the user's login shell: agent chats and
//! terminals, CLI probes, dependency installs and repository scripts. GUI launches inherit a
//! minimal environment, so every launch sources the user's profiles first. Callers only say what
//! runs, where and with which environment; dynamic values reach the shell as positional
//! arguments, never as script text, so nothing needs quoting.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::git::GIT_ENV_SCRUB;
use super::profile_environment::ProfileEnvironment;

/// How long a missing program or a profile environment that let a call fail is trusted before
/// it is looked up again. The Doctor refresh looks again right away.
pub(crate) const RECHECK_AFTER: Duration = Duration::from_secs(120);

#[cfg(unix)]
const SCRIPT_NAME: &str = "zsh";
#[cfg(windows)]
const SCRIPT_NAME: &str = "bash";

/// Bash-oriented profiles sourced under zsh routinely write noise (e.g. a stale `. <cargo/env>`
/// line), so their stderr is always discarded.
#[cfg(unix)]
const PROFILES: &str = r#"export PATH="$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
{ [ -f "$HOME/.zprofile" ] && source "$HOME/.zprofile"; [ -f "$HOME/.zshrc" ] && source "$HOME/.zshrc"; [ -f "$HOME/.profile" ] && source "$HOME/.profile"; [ -f "$HOME/.bash_profile" ] && source "$HOME/.bash_profile"; }"#;

/// Git Bash already reads `~/.bash_profile` (and through it usually `~/.bashrc`) as a login
/// shell; `~/.local/bin` is where several CLIs install themselves on Windows too.
#[cfg(windows)]
const PROFILES: &str = r#"export PATH="$HOME/.local/bin:$PATH"
{ [ -f "$HOME/.profile" ] && source "$HOME/.profile"; }"#;

/// The shell every launch goes through: zsh on macOS and Linux, Git Bash on Windows.
#[cfg(unix)]
fn shell() -> String {
    "/bin/zsh".to_string()
}

/// Git for Windows ships the bash that runs the app's POSIX scripts. `WTM_BASH` overrides the
/// lookup; otherwise `bin/bash.exe` next to the `git` on `PATH`, then the default install.
#[cfg(windows)]
fn shell() -> String {
    use std::sync::OnceLock;
    static SHELL: OnceLock<String> = OnceLock::new();
    SHELL
        .get_or_init(|| {
            if let Some(path) = std::env::var_os("WTM_BASH").filter(|path| !path.is_empty()) {
                return path.to_string_lossy().into_owned();
            }
            let beside_git = std::env::var_os("PATH").and_then(|path| {
                std::env::split_paths(&path)
                    .filter(|dir| dir.join("git.exe").is_file())
                    .filter_map(|dir| dir.parent().map(|root| root.join("bin").join("bash.exe")))
                    .find(|bash| bash.is_file())
            });
            beside_git
                .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"))
                .to_string_lossy()
                .into_owned()
        })
        .clone()
}

/// Where an interactive terminal starts when the launch names no directory.
fn default_terminal_dir() -> String {
    #[cfg(unix)]
    {
        "/".to_string()
    }
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE").unwrap_or_else(|_| r"C:\".to_string())
    }
}

/// Tests never source the profiles of the machine they run on, which are slow and change results.
pub(crate) fn test_home() -> [Option<(&'static str, &'static str)>; 2] {
    ["HOME", "ZDOTDIR"].map(|variable| cfg!(test).then_some((variable, "/nonexistent")))
}

/// The profiles the launcher sources run in the script's own scope, where they may reset its
/// positional arguments or change directory.
const SAVE_LAUNCH_STATE: &str = r#"wtm_launch_arguments=("$@") wtm_launch_dir=$PWD"#;
const RESTORE_LAUNCH_STATE: &str = r#"[ "$PWD" = "$wtm_launch_dir" ] || cd -- "$wtm_launch_dir"
set -- "${wtm_launch_arguments[@]}"; unset wtm_launch_arguments wtm_launch_dir"#;

const RUN_PROGRAM: &str = r#"exec "$@""#;

pub(crate) const SHIM_DIR_ENV: &str = "WTM_SHIM_DIR";
const PREFER_SHIMS: &str = r#"[ -z "$WTM_SHIM_DIR" ] || ! command -v doppler >/dev/null 2>&1 || PATH="$WTM_SHIM_DIR:$PATH""#;

/// A launch for the embedded PTY.
pub struct LaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub cwd: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoginShell {
    script: String,
    arguments: Vec<String>,
    cwd: Option<PathBuf>,
    env: Vec<(String, String)>,
}

#[derive(Clone, Copy)]
enum ProfileOutput {
    Hidden,
    Shown,
}

impl LoginShell {
    /// Runs `program` with `args` exactly as given.
    pub fn program<I, S>(program: &str, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::script(RUN_PROGRAM).args([program]).args(args)
    }

    /// Runs a script written by the app. Dynamic values go through `args` and are read as `"$1"`,
    /// `"$2"`, … or `"$@"`.
    pub fn script(script: &str) -> Self {
        Self {
            script: script.to_string(),
            arguments: Vec::new(),
            cwd: None,
            env: Vec::new(),
        }
    }

    /// Runs a repository setup or teardown script verbatim, stopping at its first failing line.
    /// The script is authored by the user or a repository they approved; task context reaches it
    /// only through environment variables. When `doppler` resolves after the profiles,
    /// `WTM_SHIM_DIR` goes first on the `PATH` they set.
    pub fn repo_script(script: &str) -> Self {
        Self::script(&format!("{PREFER_SHIMS}\nset -e\n{script}"))
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.arguments
            .extend(args.into_iter().map(|arg| arg.as_ref().to_string()));
        self
    }

    pub fn current_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.cwd = Some(dir.as_ref().to_path_buf());
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn envs(mut self, vars: impl IntoIterator<Item = (String, String)>) -> Self {
        self.env.extend(vars);
        self
    }

    /// A process whose output the app reads. Output of the profiles the launcher sources is
    /// discarded so it never mixes with the program's (zsh's own login files still print), and
    /// Git variables inherited by the app never redirect it to another repository.
    pub fn command(&self) -> Command {
        let mut command = Command::new(shell());
        crate::platform::hide_console(&mut command)
            .arg("-lc")
            .arg(self.shell_script(ProfileOutput::Hidden))
            .arg(SCRIPT_NAME)
            .args(&self.arguments)
            .envs(crate::platform::fresh_path().map(|path| ("PATH", path)))
            .envs(test_home().into_iter().flatten())
            .envs(self.env.iter().map(|(key, value)| (key, value)));
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
            // Git Bash derives a POSIX `PWD` from the working directory itself.
            #[cfg(unix)]
            command.env("PWD", cwd);
        }
        for variable in GIT_ENV_SCRUB {
            command.env_remove(variable);
        }
        command
    }

    /// The same captured launch of a [`Self::program`], run without the shell in an environment
    /// the profiles already built. Scripts, and an environment that could not be read, still go
    /// through the login shell.
    pub fn command_in(&self, environment: &ProfileEnvironment) -> Command {
        let (Some(variables), Some((program, args)), true) = (
            environment.variables(),
            self.arguments.split_first(),
            self.script == RUN_PROGRAM,
        ) else {
            return self.command();
        };
        let mut command = Command::new(program);
        crate::platform::hide_console(&mut command)
            .args(args)
            .env_clear()
            .envs(variables)
            .envs(self.env.iter().map(|(key, value)| (key, value)));
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
            #[cfg(unix)]
            command.env("PWD", cwd);
        }
        command
    }

    pub fn output(&self) -> io::Result<Output> {
        self.command().output()
    }

    /// A launch for an interactive terminal, where profile output stays visible as in any shell.
    pub fn terminal(self) -> LaunchSpec {
        let mut args = vec![
            "-lc".to_string(),
            self.shell_script(ProfileOutput::Shown),
            SCRIPT_NAME.to_string(),
        ];
        args.extend(self.arguments);
        let env = crate::platform::fresh_path()
            .map(|path| ("PATH".to_string(), path.to_string_lossy().into_owned()))
            .into_iter()
            .chain(self.env)
            .collect();
        LaunchSpec {
            program: shell(),
            args,
            env,
            env_remove: GIT_ENV_SCRUB.iter().map(|name| name.to_string()).collect(),
            cwd: self.cwd.map_or_else(default_terminal_dir, |dir| {
                dir.to_string_lossy().into_owned()
            }),
        }
    }

    fn shell_script(&self, profile_output: ProfileOutput) -> String {
        let redirect = match profile_output {
            ProfileOutput::Hidden => ">/dev/null 2>&1",
            ProfileOutput::Shown => "2>/dev/null",
        };
        format!(
            "{SAVE_LAUNCH_STATE}\n{PROFILES} {redirect}\n{RESTORE_LAUNCH_STATE}\n{}",
            self.script
        )
    }
}

#[derive(Clone, Copy)]
enum Availability {
    Found,
    MissingSince(Instant),
}

static AVAILABILITY: Mutex<BTreeMap<String, Availability>> = Mutex::new(BTreeMap::new());

/// True when `program` resolves after the profiles. An absolute path doesn't depend on them, so it
/// is checked directly. A found program is remembered for the rest of the process and a missing
/// one for [`RECHECK_AFTER`], so launches don't source the profiles once more just to check. The
/// Doctor refresh replaces what is remembered.
pub fn cli_available(program: &str) -> bool {
    cli_available_with(program, |program| {
        availability_probe(program)
            .output()
            .is_ok_and(|output| output.status.success())
    })
}

fn cli_available_with(program: &str, probe: impl Fn(&str) -> bool) -> bool {
    let absolute = Path::new(program).is_absolute();
    match remembered(program) {
        Some(Availability::Found) => return true,
        Some(Availability::MissingSince(since)) if !absolute && since.elapsed() < RECHECK_AFTER => {
            return false
        }
        _ => {}
    }
    let found = if absolute {
        is_executable_file(Path::new(program))
    } else {
        probe(program)
    };
    remember_availability(program, found);
    found
}

fn remembered(program: &str) -> Option<Availability> {
    AVAILABILITY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(program)
        .copied()
}

pub(crate) fn remember_availability(program: &str, found: bool) {
    let availability = if found {
        Availability::Found
    } else {
        Availability::MissingSince(Instant::now())
    };
    AVAILABILITY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(program.to_string(), availability);
}

fn is_executable_file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| crate::platform::is_executable(&metadata))
}

fn availability_probe(program: &str) -> LoginShell {
    LoginShell::script(r#"command -v "$1""#).args([program])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("wtm-login-shell-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("bin")).unwrap();
            fs::create_dir_all(root.join("work dir")).unwrap();
            fs::write(
                root.join(".zshrc"),
                "echo profile-noise\necho profile-error >&2\nset -- clobbered\ncd /\nexport PATH=\"$HOME/bin:$PATH\"\n",
            )
            .unwrap();
            executable(
                &root.join("bin/wtm-print-args"),
                "#!/bin/sh\nfor arg in \"$@\"; do printf '[%s]\\n' \"$arg\"; done\npwd -P\n",
            );
            Self(fs::canonicalize(root).unwrap())
        }

        fn work_dir(&self) -> PathBuf {
            self.0.join("work dir")
        }

        fn run(&self, launch: &LoginShell) -> Output {
            launch
                .command()
                .env("HOME", &self.0)
                .env_remove("ZDOTDIR")
                .output()
                .unwrap()
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn executable(path: &Path, contents: &str) {
        fs::write(path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn stdout(output: &Output) -> String {
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    #[test]
    fn programs_resolve_through_profiles_and_receive_arguments_verbatim() {
        let home = Home::new("program");
        let hostile = ["it's", "$(touch pwned)", "a b", "; exit 3", "`id`"];
        let output =
            home.run(&LoginShell::program("wtm-print-args", hostile).current_dir(home.work_dir()));
        assert!(output.status.success());
        assert_eq!(
            stdout(&output),
            format!(
                "[it's]\n[$(touch pwned)]\n[a b]\n[; exit 3]\n[`id`]\n{}\n",
                home.work_dir().display()
            )
        );
        assert!(!home.work_dir().join("pwned").exists());
        assert!(String::from_utf8_lossy(&output.stderr).is_empty());
    }

    #[test]
    fn scripts_read_dynamic_values_as_positional_arguments() {
        let home = Home::new("script");
        let output = home.run(
            &LoginShell::script(r#"printf '%s|%s|%s' "$#" "$1" "$FROM_ENV""#)
                .args(["a'b $(c)"])
                .env("FROM_ENV", "set"),
        );
        assert_eq!(stdout(&output), "1|a'b $(c)|set");
    }

    #[test]
    fn captured_launches_keep_the_working_directory_as_given() {
        let home = Home::new("logical-cwd");
        let link = home.0.join("linked work dir");
        std::os::unix::fs::symlink(home.work_dir(), &link).unwrap();
        let output = home.run(&LoginShell::script(r#"printf %s "$PWD""#).current_dir(&link));
        assert_eq!(stdout(&output), link.to_string_lossy());
    }

    #[test]
    fn captured_launches_scrub_inherited_git_environment() {
        let command = LoginShell::program("git", ["status"]).command();
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        for variable in GIT_ENV_SCRUB {
            assert!(removed.contains(&variable.to_string()), "{variable}");
        }
    }

    #[test]
    fn repo_scripts_stop_at_the_first_failing_line() {
        let home = Home::new("repo-script");
        let output = home.run(&LoginShell::repo_script("echo one\nfalse\necho never"));
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(stdout(&output), "one\n");
    }

    #[test]
    fn repo_scripts_prefer_the_shim_dir_over_profile_paths() {
        let home = Home::new("repo-script-shims");
        let shims = home.0.join("shims");
        fs::create_dir_all(&shims).unwrap();
        executable(&shims.join("doppler"), "#!/bin/sh\necho shim\n");
        fs::write(
            home.0.join(".zshrc"),
            "export PATH=\"$HOME/bin:/usr/bin:/bin\"\n",
        )
        .unwrap();
        let script = LoginShell::repo_script("doppler 2>/dev/null || echo absent")
            .env(SHIM_DIR_ENV, shims.to_string_lossy());
        assert_eq!(stdout(&home.run(&script)), "absent\n");

        executable(&home.0.join("bin/doppler"), "#!/bin/sh\necho real\n");
        let script = LoginShell::repo_script("doppler");
        assert_eq!(stdout(&home.run(&script)), "real\n");
        let output = home.run(&script.env(SHIM_DIR_ENV, shims.to_string_lossy()));
        assert_eq!(stdout(&output), "shim\n");
    }

    #[test]
    fn terminal_launches_show_profile_output_and_carry_cwd_env_and_scrub() {
        let home = Home::new("terminal");
        let spec = LoginShell::program("wtm-print-args", ["x y"])
            .current_dir(home.work_dir())
            .env("SESSION", "s1")
            .terminal();
        assert_eq!(spec.program, shell());
        assert_eq!(spec.cwd, home.work_dir().to_string_lossy());
        assert_eq!(spec.env, vec![("SESSION".to_string(), "s1".to_string())]);
        assert_eq!(spec.env_remove.len(), GIT_ENV_SCRUB.len());
        let output = Command::new(&spec.program)
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .env("HOME", &home.0)
            .env_remove("ZDOTDIR")
            .output()
            .unwrap();
        assert_eq!(
            stdout(&output),
            format!("profile-noise\n[x y]\n{}\n", home.work_dir().display())
        );
        assert_eq!(LoginShell::script("true").terminal().cwd, "/");
    }

    #[test]
    fn availability_resolves_through_profiles() {
        let home = Home::new("availability");
        assert!(home
            .run(&availability_probe("wtm-print-args"))
            .status
            .success());
        assert!(!home
            .run(&availability_probe("wtm-not-installed"))
            .status
            .success());
    }

    #[test]
    fn missing_programs_are_remembered_for_a_while() {
        let probes = std::cell::Cell::new(0);
        let probe = |_: &str| {
            probes.set(probes.get() + 1);
            false
        };
        assert!(!cli_available_with("wtm-remembered-missing", probe));
        assert!(!cli_available_with("wtm-remembered-missing", probe));
        assert_eq!(probes.get(), 1);
        let long_ago = Instant::now().checked_sub(RECHECK_AFTER).unwrap();
        AVAILABILITY.lock().unwrap().insert(
            "wtm-remembered-missing".into(),
            Availability::MissingSince(long_ago),
        );
        assert!(!cli_available_with("wtm-remembered-missing", probe));
        assert_eq!(probes.get(), 2);
    }

    fn environment(variables: &str) -> std::sync::Arc<ProfileEnvironment> {
        let environments = crate::commands::profile_environment::ProfileEnvironments::new(
            Box::new({
                let variables = variables.to_string();
                move || {
                    (!variables.is_empty())
                        .then(|| [("PATH".to_string(), variables.clone())].into())
                }
            }),
            RECHECK_AFTER,
        );
        environments.current()
    }

    #[test]
    fn programs_run_directly_in_the_read_environment() {
        let command = LoginShell::program("gh", ["api"])
            .current_dir("/tmp")
            .env("FROM_CALLER", "kept")
            .command_in(&environment("/read/bin"));
        assert_eq!(command.get_program(), "gh");
        let envs: Vec<_> = command.get_envs().collect();
        assert!(envs.contains(&("PATH".as_ref(), Some("/read/bin".as_ref()))));
        assert!(envs.contains(&("FROM_CALLER".as_ref(), Some("kept".as_ref()))));
        assert!(envs.contains(&("PWD".as_ref(), Some("/tmp".as_ref()))));
    }

    #[test]
    fn scripts_and_an_unreadable_environment_keep_the_login_shell() {
        let script = LoginShell::script("true").command_in(&environment("/read/bin"));
        assert_eq!(script.get_program(), shell().as_str());
        let program = LoginShell::program("gh", ["api"]).command_in(&environment(""));
        assert_eq!(program.get_program(), shell().as_str());
    }

    #[test]
    fn found_programs_are_remembered_until_a_refresh_says_otherwise() {
        let home = Home::new("remembered");
        let program = home.0.join("bin/wtm-print-args");
        let program = program.to_str().unwrap();
        assert!(cli_available(program));
        fs::remove_file(program).unwrap();
        assert!(cli_available(program));
        remember_availability(program, false);
        assert!(!cli_available(program));
        assert!(!cli_available(program));
    }
}
