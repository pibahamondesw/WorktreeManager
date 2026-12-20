use super::*;
use std::collections::VecDeque;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;

struct Repo(PathBuf);

impl Repo {
    fn new(files: &[&str]) -> Self {
        let root = std::env::temp_dir().join(format!("wtm-detected-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        for file in files {
            fs::write(root.join(file), "").unwrap();
        }
        Self(root)
    }

    fn plan(&self, runner: &mut impl SetupRunner) -> DetectedSetupPlan {
        prepare(self.0.to_string_lossy().into_owned(), runner)
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct FakeRunner<'a> {
    root: &'a Path,
    missing: Vec<&'static str>,
    probes: Vec<String>,
    launches: Vec<LoginShell>,
    results: VecDeque<io::Result<Output>>,
}

impl<'a> FakeRunner<'a> {
    fn new(repo: &'a Repo) -> Self {
        Self {
            root: &repo.0,
            missing: vec![],
            probes: vec![],
            launches: vec![],
            results: VecDeque::new(),
        }
    }
}

impl SetupRunner for FakeRunner<'_> {
    fn available(&mut self, program: &str) -> bool {
        self.probes.push(program.into());
        !self.missing.contains(&program)
    }

    fn execute(&mut self, launch: &LoginShell) -> io::Result<Output> {
        self.launches.push(launch.clone());
        if *launch == python_launch(self.root, UV_CREATE_ENV) {
            fs::create_dir(self.root.join(".venv")).unwrap();
        }
        self.results.pop_front().unwrap_or_else(|| Ok(output(0)))
    }
}

fn output(code: i32) -> Output {
    Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: b"private token".to_vec(),
        stderr: b"private registry credential".to_vec(),
    }
}

#[test]
fn detection_matrix_plans_and_runs_with_a_fake_launcher() {
    type DetectionCase = (
        &'static [&'static str],
        Option<&'static str>,
        Option<&'static str>,
        bool,
    );
    let cases: &[DetectionCase] = &[
        (&[], None, None, false),
        (&["package.json"], None, Some("npm"), false),
        (
            &["package.json", "package-lock.json"],
            None,
            Some("npm"),
            false,
        ),
        (
            &["package.json", "pnpm-lock.yaml", "yarn.lock"],
            None,
            Some("pnpm"),
            false,
        ),
        (&["package.json", "bun.lock"], None, Some("bun"), false),
        (&["package.json", "bun.lockb"], None, Some("bun"), false),
        (&[], Some("doppler.yaml"), None, false),
        (&["package.json"], Some("doppler.yaml"), Some("npm"), false),
        (&["package.json"], Some(".doppler.yaml"), Some("npm"), false),
        (
            &["pyproject.toml", "uv.lock", "requirements.txt"],
            None,
            None,
            true,
        ),
        (&["requirements.txt", "poetry.lock"], None, None, false),
        (
            &[
                "package.json",
                "pnpm-lock.yaml",
                "pyproject.toml",
                "uv.lock",
            ],
            Some("doppler.yaml"),
            Some("pnpm"),
            true,
        ),
    ];
    for (files, doppler, manager, python) in cases {
        let repo = Repo::new(files);
        if let Some(config) = doppler {
            fs::write(repo.0.join(config), "setup:\n  project: app\n").unwrap();
        }
        let mut runner = FakeRunner::new(&repo);
        let plan = repo.plan(&mut runner);
        assert!(runner.launches.is_empty());
        let mut expected = vec![];
        if doppler.is_some() {
            expected.push(
                LoginShell::program("doppler", ["setup", "--no-interactive"]).current_dir(&repo.0),
            );
        }
        if let Some(manager) = manager {
            let args = node_install_args(manager).unwrap();
            expected.push(if doppler.is_some() {
                LoginShell::program(
                    "doppler",
                    ["run", "--", manager]
                        .into_iter()
                        .chain(args.iter().copied()),
                )
                .current_dir(&repo.0)
            } else {
                LoginShell::program(manager, args.iter().copied()).current_dir(&repo.0)
            });
        }
        if *python {
            expected.push(python_launch(&repo.0, UV_CREATE_ENV));
            expected.push(python_launch(&repo.0, UV_INSTALL));
        }
        let mut events = vec![];
        let outcomes = run(plan, &mut runner, |event| events.push(event));
        assert_eq!(runner.launches, expected, "{files:?}, {doppler:?}");
        for (index, supported) in [doppler.is_some(), manager.is_some(), *python]
            .into_iter()
            .enumerate()
        {
            let status = if supported {
                SetupStatus::Completed
            } else {
                SetupStatus::Skipped
            };
            assert_eq!(outcomes[index].status, status, "{files:?}, {doppler:?}");
            assert_eq!(
                events
                    .iter()
                    .find(|e| e.stage == outcomes[index].stage && e.status != SetupStatus::Running),
                Some(&outcomes[index])
            );
        }
    }
}

#[test]
fn ignores_doppler_configs_without_a_top_level_setup_block() {
    for config in ["other: value\n", "nested:\n  setup:\n", "setup:invalid\n"] {
        let repo = Repo::new(&["package.json"]);
        fs::write(repo.0.join("doppler.yaml"), config).unwrap();
        let mut runner = FakeRunner::new(&repo);
        let plan = repo.plan(&mut runner);
        let outcomes = run(plan, &mut runner, |_| {});
        assert_eq!(outcomes[0].status, SetupStatus::Skipped);
        assert_eq!(
            runner.launches,
            vec![LoginShell::program("npm", ["install", "--ignore-scripts"]).current_dir(&repo.0)]
        );
        assert!(!runner.probes.contains(&"doppler".into()));
    }
}

#[test]
fn skips_unsupported_python_managers_without_probing() {
    for marker in [
        "pyproject.toml",
        "uv.lock",
        "poetry.lock",
        "Pipfile",
        "Pipfile.lock",
        "pdm.lock",
        "environment.yml",
        "environment.yaml",
    ] {
        let repo = Repo::new(&["requirements.txt", marker]);
        let mut runner = FakeRunner::new(&repo);
        let plan = repo.plan(&mut runner);
        let outcomes = run(plan, &mut runner, |_| {});
        assert_eq!(outcomes[2].status, SetupStatus::Skipped, "{marker}");
        assert!(runner.probes.is_empty());
        assert!(runner.launches.is_empty());
    }
}

#[test]
fn missing_clis_are_errors_and_do_not_fall_back_to_other_installers() {
    for missing in ["doppler", "pnpm", "uv"] {
        let repo = Repo::new(&[
            "package.json",
            "pnpm-lock.yaml",
            "pyproject.toml",
            "uv.lock",
            "requirements.txt",
        ]);
        fs::write(repo.0.join("doppler.yaml"), "setup:\n").unwrap();
        let mut runner = FakeRunner::new(&repo);
        runner.missing.push(missing);
        let plan = repo.plan(&mut runner);
        let outcomes = run(plan, &mut runner, |_| {});
        let expected = match missing {
            "doppler" => [
                SetupStatus::Error,
                SetupStatus::Error,
                SetupStatus::Completed,
            ],
            "pnpm" => [
                SetupStatus::Completed,
                SetupStatus::Error,
                SetupStatus::Completed,
            ],
            _ => [
                SetupStatus::Completed,
                SetupStatus::Completed,
                SetupStatus::Error,
            ],
        };
        assert_eq!(
            outcomes.iter().map(|o| o.status).collect::<Vec<_>>(),
            expected
        );
        assert!(!runner.probes.iter().any(|p| p == "npm" || p == "python3"));
        if missing == "doppler" {
            assert_eq!(runner.launches.len(), 2);
        }
    }
}

#[test]
fn preserves_existing_environments_and_broken_symlinks() {
    for symlink in [false, true] {
        let repo = Repo::new(&["pyproject.toml", "uv.lock"]);
        if symlink {
            std::os::unix::fs::symlink(repo.0.join("missing"), repo.0.join(".venv")).unwrap();
        } else {
            fs::create_dir(repo.0.join(".venv")).unwrap();
        }
        let mut runner = FakeRunner::new(&repo);
        let plan = repo.plan(&mut runner);
        let outcomes = run(plan, &mut runner, |_| {});
        assert_eq!(outcomes[2].status, SetupStatus::Skipped);
        assert!(runner.probes.is_empty());
        assert!(runner.launches.is_empty());
        assert!(repo.0.join(".venv").symlink_metadata().is_ok());
    }
}

#[test]
fn leaves_an_environment_created_after_planning_untouched() {
    let repo = Repo::new(&["pyproject.toml", "uv.lock"]);
    let mut runner = FakeRunner::new(&repo);
    let plan = repo.plan(&mut runner);
    fs::create_dir(repo.0.join(".venv")).unwrap();
    fs::write(repo.0.join(".venv/user-owned"), "keep").unwrap();
    let outcomes = run(plan, &mut runner, |_| {});
    assert_eq!(outcomes[2].status, SetupStatus::Skipped);
    assert!(runner.launches.is_empty());
    assert_eq!(
        fs::read_to_string(repo.0.join(".venv/user-owned")).unwrap(),
        "keep"
    );
}

#[test]
fn failed_python_preparation_is_reported_and_only_its_partial_environment_is_removed() {
    for spawn_error in [false, true] {
        let repo = Repo::new(&["pyproject.toml", "uv.lock", "package.json"]);
        let mut runner = FakeRunner::new(&repo);
        let plan = repo.plan(&mut runner);
        runner.results.push_back(Ok(output(0)));
        runner.results.push_back(if spawn_error {
            Err(io::Error::other("private"))
        } else {
            Ok(output(1))
        });
        let outcomes = run(plan, &mut runner, |_| {});
        assert_eq!(outcomes[1].status, SetupStatus::Completed);
        assert_eq!(outcomes[2].status, SetupStatus::Error);
        assert!(repo.0.join(".venv").symlink_metadata().is_err());
        assert!(!serde_json::to_string(&outcomes)
            .unwrap()
            .contains("private"));
    }
}

#[test]
fn failures_continue_other_steps_hide_output_and_leave_python_install_retryable() {
    for spawn_error in [false, true] {
        let repo = Repo::new(&["package.json", "pyproject.toml", "uv.lock"]);
        fs::write(repo.0.join("doppler.yaml"), "setup:\n").unwrap();
        let mut runner = FakeRunner::new(&repo);
        let plan = repo.plan(&mut runner);
        let failure = || {
            if spawn_error {
                Err(io::Error::other("private"))
            } else {
                Ok(output(1))
            }
        };
        runner
            .results
            .extend([failure(), failure(), Ok(output(0)), failure()]);
        let outcomes = run(plan, &mut runner, |_| {});
        assert!(outcomes.iter().all(|o| o.status == SetupStatus::Error));
        assert!(!serde_json::to_string(&outcomes)
            .unwrap()
            .contains("private"));
        assert_eq!(runner.launches.len(), 4);
        assert!(repo.0.join(".venv").symlink_metadata().is_err());
        runner.launches.clear();
        let plan = repo.plan(&mut runner);
        let outcomes = run(plan, &mut runner, |_| {});
        assert!(outcomes.iter().all(|o| o.status == SetupStatus::Completed));
        assert_eq!(runner.launches.len(), 4);
    }
}

#[test]
fn never_installs_into_an_environment_that_existed_before_setup() {
    let repo = Repo::new(&["pyproject.toml", "uv.lock"]);
    fs::create_dir_all(repo.0.join(".venv/bin")).unwrap();
    fs::write(repo.0.join(".venv/.worktreemanager-pending-install"), "").unwrap();
    let mut runner = FakeRunner::new(&repo);
    let plan = repo.plan(&mut runner);
    let outcomes = run(plan, &mut runner, |_| {});
    assert_eq!(outcomes[2].status, SetupStatus::Skipped);
    assert!(runner.probes.is_empty());
    assert!(runner.launches.is_empty());
}

#[test]
fn plans_list_every_command_they_run_under_a_hash_of_those_commands() {
    let repo = Repo::new(&[
        "package.json",
        "pnpm-lock.yaml",
        "pyproject.toml",
        "uv.lock",
    ]);
    fs::write(repo.0.join("doppler.yaml"), "setup:\n").unwrap();
    let mut runner = FakeRunner::new(&repo);
    let plan = repo.plan(&mut runner);
    let commands: Vec<&str> = plan
        .steps
        .iter()
        .flat_map(|step| step.commands.iter().map(String::as_str))
        .collect();
    assert_eq!(
        commands,
        [
            DOPPLER_SETUP,
            "doppler run -- pnpm install --ignore-scripts --ignore-pnpmfile",
            UV_CREATE_ENV,
            UV_INSTALL,
        ]
    );
    assert_eq!(
        plan.approval_hash,
        fingerprint("detected", "setup", &Some(commands.join("\n")))
    );
    fs::remove_file(repo.0.join("doppler.yaml")).unwrap();
    assert_ne!(repo.plan(&mut runner).approval_hash, plan.approval_hash);
}

#[test]
fn plans_that_run_nothing_need_no_approval() {
    let repo = Repo::new(&["package.json", "yarn.lock"]);
    let mut runner = FakeRunner::new(&repo);
    assert_eq!(repo.plan(&mut runner).approval_hash, None);
}

#[test]
fn plans_survive_the_ipc_round_trip_and_report_typed_progress() {
    let repo = Repo::new(&["package.json"]);
    let mut runner = FakeRunner::new(&repo);
    let plan = repo.plan(&mut runner);
    let json = serde_json::to_value(plan).unwrap();
    assert_eq!(json["steps"][0]["stage"], "doppler");
    assert_eq!(json["steps"][1]["status"], "pending");
    let plan = serde_json::from_value(json).unwrap();
    let mut events = vec![];
    run(plan, &mut runner, |event| events.push(event));
    assert_eq!(
        events
            .iter()
            .map(|e| (e.stage, e.status))
            .collect::<Vec<_>>(),
        vec![
            (DetectedStage::Doppler, SetupStatus::Skipped),
            (DetectedStage::Node, SetupStatus::Running),
            (DetectedStage::Node, SetupStatus::Completed),
            (DetectedStage::Python, SetupStatus::Skipped),
        ]
    );
}

#[test]
fn commands_skip_repositories_without_detected_setup() {
    let repo = Repo::new(&[]);
    let plan = tauri::async_runtime::block_on(prepare_detected_setup(
        repo.0.to_string_lossy().into_owned(),
    ))
    .unwrap();
    let channel = Channel::new(|_| Ok(()));
    let outcomes = tauri::async_runtime::block_on(run_detected_setup(plan, channel)).unwrap();
    assert!(outcomes.iter().all(|o| o.status == SetupStatus::Skipped));
}

#[test]
fn shell_runner_preserves_arguments_and_worktree_through_the_shared_launcher() {
    let repo = Repo::new(&[]);
    let mut runner = ShellRunner;
    super::super::login_shell::remember_availability("/usr/bin/printf", true);
    assert!(runner.available("/usr/bin/printf"));
    let literal = "spaces ' \" $PWD $(false)";
    let output = runner
        .execute(
            &LoginShell::program("/usr/bin/printf", ["%s", literal])
                .current_dir(&repo.0)
                .env("HOME", repo.0.to_string_lossy())
                .env("ZDOTDIR", repo.0.to_string_lossy()),
        )
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), literal);
}

fn assert_left_to_a_declared_script(files: &[&str], stage: usize, installer: &str) {
    let repo = Repo::new(files);
    let mut runner = FakeRunner::new(&repo);
    let plan = repo.plan(&mut runner);
    let outcomes = run(plan, &mut runner, |_| {});
    assert_eq!(outcomes[stage].status, SetupStatus::Skipped);
    assert_eq!(outcomes[stage].message, Some(declare_instead(installer)));
    assert!(runner.probes.is_empty());
    assert!(runner.launches.is_empty());
    assert!(repo.0.join(".venv").symlink_metadata().is_err());
}

#[test]
fn yarn_installs_are_left_to_a_declared_script() {
    assert_left_to_a_declared_script(&["package.json", "yarn.lock"], 1, "yarn");
}

#[test]
fn requirements_installs_are_left_to_a_declared_script() {
    assert_left_to_a_declared_script(&["requirements.txt"], 2, "pip");
}

#[test]
fn plans_naming_an_installer_without_a_safe_mode_never_launch_it() {
    let repo = Repo::new(&["package.json"]);
    let plan = serde_json::from_value(serde_json::json!({
        "worktreePath": repo.0.to_string_lossy(),
        "steps": [{
            "stage": "node",
            "status": "pending",
            "action": { "Node": { "manager": "yarn", "doppler": false } },
        }],
    }))
    .unwrap();
    let mut runner = FakeRunner::new(&repo);
    let outcomes = run(plan, &mut runner, |_| {});
    assert_eq!(outcomes[0].status, SetupStatus::Error);
    assert_eq!(outcomes[0].message, Some(declare_instead("yarn")));
    assert!(runner.launches.is_empty());
}
