//! 控えの commit の、元の中身。控えはハッシュしか持たず、写しの `.git` は Codex が書き換えられるので、企画の clone
//! から読み、控えのハッシュと合うものだけを使う。

use std::collections::{HashMap, HashSet};
use std::io::{Seek, Write};
use std::path::Path;
use std::time::Instant;

use sha2::{Digest, Sha256};

use super::secrets::{FILE_BYTES, Quota, Seen, masked};
use super::{Change, Changes, ImportError};
use crate::codex_copy::{CopyError, Kind, prepare_of};
use crate::workspace::hooks::{HOOKS_FILE, hex};
use crate::worktree_diff::{Git, Prepared, REQUEST_TIMEOUT, ReadError};

/// 一度に読む量（`git` の出力の上限より小さく）と数。これより大きい元の中身は読まない。
const READ_AT_ONCE: u64 = FILE_BYTES;
const COUNT_AT_ONCE: usize = 2_000;

pub(super) struct Originals<'a> {
    git: Git<'a>,
    /// 道のり → git の番号。変わったものと、フックの設定だけ。
    objects: HashMap<String, String>,
}

fn git_failed(what: &str, stderr: &str) -> ImportError {
    let error = ReadError::git(format!("git {what}: {}", stderr.trim()));
    CopyError::from(error).into()
}

impl<'a> Originals<'a> {
    pub(super) fn open(
        worktree: &'a Path,
        clone: &Path,
        seen: &Changes,
    ) -> Result<Self, ImportError> {
        let Prepared { git, .. } = prepare_of(worktree, clone)?;
        let git = git.per_step(REQUEST_TIMEOUT);
        let listed = git
            .run(&["ls-tree", "-r", "-z", "--full-tree", &seen.commit])
            .map_err(CopyError::from)?;
        if listed.cut || !listed.ok() {
            return Err(git_failed("ls-tree", &listed.stderr));
        }
        let mut wanted: HashSet<&str> = HashSet::from([HOOKS_FILE]);
        wanted.extend(seen.changes.iter().map(|change| change.path.as_str()));
        let text = String::from_utf8_lossy(&listed.stdout);
        let objects = text
            .split('\0')
            .filter_map(|entry| entry.split_once('\t'))
            .filter(|(_, path)| wanted.contains(path))
            .filter_map(|(fields, path)| {
                let object = fields.split(' ').nth(2)?;
                Some((path.to_string(), object.to_string()))
            })
            .collect();
        Ok(Self { git, objects })
    }

    /// 元の中身を調べる。大きすぎて読まなかったものは入らず、上限の先は数えない（中の秘密は「元からあった」と
    /// 言えなくなり、増えた方に数える）。
    pub(super) fn examine(
        &self,
        changes: &[Change],
        login: &[String],
    ) -> Result<HashMap<String, Seen>, ImportError> {
        let (mut seen, mut quota) = (HashMap::new(), Quota::default());
        let all: Vec<&Change> = changes.iter().collect();
        self.read(&all, &mut |path, bytes| {
            // メモリの中を読むだけなので、失敗しない。
            if let Ok(found) = Seen::read(bytes, login, &mut quota) {
                seen.insert(path.to_string(), found);
            }
        })?;
        Ok(seen)
    }

    /// `changes` の元の中身を、1つずつ `each` に渡す。
    pub(super) fn read(
        &self,
        changes: &[&Change],
        each: &mut dyn FnMut(&str, &[u8]),
    ) -> Result<(), ImportError> {
        let mut held: Vec<(&str, &str)> = Vec::new();
        let mut bytes = 0;
        for change in changes {
            let Some(Kind::File {
                bytes: size,
                sha256,
                ..
            }) = &change.before
            else {
                continue;
            };
            if *size > READ_AT_ONCE {
                continue;
            }
            if bytes + size > READ_AT_ONCE || held.len() >= COUNT_AT_ONCE {
                self.read_some(&held, each)?;
                held.clear();
                bytes = 0;
            }
            bytes += size;
            held.push((&change.path, sha256));
        }
        self.read_some(&held, each)
    }

    fn read_some(
        &self,
        wanted: &[(&str, &str)],
        each: &mut dyn FnMut(&str, &[u8]),
    ) -> Result<(), ImportError> {
        let differs = |path: &str| {
            ImportError::Failed(format!(
                "元の commit の中身が、写しの控えと合わない: {:?}",
                masked(path)
            ))
        };
        let mut objects = Vec::new();
        for (path, _) in wanted {
            objects.push(self.objects.get(*path).ok_or_else(|| differs(path))?);
        }
        let found = self.blobs(&objects)?;
        for ((path, sha256), bytes) in wanted.iter().zip(&found) {
            if hex(&Sha256::digest(bytes)) != *sha256 {
                return Err(differs(path));
            }
            each(path, bytes);
        }
        Ok(())
    }

    fn blobs(&self, objects: &[&String]) -> Result<Vec<Vec<u8>>, ImportError> {
        if objects.is_empty() {
            return Ok(Vec::new());
        }
        let ask = || {
            let mut file = tempfile::tempfile()?;
            for object in objects {
                writeln!(file, "{object}")?;
            }
            file.rewind()?;
            Ok(file)
        };
        let ask = ask().map_err(|error: std::io::Error| ImportError::Failed(error.to_string()))?;
        let out = self
            .git
            .run_with(&["cat-file", "--batch"], ask.into())
            .map_err(CopyError::from)?;
        if out.cut || !out.ok() {
            return Err(git_failed("cat-file", &out.stderr));
        }
        let mut rest = out.stdout.as_slice();
        let mut blobs = Vec::new();
        for _ in objects {
            // 1件は「番号 blob 大きさ」の行、中身、改行。
            let blob = rest.iter().position(|byte| *byte == b'\n').and_then(|end| {
                let head = std::str::from_utf8(&rest[..end]).ok()?;
                let (kind, size) = head.split_once(' ')?.1.split_once(' ')?;
                let size: usize = size.parse().ok()?;
                let body = rest.get(end + 1..end + 1 + size)?;
                rest = rest.get(end + 1 + size + 1..)?;
                (kind == "blob").then(|| body.to_vec())
            });
            blobs.push(blob.ok_or_else(|| git_failed("cat-file", "答えを読み解けない"))?);
        }
        Ok(blobs)
    }

    /// 作業フォルダのフックの設定（元の commit のもの）に、名前が出てくるファイル。
    pub(super) fn called(&self) -> Result<HashSet<String>, ImportError> {
        let Some(object) = self.objects.get(HOOKS_FILE) else {
            return Ok(HashSet::new());
        };
        let blobs = self.blobs(&[object])?;
        let text = String::from_utf8_lossy(&blobs[0]);
        let is_part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/');
        Ok(text
            .split(|c| !is_part(c))
            .map(|word| word.trim_start_matches("./").to_string())
            .filter(|word| !word.is_empty())
            .collect())
    }
}

/// 読む時間の始まり。
pub(super) fn soon() -> Instant {
    Instant::now() + REQUEST_TIMEOUT
}
