use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::git::git_command;

fn file_candidates(
    folders: &[String],
    base: Option<&str>,
    path: &str,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    if let Some(rest) = path.strip_prefix("~/") {
        return home.map(|home| home.join(rest)).into_iter().collect();
    }
    let path = Path::new(path);
    if path.is_absolute() {
        return vec![path.to_path_buf()];
    }
    base.into_iter()
        .chain(folders.iter().map(String::as_str))
        .map(|folder| Path::new(folder).join(path))
        .collect()
}

fn is_missing(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// Absolute and `~/` paths resolve anywhere; relative paths try the base, then each folder.
pub fn resolve_file(
    folders: &[String],
    base: Option<&str>,
    path: &str,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    let mut failure = format!("File not found: {path}");
    for candidate in file_candidates(folders, base, path, home) {
        match candidate.canonicalize() {
            Ok(real) if real.is_file() => return Ok(real),
            Err(error) if !is_missing(&error) => failure = format!("Cannot read {path}: {error}"),
            _ => {}
        }
    }
    Err(failure)
}

pub fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["md", "markdown", "mdx"].contains(&extension.to_ascii_lowercase().as_str())
        })
}

pub fn resolve_markdown_file(
    folders: &[String],
    base: Option<&str>,
    path: &str,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    if !is_markdown_path(Path::new(path)) {
        return Err(format!("Not a Markdown file: {path}"));
    }
    let found = resolve_file(folders, base, path, home)?;
    if !is_markdown_path(&found) {
        return Err(format!("Not a Markdown file: {path}"));
    }
    Ok(found)
}

/// Whether git accepts `name` as a new branch, as `git check-ref-format --branch` does.
pub fn is_valid_branch_name(name: &str) -> Result<bool, String> {
    if name.starts_with('-') || name.starts_with('/') {
        return Ok(false);
    }
    let output = git_command()
        .args(["check-ref-format", "--branch", name])
        .output()
        .map_err(|_| "Cannot validate branch")?;
    Ok(output.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_resolve_from_the_home_an_absolute_path_the_base_or_a_folder() {
        let root = std::env::temp_dir().join(format!("wtm-resolve-{}", uuid::Uuid::new_v4()));
        let (base, folder) = (root.join("base"), root.join("folder"));
        for dir in [&base, &folder] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(base.join("both.md"), "").unwrap();
        std::fs::write(folder.join("both.md"), "").unwrap();
        std::fs::write(folder.join("code.rs"), "").unwrap();
        let real = |path: PathBuf| path.canonicalize().unwrap();
        let folders = [folder.to_string_lossy().into_owned()];
        let base_path = base.to_str();
        let resolve = |path: &str| resolve_file(&folders, base_path, path, Some(&folder));
        let resolve_markdown =
            |path: &str| resolve_markdown_file(&folders, base_path, path, Some(&folder));

        assert_eq!(resolve("both.md"), Ok(real(base.join("both.md"))));
        assert_eq!(resolve("code.rs"), Ok(real(folder.join("code.rs"))));
        assert_eq!(resolve("~/both.md"), Ok(real(folder.join("both.md"))));
        let absolute = folder.join("both.md");
        assert_eq!(resolve(absolute.to_str().unwrap()), Ok(real(absolute)));
        assert_eq!(resolve("none.md"), Err("File not found: none.md".into()));

        assert_eq!(resolve_markdown("both.md"), Ok(real(base.join("both.md"))));
        assert_eq!(
            resolve_markdown("code.rs"),
            Err("Not a Markdown file: code.rs".into())
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(folder.join("code.rs"), folder.join("link.md")).unwrap();
            assert_eq!(
                resolve_markdown("link.md"),
                Err("Not a Markdown file: link.md".into())
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn branch_names_follow_git() {
        for (name, valid) in [
            ("feature/one", true),
            ("-flag", false),
            ("/root", false),
            ("two..dots", false),
        ] {
            assert_eq!(is_valid_branch_name(name), Ok(valid), "{name}");
        }
    }
}
