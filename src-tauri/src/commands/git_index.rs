//! Rewrites the stat data of a Git index (format versions 2 to 4) so it describes clones of the
//! files it was recorded for. Git trusts matching stat data instead of hashing a file again, so an
//! entry only takes the clone's stat when the clone kept the recorded mtime and size; any other
//! entry keeps its old stat and Git hashes that file on its next refresh.

use crate::platform::IndexStat;
use sha1::{Digest, Sha1};

const HEADER_LEN: usize = 12;
const CHECKSUM_LEN: usize = 20;
const ENTRY_FIXED_LEN: usize = 62;
const FLAGS_OFFSET: usize = 60;
const EXTENDED_FLAG: u16 = 0x4000;
const CACHE_TREE_EXTENSION: &[u8] = b"TREE";

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

/// Git's offset varint, which index version 4 uses for the length stripped from the previous path.
fn read_varint(bytes: &[u8], mut at: usize) -> Option<(usize, usize)> {
    let mut byte = *bytes.get(at)?;
    at += 1;
    let mut value = usize::from(byte & 0x7f);
    while byte & 0x80 != 0 {
        byte = *bytes.get(at)?;
        at += 1;
        value = (value + 1).checked_mul(128)? | usize::from(byte & 0x7f);
    }
    Some((value, at))
}

fn nul_after(bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    Some(start + bytes.get(start..end)?.iter().position(|byte| *byte == 0)?)
}

fn recorded_stat(entry: &[u8]) -> (u32, u32, u32) {
    let field = |at| read_u32(entry, at).unwrap_or_default();
    (field(8), field(12), field(36))
}

fn write_stat(entry: &mut [u8], stat: IndexStat) {
    put_u32(entry, 0, stat.ctime.0);
    put_u32(entry, 4, stat.ctime.1);
    put_u32(entry, 8, stat.mtime.0);
    put_u32(entry, 12, stat.mtime.1);
    put_u32(entry, 16, stat.dev);
    put_u32(entry, 20, stat.ino);
    put_u32(entry, 28, stat.uid);
    put_u32(entry, 32, stat.gid);
    put_u32(entry, 36, stat.size);
}

/// Returns the index with each entry restated from `stat_of(path)`, keeping only the cache-tree
/// extension. `None` when the index uses something that ties it to its original worktree or that
/// this cannot rewrite: split or sparse indexes, extended entry flags such as skip-worktree, or a
/// malformed file.
pub(super) fn restat(
    index: &[u8],
    stat_of: impl Fn(&[u8]) -> Option<IndexStat>,
) -> Option<Vec<u8>> {
    if index.get(..4)? != b"DIRC" || index.len() < HEADER_LEN + CHECKSUM_LEN {
        return None;
    }
    let version = read_u32(index, 4)?;
    if !(2..=4).contains(&version) {
        return None;
    }
    let body_end = index.len() - CHECKSUM_LEN;
    let mut restated = index[..HEADER_LEN].to_vec();
    let mut position = HEADER_LEN;
    let mut previous_path = Vec::new();
    for _ in 0..read_u32(index, 8)? {
        if read_u16(index, position + FLAGS_OFFSET)? & EXTENDED_FLAG != 0 {
            return None;
        }
        let name_start = position + ENTRY_FIXED_LEN;
        let (path, entry_end) = if version == 4 {
            let (stripped, suffix_start) = read_varint(index, name_start)?;
            let nul = nul_after(index, suffix_start, body_end)?;
            let mut path = previous_path[..previous_path.len().checked_sub(stripped)?].to_vec();
            path.extend_from_slice(&index[suffix_start..nul]);
            (path, nul + 1)
        } else {
            let nul = nul_after(index, name_start, body_end)?;
            let padded_len = (ENTRY_FIXED_LEN + nul - name_start + 8) & !7;
            (index[name_start..nul].to_vec(), position + padded_len)
        };
        let mut entry = index
            .get(position..entry_end)
            .filter(|_| entry_end <= body_end)?
            .to_vec();
        if let Some(stat) = stat_of(&path) {
            if recorded_stat(&entry) == (stat.mtime.0, stat.mtime.1, stat.size) {
                write_stat(&mut entry, stat);
            }
        }
        restated.extend_from_slice(&entry);
        previous_path = path;
        position = entry_end;
    }
    while position < body_end {
        let signature = index.get(position..position + 4)?;
        let end = (position + 8).checked_add(read_u32(index, position + 4)? as usize)?;
        if end > body_end || !signature[0].is_ascii_uppercase() {
            return None;
        }
        if signature == CACHE_TREE_EXTENSION {
            restated.extend_from_slice(&index[position..end]);
        }
        position = end;
    }
    let checksum = Sha1::digest(&restated);
    restated.extend_from_slice(&checksum);
    Some(restated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::git::git_command;
    use std::path::{Path, PathBuf};

    struct Repo(PathBuf);

    /// The long directory makes index version 4 strip more than 127 bytes, a multi-byte varint.
    fn files() -> Vec<String> {
        let long_directory = "long-directory-name-".repeat(8);
        ["dir/sub/a.txt", "dir/sub/b.txt", "dir/c.txt", "root.txt"]
            .into_iter()
            .map(str::to_string)
            .chain([format!("{long_directory}/file.txt")])
            .collect()
    }

    impl Repo {
        fn new(index_version: &str) -> Self {
            let path = std::env::temp_dir().join(format!("wm-git-index-{}", uuid::Uuid::new_v4()));
            let repo = Self(path);
            for file in files() {
                let path = repo.0.join(&file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, &file).unwrap();
            }
            repo.git(&["init", "--initial-branch=main"]);
            repo.git(&["-c", &format!("index.version={index_version}"), "add", "-A"]);
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            let output = git_command()
                .arg("-C")
                .arg(&self.0)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8_lossy(&output.stdout).into_owned()
        }

        fn index(&self) -> Vec<u8> {
            std::fs::read(self.0.join(".git/index")).unwrap()
        }

        fn stat_of(&self) -> impl Fn(&[u8]) -> Option<IndexStat> + '_ {
            |path| {
                crate::platform::index_stat(
                    &self.0.join(Path::new(std::str::from_utf8(path).unwrap())),
                )
                .ok()
            }
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn moved_stat(stat: IndexStat) -> IndexStat {
        IndexStat {
            ino: stat.ino.wrapping_add(1),
            ctime: (stat.ctime.0 + 1, 0),
            ..stat
        }
    }

    fn assert_restates_every_entry(index_version: &str) {
        let repo = Repo::new(index_version);
        assert_eq!(read_u32(&repo.index(), 4), index_version.parse().ok());
        let stat_of = repo.stat_of();
        let restated = restat(&repo.index(), |path| stat_of(path).map(moved_stat)).unwrap();
        std::fs::write(repo.0.join(".git/index"), &restated).unwrap();
        let debug = repo.git(&["ls-files", "--debug"]);
        for file in files() {
            let moved = moved_stat(stat_of(file.as_bytes()).unwrap());
            assert!(debug.contains(&format!("{file}\n")), "{debug}");
            assert!(debug.contains(&format!("ino: {}", moved.ino)), "{debug}");
        }
        repo.git(&["fsck", "--no-dangling"]);
    }

    #[test]
    fn restates_version_2_indexes() {
        assert_restates_every_entry("2");
    }

    #[test]
    fn restates_version_4_indexes_with_compressed_paths() {
        assert_restates_every_entry("4");
    }

    #[test]
    fn entries_whose_mtime_or_size_changed_keep_their_recorded_stat() {
        let repo = Repo::new("2");
        let index = repo.index();
        let stat_of = repo.stat_of();
        let restated = restat(&index, |path| {
            stat_of(path).map(|stat| IndexStat {
                size: stat.size + 1,
                ..moved_stat(stat)
            })
        })
        .unwrap();
        assert_eq!(
            restated[..index.len() - CHECKSUM_LEN],
            index[..index.len() - CHECKSUM_LEN]
        );
    }

    #[test]
    fn keeps_the_cache_tree_and_drops_other_optional_extensions() {
        let repo = Repo::new("2");
        repo.git(&["write-tree"]);
        repo.git(&[
            "-c",
            "core.untrackedCache=true",
            "update-index",
            "--untracked-cache",
        ]);
        repo.git(&["-c", "core.untrackedCache=true", "status"]);
        let index = repo.index();
        let contains =
            |bytes: &[u8], signature: &[u8]| bytes.windows(4).any(|window| window == signature);
        assert!(contains(&index, b"UNTR") && contains(&index, b"TREE"));
        let restated = restat(&index, |_| None).unwrap();
        assert!(contains(&restated, b"TREE"));
        assert!(!contains(&restated, b"UNTR"));
    }

    #[test]
    fn skip_worktree_entries_are_not_rewritten() {
        let repo = Repo::new("2");
        repo.git(&["update-index", "--skip-worktree", "root.txt"]);
        assert!(restat(&repo.index(), |_| None).is_none());
    }

    #[test]
    fn split_indexes_are_not_rewritten() {
        let repo = Repo::new("2");
        repo.git(&["update-index", "--split-index"]);
        assert!(restat(&repo.index(), |_| None).is_none());
    }

    #[test]
    fn malformed_indexes_are_not_rewritten() {
        let index = Repo::new("2").index();
        assert!(restat(b"not an index", |_| None).is_none());
        assert!(restat(&index[..HEADER_LEN + 40], |_| None).is_none());
        let mut unknown_version = index.clone();
        put_u32(&mut unknown_version, 4, 9);
        assert!(restat(&unknown_version, |_| None).is_none());
        let mut overlong_extension = index.clone();
        let body_end = overlong_extension.len() - CHECKSUM_LEN;
        overlong_extension.splice(body_end..body_end, *b"ZZZZ\xff\xff\xff\xff");
        assert!(restat(&overlong_extension, |_| None).is_none());
    }
}
