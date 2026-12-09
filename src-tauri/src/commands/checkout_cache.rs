//! Creates worktrees by cloning a cached checkout with APFS `clonefile` and moving it to the target
//! tree, instead of writing every file again. Keeps the most recently used checkouts per
//! repository, taken from freshly created worktrees. Any step that cannot vouch for the result
//! returns `None`, leaving nothing behind, so the caller falls back to `git worktree add`.

use super::git::git_command;
use super::git_index;
use crate::platform;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

const KEEP_PER_REPOSITORY: usize = 3;
const REBUILD_AFTER_CHANGED_FILES: usize = 500;
const UNUSED_REPOSITORY_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const LEFTOVER_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// `git hook run` arrived in Git 2.36; it replaces the post-checkout hook `--no-checkout` skips.
const MINIMUM_GIT_VERSION: (u32, u32) = (2, 36);
const NULL_OID: &str = "0000000000000000000000000000000000000000";
const CHECKOUT_CONFIG: &str = r"^(core\.(autocrlf|eol|safecrlf|symlinks|filemode|ignorecase|precomposeunicode|sparsecheckout|attributesfile)|filter\.|lfs\.|index\.)";
const UNSUPPORTED_ATTRIBUTES: &str = "filter|ident|working-tree-encoding";
const REPOSITORY_DETAILS: [&str; 4] = [
    "rev-parse",
    "--path-format=absolute",
    "--git-common-dir",
    "--show-object-format",
];
const FILES_DIR: &str = "files";
const INDEX_FILE: &str = "index";

pub fn default_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Caches/WorktreeManager/checkouts"))
}

fn git(dir: &str, args: &[&str]) -> Option<Output> {
    git_command().arg("-C").arg(dir).args(args).output().ok()
}

fn git_stdout(dir: &str, args: &[&str]) -> Option<String> {
    let output = git(dir, args).filter(|output| output.status.success())?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn succeeds(dir: &str, args: &[&str]) -> bool {
    git(dir, args).is_some_and(|output| output.status.success())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn short_hash(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hex(&hasher.finalize()[..8])
}

fn parse_git_version(text: &str) -> Option<(u32, u32)> {
    let mut numbers = text.strip_prefix("git version ")?.split('.');
    Some((numbers.next()?.parse().ok()?, numbers.next()?.parse().ok()?))
}

fn git_supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        git_stdout(".", &["version"])
            .and_then(|text| parse_git_version(&text))
            .is_some_and(|version| version >= MINIMUM_GIT_VERSION)
    })
}

fn sparse_checkout(config: &str) -> bool {
    config.split('\0').any(|pair| {
        pair.split_once('\n').is_some_and(|(key, value)| {
            key == "core.sparsecheckout"
                && ["true", "yes", "on", "1"].contains(&value.to_ascii_lowercase().as_str())
        })
    })
}

fn global_attributes_file(repo: &str) -> Option<PathBuf> {
    if let Some(path) = git_stdout(repo, &["config", "--path", "--get", "core.attributesfile"]) {
        return Some(PathBuf::from(path));
    }
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config_home.join("git/attributes"))
}

fn unsupported_attributes(text: &str) -> bool {
    UNSUPPORTED_ATTRIBUTES
        .split('|')
        .any(|attribute| text.contains(attribute))
}

/// Tracked `.gitattributes` in `tree` that ask for content conversion (LFS and other filters)
/// would make a clone differ from a checkout. A failed search counts as one.
fn tree_converts_content(repo: &str, tree: &str) -> bool {
    !git(
        repo,
        &[
            "grep",
            "-q",
            "-E",
            UNSUPPORTED_ATTRIBUTES,
            tree,
            "--",
            ":(glob)**/.gitattributes",
        ],
    )
    .is_some_and(|output| output.status.code() == Some(1))
}

fn tree_of(dir: &str, revision: &str) -> Option<String> {
    git_stdout(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{revision}^{{tree}}"),
        ],
    )
}

fn changed_paths(repo: &str, from: &str, to: &str) -> Option<Vec<String>> {
    let output = git(
        repo,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            from,
            to,
        ],
    )
    .filter(|output| output.status.success())?;
    Some(
        String::from_utf8_lossy(&output.stdout)
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

fn touches_attributes(paths: &[String]) -> bool {
    paths
        .iter()
        .any(|path| path == ".gitattributes" || path.ends_with("/.gitattributes"))
}

fn modified(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn touch(path: &Path) {
    let _ = fs::File::open(path).and_then(|dir| dir.set_modified(SystemTime::now()));
}

/// Renames first so an interrupted removal never leaves a partial entry under a valid name.
fn discard(path: &Path) {
    let Some(parent) = path.parent() else { return };
    let trash = parent.join(format!(".trash-{}", uuid::Uuid::new_v4()));
    if fs::rename(path, &trash).is_ok() {
        let _ = fs::remove_dir_all(trash);
    }
}

fn clone_children(source: &Path, destination: &Path, skip: &str) -> std::io::Result<()> {
    for child in fs::read_dir(source)? {
        let name = child?.file_name();
        if name != skip {
            platform::clone_path(&source.join(&name), &destination.join(&name))?;
        }
    }
    Ok(())
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension(format!("wtm-{}", uuid::Uuid::new_v4()));
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)
}

struct Entry {
    path: PathBuf,
    tree: String,
}

/// The cached checkouts of one repository that were made with its current checkout settings.
struct Repository<'a> {
    path: &'a str,
    bucket: PathBuf,
    fingerprint: String,
}

impl Repository<'_> {
    fn entries(&self) -> Vec<Entry> {
        let suffix = format!("-{}", self.fingerprint);
        let mut entries: Vec<_> = fs::read_dir(&self.bucket)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|child| {
                let name = child.file_name().into_string().ok()?;
                let tree = name.strip_suffix(&suffix)?.to_string();
                Some(Entry {
                    path: child.path(),
                    tree,
                })
            })
            .collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(modified(&entry.path)));
        entries
    }

    /// The same tree when cached, else the most recent entry whose way to `tree` keeps every
    /// `.gitattributes`, since a changed one could convert unchanged files differently.
    fn nearest(&self, tree: &str) -> Option<Entry> {
        let mut entries = self.entries();
        let chosen = entries
            .iter()
            .position(|entry| entry.tree == tree)
            .or_else(|| {
                entries.iter().position(|entry| {
                    changed_paths(self.path, &entry.tree, tree)
                        .is_some_and(|paths| !touches_attributes(&paths))
                })
            })?;
        Some(entries.swap_remove(chosen))
    }

    fn close_entry_exists(&self, tree: &str) -> bool {
        self.entries().iter().any(|entry| {
            changed_paths(self.path, &entry.tree, tree)
                .is_some_and(|paths| paths.len() < REBUILD_AFTER_CHANGED_FILES)
        })
    }

    fn prune(&self, root: &Path) {
        for entry in self.entries().into_iter().skip(KEEP_PER_REPOSITORY) {
            discard(&entry.path);
        }
        let now = SystemTime::now();
        let stale = |path: &Path, age| {
            now.duration_since(modified(path))
                .is_ok_and(|elapsed| elapsed > age)
        };
        for child in fs::read_dir(&self.bucket).into_iter().flatten().flatten() {
            if child.file_name().to_string_lossy().starts_with('.')
                && stale(&child.path(), LEFTOVER_AGE)
            {
                let _ = fs::remove_dir_all(child.path());
            }
        }
        for child in fs::read_dir(root).into_iter().flatten().flatten() {
            if child.path() != self.bucket && stale(&child.path(), UNUSED_REPOSITORY_AGE) {
                discard(&child.path());
            }
        }
    }
}

pub struct CheckoutCache {
    root: PathBuf,
}

impl CheckoutCache {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// `None` when cloning cannot reproduce a checkout of this repository: old Git, SHA-256
    /// objects, sparse checkout, or attributes outside the tree that convert content.
    fn repository<'a>(&self, repo: &'a str) -> Option<Repository<'a>> {
        git_supported().then_some(())?;
        let details = git_stdout(repo, &REPOSITORY_DETAILS)?;
        let (common_dir, object_format) = details.split_once('\n')?;
        if object_format != "sha1" {
            return None;
        }
        let config = git(repo, &["config", "--null", "--get-regexp", CHECKOUT_CONFIG])
            .filter(|output| matches!(output.status.code(), Some(0 | 1)))?;
        let config = String::from_utf8_lossy(&config.stdout).to_string();
        if sparse_checkout(&config) {
            return None;
        }
        let read = |path: Option<PathBuf>| {
            path.and_then(|path| fs::read_to_string(path).ok())
                .unwrap_or_default()
        };
        let common_dir = fs::canonicalize(common_dir).ok()?;
        let attributes =
            read(Some(common_dir.join("info/attributes"))) + &read(global_attributes_file(repo));
        if unsupported_attributes(&attributes) {
            return None;
        }
        let repository_key = short_hash(&[platform::os_bytes(common_dir.as_os_str()).as_slice()]);
        Some(Repository {
            path: repo,
            bucket: self.root.join(repository_key),
            fingerprint: short_hash(&[config.as_bytes(), attributes.as_bytes()]),
        })
    }

    /// Registers `worktree` on the new `branch` from `start`, or on the existing `branch` when
    /// `start` is `None`, and fills it from the nearest cached checkout. Returns Git's output.
    pub fn add(
        &self,
        repo: &str,
        worktree: &str,
        branch: &str,
        start: Option<&str>,
    ) -> Option<String> {
        let repository = self.repository(repo)?;
        let target_tree = tree_of(repo, start.unwrap_or(branch))?;
        let parent = Path::new(worktree).parent()?;
        if tree_converts_content(repo, &target_tree)
            || !platform::same_volume(&repository.bucket, parent).unwrap_or(false)
        {
            return None;
        }
        let entry = repository.nearest(&target_tree)?;
        let mut add = vec!["worktree", "add", "--no-checkout", worktree];
        add.extend(match start {
            Some(start) => vec!["-b", branch, start],
            None => vec![branch],
        });
        let added = git(repo, &add).filter(|output| output.status.success())?;
        if populate(worktree, &entry, &target_tree).is_none() {
            discard(&entry.path);
            let _ = git(repo, &["worktree", "remove", "--force", worktree]);
            if start.is_some() {
                let _ = git(repo, &["branch", "-D", branch]);
            }
            return None;
        }
        touch(&entry.path);
        touch(&repository.bucket);
        Some(String::from_utf8_lossy(&added.stdout).to_string())
    }

    /// Caches the freshly created `worktree` unless a cached checkout is already close to it, or
    /// it is not a clean checkout: changed tracked files or files Git does not track, which a later
    /// clone would copy along.
    pub fn remember(&self, repo: &str, worktree: &str) {
        let Some(repository) = self.repository(repo) else {
            return;
        };
        let Some(tree) = tree_of(worktree, "HEAD") else {
            return;
        };
        if fs::create_dir_all(&repository.bucket).is_err()
            || tree_converts_content(repo, &tree)
            || repository.close_entry_exists(&tree)
            || !platform::same_volume(&repository.bucket, Path::new(worktree)).unwrap_or(false)
            || git_stdout(
                worktree,
                &[
                    "ls-files",
                    "--others",
                    "--directory",
                    "--no-empty-directory",
                ],
            )
            .map_or(true, |untracked| !untracked.is_empty())
            || !succeeds(worktree, &["diff-files", "--quiet"])
        {
            return;
        }
        let staging = repository
            .bucket
            .join(format!(".staging-{}", uuid::Uuid::new_v4()));
        let built = build_entry(worktree, &staging).and_then(|_| {
            let name = format!("{tree}-{}", repository.fingerprint);
            fs::rename(&staging, repository.bucket.join(name))
        });
        if built.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        repository.prune(&self.root);
    }
}

fn build_entry(worktree: &str, staging: &Path) -> std::io::Result<()> {
    let git_dir = git_stdout(worktree, &["rev-parse", "--absolute-git-dir"])
        .ok_or_else(|| std::io::Error::other("Cannot resolve the worktree's Git directory"))?;
    fs::create_dir_all(staging.join(FILES_DIR))?;
    clone_children(Path::new(worktree), &staging.join(FILES_DIR), ".git")?;
    let index = Path::new(&git_dir).join(INDEX_FILE);
    fs::copy(index, staging.join(INDEX_FILE)).map(drop)
}

/// Clones the entry into the registered, still empty worktree, gives it the entry's index restated
/// for the clones, checks every tracked file against it, then moves it to `target_tree` and runs
/// the post-checkout hook as `git worktree add` would.
fn populate(worktree: &str, entry: &Entry, target_tree: &str) -> Option<()> {
    let git_dir = PathBuf::from(git_stdout(worktree, &["rev-parse", "--absolute-git-dir"])?);
    clone_children(&entry.path.join(FILES_DIR), Path::new(worktree), ".git").ok()?;
    let index = fs::read(entry.path.join(INDEX_FILE)).ok()?;
    let restated = git_index::restat(&index, |path| {
        platform::index_stat(&Path::new(worktree).join(platform::os_from_bytes(path))).ok()
    })?;
    write_atomically(&git_dir.join(INDEX_FILE), &restated).ok()?;
    let _ = git(worktree, &["update-index", "-q", "--refresh"]);
    let moved = entry.tree == target_tree
        || succeeds(
            worktree,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "read-tree",
                "-m",
                "-u",
                &entry.tree,
                target_tree,
            ],
        );
    let head = git_stdout(worktree, &["rev-parse", "HEAD"])?;
    (moved
        && succeeds(worktree, &["diff-files", "--quiet"])
        && succeeds(
            worktree,
            &[
                "hook",
                "run",
                "--ignore-missing",
                "post-checkout",
                "--",
                NULL_OID,
                &head,
                "1",
            ],
        ))
    .then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("wm-checkout-cache-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(path.join("repo/src/nested")).unwrap();
            let sandbox = Self(fs::canonicalize(path).unwrap());
            sandbox.git(&["init", "--initial-branch=main"]);
            sandbox.write("README.md", "readme\n");
            sandbox.write("src/nested/lib.rs", "pub fn lib() {}\n");
            sandbox.write("removed.txt", "gone soon\n");
            sandbox.commit("init");
            sandbox
        }

        fn repo(&self) -> String {
            self.0.join("repo").to_string_lossy().into_owned()
        }

        fn worktree(&self, name: &str) -> String {
            self.0
                .join("worktrees")
                .join(name)
                .to_string_lossy()
                .into_owned()
        }

        fn cache(&self) -> CheckoutCache {
            CheckoutCache::new(self.0.join("cache"))
        }

        fn write(&self, path: &str, contents: &str) {
            fs::write(self.0.join("repo").join(path), contents).unwrap();
        }

        fn git_in(&self, dir: &str, args: &[&str]) -> String {
            let output = git(dir, args).unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }

        fn git(&self, args: &[&str]) -> String {
            self.git_in(&self.repo(), args)
        }

        fn commit(&self, message: &str) {
            self.git(&["add", "-A"]);
            self.git(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                message,
            ]);
        }

        /// A worktree created by Git and cached, as after a normal task creation.
        fn cache_checkout(&self, name: &str) -> String {
            let worktree = self.worktree(name);
            self.git(&["worktree", "add", "-b", name, &worktree]);
            self.cache().remember(&self.repo(), &worktree);
            worktree
        }

        fn entries(&self) -> Vec<PathBuf> {
            let repo = self.repo();
            let cache = self.cache();
            cache
                .repository(&repo)
                .unwrap()
                .entries()
                .into_iter()
                .map(|entry| entry.path)
                .collect()
        }

        fn advance_main(&self) {
            self.write("README.md", "readme, edited\n");
            self.write("added.txt", "new\n");
            fs::remove_file(self.0.join("repo/removed.txt")).unwrap();
            self.commit("advance");
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_new_branch_is_cloned_from_the_cache_and_moved_to_its_start_point() {
        let sandbox = Sandbox::new();
        sandbox.cache_checkout("cached");
        assert_eq!(sandbox.entries().len(), 1);
        sandbox.advance_main();
        let worktree = sandbox.worktree("feature");
        let output = sandbox
            .cache()
            .add(&sandbox.repo(), &worktree, "feature", Some("main"));
        assert!(output.is_some());
        assert_eq!(sandbox.git_in(&worktree, &["status", "--porcelain"]), "");
        assert_eq!(
            sandbox.git_in(&worktree, &["rev-parse", "HEAD"]),
            sandbox.git(&["rev-parse", "main"])
        );
        assert_eq!(
            fs::read_to_string(Path::new(&worktree).join("README.md")).unwrap(),
            "readme, edited\n"
        );
        assert!(Path::new(&worktree).join("added.txt").exists());
        assert!(!Path::new(&worktree).join("removed.txt").exists());
        assert_eq!(
            sandbox.git_in(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "feature"
        );
    }

    #[test]
    fn the_index_takes_the_clones_stat_so_git_does_not_hash_them_again() {
        let sandbox = Sandbox::new();
        sandbox.cache_checkout("cached");
        let worktree = sandbox.worktree("feature");
        sandbox
            .cache()
            .add(&sandbox.repo(), &worktree, "feature", Some("main"))
            .unwrap();
        let debug = sandbox.git_in(&worktree, &["ls-files", "--debug", "src/nested/lib.rs"]);
        let inode = platform::index_stat(&Path::new(&worktree).join("src/nested/lib.rs"))
            .unwrap()
            .ino;
        assert!(debug.contains(&format!("ino: {inode}")), "{debug}");
    }

    #[test]
    fn an_existing_branch_is_cloned_at_its_own_commit() {
        let sandbox = Sandbox::new();
        sandbox.git(&["branch", "existing"]);
        sandbox.advance_main();
        sandbox.cache_checkout("cached");
        let worktree = sandbox.worktree("existing");
        assert!(sandbox
            .cache()
            .add(&sandbox.repo(), &worktree, "existing", None)
            .is_some());
        assert_eq!(
            sandbox.git_in(&worktree, &["rev-parse", "HEAD"]),
            sandbox.git(&["rev-parse", "existing"])
        );
        assert!(Path::new(&worktree).join("removed.txt").exists());
        assert_eq!(sandbox.git_in(&worktree, &["status", "--porcelain"]), "");
    }

    #[test]
    fn the_post_checkout_hook_runs_as_after_git_worktree_add() {
        let sandbox = Sandbox::new();
        sandbox.cache_checkout("cached");
        let marker = sandbox.0.join("hook-ran");
        let hook = sandbox.0.join("repo/.git/hooks/post-checkout");
        fs::write(
            &hook,
            format!("#!/bin/sh\necho \"$@\" > '{}'\n", marker.display()),
        )
        .unwrap();
        crate::platform::set_mode(&hook, 0o755).unwrap();
        let worktree = sandbox.worktree("feature");
        sandbox
            .cache()
            .add(&sandbox.repo(), &worktree, "feature", Some("main"))
            .unwrap();
        let head = sandbox.git(&["rev-parse", "main"]);
        assert_eq!(
            fs::read_to_string(marker).unwrap(),
            format!("{NULL_OID} {head} 1\n")
        );
    }

    #[test]
    fn a_failing_hook_rolls_back_the_worktree_and_its_new_branch() {
        let sandbox = Sandbox::new();
        sandbox.cache_checkout("cached");
        let hook = sandbox.0.join("repo/.git/hooks/post-checkout");
        fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        crate::platform::set_mode(&hook, 0o755).unwrap();
        let worktree = sandbox.worktree("feature");
        assert!(sandbox
            .cache()
            .add(&sandbox.repo(), &worktree, "feature", Some("main"))
            .is_none());
        assert!(!Path::new(&worktree).exists());
        assert!(git(
            &sandbox.repo(),
            &["rev-parse", "--verify", "refs/heads/feature"]
        )
        .is_some_and(|output| !output.status.success()));
    }

    #[test]
    fn a_cached_file_that_no_longer_matches_its_index_rolls_back() {
        let sandbox = Sandbox::new();
        sandbox.cache_checkout("cached");
        let cached_readme = sandbox.entries()[0].join("files/README.md");
        fs::write(cached_readme, "tampered, longer contents\n").unwrap();
        let worktree = sandbox.worktree("feature");
        assert!(sandbox
            .cache()
            .add(&sandbox.repo(), &worktree, "feature", Some("main"))
            .is_none());
        assert!(!Path::new(&worktree).exists());
        assert!(sandbox.entries().is_empty());
    }

    #[test]
    fn worktrees_with_changed_tracked_files_are_not_cached() {
        let sandbox = Sandbox::new();
        let worktree = sandbox.worktree("cached");
        sandbox.git(&["worktree", "add", "-b", "cached", &worktree]);
        fs::write(Path::new(&worktree).join("README.md"), "edited by a hook\n").unwrap();
        sandbox.cache().remember(&sandbox.repo(), &worktree);
        assert!(sandbox.entries().is_empty());
    }

    #[test]
    fn an_unreadable_cached_index_rolls_back() {
        let sandbox = Sandbox::new();
        sandbox.cache_checkout("cached");
        fs::write(sandbox.entries()[0].join("index"), "not an index").unwrap();
        let worktree = sandbox.worktree("feature");
        assert!(sandbox
            .cache()
            .add(&sandbox.repo(), &worktree, "feature", Some("main"))
            .is_none());
        assert!(!Path::new(&worktree).exists());
    }

    #[test]
    fn without_a_cached_checkout_nothing_is_created() {
        let sandbox = Sandbox::new();
        let worktree = sandbox.worktree("feature");
        assert!(sandbox
            .cache()
            .add(&sandbox.repo(), &worktree, "feature", Some("main"))
            .is_none());
        assert!(!Path::new(&worktree).exists());
    }

    #[test]
    fn sparse_checkouts_are_not_cached_or_cloned() {
        let sandbox = Sandbox::new();
        let worktree = sandbox.worktree("sparse");
        sandbox.git(&["worktree", "add", "-b", "sparse", &worktree]);
        sandbox.git(&["config", "core.sparseCheckout", "true"]);
        assert!(sandbox.cache().repository(&sandbox.repo()).is_none());
        sandbox.cache().remember(&sandbox.repo(), &worktree);
        assert!(!sandbox.0.join("cache").exists());
    }

    #[test]
    fn sha256_repositories_are_not_cached() {
        let sandbox = Sandbox::new();
        let repo = sandbox.0.join("sha256");
        fs::create_dir_all(&repo).unwrap();
        let repo = repo.to_string_lossy().into_owned();
        sandbox.git_in(&repo, &["init", "--object-format=sha256"]);
        assert!(sandbox.cache().repository(&repo).is_none());
    }

    #[test]
    fn a_repository_without_commits_is_not_cached() {
        let sandbox = Sandbox::new();
        let repo = sandbox.0.join("empty");
        fs::create_dir_all(&repo).unwrap();
        let repo = repo.to_string_lossy().into_owned();
        sandbox.git_in(&repo, &["init"]);
        sandbox.cache().remember(&repo, &repo);
        assert!(fs::read_dir(sandbox.0.join("cache")).is_err());
    }

    #[test]
    fn a_failed_build_leaves_no_entry_behind() {
        let sandbox = Sandbox::new();
        let repo = sandbox.repo();
        let bucket = sandbox.cache().repository(&repo).unwrap().bucket;
        fs::create_dir_all(&bucket).unwrap();
        platform::set_mode(&bucket, 0o555).unwrap();
        sandbox.cache_checkout("cached");
        platform::set_mode(&bucket, 0o755).unwrap();
        assert!(sandbox.entries().is_empty());
    }

    #[test]
    fn a_global_attributes_file_that_converts_content_disables_the_cache() {
        let sandbox = Sandbox::new();
        let attributes = sandbox.0.join("attributes");
        fs::write(&attributes, "*.txt working-tree-encoding=UTF-16\n").unwrap();
        sandbox.git(&[
            "config",
            "core.attributesFile",
            attributes.to_str().unwrap(),
        ]);
        assert!(sandbox.cache().repository(&sandbox.repo()).is_none());
    }

    #[test]
    fn attributes_outside_the_tree_that_convert_content_disable_the_cache() {
        let sandbox = Sandbox::new();
        fs::create_dir_all(sandbox.0.join("repo/.git/info")).unwrap();
        fs::write(
            sandbox.0.join("repo/.git/info/attributes"),
            "*.bin filter=lfs\n",
        )
        .unwrap();
        assert!(sandbox.cache().repository(&sandbox.repo()).is_none());
    }

    #[test]
    fn trees_with_content_filters_are_not_cached_or_cloned() {
        let sandbox = Sandbox::new();
        sandbox.write(
            ".gitattributes",
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        );
        sandbox.commit("lfs");
        sandbox.cache_checkout("cached");
        assert!(sandbox.entries().is_empty());
        let worktree = sandbox.worktree("feature");
        assert!(sandbox
            .cache()
            .add(&sandbox.repo(), &worktree, "feature", Some("main"))
            .is_none());
    }

    #[test]
    fn an_entry_is_not_moved_across_a_change_to_gitattributes() {
        let sandbox = Sandbox::new();
        sandbox.cache_checkout("cached");
        sandbox.write(".gitattributes", "*.txt text eol=crlf\n");
        sandbox.commit("attributes");
        let worktree = sandbox.worktree("feature");
        assert!(sandbox
            .cache()
            .add(&sandbox.repo(), &worktree, "feature", Some("main"))
            .is_none());
    }

    #[test]
    fn worktrees_with_untracked_files_are_not_cached() {
        let sandbox = Sandbox::new();
        let worktree = sandbox.worktree("cached");
        sandbox.git(&["worktree", "add", "-b", "cached", &worktree]);
        fs::write(Path::new(&worktree).join("generated.log"), "untracked").unwrap();
        sandbox.cache().remember(&sandbox.repo(), &worktree);
        assert!(sandbox.entries().is_empty());
    }

    #[test]
    fn a_close_cached_checkout_is_reused_instead_of_caching_another() {
        let sandbox = Sandbox::new();
        sandbox.cache_checkout("first");
        sandbox.advance_main();
        sandbox.cache_checkout("second");
        assert_eq!(sandbox.entries().len(), 1);
    }

    #[test]
    fn only_the_most_recent_checkouts_and_repositories_are_kept() {
        let sandbox = Sandbox::new();
        let root = sandbox.0.join("cache");
        let unused_repository = root.join("unused");
        fs::create_dir_all(&unused_repository).unwrap();
        fs::File::open(&unused_repository)
            .unwrap()
            .set_modified(SystemTime::now() - UNUSED_REPOSITORY_AGE * 2)
            .unwrap();
        let repo = sandbox.repo();
        let repository = sandbox.cache().repository(&repo).unwrap();
        let leftover = repository.bucket.join(".staging-leftover");
        fs::create_dir_all(&leftover).unwrap();
        fs::File::open(&leftover)
            .unwrap()
            .set_modified(SystemTime::now() - LEFTOVER_AGE * 2)
            .unwrap();
        for index in 0..=KEEP_PER_REPOSITORY {
            let tree = format!("{index:040}");
            fs::create_dir_all(
                repository
                    .bucket
                    .join(format!("{tree}-{}", repository.fingerprint)),
            )
            .unwrap();
        }
        repository.prune(&root);
        assert_eq!(sandbox.entries().len(), KEEP_PER_REPOSITORY);
        assert!(!leftover.exists());
        assert!(!unused_repository.exists());
    }

    #[test]
    fn settings_that_change_checkouts_separate_cached_entries() {
        let sandbox = Sandbox::new();
        let before = sandbox
            .cache()
            .repository(&sandbox.repo())
            .unwrap()
            .fingerprint;
        sandbox.git(&["config", "core.autocrlf", "input"]);
        let after = sandbox
            .cache()
            .repository(&sandbox.repo())
            .unwrap()
            .fingerprint;
        assert_ne!(before, after);
    }

    #[test]
    fn git_versions_parse_from_release_and_vendor_strings() {
        assert_eq!(
            parse_git_version("git version 2.50.1 (Apple Git-155)"),
            Some((2, 50))
        );
        assert_eq!(
            parse_git_version("git version 2.35.0.windows.1"),
            Some((2, 35))
        );
        assert_eq!(parse_git_version("not git"), None);
    }
}
