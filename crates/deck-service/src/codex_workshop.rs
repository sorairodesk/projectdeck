//! Codex を始める前と終わった後の、専用の写し（[`crate::codex_copy`]）の扱い（#90）。サービスは [`CodexWorkshop`] を
//! 通して呼ぶので、試験は本物の `git` なしで差し替えられる。
//!
//! 会話の控えの隣の `end.json` に、片付けに要ることを残す。**書いていない会話は、まだ調べていないので消さない。**

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use deck_api::{RepoRef, SessionId, Timestamp};
use serde::{Deserialize, Serialize};

use crate::clones::free_mib;
use crate::codex_copy::{CodexCopies, CopyError, Refusal, compare, head, uncommitted};
use crate::codex_import;
use crate::project_registry::write_private;

const END_FILE: &str = "end.json";
/// `end.json` を読めないまま、利用者が捨てた印。
const DROPPED_FILE: &str = "dropped";
/// `end.json` の形の版。知らない版は、読まず、消さない。
const END_VERSION: u32 = 1;

/// 会話の写しを、もう使わないわけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Codex を起こせなかった。
    NotStarted,
    /// 調べて、変更がなかった。
    Unchanged,
    Applied,
    Discarded,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct End {
    pub(crate) version: u32,
    /// 終わり方と、そうなった時刻。`None` は、まだ調べていないか、取り込みを待っている。
    pub outcome: Option<(Outcome, Timestamp)>,
    /// 終わった後に消した、無視されるものの数。`None` は、まだ消していない。
    pub ignored: Option<u64>,
    /// 取り込みを待っている（`outcome` が `None` の間）。
    #[serde(default)]
    pub waiting: Option<Waiting>,
    /// 期限切れを利用者に知らせた。
    #[serde(default)]
    pub told: bool,
}

/// 取り込み待ちの記録。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// Codex が終わったと分かった時刻。7日はここから数える。
    pub since: Timestamp,
    /// 変わったものと読めなかったものの数。`None` は調べ中。
    pub changes: Option<u64>,
    /// 途中で止まったまま7日たったことを、利用者に知らせた。
    #[serde(default)]
    pub overdue_told: bool,
}

impl Default for End {
    fn default() -> Self {
        Self {
            version: END_VERSION,
            outcome: None,
            ignored: None,
            waiting: None,
            told: false,
        }
    }
}

/// サービスが写しに頼むこと。
pub trait CodexWorkshop: Send + Sync {
    /// 作業フォルダの、commit していない変更の数（写しに入らない）。
    fn uncommitted(&self, worktree: &Path, repo: &RepoRef) -> Result<usize, CopyError>;
    /// 写しを作り、Codex を動かすフォルダ（実体のパス）を返す。取り込めない違いが始めからあれば、何も残さず断る。
    fn make(&self, id: &SessionId, worktree: &Path, repo: &RepoRef) -> Result<PathBuf, CopyError>;
    /// 写しと `codex_home` のあるディスクの、空きの少ない方（MiB）。
    fn free_mib(&self, codex_home: &Path) -> Result<u64, String>;
    /// 写しか控えの残っている会話。
    fn kept(&self) -> Result<BTreeSet<SessionId>, CopyError>;
    /// 前に途中で落ちた、作りかけと消しかけを消す。[`CodexWorkshop::make`] と重ねない。
    fn remove_unfinished(&self) -> Result<(), CopyError>;
    /// 写しと控えを消す。Codex が残っていないと確かめてから呼ぶ。
    fn remove(&self, id: &SessionId) -> Result<(), CopyError>;
    fn end(&self, id: &SessionId) -> Result<End, CopyError>;
    /// 控えのない会話には、何も書かない。
    fn set_end(&self, id: &SessionId, end: &End) -> Result<(), CopyError>;
    /// `end.json` を読めないまま捨てたか。
    fn is_dropped(&self, id: &SessionId) -> bool;
    /// 捨てた印を置く。`end.json` は書き換えない。
    fn set_dropped(&self, id: &SessionId) -> Result<(), CopyError>;
    /// 無視されるものを消し、消した数を返す。
    fn prune_ignored(&self, id: &SessionId) -> Result<u64, CopyError>;
    /// 取り込みの部品に渡す写し。`None` なら、取り込めない。
    fn copies(&self) -> Option<&CodexCopies>;
    /// 写しを控えと比べ（[`codex_import::look`]）、変わったものと読めなかったものの数を返す。`login` は、その Codex の
    /// `auth.json`。Codex が残っていないと確かめてから呼ぶ。
    fn look(
        &self,
        id: &SessionId,
        worktree: &Path,
        repo: &RepoRef,
        login: &Path,
    ) -> Result<u64, String>;
}

/// 企画の本体の clone の場所。画面から足した企画は動いたまま増えるので、呼ぶたびに聞く。
pub type CloneOf = Box<dyn Fn(&RepoRef) -> Option<PathBuf> + Send + Sync>;

pub struct Workshop {
    pub(crate) copies: CodexCopies,
    pub(crate) worktree_root: PathBuf,
    pub(crate) clone_of: CloneOf,
}

impl Workshop {
    pub fn new(worktree_root: &Path, data_dir: &Path, clone_of: CloneOf) -> Self {
        Self {
            copies: CodexCopies::new(worktree_root, data_dir),
            worktree_root: worktree_root.into(),
            clone_of,
        }
    }

    fn clone_path(&self, repo: &RepoRef) -> Result<PathBuf, CopyError> {
        (self.clone_of)(repo).ok_or_else(|| {
            CopyError::Failed(format!(
                "{}/{} の手元の clone がない",
                repo.owner, repo.name
            ))
        })
    }

    fn end_file(&self, id: &SessionId) -> Result<PathBuf, CopyError> {
        Ok(self.copies.record(id)?.join(END_FILE))
    }
}

fn failed(path: &Path, error: impl std::fmt::Display) -> CopyError {
    CopyError::Failed(format!("{}: {error}", path.display()))
}

impl CodexWorkshop for Workshop {
    fn uncommitted(&self, worktree: &Path, repo: &RepoRef) -> Result<usize, CopyError> {
        uncommitted(worktree, &self.clone_path(repo)?)
    }

    fn make(&self, id: &SessionId, worktree: &Path, repo: &RepoRef) -> Result<PathBuf, CopyError> {
        let clone = self.clone_path(repo)?;
        let commit = head(worktree, &clone)?;
        let base = self.copies.make(id, worktree, &clone, &commit)?;
        let checked = compare(worktree, &clone, &base).and_then(|found| {
            if !found.from_start.is_empty() {
                return Err(Refusal::DiffersFromStart(found.from_start).into());
            }
            // `worktree_root` にリンクがあっても、Codex の答える道のりと合うようにする。
            let tree = self.copies.tree(id)?;
            fs::canonicalize(&tree).map_err(|error| failed(&tree, error))
        });
        if checked.is_err()
            && let Err(error) = self.copies.remove(id)
        {
            eprintln!("deck-service: {id} の Codex の写しを消せない: {error}");
        }
        checked
    }

    fn free_mib(&self, codex_home: &Path) -> Result<u64, String> {
        Ok(free_mib(&self.worktree_root)?.min(free_mib(codex_home)?))
    }

    fn kept(&self) -> Result<BTreeSet<SessionId>, CopyError> {
        let left = self.copies.leftovers()?;
        Ok(left.copies.into_iter().chain(left.records).collect())
    }

    fn remove_unfinished(&self) -> Result<(), CopyError> {
        self.copies.remove_unfinished()
    }

    fn remove(&self, id: &SessionId) -> Result<(), CopyError> {
        self.copies.remove(id)
    }

    fn end(&self, id: &SessionId) -> Result<End, CopyError> {
        let path = self.end_file(id)?;
        let text = match fs::read(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(End::default()),
            Err(error) => return Err(failed(&path, error)),
        };
        let end: End = serde_json::from_slice(&text).map_err(|error| failed(&path, error))?;
        match end.version {
            END_VERSION => Ok(end),
            other => Err(CopyError::UnknownVersion(other)),
        }
    }

    fn set_end(&self, id: &SessionId, end: &End) -> Result<(), CopyError> {
        let path = self.end_file(id)?;
        if !self.copies.record(id)?.is_dir() {
            return Ok(());
        }
        let text = serde_json::to_vec(end).map_err(|error| failed(&path, error))?;
        write_private(&path, &text).map_err(|error| failed(&path, error))
    }

    fn is_dropped(&self, id: &SessionId) -> bool {
        let record = self.copies.record(id);
        record.is_ok_and(|record| record.join(DROPPED_FILE).exists())
    }

    fn set_dropped(&self, id: &SessionId) -> Result<(), CopyError> {
        let path = self.copies.record(id)?.join(DROPPED_FILE);
        write_private(&path, b"").map_err(|error| failed(&path, error))
    }

    fn prune_ignored(&self, id: &SessionId) -> Result<u64, CopyError> {
        self.copies.prune_ignored(id)
    }

    fn copies(&self) -> Option<&CodexCopies> {
        Some(&self.copies)
    }

    fn look(
        &self,
        id: &SessionId,
        worktree: &Path,
        repo: &RepoRef,
        login: &Path,
    ) -> Result<u64, String> {
        let clone = self.clone_path(repo).map_err(|error| error.to_string())?;
        let look = codex_import::look(&self.copies, id, worktree, &clone, Some(login))
            .map_err(|error| error.to_string())?;
        Ok((look.seen.changes.len() + look.seen.unread.len()) as u64)
    }
}
