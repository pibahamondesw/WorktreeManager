use super::process::{tail, OwnedProcess};
use super::redact::redact;
use serde::Serialize;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Runtime};
use tauri_plugin_store::StoreExt;
use tokio::sync::Semaphore;
pub use wtm_base::git::{git_command, GIT_ENV_SCRUB};

static WORKTREE_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();

fn worktree_lock(repo_path: &str) -> Result<Arc<Mutex<()>>, String> {
    let output = git_command()
        .args([
            "-C",
            repo_path,
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
        ])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("Cannot resolve Git common directory".into());
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let mut locks = WORKTREE_LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|_| "Worktree lock unavailable")?;
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&path).and_then(Weak::upgrade) {
        return Ok(lock);
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(path, Arc::downgrade(&lock));
    Ok(lock)
}

fn matching_worktree(repo_path: &str, path: &str, branch: &str) -> Result<bool, String> {
    let destination = super::validation::resolved_path(Path::new(path))?;
    Ok(Path::new(path).join(".git").exists()
        && git_worktree_list(repo_path.into())?.iter().any(|tree| {
            !tree.bare
                && tree.branch == branch
                && super::validation::resolved_path(Path::new(&tree.path))
                    .ok()
                    .as_ref()
                    == Some(&destination)
        }))
}

#[derive(Serialize)]
pub struct WorktreeInfo {
    pub path: String,
    pub branch: String,
    pub head: String,
    pub bare: bool,
}

/// True when `refname` resolves to a commit in `repo_path`.
fn ref_resolves(repo_path: &str, refname: &str) -> bool {
    git_command()
        .args([
            "-C",
            repo_path,
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{refname}^{{commit}}"),
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Detect the default branch (main, master, etc.), preferring what the remote reports but
/// falling back to local branches so an unreachable origin still yields a usable answer.
fn detect_default_branch(repo_path: &str) -> String {
    // Try reading the remote HEAD symbolic ref
    if let Ok(output) = git_command()
        .args(["-C", repo_path, "symbolic-ref", "refs/remotes/origin/HEAD"])
        .output()
    {
        if output.status.success() {
            let refname = String::from_utf8_lossy(&output.stdout).trim().to_string();
            // refs/remotes/origin/main -> main
            if let Some(branch) = refname.strip_prefix("refs/remotes/origin/") {
                return branch.to_string();
            }
        }
    }

    // Fallback: whichever conventional branch exists, remote-tracking first
    for candidate in [
        "origin/main",
        "origin/master",
        "refs/heads/main",
        "refs/heads/master",
    ] {
        if ref_resolves(repo_path, candidate) {
            return candidate.rsplit('/').next().unwrap_or("main").to_string();
        }
    }

    "main".to_string()
}

/// Pick the ref a new branch should start from: the remote-tracking branch when available
/// (fresh after a successful fetch), else the local branch of the same name, else the repo's
/// HEAD — so a worktree can still be created while origin is unreachable.
fn pick_start_point(default_branch: &str, resolves: impl Fn(&str) -> bool) -> Option<String> {
    [
        format!("origin/{default_branch}"),
        default_branch.to_string(),
        "HEAD".to_string(),
    ]
    .into_iter()
    .find(|candidate| resolves(candidate))
}

/// First non-empty line of git's stderr, for messages that have to fit in a toast.
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("unknown error")
        .to_string()
}

/// The error of a worktree command, logged and without credentials so it can be shown.
fn worktree_failure(action: &str, worktree_path: &str, error: &str) -> String {
    let error = redact(error);
    let reason = error
        .lines()
        .filter(|line| !line.starts_with("Preparing worktree"))
        .collect::<Vec<_>>()
        .join("\n");
    let reason = match tail(reason.trim()) {
        "" => "Git did not say why",
        reason => reason,
    };
    let failed = format!("Could not {action} the worktree {worktree_path}: {reason}");
    log::warn!("{failed}");
    reason.to_string()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeAddResult {
    pub output: String,
    /// Set when the worktree could not be based on a freshly fetched remote branch, so the
    /// caller can tell the user their new branch may be behind origin.
    pub warning: Option<String>,
    /// True only for a new branch started from the default branch: any other checkout holds
    /// contents the user has not necessarily seen, so its setup waits for confirmation.
    pub from_default_branch: bool,
}

fn exclude_generated_files(worktree_path: &str) -> Result<(), String> {
    let output = git_command()
        .args([
            "-C",
            worktree_path,
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ])
        .output()
        .map_err(|e| format!("Failed to locate Git exclusions: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }
    let path = std::path::PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let mut contents = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("Failed to read Git exclusions: {e}")),
    };
    let patterns = [
        "/.vscode/tasks.json".to_string(),
        format!("/{}", super::shell_env::WM_CLAUDE_SESSION_MARKER_FILE),
    ]
    .into_iter()
    .chain([".vscode", ".zed"].into_iter().flat_map(|dir| {
        [
            super::shell_env::WM_CLAUDE_SCRIPT_FILE,
            super::shell_env::WM_CLAUDE_SESSION_MARKER_FILE,
        ]
        .map(|file| format!("/{dir}/{file}"))
    }));
    let mut changed = false;
    for pattern in patterns {
        if !contents.lines().any(|line| line == pattern) {
            if !contents.is_empty() && !contents.ends_with('\n') {
                contents.push('\n');
            }
            contents.push_str(&pattern);
            contents.push('\n');
            changed = true;
        }
    }
    if changed {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create Git info directory: {e}"))?;
        }
        std::fs::write(path, contents)
            .map_err(|e| format!("Failed to write Git exclusions: {e}"))?;
    }
    Ok(())
}

const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs a fetch without letting it ask for credentials, and stops it once `timeout` passes.
fn run_fetch(command: &mut Command, timeout: Duration) -> Result<(), String> {
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut process = OwnedProcess::spawn(command)?;
    let mut stderr = process.child_mut().stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + timeout;
    let code = loop {
        if let Some(code) = process.poll()? {
            break code;
        }
        if Instant::now() >= deadline {
            return Err(format!("no answer after {}s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if code == Some(0) {
        return Ok(());
    }
    let errors = reader.join().unwrap_or_default();
    Err(first_line(&String::from_utf8_lossy(&errors)))
}

const PREFERENCES_STORE: &str = "store.json";
const CLONE_CHECKOUTS_KEY: &str = "cloneCheckouts";

/// Where cached checkouts live while the `cloneCheckouts` preference is on (the default).
fn checkout_cache_root<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    let stored = app
        .get_store(PREFERENCES_STORE)
        .and_then(|store| store.get(CLONE_CHECKOUTS_KEY));
    if stored == Some(serde_json::Value::Bool(false)) {
        return None;
    }
    default_checkout_cache_root()
}

#[cfg(target_os = "macos")]
fn default_checkout_cache_root() -> Option<PathBuf> {
    super::checkout_cache::default_root()
}

#[cfg(not(target_os = "macos"))]
fn default_checkout_cache_root() -> Option<PathBuf> {
    None
}

#[cfg(target_os = "macos")]
fn add_from_checkout_cache(
    cache_root: Option<&Path>,
    repo_path: &str,
    worktree_path: &str,
    branch_name: &str,
    start: Option<&str>,
) -> Option<String> {
    super::checkout_cache::CheckoutCache::new(cache_root?.to_path_buf()).add(
        repo_path,
        worktree_path,
        branch_name,
        start,
    )
}

#[cfg(not(target_os = "macos"))]
fn add_from_checkout_cache(
    _: Option<&Path>,
    _: &str,
    _: &str,
    _: &str,
    _: Option<&str>,
) -> Option<String> {
    None
}

#[cfg(target_os = "macos")]
fn remember_checkout(cache_root: Option<&Path>, repo_path: &str, worktree_path: &str) {
    if let Some(root) = cache_root {
        super::checkout_cache::CheckoutCache::new(root.to_path_buf())
            .remember(repo_path, worktree_path);
    }
}

#[cfg(not(target_os = "macos"))]
fn remember_checkout(_: Option<&Path>, _: &str, _: &str) {}

#[tauri::command]
pub async fn git_worktree_add<R: Runtime>(
    app: AppHandle<R>,
    repo_path: String,
    worktree_path: String,
    branch_name: String,
    base: Option<String>,
) -> Result<WorktreeAddResult, String> {
    let cache_root = checkout_cache_root(&app);
    tauri::async_runtime::spawn_blocking(move || {
        worktree_add_blocking(
            repo_path,
            worktree_path.clone(),
            branch_name,
            base,
            cache_root.as_deref(),
        )
        .map_err(|error| worktree_failure("create", &worktree_path, &error))
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

/// A new branch starts from `base` when given, or else from the freshest default branch. With a
/// `cache_root`, the worktree is cloned from a cached checkout when possible.
fn worktree_add_blocking(
    repo_path: String,
    worktree_path: String,
    branch_name: String,
    base: Option<String>,
    cache_root: Option<&Path>,
) -> Result<WorktreeAddResult, String> {
    let lock = worktree_lock(&repo_path)?;
    let _guard = lock.lock().map_err(|_| "Worktree lock unavailable")?;
    // Ensure the worktree parent directory exists
    let worktree = std::path::Path::new(&worktree_path);
    if let Some(parent) = worktree.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory: {}", e))?;
    }

    // If the worktree already exists from a previous attempt, reuse it
    let wt_path = std::path::Path::new(&worktree_path);
    if wt_path.exists() {
        if !matching_worktree(&repo_path, &worktree_path, &branch_name)? {
            return Err("Destination already exists and does not match this worktree".into());
        }
        exclude_generated_files(&worktree_path)?;
        return Ok(WorktreeAddResult {
            output: format!("Worktree already exists at {}", worktree_path),
            warning: None,
            from_default_branch: false,
        });
    }

    // 1. Fetch latest from origin so the new branch starts from up-to-date main. Best-effort:
    //    when origin is unreachable (offline, GitHub down, expired credentials) we branch from
    //    the local repo instead of refusing to create the worktree.
    let fetch_error = run_fetch(
        git_command().args(["-C", &repo_path, "fetch", "origin"]),
        FETCH_TIMEOUT,
    )
    .err();

    // 2. Detect default branch (main/master/etc.)
    let default_branch = detect_default_branch(&repo_path);
    let remote_start = base
        .clone()
        .unwrap_or_else(|| format!("origin/{}", default_branch));

    // 3. Resolve the start point, degrading to local refs when the remote one is unavailable
    let explicit_base = base.is_some();
    let start_point = match base {
        Some(base) if ref_resolves(&repo_path, &base) => Some(base),
        Some(base) => return Err(format!("The base {base} does not exist in {repo_path}")),
        None => pick_start_point(&default_branch, |candidate| {
            ref_resolves(&repo_path, candidate)
        }),
    }
    .ok_or_else(|| match &fetch_error {
        Some(err) => format!(
            "Failed to fetch from origin and found no local {} to branch from: {}",
            default_branch, err
        ),
        None => format!(
            "Found no commit to branch from (tried {}, {}, HEAD)",
            remote_start, default_branch
        ),
    })?;

    let default_start = !explicit_base && start_point != "HEAD";
    let warning = match (&fetch_error, start_point == remote_start) {
        (None, true) => None,
        (Some(err), _) => Some(format!(
            "could not reach origin — branched from {}, which may be stale ({})",
            start_point, err
        )),
        (None, false) => Some(format!(
            "{} not found — branched from {}",
            remote_start, start_point
        )),
    };

    let existing_branch_warning = || {
        fetch_error.as_ref().map(|err| {
            format!(
                "could not reach origin — {} may be behind ({})",
                branch_name, err
            )
        })
    };
    let finish = |output: String, warning: Option<String>, from_default_branch: bool| {
        exclude_generated_files(&worktree_path)?;
        remember_checkout(cache_root, &repo_path, &worktree_path);
        Ok(WorktreeAddResult {
            output,
            warning,
            from_default_branch,
        })
    };

    let branch_exists =
        cache_root.is_some() && ref_resolves(&repo_path, &format!("refs/heads/{branch_name}"));
    let cache_start = (!branch_exists).then_some(start_point.as_str());
    if let Some(output) = add_from_checkout_cache(
        cache_root,
        &repo_path,
        &worktree_path,
        &branch_name,
        cache_start,
    ) {
        let warning = if branch_exists {
            existing_branch_warning()
        } else {
            warning
        };
        return finish(output, warning, default_start && !branch_exists);
    }

    // 4. Create worktree with new branch based on the resolved start point
    let output = git_command()
        .args([
            "-C",
            &repo_path,
            "worktree",
            "add",
            &worktree_path,
            "-b",
            &branch_name,
            &start_point,
        ])
        .output()
        .map_err(|e| format!("Failed to execute git: {}", e))?;

    if output.status.success() {
        return finish(
            String::from_utf8_lossy(&output.stdout).to_string(),
            warning,
            default_start,
        );
    }

    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if !stderr.contains("already exists") {
        return Err(stderr);
    }

    // The branch already exists, so check it out into the worktree instead
    let output2 = git_command()
        .args([
            "-C",
            &repo_path,
            "worktree",
            "add",
            &worktree_path,
            &branch_name,
        ])
        .output()
        .map_err(|e| format!("Failed to execute git: {}", e))?;

    if output2.status.success() {
        // The start point never applied to an existing branch, so only a failed fetch is worth
        // reporting here.
        finish(
            String::from_utf8_lossy(&output2.stdout).to_string(),
            existing_branch_warning(),
            false,
        )
    } else {
        Err(String::from_utf8_lossy(&output2.stderr).to_string())
    }
}

const AGENT_WORKTREES_DIR: &str = ".claude/worktrees";

fn copy_missing_configs(src: &Path, dst: &Path, skipped: &Path) -> std::io::Result<bool> {
    if src.starts_with(skipped)
        || dst
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        || (dst.exists() && !(src.is_dir() && dst.is_dir()))
    {
        return Ok(false);
    }
    if src.is_dir() {
        let mut copied = !dst.exists();
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copied |= copy_missing_configs(&entry.path(), &dst.join(entry.file_name()), skipped)?;
        }
        Ok(copied)
    } else {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst)?;
        Ok(true)
    }
}

/// Copy gitignored local config from the base repo into a new worktree: the repo-relative `paths`
/// plus the files `.worktreeinclude` selects, or `fallback_paths` when the repository has none.
/// Preserves existing files and fills missing directory entries, and never copies Claude Code's
/// agent worktrees. Returns the paths actually copied.
#[tauri::command]
pub async fn copy_local_configs(
    source_repo: String,
    worktree_path: String,
    paths: Vec<String>,
    fallback_paths: Vec<String>,
) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let included = super::scripts::include_paths(Path::new(&source_repo))?;
        let paths = paths
            .into_iter()
            .chain(included.unwrap_or(fallback_paths))
            .collect();
        copy_local_configs_blocking(source_repo, worktree_path, paths)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

fn copy_local_configs_blocking(
    source_repo: String,
    worktree_path: String,
    paths: Vec<String>,
) -> Result<Vec<String>, String> {
    let src_root = std::path::Path::new(&source_repo);
    let dst_root = std::path::Path::new(&worktree_path);
    let agent_worktrees = src_root.join(AGENT_WORKTREES_DIR);
    let mut copied = Vec::new();

    for rel in paths {
        // Guard against absolute paths and traversal escaping the repo root.
        if rel.is_empty() || std::path::Path::new(&rel).is_absolute() || rel.contains("..") {
            continue;
        }

        let src = src_root.join(&rel);
        let dst = dst_root.join(&rel);

        if src.exists()
            && copy_missing_configs(&src, &dst, &agent_worktrees)
                .map_err(|e| format!("Failed to copy {}: {}", rel, e))?
        {
            copied.push(rel);
        }
    }

    Ok(copied)
}

#[tauri::command]
pub async fn git_worktree_remove(
    repo_path: String,
    worktree_path: String,
    force: Option<bool>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        remove_worktree(&repo_path, &worktree_path, force)
            .map_err(|error| worktree_failure("remove", &worktree_path, &error))
    })
    .await
    .map_err(|e| format!("Failed to remove worktree: {}", e))?
}

fn remove_worktree(
    repo_path: &str,
    worktree_path: &str,
    force: Option<bool>,
) -> Result<String, String> {
    let wt_path = std::path::Path::new(&worktree_path);

    if !wt_path.exists() {
        // Directory already gone — prune stale git worktree references
        let _ = git_command()
            .args(["-C", repo_path, "worktree", "prune"])
            .output();
        return Ok("Worktree directory already removed".to_string());
    }

    let mut command = git_command();
    command.args(["-C", repo_path, "worktree", "remove", worktree_path]);
    if force.unwrap_or(false) {
        command.arg("--force");
    }
    let output = command
        .output()
        .map_err(|e| format!("Failed to execute git: {}", e))?;

    if output.status.success() {
        Ok("Worktree removed successfully".to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        Err(stderr)
    }
}

#[derive(Serialize, Clone)]
pub struct WorktreeStatus {
    pub ahead: i32,
    pub behind: i32,
    pub dirty: bool,
    pub last_commit_epoch: i64,
}

fn compute_worktree_status(worktree_path: &str, upstream: &str) -> WorktreeStatus {
    let (ahead, behind) = if let Ok(output) = git_command()
        .args([
            "-C",
            worktree_path,
            "rev-list",
            "--left-right",
            "--count",
            &format!("HEAD...{}", upstream),
        ])
        .output()
    {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let parts: Vec<&str> = text.split('\t').collect();
            if parts.len() == 2 {
                (parts[0].parse().unwrap_or(0), parts[1].parse().unwrap_or(0))
            } else {
                (0, 0)
            }
        } else {
            (0, 0)
        }
    } else {
        (0, 0)
    };

    let dirty = if let Ok(output) = git_command()
        .args([
            "--no-optional-locks",
            "-C",
            worktree_path,
            "status",
            "--porcelain",
        ])
        .output()
    {
        output.status.success() && !String::from_utf8_lossy(&output.stdout).trim().is_empty()
    } else {
        false
    };

    let last_commit_epoch = if let Ok(output) = git_command()
        .args(["-C", worktree_path, "log", "-1", "--format=%ct"])
        .output()
    {
        if output.status.success() {
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse()
                .unwrap_or(0)
        } else {
            0
        }
    } else {
        0
    };

    WorktreeStatus {
        ahead,
        behind,
        dirty,
        last_commit_epoch,
    }
}

#[tauri::command(async)]
pub fn git_worktree_status(
    worktree_path: String,
    repo_path: String,
) -> Result<WorktreeStatus, String> {
    let default_branch = detect_default_branch(&repo_path);
    let upstream = format!("origin/{}", default_branch);
    Ok(compute_worktree_status(&worktree_path, &upstream))
}

#[tauri::command]
pub async fn git_worktree_status_batch(
    worktree_paths: Vec<String>,
    repo_path: String,
) -> Result<HashMap<String, WorktreeStatus>, String> {
    let upstream = tauri::async_runtime::spawn_blocking(move || {
        format!("origin/{}", detect_default_branch(&repo_path))
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?;
    let pending: Vec<_> = worktree_paths
        .into_iter()
        .map(|path| tauri::async_runtime::spawn(worktree_status_in_turn(path, upstream.clone())))
        .collect();
    let mut statuses = HashMap::new();
    for status in pending {
        let (path, status) = status
            .await
            .and_then(|status| status)
            .map_err(|e| format!("Task failed: {}", e))?;
        statuses.insert(path, status);
    }
    Ok(statuses)
}

/// Shared by every repository, so a workspace with many of them does not multiply the processes.
static STATUS_TURNS: Semaphore = Semaphore::const_new(4);

async fn worktree_status_in_turn(
    path: String,
    upstream: String,
) -> tauri::Result<(String, WorktreeStatus)> {
    let _turn = STATUS_TURNS.acquire().await;
    tauri::async_runtime::spawn_blocking(move || {
        let status = compute_worktree_status(&path, &upstream);
        (path, status)
    })
    .await
}

#[tauri::command]
pub async fn git_remote_url(repo_path: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let output = git_command()
            .args(["-C", &repo_path, "remote", "get-url", "origin"])
            .output()
            .map_err(|e| format!("Failed to get remote URL: {}", e))?;

        if output.status.success() {
            let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
            // Convert SSH URL to HTTPS: git@github.com:org/repo.git -> https://github.com/org/repo
            if url.starts_with("git@") {
                let cleaned = url.trim_end_matches(".git");
                Ok(cleaned.replace(":", "/").replace("git@", "https://"))
            } else {
                Ok(url.trim_end_matches(".git").to_string())
            }
        } else {
            Err(String::from_utf8_lossy(&output.stderr).to_string())
        }
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

#[tauri::command(async)]
pub fn git_worktree_list(repo_path: String) -> Result<Vec<WorktreeInfo>, String> {
    let output = git_command()
        .args(["-C", &repo_path, "worktree", "list", "--porcelain"])
        .output()
        .map_err(|e| format!("Failed to execute git: {}", e))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut worktrees = Vec::new();
    let mut current_path = String::new();
    let mut current_head = String::new();
    let mut current_branch = String::new();
    let mut is_bare = false;

    for line in stdout.lines() {
        if line.starts_with("worktree ") {
            if !current_path.is_empty() {
                worktrees.push(WorktreeInfo {
                    path: current_path.clone(),
                    branch: current_branch.clone(),
                    head: current_head.clone(),
                    bare: is_bare,
                });
            }
            current_path = line.strip_prefix("worktree ").unwrap_or("").to_string();
            current_head = String::new();
            current_branch = String::new();
            is_bare = false;
        } else if line.starts_with("HEAD ") {
            current_head = line.strip_prefix("HEAD ").unwrap_or("").to_string();
        } else if line.starts_with("branch ") {
            current_branch = line
                .strip_prefix("branch refs/heads/")
                .unwrap_or(line.strip_prefix("branch ").unwrap_or(""))
                .to_string();
        } else if line == "bare" {
            is_bare = true;
        }
    }

    // Push the last worktree
    if !current_path.is_empty() {
        worktrees.push(WorktreeInfo {
            path: current_path,
            branch: current_branch,
            head: current_head,
            bare: is_bare,
        });
    }

    Ok(worktrees)
}

/// Slugify a string to lowercase `[a-z0-9-]`, collapsing runs of other chars into `-`.
fn slugify(input: &str) -> String {
    let mut s: String = input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    s.trim_matches('-').to_string()
}

/// Derive a short username slug used to namespace manual (non-Linear) worktrees, from the
/// repo's git identity (`user.email` local-part, then `user.name`). Falls back to `"local"`.
fn git_user_slug_internal(repo_path: &str) -> String {
    let read = |key: &str| -> Option<String> {
        let out = git_command()
            .args(["-C", repo_path, "config", key])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if v.is_empty() {
            None
        } else {
            Some(v)
        }
    };

    if let Some(slug) = read("user.email")
        .and_then(|e| e.split('@').next().map(str::to_string))
        .map(|local| slugify(&local))
        .filter(|s| !s.is_empty())
    {
        return slug;
    }

    read("user.name")
        .map(|n| slugify(&n))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local".to_string())
}

#[tauri::command(async)]
pub fn git_user_slug(repo_path: String) -> Result<String, String> {
    Ok(git_user_slug_internal(&repo_path))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedWorktree {
    pub branch_name: String,
    pub path: String,
}

/// Sanitize a user-typed branch name into a git-safe suffix: trim, turn whitespace into
/// `-`, and collapse repeated/edge slashes. Keeps `/`, `.`, `_`, `-`, and alphanumerics.
fn sanitize_branch_input(raw: &str) -> String {
    let mut s: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .collect();
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    s.trim_matches('/').to_string()
}

fn branch_exists(repo_path: &str, branch: &str) -> bool {
    git_command()
        .args([
            "-C",
            repo_path,
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Resolve a namespaced destination, reusing matching unowned worktrees.
#[tauri::command]
pub async fn resolve_manual_worktree(
    repo_path: String,
    worktree_base_path: String,
    raw_name: String,
    owned_paths: Vec<String>,
) -> Result<ResolvedWorktree, String> {
    tauri::async_runtime::spawn_blocking(move || {
        resolve_manual_worktree_blocking(repo_path, worktree_base_path, raw_name, owned_paths)
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?
}

fn resolve_manual_worktree_blocking(
    repo_path: String,
    worktree_base_path: String,
    raw_name: String,
    owned_paths: Vec<String>,
) -> Result<ResolvedWorktree, String> {
    let sanitized = sanitize_branch_input(&raw_name);
    if sanitized.is_empty() {
        return Err("Branch name is empty".to_string());
    }
    let slug = git_user_slug_internal(&repo_path);
    let base_branch = format!("{slug}/{sanitized}");

    let owned = owned_paths
        .iter()
        .map(|path| super::validation::resolved_path(Path::new(path)))
        .collect::<Result<Vec<_>, _>>()?;
    let mut n: u32 = 1;
    loop {
        let candidate = if n == 1 {
            base_branch.clone()
        } else {
            format!("{base_branch}-{n}")
        };
        let path = format!("{worktree_base_path}/{candidate}");
        let unowned = !owned.contains(&super::validation::resolved_path(Path::new(&path))?);
        if unowned
            && ((!Path::new(&path).exists() && !branch_exists(&repo_path, &candidate))
                || matching_worktree(&repo_path, &path, &candidate)?)
        {
            return Ok(ResolvedWorktree {
                branch_name: candidate,
                path,
            });
        }
        n += 1;
        if n > 1000 {
            return Err("Could not find a unique worktree name".to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEXT_REPO_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    struct TestRepo(std::path::PathBuf);

    impl TestRepo {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "wm-git-exclude-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT_REPO_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            let repo = Self(path);
            repo.git(&["init", "--initial-branch=main"]);
            repo.git(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ]);
            repo
        }

        fn git(&self, args: &[&str]) {
            let output = git_command()
                .arg("-C")
                .arg(&self.0)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    impl Drop for TestRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn manual_creation_reuses_unowned_worktrees_and_preserves_changes() {
        let repo = TestRepo::new();
        let root = repo.0.to_string_lossy().into_owned();
        let base = repo.0.join("worktrees").to_string_lossy().into_owned();
        let first =
            resolve_manual_worktree_blocking(root.clone(), base.clone(), "feature".into(), vec![])
                .unwrap();
        repo.git(&["worktree", "add", "-b", &first.branch_name, &first.path]);
        let local = Path::new(&first.path).join("local-file");
        std::fs::write(&local, "keep").unwrap();
        let reused =
            resolve_manual_worktree_blocking(root.clone(), base.clone(), "feature".into(), vec![])
                .unwrap();
        assert_eq!(reused.path, first.path);
        let added =
            worktree_add_blocking(root.clone(), reused.path, reused.branch_name, None, None)
                .unwrap();
        assert!(!added.from_default_branch);
        assert_eq!(std::fs::read_to_string(local).unwrap(), "keep");
        let owned =
            resolve_manual_worktree_blocking(root, base, "feature".into(), vec![first.path])
                .unwrap();
        assert_eq!(owned.branch_name, format!("{}-2", first.branch_name));
    }

    #[test]
    fn app_tests_ignore_the_git_config_and_profiles_of_the_machine() {
        let command = git_command();
        let global_config = command
            .get_envs()
            .find(|(name, _)| *name == "GIT_CONFIG_GLOBAL");
        assert_eq!(global_config.unwrap().1.unwrap(), "/dev/null");
        let homes = crate::commands::login_shell::test_home();
        assert!(homes
            .iter()
            .all(|home| home.is_some_and(|(_, path)| path == "/nonexistent")));
    }

    #[test]
    fn a_fetch_that_never_answers_is_stopped() {
        let started = Instant::now();
        let error = run_fetch(
            Command::new("/bin/sleep").arg("600"),
            Duration::from_millis(50),
        );
        assert_eq!(error, Err("no answer after 0s".into()));
        assert!(started.elapsed() < Duration::from_secs(60));
    }

    #[test]
    fn a_worktree_failure_keeps_the_reason_without_progress_or_credentials() {
        let stderr = "Preparing worktree (new branch 'x')\n\
            fatal: unable to access 'https://user:pw@example.com/r/'\n";
        assert_eq!(
            worktree_failure("create", "/wt/x", stderr),
            "fatal: unable to access 'https://<redacted>@example.com/r/'"
        );
        assert_eq!(
            worktree_failure("create", "/wt/x", "\n"),
            "Git did not say why"
        );
    }

    #[test]
    fn a_failed_fetch_reports_its_first_error_line() {
        let script = "echo 'fatal: no remote' >&2; echo more >&2; exit 1";
        let error = run_fetch(
            Command::new("/bin/sh").args(["-c", script]),
            Duration::from_secs(60),
        );
        assert_eq!(error, Err("fatal: no remote".into()));
    }

    #[test]
    fn a_new_worktree_starts_from_the_fetched_default_branch() {
        let origin = TestRepo::new();
        let repo = TestRepo::new();
        repo.git(&["remote", "add", "origin", origin.0.to_str().unwrap()]);
        let path = repo.0.join("worktrees").join("feature");
        let added = worktree_add_blocking(
            repo.0.to_string_lossy().into_owned(),
            path.to_string_lossy().into_owned(),
            "feature".into(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(added.warning, None);
        assert!(added.from_default_branch);
        assert!(path.join(".git").exists());
    }

    #[test]
    fn a_status_batch_reports_every_worktree() {
        let repo = TestRepo::new();
        let root = repo.0.to_string_lossy().into_owned();
        let paths: Vec<String> = (0..6)
            .map(|index| {
                let path = repo.0.join(format!("linked-{index}"));
                let path = path.to_string_lossy().into_owned();
                repo.git(&["worktree", "add", "-b", &format!("b{index}"), &path]);
                path
            })
            .collect();
        std::fs::write(Path::new(&paths[4]).join("new"), "x").unwrap();
        let statuses =
            tauri::async_runtime::block_on(git_worktree_status_batch(paths.clone(), root)).unwrap();
        assert_eq!(statuses.len(), paths.len());
        for (index, path) in paths.iter().enumerate() {
            assert_eq!(statuses[path].dirty, index == 4, "{path}");
        }
    }

    #[test]
    fn manual_creation_skips_mismatched_destinations() {
        let repo = TestRepo::new();
        let root = repo.0.to_string_lossy().into_owned();
        let base = repo.0.join("worktrees").to_string_lossy().into_owned();
        let first =
            resolve_manual_worktree_blocking(root.clone(), base.clone(), "feature".into(), vec![])
                .unwrap();
        repo.git(&["worktree", "add", "-b", "unrelated", &first.path]);
        assert!(worktree_add_blocking(
            root.clone(),
            first.path.clone(),
            first.branch_name.clone(),
            None,
            None
        )
        .is_err());
        let next = resolve_manual_worktree_blocking(root, base, "feature".into(), vec![]).unwrap();
        assert_eq!(next.branch_name, format!("{}-2", first.branch_name));
    }

    #[test]
    fn linked_repositories_share_creation_lock_but_independent_repos_do_not() {
        let repo = TestRepo::new();
        let other = TestRepo::new();
        let linked = repo.0.join("linked");
        repo.git(&["worktree", "add", "-b", "linked", linked.to_str().unwrap()]);
        let root_lock = worktree_lock(repo.0.to_str().unwrap()).unwrap();
        let linked_lock = worktree_lock(linked.to_str().unwrap()).unwrap();
        let other_lock = worktree_lock(other.0.to_str().unwrap()).unwrap();
        let _guard = root_lock.lock().unwrap();
        assert!(linked_lock.try_lock().is_err());
        assert!(other_lock.try_lock().is_ok());
    }

    #[test]
    fn config_copy_command_selects_includes_or_fallbacks_and_always_copies_editor_config() {
        let repo = TestRepo::new();
        std::fs::write(repo.0.join(".gitignore"), ".env*\n").unwrap();
        for file in [".editor", ".env", ".env.selected", ".env.unselected"] {
            std::fs::write(repo.0.join(file), file).unwrap();
        }
        for (name, selection, expected) in [
            ("fallback", None, vec![".editor", ".env"]),
            (
                "selected",
                Some(".env.selected\n"),
                vec![".editor", ".env.selected"],
            ),
            ("empty", Some(""), vec![".editor"]),
        ] {
            if let Some(selection) = selection {
                std::fs::write(repo.0.join(".worktreeinclude"), selection).unwrap();
            }
            let target = repo.0.join(name);
            let copied = tauri::async_runtime::block_on(copy_local_configs(
                repo.0.to_string_lossy().into_owned(),
                target.to_string_lossy().into_owned(),
                vec![".editor".into()],
                vec![".env".into()],
            ))
            .unwrap();
            assert_eq!(copied, expected);
            for file in [".editor", ".env", ".env.selected", ".env.unselected"] {
                assert_eq!(target.join(file).exists(), expected.contains(&file));
            }
        }
    }

    #[test]
    fn config_copy_fills_partial_directories_without_overwriting_files() {
        let repo = TestRepo::new();
        let source = repo.0.join("source");
        let target = repo.0.join("target");
        std::fs::create_dir_all(source.join(".config")).unwrap();
        std::fs::create_dir_all(target.join(".config")).unwrap();
        std::fs::write(source.join(".config/existing"), "source").unwrap();
        std::fs::write(source.join(".config/missing"), "fill").unwrap();
        std::fs::write(target.join(".config/existing"), "user").unwrap();
        let copy = || {
            copy_local_configs_blocking(
                source.to_string_lossy().into_owned(),
                target.to_string_lossy().into_owned(),
                vec![".config".into()],
            )
            .unwrap()
        };
        assert_eq!(copy(), vec![".config"]);
        assert_eq!(
            std::fs::read_to_string(target.join(".config/existing")).unwrap(),
            "user"
        );
        assert_eq!(
            std::fs::read_to_string(target.join(".config/missing")).unwrap(),
            "fill"
        );
        assert!(copy().is_empty());
        std::fs::remove_file(target.join(".config/missing")).unwrap();
        std::os::unix::fs::symlink(source.join("absent"), target.join(".config/missing")).unwrap();
        assert!(copy().is_empty());
        assert!(!source.join("absent").exists());
    }

    #[test]
    fn config_copy_skips_claude_code_agent_worktrees() {
        let repo = TestRepo::new();
        let source = repo.0.join("source");
        let target = repo.0.join("target");
        std::fs::create_dir_all(source.join(".claude/worktrees/agent")).unwrap();
        std::fs::write(source.join(".claude/settings.local.json"), "{}").unwrap();
        std::fs::write(source.join(".claude/worktrees/agent/file"), "checkout").unwrap();
        let copied = copy_local_configs_blocking(
            source.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
            vec![".claude".into(), ".claude/worktrees/agent".into()],
        )
        .unwrap();
        assert_eq!(copied, vec![".claude"]);
        assert!(target.join(".claude/settings.local.json").exists());
        assert!(!target.join(".claude/worktrees").exists());
    }

    #[test]
    fn removal_requires_force_for_local_changes_and_preserves_the_branch() {
        let repo = TestRepo::new();
        let worktree = repo.0.join("linked");
        let root = repo.0.to_string_lossy().into_owned();
        let path = worktree.to_string_lossy().into_owned();
        worktree_add_blocking(root.clone(), path.clone(), "feature".into(), None, None).unwrap();
        std::fs::write(worktree.join("uncommitted"), "keep me").unwrap();
        let refused =
            tauri::async_runtime::block_on(git_worktree_remove(root.clone(), path.clone(), None))
                .unwrap_err();
        assert!(
            refused.contains("contains modified or untracked files"),
            "{refused}"
        );
        assert!(worktree.join("uncommitted").exists());
        remove_worktree(&root, &path, Some(true)).unwrap();
        assert!(!worktree.exists());
        assert!(ref_resolves(&root, "refs/heads/feature"));
        remove_worktree(&root, &path, None).unwrap();
    }

    #[test]
    fn new_branches_start_from_the_requested_base() {
        let repo = TestRepo::new();
        let root = repo.0.to_string_lossy().into_owned();
        repo.git(&["branch", "develop"]);
        repo.git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "ahead of develop",
        ]);
        let path = repo.0.join("based").to_string_lossy().into_owned();
        let added = worktree_add_blocking(
            root.clone(),
            path.clone(),
            "based".into(),
            Some("develop".into()),
            None,
        )
        .unwrap();
        assert!(!added.from_default_branch);
        let head = |reference: &str| {
            let output = git_command()
                .args(["-C", &root, "rev-parse", reference])
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        assert_eq!(head("based"), head("develop"));
        let missing = repo.0.join("missing").to_string_lossy().into_owned();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let added = tauri::async_runtime::block_on(git_worktree_add(
            app.handle().clone(),
            root.clone(),
            missing,
            "other".into(),
            Some("gone".into()),
        ));
        assert_eq!(
            added.err(),
            Some(format!("The base gone does not exist in {root}"))
        );
    }

    #[test]
    fn a_branch_started_from_head_is_not_reported_as_from_the_default_branch() {
        let repo = TestRepo::new();
        repo.git(&["branch", "-m", "trunk"]);
        let path = repo.0.join("from-head").to_string_lossy().into_owned();
        let added = worktree_add_blocking(
            repo.0.to_string_lossy().into_owned(),
            path,
            "from-head".into(),
            None,
            None,
        )
        .unwrap();
        assert!(!added.from_default_branch);
    }

    #[test]
    fn removal_does_not_claim_to_delete_an_unregistered_directory() {
        let repo = TestRepo::new();
        let other = repo.0.join("ordinary-folder");
        std::fs::create_dir(&other).unwrap();
        assert!(remove_worktree(
            &repo.0.to_string_lossy(),
            &other.to_string_lossy(),
            Some(true)
        )
        .is_err());
        assert!(other.exists());
    }

    #[test]
    fn worktree_creation_excludes_generated_files_for_new_and_existing_branches() {
        for existing_branch in [false, true] {
            let repo = TestRepo::new();
            if existing_branch {
                repo.git(&["branch", "feature"]);
            }
            let worktree = repo.0.join("linked worktree");
            let path = worktree.to_str().unwrap();
            let added = worktree_add_blocking(
                repo.0.to_str().unwrap().into(),
                path.into(),
                "feature".into(),
                None,
                None,
            )
            .unwrap();
            assert_eq!(added.from_default_branch, !existing_branch);
            assert!(worktree.join(".git").is_file());
            for file in [
                ".vscode/tasks.json",
                ".vscode/wm-start-claude.sh",
                ".vscode/.wm-claude-session-init",
                ".zed/wm-start-claude.sh",
                ".zed/.wm-claude-session-init",
                ".wm-claude-session-init",
            ] {
                let file = worktree.join(file);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, "generated").unwrap();
            }
            assert!(!compute_worktree_status(path, "HEAD").dirty);
            std::fs::write(worktree.join(".vscode/settings.json"), "user config").unwrap();
            assert!(compute_worktree_status(path, "HEAD").dirty);
            std::fs::remove_file(worktree.join(".vscode/settings.json")).unwrap();
            let output = git_command()
                .args(["-C", path, "add", "-f", ".vscode/tasks.json"])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert!(compute_worktree_status(path, "HEAD").dirty);
        }
    }

    #[test]
    fn exclusions_preserve_existing_rules_and_are_idempotent_on_reuse() {
        let repo = TestRepo::new();
        let path = repo.0.to_str().unwrap();
        let exclude = repo.0.join(".git/info/exclude");
        let original = "# user rules\n/local-only\n/.vscode/tasks.json";
        std::fs::write(&exclude, original).unwrap();
        worktree_add_blocking(path.into(), path.into(), "main".into(), None, None).unwrap();
        let contents = std::fs::read_to_string(&exclude).unwrap();
        assert!(contents.starts_with(&format!("{original}\n")));
        assert_eq!(contents.matches("/.vscode/tasks.json").count(), 1);
        worktree_add_blocking(path.into(), path.into(), "main".into(), None, None).unwrap();
        assert_eq!(std::fs::read_to_string(&exclude).unwrap(), contents);
        std::fs::remove_dir_all(exclude.parent().unwrap()).unwrap();
        exclude_generated_files(path).unwrap();
        assert!(exclude.exists());
    }

    #[cfg(target_os = "macos")]
    fn add_through_checkout_cache(repo: &TestRepo, branch: &str) -> (PathBuf, bool) {
        let root = repo.0.to_string_lossy().into_owned();
        let cache = repo.0.join("checkout-cache");
        let add = |name: &str| {
            let path = repo.0.join("worktrees").join(name);
            let added = worktree_add_blocking(
                root.clone(),
                path.to_string_lossy().into_owned(),
                name.into(),
                None,
                Some(&cache),
            )
            .unwrap();
            (path, added.from_default_branch)
        };
        add("cached");
        let entry = std::fs::read_dir(cache.read_dir().unwrap().next().unwrap().unwrap().path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::write(entry.join("files/from-cache"), "marker").unwrap();
        let (worktree, from_default_branch) = add(branch);
        assert!(worktree.join("from-cache").exists());
        let tracked_changes = git_command()
            .args([
                "-C",
                worktree.to_str().unwrap(),
                "status",
                "--porcelain",
                "--untracked-files=no",
            ])
            .output()
            .unwrap();
        assert!(tracked_changes.status.success() && tracked_changes.stdout.is_empty());
        (worktree, from_default_branch)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn creation_clones_new_branches_from_cached_checkouts() {
        let repo = TestRepo::new();
        let (worktree, from_default_branch) = add_through_checkout_cache(&repo, "feature");
        assert!(from_default_branch);
        assert!(ref_resolves(repo.0.to_str().unwrap(), "refs/heads/feature"));
        assert!(worktree.join(".git").is_file());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn creation_clones_existing_branches_from_cached_checkouts() {
        let repo = TestRepo::new();
        repo.git(&["branch", "existing"]);
        let (_, from_default_branch) = add_through_checkout_cache(&repo, "existing");
        assert!(!from_default_branch);
    }

    #[test]
    fn the_clone_checkouts_preference_turns_the_checkout_cache_off() {
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        assert_eq!(
            checkout_cache_root(app.handle()),
            default_checkout_cache_root()
        );
        app.store_builder(PREFERENCES_STORE)
            .disable_auto_save()
            .build()
            .unwrap()
            .set(CLONE_CHECKOUTS_KEY, false);
        assert_eq!(checkout_cache_root(app.handle()), None);
    }

    #[test]
    fn exclusions_report_invalid_repository() {
        let repo = TestRepo::new();
        std::fs::remove_dir_all(repo.0.join(".git")).unwrap();
        assert!(exclude_generated_files(repo.0.to_str().unwrap()).is_err());
    }

    #[test]
    fn slugify_lowercases_and_collapses() {
        assert_eq!(slugify("Pedro.Bahamondes"), "pedro-bahamondes");
        assert_eq!(slugify("  --John__Doe-- "), "john-doe");
        assert_eq!(slugify("a@@@b"), "a-b");
    }

    #[test]
    fn pick_start_point_falls_back_to_local_refs() {
        assert_eq!(
            pick_start_point("main", |_| true).as_deref(),
            Some("origin/main")
        );
        assert_eq!(
            pick_start_point("main", |r| r != "origin/main").as_deref(),
            Some("main")
        );
        assert_eq!(
            pick_start_point("main", |r| r == "HEAD").as_deref(),
            Some("HEAD")
        );
        assert_eq!(pick_start_point("main", |_| false), None);
    }

    #[test]
    fn first_line_takes_first_non_empty_line() {
        assert_eq!(
            first_line("\n  fatal: could not read from remote \nmore"),
            "fatal: could not read from remote"
        );
        assert_eq!(first_line("   "), "unknown error");
    }

    #[test]
    fn sanitize_branch_input_normalizes() {
        assert_eq!(sanitize_branch_input("  my fix  "), "my-fix");
        assert_eq!(sanitize_branch_input("/feature//x/"), "feature/x");
        assert_eq!(
            sanitize_branch_input("feature/my-branch"),
            "feature/my-branch"
        );
    }
}
