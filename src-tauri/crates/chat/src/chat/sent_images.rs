//! Images sent in a chat are saved once, named by their content, so the user's message can show
//! them after a resume or a restart, and Codex reads them from there. Claude's transcript keeps
//! its own copy, so its history saves them again when a purge removed them; Codex's history keeps
//! only the path. Sending or showing an image refreshes its age, so only images unused for a month
//! are purged.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use base64::Engine;
use sha2::{Digest, Sha256};
use wtm_base::app_data::AppData;

use super::model::ChatImage;

pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const STALE_IMAGE_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

static ROOT: OnceLock<PathBuf> = OnceLock::new();

fn root_in(app_data: &Path) -> PathBuf {
    AppData::ChatImages.path(app_data)
}

/// Before the app sets its data folder, as in tests, images go to one in the temp folder.
fn fallback_app_data() -> PathBuf {
    std::env::temp_dir().join("worktreemanager")
}

pub fn set_root(app_data: &Path) {
    let _ = ROOT.set(root_in(app_data));
}

pub fn root() -> PathBuf {
    ROOT.get()
        .cloned()
        .unwrap_or_else(|| root_in(&fallback_app_data()))
}

fn extension(media_type: &str) -> Result<&'static str, String> {
    match media_type {
        "image/png" => Ok("png"),
        "image/jpeg" => Ok("jpg"),
        "image/gif" => Ok("gif"),
        "image/webp" => Ok("webp"),
        other => Err(format!("Unsupported image type: {other}")),
    }
}

pub fn store(dir: &Path, image: &ChatImage) -> Result<PathBuf, String> {
    let extension = extension(&image.media_type)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&image.data)
        .map_err(|e| format!("Invalid image data: {e}"))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("Images must be 10 MB or smaller".into());
    }
    let path = dir.join(format!("{:x}.{extension}", Sha256::digest(&bytes)));
    if keep(&path) {
        return Ok(path);
    }
    let partial = dir.join(format!("{}.partial", uuid::Uuid::new_v4()));
    fs::create_dir_all(dir)
        .and_then(|_| fs::write(&partial, bytes))
        .and_then(|_| fs::rename(&partial, &path))
        .map_err(|e| {
            let _ = fs::remove_file(&partial);
            format!("Could not save image: {e}")
        })?;
    Ok(path)
}

/// The saved copies of `images`, leaving out any that cannot be saved.
pub fn store_all(images: &[ChatImage]) -> Vec<PathBuf> {
    let root = root();
    images
        .iter()
        .filter_map(|image| {
            let stored = store(&root, image);
            if let Err(error) = &stored {
                log::warn!("could not save a sent image: {error}");
            }
            stored.ok()
        })
        .collect()
}

/// Refreshes the age of an image this store saved, leaving any other file untouched.
pub fn keep_saved(path: &Path) {
    if path.starts_with(root()) {
        keep(path);
    }
}

/// Refreshes the age of a saved image; false when it is gone.
fn keep(path: &Path) -> bool {
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(SystemTime::now()))
        .is_ok()
}

pub fn purge_stale() {
    purge(&root(), STALE_IMAGE_AGE);
}

fn purge(root: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > max_age);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        std::env::temp_dir().join(format!("wtm-sent-images-{}", uuid::Uuid::new_v4()))
    }

    fn png(data: &str) -> ChatImage {
        ChatImage {
            media_type: "image/png".into(),
            data: data.into(),
        }
    }

    #[test]
    fn saves_each_image_once_by_its_content() {
        let dir = scratch();
        let first = store(&dir, &png("aGk=")).unwrap();
        let again = store(&dir, &png("aGk=")).unwrap();
        let other = store(&dir, &png("aG8=")).unwrap();

        assert_eq!(first, again);
        assert_ne!(first, other);
        assert!(first.extension().is_some_and(|ext| ext == "png"));
        assert_eq!(fs::read(&first).unwrap(), b"hi");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn leaves_out_images_that_cannot_be_saved() {
        let svg = ChatImage {
            media_type: "image/svg+xml".into(),
            data: "aGk=".into(),
        };
        let saved = store_all(&[svg, png("aGk=")]);

        assert_eq!(saved.len(), 1);
        assert!(saved[0].starts_with(root()));
    }

    #[test]
    fn rejects_unsupported_invalid_or_oversized_images() {
        let dir = scratch();
        let svg = ChatImage {
            media_type: "image/svg+xml".into(),
            data: "aGk=".into(),
        };
        let huge =
            png(&base64::engine::general_purpose::STANDARD.encode(vec![0; MAX_IMAGE_BYTES + 1]));

        assert_eq!(
            store(&dir, &svg).unwrap_err(),
            "Unsupported image type: image/svg+xml"
        );
        assert!(store(&dir, &png("not base64!"))
            .unwrap_err()
            .starts_with("Invalid image data"));
        assert_eq!(
            store(&dir, &huge).unwrap_err(),
            "Images must be 10 MB or smaller"
        );
        assert!(!dir.exists());
    }

    #[test]
    fn reports_a_failed_save() {
        let blocker = scratch();
        fs::write(&blocker, "").unwrap();

        assert!(store(&blocker.join("images"), &png("aGk="))
            .unwrap_err()
            .starts_with("Could not save image"));
        fs::remove_file(blocker).unwrap();
    }

    #[test]
    fn purges_only_images_unused_for_too_long() {
        let dir = scratch();
        let path = store(&dir, &png("aGk=")).unwrap();
        purge(&dir, Duration::from_secs(3600));
        assert!(path.exists());

        let old = SystemTime::now() - Duration::from_secs(7200);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(keep(&path));
        purge(&dir, Duration::from_secs(3600));
        assert!(path.exists());

        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        purge(&dir, Duration::from_secs(3600));
        assert!(!path.exists());
        assert!(!keep(&path));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refreshes_only_images_it_saved() {
        let elsewhere = scratch();
        fs::write(&elsewhere, "hi").unwrap();
        let old = SystemTime::now() - Duration::from_secs(7200);
        fs::File::options()
            .write(true)
            .open(&elsewhere)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let saved = store_all(&[png("aGk=")]).remove(0);
        fs::File::options()
            .write(true)
            .open(&saved)
            .unwrap()
            .set_modified(old)
            .unwrap();

        keep_saved(&elsewhere);
        keep_saved(&saved);
        let modified = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
        assert_eq!(modified(&elsewhere), old);
        assert!(modified(&saved) > old);
        fs::remove_file(elsewhere).unwrap();
    }

    #[test]
    fn leaves_no_partial_file_when_saving_fails() {
        let dir = scratch();
        let image = png("aGk=");
        let path = store(&dir, &image).unwrap();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();

        assert!(store(&dir, &image)
            .unwrap_err()
            .starts_with("Could not save image"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_app_data_folder_holds_the_images() {
        set_root(&fallback_app_data());
        assert_eq!(root(), fallback_app_data().join("chat-images"));
    }

    #[test]
    fn the_startup_purge_removes_images_unused_for_a_month() {
        let unique = base64::engine::general_purpose::STANDARD.encode(uuid::Uuid::new_v4());
        let saved = store_all(&[png(&unique)]).remove(0);
        let old = SystemTime::now() - STALE_IMAGE_AGE * 2;
        fs::File::options()
            .write(true)
            .open(&saved)
            .unwrap()
            .set_modified(old)
            .unwrap();

        purge_stale();
        assert!(!saved.exists());
    }

    #[test]
    fn purging_a_missing_folder_does_nothing() {
        purge(&scratch(), Duration::from_secs(1));
    }
}
