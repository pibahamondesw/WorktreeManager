//! Git and `gh` as the owner runs them: pushes and GitHub calls go through the login shell so
//! hooks, credential helpers and `gh` auth see the user's environment.

use std::io;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::{Forge, NewPullRequest, PullRequest};
use wtm_base::git::git_command;
use wtm_base::github::{run_gh_launch, run_process};
use wtm_base::login_shell::LoginShell;
use wtm_base::process::{output_within, tail};
use wtm_base::pty::run_headless;
use wtm_base::service::{Service, ServiceError};

const HEADLESS_SESSION: &str = "automation-publish";
/// What git says when `origin` rejects a push or a hook stops it, rather than GitHub being out.
const PUSH_REFUSED: &str = "failed to push some refs";
/// The rejection that is GitHub's own failure.
const REMOTE_FAILED: &str = "(Internal Server Error)";
const CHECK_QUERY: &str = "query=query { viewer { login } }";
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// How long GitHub may take to answer one `gh` command or a query to `origin`.
const CALL_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// A fetch also downloads the branch's commits.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const PR_FIELDS: &str = "number,url,title,body,isDraft";

pub struct CliForge {
    gh: String,
    env: Vec<(String, String)>,
    call_timeout: Duration,
    fetch_timeout: Duration,
}

impl Default for CliForge {
    fn default() -> Self {
        Self::with("gh", Vec::new())
    }
}

impl CliForge {
    /// `gh` is the program GitHub calls run; `env` reaches every command.
    pub(crate) fn with(gh: &str, env: Vec<(String, String)>) -> Self {
        Self {
            gh: gh.to_string(),
            env,
            call_timeout: CALL_TIMEOUT,
            fetch_timeout: FETCH_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(crate) fn answering_within(self, timeout: Duration) -> Self {
        Self {
            call_timeout: timeout,
            fetch_timeout: timeout,
            ..self
        }
    }

    fn login(&self, program: &str, args: &[&str], worktree: &Path) -> LoginShell {
        LoginShell::program(program, args)
            .current_dir(worktree)
            .envs(self.env.iter().cloned())
    }

    fn gh(&self, worktree: &Path, args: &[&str]) -> Result<String, ServiceError> {
        run_gh_launch(&self.login(&self.gh, args, worktree), |command| {
            run_process(command, &[], self.call_timeout, false)
                .map_err(|error| error.during(&format!("gh {} {}", args[0], args[1])))
        })
        .map(|output| String::from_utf8_lossy(&output).into_owned())
    }

    fn git(&self, worktree: &Path, args: &[&str]) -> Result<String, String> {
        let output = git_command()
            .arg("-C")
            .arg(worktree)
            .args(args)
            .envs(self.env.iter().cloned())
            .output()
            .map_err(|e| format!("git {}: {e}", args[0]))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("git {}: {}", args[0], stderr.trim()));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string())
    }
}

impl Forge for CliForge {
    fn head(&self, worktree: &Path) -> Result<String, String> {
        self.git(worktree, &["rev-parse", "HEAD"])
    }

    fn check(&self) -> Result<(), ServiceError> {
        let args = [
            "api",
            "graphql",
            "--hostname",
            "github.com",
            "-f",
            CHECK_QUERY,
        ];
        let launch = LoginShell::program(&self.gh, args).envs(self.env.iter().cloned());
        run_gh_launch(&launch, |command| {
            run_process(command, &[], CHECK_TIMEOUT, false)
        })
        .map(drop)
    }

    fn remote_head(&self, worktree: &Path, branch: &str) -> Result<Option<String>, ServiceError> {
        let reference = format!("refs/heads/{branch}");
        let launch = self.login("git", &["ls-remote", "origin", &reference], worktree);
        let output =
            output_within(&mut launch.command(), &[], self.call_timeout).map_err(|error| {
                let message = format!("git ls-remote: {error}");
                match error.kind() {
                    io::ErrorKind::TimedOut => ServiceError::unreachable(Service::Github, message),
                    _ => message.into(),
                }
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = format!("git ls-remote: {}", stderr.trim());
            return Err(ServiceError::unreachable(Service::Github, message));
        }
        let listed = String::from_utf8_lossy(&output.stdout);
        Ok(listed.split_whitespace().next().map(String::from))
    }

    fn push(
        &self,
        worktree: &Path,
        branch: &str,
        lease: Option<&str>,
        env: &[(String, String)],
        timeout: Duration,
    ) -> Result<(), ServiceError> {
        let refspec = format!("HEAD:refs/heads/{branch}");
        let lease = lease.map(|commit| format!("--force-with-lease=refs/heads/{branch}:{commit}"));
        let mut args = vec!["push", "--set-upstream"];
        args.extend(lease.as_deref());
        args.extend(["origin", refspec.as_str()]);
        let spec = self
            .login("git", &args, worktree)
            .envs(env.iter().cloned())
            .terminal();
        let exit = run_headless(&spec, HEADLESS_SESSION, Some(timeout))?;
        match (exit.timed_out, exit.code) {
            (true, _) => Err(ServiceError::unreachable(
                Service::Github,
                format!("git push timed out: {}", tail(&exit.output)),
            )),
            (false, Some(0)) => Ok(()),
            _ => {
                let message = format!("git push failed: {}", tail(exit.output.trim()));
                let refused =
                    exit.output.contains(PUSH_REFUSED) && !exit.output.contains(REMOTE_FAILED);
                Err(if refused {
                    message.into()
                } else {
                    ServiceError::unreachable(Service::Github, message)
                })
            }
        }
    }

    fn fast_forward(&self, worktree: &Path, branch: &str) -> Result<(), String> {
        let reference = format!("refs/heads/{branch}");
        let launch = self.login("git", &["fetch", "origin", &reference], worktree);
        let output = output_within(&mut launch.command(), &[], self.fetch_timeout)
            .map_err(|e| format!("git fetch: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("git fetch: {}", stderr.trim()));
        }
        self.git(worktree, &["merge", "--ff-only", "FETCH_HEAD"])
            .map(drop)
    }

    fn last_subject(&self, worktree: &Path) -> Result<String, String> {
        self.git(worktree, &["log", "-1", "--format=%s"])
    }

    fn dirty_paths(&self, worktree: &Path) -> Result<Vec<String>, String> {
        let status = self.git(worktree, &["status", "--porcelain"])?;
        Ok(status
            .lines()
            .filter_map(|line| line.get(3..).map(String::from))
            .collect())
    }

    fn open_pull_request(
        &self,
        worktree: &Path,
        branch: &str,
    ) -> Result<Option<PullRequest>, ServiceError> {
        let args = [
            "pr", "list", "--head", branch, "--state", "open", "--limit", "1", "--json", PR_FIELDS,
        ];
        let listed: Value = serde_json::from_str(&self.gh(worktree, &args)?)
            .map_err(|e| format!("gh pr list: {e}"))?;
        let newest = listed.as_array().and_then(|prs| prs.first());
        Ok(newest.map(pull_request).transpose()?)
    }

    fn create_pull_request(
        &self,
        worktree: &Path,
        new: &NewPullRequest,
    ) -> Result<PullRequest, ServiceError> {
        let mut args = vec![
            "pr",
            "create",
            "--head",
            &new.branch,
            "--title",
            &new.title,
            "--body",
            &new.body,
            "--assignee",
            &new.assignee,
        ];
        if new.draft {
            args.push("--draft");
        }
        self.gh(worktree, &args)?;
        self.open_pull_request(worktree, &new.branch)?
            .ok_or_else(|| format!("gh pr create: no open PR for {} afterwards", new.branch).into())
    }

    fn edit_pull_request(
        &self,
        worktree: &Path,
        number: u64,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Result<(), ServiceError> {
        let number = number.to_string();
        let mut args = vec!["pr", "edit", number.as_str()];
        if let Some(title) = title {
            args.extend(["--title", title]);
        }
        if let Some(body) = body {
            args.extend(["--body", body]);
        }
        self.gh(worktree, &args).map(|_| ())
    }

    fn set_draft(&self, worktree: &Path, number: u64, draft: bool) -> Result<(), ServiceError> {
        let number = number.to_string();
        let mut args = vec!["pr", "ready", number.as_str()];
        if draft {
            args.push("--undo");
        }
        self.gh(worktree, &args).map(|_| ())
    }

    fn has_comment(
        &self,
        worktree: &Path,
        number: u64,
        marker: &str,
    ) -> Result<bool, ServiceError> {
        let number = number.to_string();
        let args = ["pr", "view", number.as_str(), "--json", "comments"];
        let viewed: Value = serde_json::from_str(&self.gh(worktree, &args)?)
            .map_err(|e| format!("gh pr view: {e}"))?;
        let comments = viewed["comments"].as_array().into_iter().flatten();
        Ok(comments
            .filter_map(|comment| comment["body"].as_str())
            .any(|body| body.contains(marker)))
    }

    fn comment(&self, worktree: &Path, number: u64, body: &str) -> Result<(), ServiceError> {
        let number = number.to_string();
        let args = ["pr", "comment", number.as_str(), "--body", body];
        self.gh(worktree, &args).map(|_| ())
    }
}

fn pull_request(value: &Value) -> Result<PullRequest, String> {
    let field = |key: &str| {
        value[key]
            .as_str()
            .map(String::from)
            .ok_or_else(|| format!("gh answered a PR without {key}"))
    };
    Ok(PullRequest {
        number: value["number"]
            .as_u64()
            .ok_or("gh answered a PR without number")?,
        url: field("url")?,
        title: field("title")?,
        body: value["body"].as_str().unwrap_or_default().to_string(),
        draft: value["isDraft"] == true,
    })
}
