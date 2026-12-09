//! CPU and memory per task, sampled only while someone asks for it. A process belongs to the task
//! whose worktree holds its working directory; one outside every worktree belongs to the task of
//! its nearest such ancestor, so editors and servers that change directory still count.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRoots {
    pub task_id: String,
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskResources {
    pub task_id: String,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub processes: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceSnapshot {
    pub used_memory_bytes: u64,
    pub total_memory_bytes: u64,
    pub tasks: Vec<TaskResources>,
}

#[derive(Clone)]
struct ProcessSample {
    parent: Option<u32>,
    cwd: Option<PathBuf>,
    cpu_percent: f32,
    memory_bytes: u64,
}

/// Kept between calls: CPU usage is measured against the previous refresh.
static SYSTEM: Mutex<Option<System>> = Mutex::new(None);

#[tauri::command]
pub async fn resource_snapshot(tasks: Vec<TaskRoots>) -> Result<ResourceSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || snapshot(&tasks))
        .await
        .map_err(|error| error.to_string())
}

fn snapshot(tasks: &[TaskRoots]) -> ResourceSnapshot {
    let mut guard = SYSTEM.lock().unwrap_or_else(PoisonError::into_inner);
    let system = guard.get_or_insert_with(System::new);
    system.refresh_memory();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_cwd(UpdateKind::OnlyIfNotSet),
    );
    let processes = system
        .processes()
        .iter()
        .map(|(pid, process)| {
            (
                pid.as_u32(),
                ProcessSample {
                    parent: process.parent().map(Pid::as_u32),
                    cwd: process.cwd().map(Path::to_path_buf),
                    cpu_percent: process.cpu_usage(),
                    memory_bytes: process.memory(),
                },
            )
        })
        .collect();
    ResourceSnapshot {
        used_memory_bytes: system.used_memory(),
        total_memory_bytes: system.total_memory(),
        tasks: attribute(&processes, &resolved(tasks)),
    }
}

/// Worktree paths as the kernel reports working directories: absolute and with symlinks resolved.
fn resolved(tasks: &[TaskRoots]) -> Vec<TaskRoots> {
    tasks
        .iter()
        .map(|task| TaskRoots {
            task_id: task.task_id.clone(),
            paths: task
                .paths
                .iter()
                .filter(|path| path.is_absolute())
                .map(|path| dunce::canonicalize(path).unwrap_or_else(|_| path.clone()))
                .collect(),
        })
        .collect()
}

fn attribute(processes: &HashMap<u32, ProcessSample>, tasks: &[TaskRoots]) -> Vec<TaskResources> {
    let mut totals: Vec<TaskResources> = tasks
        .iter()
        .map(|task| TaskResources {
            task_id: task.task_id.clone(),
            ..TaskResources::default()
        })
        .collect();
    let mut owners = HashMap::new();
    for (&pid, process) in processes {
        if let Some(index) = owner(pid, processes, tasks, &mut owners) {
            let total = &mut totals[index];
            total.cpu_percent += process.cpu_percent;
            total.memory_bytes += process.memory_bytes;
            total.processes += 1;
        }
    }
    totals
}

/// The task owning `pid`, walking up its ancestors; memoized so each process is resolved once.
fn owner(
    pid: u32,
    processes: &HashMap<u32, ProcessSample>,
    tasks: &[TaskRoots],
    owners: &mut HashMap<u32, Option<usize>>,
) -> Option<usize> {
    let mut chain = Vec::new();
    let mut current = Some(pid);
    let found = loop {
        let Some(pid) = current else { break None };
        if let Some(&known) = owners.get(&pid) {
            break known;
        }
        if chain.contains(&pid) {
            break None;
        }
        chain.push(pid);
        let Some(process) = processes.get(&pid) else {
            break None;
        };
        if let Some(index) = process
            .cwd
            .as_deref()
            .and_then(|cwd| task_holding(cwd, tasks))
        {
            break Some(index);
        }
        current = process.parent;
    };
    for pid in chain {
        owners.insert(pid, found);
    }
    found
}

/// The task with the deepest worktree containing `cwd`.
fn task_holding(cwd: &Path, tasks: &[TaskRoots]) -> Option<usize> {
    tasks
        .iter()
        .enumerate()
        .flat_map(|(index, task)| task.paths.iter().map(move |path| (index, path)))
        .filter(|(_, path)| cwd.starts_with(path))
        .max_by_key(|(_, path)| path.components().count())
        .map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(parent: Option<u32>, cwd: Option<&str>, memory_bytes: u64) -> ProcessSample {
        ProcessSample {
            parent,
            cwd: cwd.map(PathBuf::from),
            cpu_percent: 1.5,
            memory_bytes,
        }
    }

    fn roots(task_id: &str, paths: &[&str]) -> TaskRoots {
        TaskRoots {
            task_id: task_id.to_string(),
            paths: paths.iter().map(PathBuf::from).collect(),
        }
    }

    fn usage(
        task_id: &str,
        cpu_percent: f32,
        memory_bytes: u64,
        processes: usize,
    ) -> TaskResources {
        TaskResources {
            task_id: task_id.to_string(),
            cpu_percent,
            memory_bytes,
            processes,
        }
    }

    #[test]
    fn processes_inside_a_worktree_count_for_its_task() {
        let processes = HashMap::from([
            (10, sample(None, Some("/wt/a/src"), 100)),
            (11, sample(None, Some("/wt/b"), 200)),
            (12, sample(None, Some("/elsewhere"), 400)),
        ]);
        let tasks = [roots("a", &["/wt/a"]), roots("b", &["/wt/b"])];

        assert_eq!(
            attribute(&processes, &tasks),
            vec![usage("a", 1.5, 100, 1), usage("b", 1.5, 200, 1)]
        );
    }

    #[test]
    fn descendants_outside_the_worktree_count_for_their_ancestors_task() {
        let processes = HashMap::from([
            (1, sample(None, Some("/"), 1)),
            (10, sample(Some(1), Some("/wt/a"), 100)),
            (11, sample(Some(10), Some("/tmp"), 200)),
            (12, sample(Some(11), None, 400)),
        ]);
        let tasks = [roots("a", &["/wt/a"])];

        assert_eq!(attribute(&processes, &tasks), vec![usage("a", 4.5, 700, 3)]);
    }

    #[test]
    fn the_deepest_worktree_owns_nested_paths() {
        let processes = HashMap::from([(10, sample(None, Some("/wt/a/nested/x"), 100))]);
        let tasks = [
            roots("outer", &["/wt/a"]),
            roots("inner", &["/wt/b", "/wt/a/nested"]),
        ];

        assert_eq!(
            attribute(&processes, &tasks),
            vec![usage("outer", 0.0, 0, 0), usage("inner", 1.5, 100, 1)]
        );
    }

    #[test]
    fn worktree_paths_match_whole_directory_names() {
        let processes = HashMap::from([(10, sample(None, Some("/wt/a-other"), 100))]);

        assert_eq!(
            attribute(&processes, &[roots("a", &["/wt/a"])]),
            vec![usage("a", 0.0, 0, 0)]
        );
    }

    #[test]
    fn a_parent_cycle_or_missing_parent_owns_nothing() {
        let processes = HashMap::from([
            (10, sample(Some(11), Some("/tmp"), 100)),
            (11, sample(Some(10), Some("/tmp"), 200)),
            (12, sample(Some(99), Some("/tmp"), 400)),
        ]);

        assert_eq!(
            attribute(&processes, &[roots("a", &["/wt/a"])]),
            vec![usage("a", 0.0, 0, 0)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_snapshot_counts_a_process_running_in_a_worktree() {
        let worktree = std::env::temp_dir().join(format!("wtm-resources-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&worktree).unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .current_dir(&worktree)
            .spawn()
            .unwrap();
        let tasks = [roots("a", &[worktree.to_str().unwrap()])];

        let result = snapshot(&tasks);
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir_all(&worktree).unwrap();

        assert!(result.total_memory_bytes >= result.used_memory_bytes);
        assert_eq!(result.tasks[0].processes, 1);
        assert!(result.tasks[0].memory_bytes > 0);
    }

    #[test]
    fn roots_drop_relative_paths_and_keep_missing_ones_as_given() {
        let missing = std::env::temp_dir().join(format!("wtm-missing-{}", uuid::Uuid::new_v4()));
        let tasks = [roots("a", &["", "relative", missing.to_str().unwrap()])];

        assert_eq!(resolved(&tasks)[0].paths, vec![missing]);
    }

    #[test]
    fn the_command_reports_system_memory() {
        let result = tauri::async_runtime::block_on(resource_snapshot(Vec::new())).unwrap();

        assert!(result.total_memory_bytes > 0);
        assert!(result.tasks.is_empty());
    }
}
