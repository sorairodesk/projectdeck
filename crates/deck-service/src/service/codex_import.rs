//! Codex の変更の取り込みを、作業フォルダをだれにも使わせずに行う（#90）。**まだどこからも呼ばない。**
//! 分け方と書き方は [`crate::codex_import`]。
//!
//! 鍵の順は、同じ worktree の操作の鍵（`checkpoint_slot`）→ `runtime` → worktree の片付けの鍵。会話が全部手の空きで、
//! setup も片付けも動いていないと確かめ、同じ鍵の中で印（[`Service::importing`]）を付け、その後で比べて書く。プレビューと
//! 端末は止めないので、画面が前もって知らせる。
//!
//! 起動のときは、公開の前に [`Service::mark_unfinished_codex_imports`]、作業フォルダの場所（`enable_session_diff`）が
//! 決まった後に [`Service::resume_codex_imports`]。待機の起動は写しの上で動くが、作業フォルダは本番のものなので、
//! どれも計画を読まず、触らない。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use deck_api::{ApiError, SessionId};

use super::checkpoints::Rewrite;
use super::{Service, conflict, internal, invalid, lock};
use crate::codex_copy::{CodexCopies, CopyError};
use crate::codex_import::{self, Import, ImportError, Imports, Look};

const WHAT: &str = "Codex の変更を取り込める";

fn import_error(id: &SessionId, error: ImportError) -> ApiError {
    let message = error.to_string();
    match error {
        ImportError::NotOffered(_) => invalid(message),
        ImportError::Copy(_)
        | ImportError::NotSeen(_)
        | ImportError::Broken(_)
        | ImportError::UnknownVersion(_)
        | ImportError::Failed(_) => {
            if let ImportError::Copy(CopyError::Git { detail, .. }) = &error {
                eprintln!("deck-service: {id} の Codex の変更: {detail}");
            }
            internal(message)
        }
        ImportError::NotLooked
        | ImportError::Stale
        | ImportError::Unread(_)
        | ImportError::Nothing
        | ImportError::Conflict(_)
        | ImportError::Started
        | ImportError::OtherDeck
        | ImportError::OtherWorktree => conflict(message),
    }
}

/// 計画の作業フォルダの、実体のパス。
fn real(import: &Import) -> PathBuf {
    std::fs::canonicalize(&import.worktree).unwrap_or_else(|_| import.worktree.clone())
}

impl Service {
    fn refuse_on_standby(&self) -> Result<(), ApiError> {
        match self.standby {
            true => Err(conflict("待機の起動では、Codex の変更を取り込まない")),
            false => Ok(()),
        }
    }

    /// 終わった Codex の会話の変更を調べ直す（[`codex_import::look`]）。`clone` は企画の本体の clone、`login` はその
    /// Codex の `auth.json`。写しの大きさに応じて、数分かかることがある。
    pub fn look_at_codex_changes(
        &self,
        copies: &CodexCopies,
        id: &SessionId,
        clone: &Path,
        login: Option<&Path>,
    ) -> Result<Look, ApiError> {
        self.refuse_on_standby()?;
        let slot = self.checkpoint_slot(id);
        let _writes = slot.as_deref().map(lock);
        let (dir, _) = self.work_dir(id, WHAT)?;
        self.ensure_reclaimed(&dir)?;
        codex_import::look(copies, id, &dir, clone, login).map_err(|error| import_error(id, error))
    }

    /// 見せた変更（`version`）を、会話の作業フォルダに書く（[`codex_import::write()`]）。途中で止まったときも `Ok` で、
    /// わけは [`Import::state`]。
    pub fn import_codex_changes(
        &self,
        copies: &CodexCopies,
        id: &SessionId,
        version: &str,
        picked: &BTreeSet<String>,
    ) -> Result<Import, ApiError> {
        self.alone_in(id, |dir| {
            codex_import::write(copies, id, dir, version, picked)
        })
    }

    /// 途中で止まった取り込み（[`codex_import::State::Stopped`]）を続ける。
    pub fn continue_codex_import(
        &self,
        copies: &CodexCopies,
        id: &SessionId,
    ) -> Result<Import, ApiError> {
        self.alone_in(id, |dir| {
            // 使わせないようにしたのは `dir` だけ。
            match codex_import::progress(copies, id)? {
                Some(import) if real(&import) != dir => Err(ImportError::OtherWorktree),
                _ => codex_import::resume(copies, id),
            }
        })
    }

    /// 会話の作業フォルダを、だれにも使わせずに `write` する。
    fn alone_in(
        &self,
        id: &SessionId,
        write: impl FnOnce(&Path) -> Result<Import, ImportError>,
    ) -> Result<Import, ApiError> {
        self.refuse_on_standby()?;
        let slot = self.checkpoint_slot(id);
        let _writes = slot.as_deref().map(lock);
        self.refuse_while_draining()?;
        let (dir, _) = self.work_dir(id, WHAT)?;
        let _importing = self.ensure_worktree_idle(id, &dir, Rewrite::Import, true)?;
        write(&dir).map_err(|error| import_error(id, error))
    }

    /// 前の起動が書いている途中で落ちた取り込みの作業フォルダに、印を付け直す。
    pub fn mark_unfinished_codex_imports(&self, copies: &CodexCopies) {
        for (id, import) in self.unfinished_codex_imports(copies) {
            match import {
                Ok(import) => {
                    lock(&self.importing).insert(real(&import));
                }
                Err(error) => eprintln!("deck-service: {id} の取り込みの計画を読めない: {error}"),
            }
        }
    }

    /// 印を付け直した取り込みを続け、印を外す。止まったものと読めなかったものは、呼ぶ側が利用者に
    /// 知らせる。
    pub fn resume_codex_imports(&self, copies: &CodexCopies) -> Imports {
        let mut resumed = Vec::new();
        for (id, import) in self.unfinished_codex_imports(copies) {
            let done = import.and_then(|import| {
                let dir = real(&import);
                let slot = self.dir_slot(dir.clone());
                let _writes = lock(&slot);
                let _importing = self.mark_rewriting(&dir, Rewrite::Import);
                codex_import::resume(copies, &id)
            });
            resumed.push((id, done));
        }
        resumed
    }

    fn unfinished_codex_imports(&self, copies: &CodexCopies) -> Imports {
        if self.standby {
            return Vec::new();
        }
        let mut left = codex_import::unfinished(copies).unwrap_or_else(|error| {
            eprintln!("deck-service: 途中の取り込みを探せない: {error}");
            Vec::new()
        });
        // 捨てたものなど、終わり方の決まったものは、続けない。
        left.retain(|(id, _)| !self.codex_import_closed(id));
        left
    }
}

#[cfg(test)]
mod tests;
