use std::fs;
use std::io;
use std::path::Path;
use std::process::Output;

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;

use super::doppler::{configure, repo_uses_doppler};
use super::login_shell::{cli_available, LoginShell};
use super::scripts::fingerprint;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectedStage {
    Doppler,
    Node,
    Python,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupStatus {
    Pending,
    Running,
    Completed,
    Skipped,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepOutcome {
    stage: DetectedStage,
    status: SetupStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

impl StepOutcome {
    fn new(stage: DetectedStage, status: SetupStatus, message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            stage,
            status,
            message: (!message.is_empty()).then_some(message),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedSetupPlan {
    worktree_path: String,
    steps: Vec<PlannedStep>,
    /// Identifies the exact commands the plan runs, so the user approves them once per repository
    /// and again whenever they change; absent when nothing would run.
    approval_hash: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct PlannedStep {
    #[serde(flatten)]
    outcome: StepOutcome,
    action: Option<SetupAction>,
    /// What the action runs, for the user to review before approving it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    commands: Vec<String>,
}

impl PlannedStep {
    fn pending(stage: DetectedStage, action: SetupAction) -> Self {
        Self {
            outcome: StepOutcome::new(stage, SetupStatus::Pending, ""),
            commands: action.commands(),
            action: Some(action),
        }
    }

    fn finished(stage: DetectedStage, status: SetupStatus, message: impl Into<String>) -> Self {
        Self {
            outcome: StepOutcome::new(stage, status, message),
            action: None,
            commands: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
enum SetupAction {
    Doppler,
    Node { manager: String, doppler: bool },
    Python,
}

const DOPPLER_SETUP: &str = "doppler setup --no-interactive";

impl SetupAction {
    fn commands(&self) -> Vec<String> {
        match self {
            Self::Doppler => vec![DOPPLER_SETUP.into()],
            Self::Node { manager, doppler } => node_install_argv(manager, *doppler)
                .map(|argv| vec![argv.join(" ")])
                .unwrap_or_default(),
            Self::Python => vec![UV_CREATE_ENV.into(), UV_INSTALL.into()],
        }
    }
}

/// Installers that may run code from the checkout are left to a declared setup script, which the
/// user approves; detected setup only runs installs that skip lifecycle scripts and local builds.
fn declare_instead(installer: &str) -> String {
    format!("{installer} can run repository code while installing; declare the install in .worktreemanager.toml to run it")
}

fn node_install_args(manager: &str) -> Option<&'static [&'static str]> {
    match manager {
        "npm" | "bun" => Some(&["install", "--ignore-scripts"]),
        "pnpm" => Some(&["install", "--ignore-scripts", "--ignore-pnpmfile"]),
        _ => None,
    }
}

fn node_install_argv(manager: &str, doppler: bool) -> Option<Vec<&str>> {
    let args = node_install_args(manager)?;
    let runner: &[&str] = if doppler {
        &["doppler", "run", "--"]
    } else {
        &[]
    };
    Some(
        runner
            .iter()
            .copied()
            .chain([manager])
            .chain(args.iter().copied())
            .collect(),
    )
}

const UV_CREATE_ENV: &str = "uv venv --quiet .venv";
const UV_INSTALL: &str =
    "UV_PROJECT_ENVIRONMENT=\"$PWD/.venv\" uv sync --locked --no-install-project --no-build";

trait SetupRunner {
    fn available(&mut self, program: &str) -> bool;
    fn execute(&mut self, launch: &LoginShell) -> io::Result<Output>;
}

struct ShellRunner;

impl SetupRunner for ShellRunner {
    fn available(&mut self, program: &str) -> bool {
        cli_available(program)
    }

    fn execute(&mut self, launch: &LoginShell) -> io::Result<Output> {
        launch.output()
    }
}

pub(crate) fn detect_package_manager(root: &Path) -> &'static str {
    [
        ("pnpm-lock.yaml", "pnpm"),
        ("yarn.lock", "yarn"),
        ("bun.lockb", "bun"),
        ("bun.lock", "bun"),
    ]
    .into_iter()
    .find(|(lockfile, _)| root.join(lockfile).is_file())
    .map_or("npm", |(_, manager)| manager)
}

fn uses_uv(root: &Path) -> bool {
    root.join("pyproject.toml").is_file() && root.join("uv.lock").is_file()
}

fn requirements_only(root: &Path) -> bool {
    let managed = [
        "pyproject.toml",
        "uv.lock",
        "poetry.lock",
        "Pipfile",
        "Pipfile.lock",
        "pdm.lock",
        "environment.yml",
        "environment.yaml",
    ]
    .iter()
    .any(|file| root.join(file).is_file());
    root.join("requirements.txt").is_file() && !managed
}

fn python_launch(root: &Path, command: &str) -> LoginShell {
    LoginShell::script(&format!("unset VIRTUAL_ENV PYTHONHOME; {command}")).current_dir(root)
}

fn pending_install_marker(root: &Path) -> std::path::PathBuf {
    root.join(".venv/.worktreemanager-pending-install")
}

fn prepare_python(root: &Path, runner: &mut impl SetupRunner) -> PlannedStep {
    let stage = DetectedStage::Python;
    if !uses_uv(root) {
        let message = if requirements_only(root) {
            declare_instead("pip")
        } else {
            "No supported Python setup found".into()
        };
        return PlannedStep::finished(stage, SetupStatus::Skipped, message);
    }
    let existing = root.join(".venv").symlink_metadata().is_ok();
    if existing && !pending_install_marker(root).is_file() {
        return PlannedStep::finished(stage, SetupStatus::Skipped, "Existing .venv left unchanged");
    }
    if !runner.available("uv") {
        return PlannedStep::finished(stage, SetupStatus::Error, "uv CLI not found on PATH");
    }
    PlannedStep::pending(stage, SetupAction::Python)
}

fn prepare(worktree_path: String, runner: &mut impl SetupRunner) -> DetectedSetupPlan {
    let root = Path::new(&worktree_path);
    let use_doppler = repo_uses_doppler(&worktree_path);
    let doppler = if use_doppler {
        PlannedStep::pending(DetectedStage::Doppler, SetupAction::Doppler)
    } else {
        PlannedStep::finished(
            DetectedStage::Doppler,
            SetupStatus::Skipped,
            "No Doppler configuration with a setup block found",
        )
    };
    let node = if root.join("package.json").is_file() {
        let manager = detect_package_manager(root);
        if node_install_args(manager).is_some() {
            PlannedStep::pending(
                DetectedStage::Node,
                SetupAction::Node {
                    manager: manager.into(),
                    doppler: use_doppler,
                },
            )
        } else {
            PlannedStep::finished(
                DetectedStage::Node,
                SetupStatus::Skipped,
                declare_instead(manager),
            )
        }
    } else {
        PlannedStep::finished(
            DetectedStage::Node,
            SetupStatus::Skipped,
            "No package.json found",
        )
    };
    let python = prepare_python(root, runner);
    let steps = vec![doppler, node, python];
    let commands: Vec<&str> = steps
        .iter()
        .flat_map(|step| step.commands.iter().map(String::as_str))
        .collect();
    let approval_hash = (!commands.is_empty())
        .then(|| fingerprint("detected", "setup", &Some(commands.join("\n"))))
        .flatten();
    DetectedSetupPlan {
        worktree_path,
        steps,
        approval_hash,
    }
}

fn execute_action(
    root: &Path,
    action: SetupAction,
    runner: &mut impl SetupRunner,
) -> Result<SetupStatus, String> {
    let environment_exists = root.join(".venv").symlink_metadata().is_ok();
    if matches!(action, SetupAction::Python)
        && environment_exists
        && !pending_install_marker(root).is_file()
    {
        return Ok(SetupStatus::Skipped);
    }
    let required = match &action {
        SetupAction::Doppler => "doppler",
        SetupAction::Node { manager, .. } => manager,
        SetupAction::Python => "uv",
    };
    if !runner.available(required) {
        return Err(format!("{required} CLI not found on PATH"));
    }
    let (output, failure) = match action {
        SetupAction::Doppler => (
            configure(root, |launch| runner.execute(launch))?,
            "Doppler setup failed; check your Doppler login and repository configuration".into(),
        ),
        SetupAction::Node { manager, doppler } => {
            let argv =
                node_install_argv(&manager, doppler).ok_or_else(|| declare_instead(&manager))?;
            if doppler && !runner.available("doppler") {
                return Err("doppler CLI not found on PATH".into());
            }
            let launch = LoginShell::program(argv[0], &argv[1..]);
            (
                runner
                    .execute(&launch.current_dir(root))
                    .map_err(|_| format!("Could not start {manager} install"))?,
                format!("{manager} install failed; run the repository's setup manually"),
            )
        }
        SetupAction::Python => {
            if !environment_exists {
                let created = runner
                    .execute(&python_launch(root, UV_CREATE_ENV))
                    .is_ok_and(|output| output.status.success())
                    && fs::write(pending_install_marker(root), "").is_ok();
                if !created {
                    let _ = fs::remove_dir_all(root.join(".venv"));
                    return Err("Python environment preparation failed; retry setup".into());
                }
            }
            let output = runner
                .execute(&python_launch(root, UV_INSTALL))
                .map_err(|_| "Could not start Python dependency installation")?;
            if output.status.success() {
                let _ = fs::remove_file(pending_install_marker(root));
            }
            (
                output,
                "Python dependency installation failed; run the repository's setup manually".into(),
            )
        }
    };
    if output.status.success() {
        Ok(SetupStatus::Completed)
    } else {
        Err(failure)
    }
}

fn run(
    plan: DetectedSetupPlan,
    runner: &mut impl SetupRunner,
    mut report: impl FnMut(StepOutcome),
) -> Vec<StepOutcome> {
    plan.steps
        .into_iter()
        .map(|step| {
            let outcome = if let Some(action) = step.action {
                report(StepOutcome::new(
                    step.outcome.stage,
                    SetupStatus::Running,
                    "",
                ));
                match execute_action(Path::new(&plan.worktree_path), action, runner) {
                    Ok(status) => StepOutcome::new(step.outcome.stage, status, ""),
                    Err(message) => {
                        StepOutcome::new(step.outcome.stage, SetupStatus::Error, message)
                    }
                }
            } else {
                step.outcome
            };
            report(outcome.clone());
            outcome
        })
        .collect()
}

#[tauri::command]
pub async fn prepare_detected_setup(worktree_path: String) -> Result<DetectedSetupPlan, String> {
    tauri::async_runtime::spawn_blocking(move || prepare(worktree_path, &mut ShellRunner))
        .await
        .map_err(|_| "Detected setup preparation could not finish".into())
}

#[tauri::command]
pub async fn run_detected_setup(
    plan: DetectedSetupPlan,
    on_step: Channel<StepOutcome>,
) -> Result<Vec<StepOutcome>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        run(plan, &mut ShellRunner, |outcome| {
            let _ = on_step.send(outcome);
        })
    })
    .await
    .map_err(|_| "Detected setup could not finish".into())
}

#[cfg(test)]
mod tests;
