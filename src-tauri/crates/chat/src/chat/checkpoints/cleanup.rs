//! Removes what the checkpoints of a deleted task left. Every checkpoint names the worktrees it
//! covers, so what belongs to the task is found from their folders. Stored contents are shared by
//! content, so only those no remaining checkpoint uses go.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::PoisonError;
use std::time::Duration;

use super::{
    canonical_location, legacy_base_name, stamp_cache_name, Checkpoint, Checkpoints, Confirmation,
    Repository, TurnCheckpoints, BLOBS,
};

/// Contents nothing uses are the merges of a rebased diff, computed again when needed. Recent ones
/// may belong to a checkpoint another instance of the app is still writing.
const UNUSED_BLOB_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Default)]
struct Survey {
    seen: BTreeSet<String>,
    /// The file names of the task's checkpoints.
    owned: BTreeSet<String>,
    owned_blobs: BTreeSet<String>,
    /// File trees that earlier versions saved for the commits of the task's checkpoints.
    bases: BTreeSet<String>,
    used_blobs: BTreeSet<String>,
    unreadable: Option<String>,
}

impl Survey {
    fn add(&mut self, name: &str, checkpoint: Checkpoint, folders: &BTreeSet<String>) {
        let owned = checkpoint
            .repositories
            .iter()
            .any(|repository| folders.contains(&repository.folder));
        let blobs = if owned {
            self.owned.insert(name.to_string());
            self.bases
                .extend(checkpoint.repositories.iter().flat_map(base_names));
            &mut self.owned_blobs
        } else {
            &mut self.used_blobs
        };
        blobs.extend(
            checkpoint
                .repositories
                .into_iter()
                .flat_map(|repository| repository.files.into_values())
                .filter(|file| file.git_blob.is_none())
                .map(|file| file.blob),
        );
    }

    fn owns(&self, checkpoint: &str) -> bool {
        self.owned.contains(&format!("{checkpoint}.json"))
    }
}

fn base_names(repository: &Repository) -> Vec<String> {
    [
        Some(repository.head.as_str()),
        Some(repository.head.trim()),
        repository.upstream_base.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(|head| legacy_base_name(&repository.folder, head))
    .collect()
}

fn is_checkpoint(name: &str) -> bool {
    name.strip_suffix(".json")
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
}

fn remove_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(format!("Cannot remove {}: {error}", path.display()))
        }
        _ => Ok(()),
    }
}

/// The names in a folder, none when it does not exist.
fn names(dir: &Path) -> Result<Vec<String>, String> {
    let listed = fs::read_dir(dir).and_then(|entries| {
        entries
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect()
    });
    match listed {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        listed => listed.map_err(|error| format!("Cannot list {}: {error}", dir.display())),
    }
}

impl Checkpoints {
    /// Removes the checkpoints of deleted worktrees and all that depends on them. What refers to a
    /// checkpoint goes before it, and contents go last, so an interrupted cleanup can run again.
    pub fn forget_folders(&self, folders: &[String]) -> Result<(), String> {
        let folders: BTreeSet<String> = folders
            .iter()
            .flat_map(|folder| [folder.clone(), canonical_location(folder)])
            .collect();
        for folder in &folders {
            remove_file(&self.dir.join(stamp_cache_name(folder)))?;
        }
        let names = names(&self.dir)?;
        let mut survey = Survey::default();
        self.survey(&names, &folders, &mut survey);
        if survey.owned.is_empty() {
            return Ok(());
        }
        let dependents = names
            .iter()
            .filter(|name| self.depends_on(name, &survey, &folders));
        for name in dependents.chain(&survey.bases).chain(&survey.owned) {
            remove_file(&self.dir.join(name))?;
        }
        self.remove_unused_blobs(&folders, survey)
    }

    /// The folders of every checkpoint that can be read.
    pub fn folders(&self) -> Result<Vec<Vec<String>>, String> {
        let names = names(&self.dir)?;
        Ok(names
            .iter()
            .filter(|name| is_checkpoint(name))
            .filter_map(|name| self.read::<Checkpoint>(name).ok())
            .map(|checkpoint| {
                let repositories = checkpoint.repositories.into_iter();
                repositories.map(|repository| repository.folder).collect()
            })
            .collect())
    }

    /// Removes the contents an interrupted cleanup left without a checkpoint.
    pub fn forget_unused_contents(&self) -> Result<(), String> {
        let no_folders = BTreeSet::new();
        let mut survey = Survey::default();
        self.survey(&names(&self.dir)?, &no_folders, &mut survey);
        self.remove_unused_blobs(&no_folders, survey)
    }

    /// Adds the checkpoints not surveyed yet; a saved one never changes.
    fn survey(&self, names: &[String], folders: &BTreeSet<String>, survey: &mut Survey) {
        for name in names.iter().filter(|name| is_checkpoint(name)) {
            if !survey.seen.insert(name.clone()) {
                continue;
            }
            match self.read::<Checkpoint>(name) {
                Ok(checkpoint) => survey.add(name, checkpoint, folders),
                Err(error) => survey.unreadable = Some(format!("{name}: {error}")),
            }
        }
    }

    /// Whether a message, a turn, its changes, a rewind preview or a review mark is about the
    /// task's checkpoints.
    fn depends_on(&self, name: &str, survey: &Survey, folders: &BTreeSet<String>) -> bool {
        let kind = name.split('-').next().unwrap_or_default();
        match kind {
            "message" => self
                .read::<String>(name)
                .is_ok_and(|checkpoint| survey.owns(&checkpoint)),
            "turn" | "changes" => self
                .read::<TurnCheckpoints>(name)
                .is_ok_and(|turn| survey.owns(&turn.before) || survey.owns(&turn.after)),
            "preview" => {
                self.read::<Confirmation>(name)
                    .is_ok_and(|confirmation| match confirmation {
                        Confirmation::Current { checkpoint, .. }
                        | Confirmation::Legacy(checkpoint) => survey.owns(&checkpoint),
                    })
            }
            "reviewed" => self.read::<BTreeSet<String>>(name).is_ok_and(|keys| {
                keys.iter()
                    .filter_map(|key| key.split('\n').next())
                    .any(|folder| folders.contains(folder))
            }),
            _ => false,
        }
    }

    /// Chats cannot save checkpoints meanwhile, so only those saved since the survey are read.
    fn remove_unused_blobs(
        &self,
        folders: &BTreeSet<String>,
        mut survey: Survey,
    ) -> Result<(), String> {
        let _exclusive = BLOBS.write().unwrap_or_else(PoisonError::into_inner);
        self.survey(&names(&self.dir)?, folders, &mut survey);
        if let Some(unreadable) = &survey.unreadable {
            return Err(format!(
                "Stored file contents were kept because a checkpoint cannot be read: {unreadable}"
            ));
        }
        let blobs = self.dir.join("blobs");
        for name in names(&blobs)? {
            let path = blobs.join(&name);
            let unused = !survey.used_blobs.contains(&name);
            if unused && (survey.owned_blobs.contains(&name) || is_old(&path)) {
                remove_file(&path)?;
            }
        }
        Ok(())
    }
}

fn is_old(path: &Path) -> bool {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > UNUSED_BLOB_AGE)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::SystemTime;

    use super::super::tests::Fixture;
    use super::super::{git, hash};
    use super::*;
    use crate::chat::changes;

    const CONVERSATION: &str = "conversation";

    /// One turn in a worktree that changes `name`, with its message, changes and review mark.
    fn turn(fixture: &Fixture, repo: usize, name: &str, content: &str) -> TurnCheckpoints {
        let store = &fixture.store;
        let folders = [fixture.folders[repo].clone()];
        let conversation = conversation(repo);
        let before = store.capture(&folders).unwrap();
        fs::write(fixture.file(repo, name), content).unwrap();
        let after = store.capture(&folders).unwrap();
        let turn = TurnCheckpoints { before, after };
        store.bind(&conversation, "u1", &turn.before).unwrap();
        store.bind_turn(&conversation, "u1", &turn).unwrap();
        changes::change_set(store, &turn.before, &turn.after).unwrap();
        store.preview(&turn.after).unwrap();
        let key = format!("{}\n{name}\n{}", folders[0], hash(content.as_bytes()));
        changes::set_file_reviewed(store, &conversation, &key, true).unwrap();
        turn
    }

    fn conversation(repo: usize) -> String {
        format!("{CONVERSATION}-{repo}")
    }

    fn blob(fixture: &Fixture, content: &str) -> PathBuf {
        let name = hash(content.as_bytes());
        fixture.store.dir.join("blobs").join(name)
    }

    fn files(fixture: &Fixture) -> Vec<String> {
        names(&fixture.store.dir)
            .unwrap()
            .into_iter()
            .filter(|name| name != "blobs" && !name.starts_with("hashes-"))
            .collect()
    }

    fn forget(fixture: &Fixture, repo: usize) -> Result<(), String> {
        fixture.store.forget_folders(&fixture.folders[repo..=repo])
    }

    #[test]
    fn a_deleted_task_leaves_nothing_behind() {
        let fixture = Fixture::new(1);
        turn(&fixture, 0, "notes.txt", "draft");
        assert!(blob(&fixture, "draft").exists());
        fs::remove_dir_all(&fixture.folders[0]).unwrap();
        forget(&fixture, 0).unwrap();
        assert_eq!(files(&fixture), Vec::<String>::new());
        assert!(!blob(&fixture, "draft").exists());
        forget(&fixture, 0).unwrap();
    }

    #[test]
    fn other_tasks_keep_their_diff_their_rewind_and_the_contents_they_share() {
        let fixture = Fixture::new(2);
        turn(&fixture, 0, "notes.txt", "shared");
        turn(&fixture, 0, "own.txt", "own");
        let kept = turn(&fixture, 1, "notes.txt", "shared");
        let before = files(&fixture).len();
        forget(&fixture, 0).unwrap();
        assert!(files(&fixture).len() < before);
        assert!(!blob(&fixture, "own").exists());
        assert!(blob(&fixture, "shared").exists());

        let store = &fixture.store;
        assert_eq!(store.find_turn(&conversation(1), "u1"), Some(kept.clone()));
        assert_eq!(store.find(&conversation(1), "u1"), Some(kept.before));
        assert_eq!(changes::reviewed_files(store, &conversation(1)).len(), 1);
        fs::write(fixture.file(1, "notes.txt"), "edited").unwrap();
        let preview = store.preview(&kept.after).unwrap();
        store.restore(&kept.after, &preview.token).unwrap();
        let restored = fs::read_to_string(fixture.file(1, "notes.txt")).unwrap();
        assert_eq!(restored, "shared");
    }

    #[test]
    fn a_checkpoint_of_several_worktrees_goes_with_any_of_them() {
        let fixture = Fixture::new(3);
        fixture.store.capture(&fixture.folders[..2]).unwrap();
        let kept = fixture.store.capture(&fixture.folders[2..]).unwrap();
        forget(&fixture, 0).unwrap();
        let left = files(&fixture);
        let left: Vec<_> = left.iter().filter(|name| is_checkpoint(name)).collect();
        assert_eq!(left, [&format!("{kept}.json")]);
    }

    #[test]
    fn contents_of_a_checkpoint_saved_during_the_cleanup_stay() {
        let fixture = Fixture::new(2);
        turn(&fixture, 0, "notes.txt", "shared");
        let folders = BTreeSet::from([fixture.folders[0].clone()]);
        let mut survey = Survey::default();
        let store = &fixture.store;
        store.survey(&names(&store.dir).unwrap(), &folders, &mut survey);
        turn(&fixture, 1, "notes.txt", "shared");
        store.remove_unused_blobs(&folders, survey).unwrap();
        assert!(blob(&fixture, "shared").exists());
    }

    #[test]
    fn removes_the_trees_earlier_versions_saved_only_for_the_task() {
        let fixture = Fixture::new(2);
        let store = &fixture.store;
        let legacy = |repo: usize| {
            let folder = &fixture.folders[repo];
            let head = String::from_utf8(git(folder, &["rev-parse", "HEAD"]).unwrap()).unwrap();
            legacy_base_name(folder, &head)
        };
        for repo in 0..2 {
            turn(&fixture, repo, "notes.txt", "draft");
            fs::write(store.dir.join(legacy(repo)), "{}").unwrap();
        }
        forget(&fixture, 0).unwrap();
        assert!(!store.dir.join(legacy(0)).exists());
        assert!(store.dir.join(legacy(1)).exists());
    }

    #[test]
    fn removes_old_contents_nothing_uses_and_keeps_recent_ones() {
        let fixture = Fixture::new(1);
        turn(&fixture, 0, "notes.txt", "draft");
        for (content, age) in [("old", UNUSED_BLOB_AGE * 2), ("recent", Duration::ZERO)] {
            let path = blob(&fixture, content);
            fs::write(&path, content).unwrap();
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(SystemTime::now() - age).unwrap();
        }
        forget(&fixture, 0).unwrap();
        assert!(!blob(&fixture, "old").exists());
        assert!(blob(&fixture, "recent").exists());
    }

    #[test]
    fn an_interrupted_cleanup_can_still_remove_the_contents_it_left() {
        let fixture = Fixture::new(2);
        let kept = turn(&fixture, 1, "notes.txt", "used");
        let left = blob(&fixture, "left");
        fs::write(&left, "left").unwrap();
        let file = fs::File::options().write(true).open(&left).unwrap();
        file.set_modified(SystemTime::now() - UNUSED_BLOB_AGE * 2)
            .unwrap();
        fixture.store.forget_unused_contents().unwrap();
        assert!(!left.exists() && blob(&fixture, "used").exists());
        let folders = fixture.store.folders().unwrap();
        assert!(folders.len() >= 2);
        assert!(folders.iter().all(|of| *of == fixture.folders[1..]));
        assert!(fixture.store.load(&kept.after).is_ok());
    }

    #[test]
    fn keeps_every_content_when_a_checkpoint_cannot_be_read() {
        let fixture = Fixture::new(1);
        turn(&fixture, 0, "notes.txt", "draft");
        let damaged = format!("{}.json", uuid::Uuid::new_v4());
        fs::write(fixture.store.dir.join(&damaged), "{ not json").unwrap();
        let error = forget(&fixture, 0).unwrap_err();
        assert!(error.contains(&damaged), "{error}");
        assert!(blob(&fixture, "draft").exists());
        assert_eq!(files(&fixture), [damaged]);
    }

    #[test]
    fn reports_what_it_cannot_remove_or_list() {
        let fixture = Fixture::new(1);
        let store = &fixture.store;
        let stamps = store.dir.join(stamp_cache_name(&fixture.folders[0]));
        fs::create_dir_all(stamps).unwrap();
        assert!(forget(&fixture, 0).unwrap_err().contains("Cannot remove"));
        fs::remove_dir_all(&store.dir).unwrap();
        forget(&fixture, 0).unwrap();
        fs::write(&store.dir, "").unwrap();
        assert!(names(&store.dir).unwrap_err().contains("Cannot list"));
    }
}
