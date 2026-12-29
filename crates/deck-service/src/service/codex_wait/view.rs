//! 取り込みの画面に出す形にする（#90）。守りと書き方は、親（`codex_wait.rs`）と [`crate::codex_import`] のもの。

use std::collections::BTreeSet;

use deck_api::{
    ApiError, CodexChange, CodexChanges, CodexFile, CodexImport, CodexLines, CodexSort, SessionId,
};

use super::super::{Service, lock};
use crate::codex_copy::Kind;
use crate::codex_import::{self, Change, Look, Sort, State};
use crate::hidden::visible;

const UNREADABLE_END: &str = "Codex の終わり方の記録を読めないので、変更を取り込めません。";

impl Service {
    /// 会話の「取り込み」の様子。まだ調べていなければ、調べる（写しの大きさに応じて、数分かかる）。
    pub fn codex_import(&self, id: &SessionId) -> Result<CodexImport, ApiError> {
        if !self.awaits_import(id) {
            return Ok(match self.may_await_import(id) {
                true => CodexImport::Checking,
                false => CodexImport::NotWaiting,
            });
        }
        if self.standby {
            let why = "待機の起動では、Codex の変更を扱わない".into();
            return Ok(CodexImport::Unavailable { why });
        }
        let Some(workshop) = self.codex_workshop.get() else {
            return Ok(CodexImport::NotWaiting);
        };
        match workshop.end(id) {
            Ok(end) if end.outcome.is_some() => return Ok(CodexImport::NotWaiting),
            Ok(_) => {}
            Err(_) => {
                let why = UNREADABLE_END.into();
                return Ok(CodexImport::Unavailable { why });
            }
        }
        if let Some(copies) = workshop.copies() {
            // 書いている途中の操作が終わってから、計画を読む。
            let progress = {
                let _reading = lock(&self.codex_tidying);
                codex_import::progress(copies, id)
            };
            match progress {
                Ok(Some(import)) => {
                    let why = match import.state {
                        State::Stopped(halt) => halt.to_string(),
                        State::Writing => "取り込みを書いている途中で止まった".into(),
                        State::Done => return Ok(CodexImport::NotWaiting),
                    };
                    return Ok(CodexImport::Stopped { why });
                }
                Ok(None) => {}
                Err(error) => {
                    let why = error.to_string();
                    return Ok(CodexImport::Unavailable { why });
                }
            }
        }
        Ok(match self.codex_changes(id) {
            Ok(look) if look.seen.is_empty() => CodexImport::NotWaiting,
            Ok(look) => CodexImport::Changes(changes(look)),
            Err(error) => CodexImport::Unavailable { why: error.message },
        })
    }

    /// 見せた変更を取り込み、その後の様子を返す。
    pub fn take_codex_changes_shown(
        &self,
        id: &SessionId,
        version: &str,
        picked: &BTreeSet<String>,
    ) -> Result<CodexImport, ApiError> {
        self.take_codex_changes(id, version, picked)?;
        self.codex_import(id)
    }
}

fn changes(look: Look) -> CodexChanges {
    let seen = look.seen;
    CodexChanges {
        version: look.version,
        changes: seen.changes.into_iter().map(change).collect(),
        ignored: seen.ignored,
        unread: seen.unread.iter().map(|path| visible(path, &[])).collect(),
    }
}

fn change(change: Change) -> CodexChange {
    let shown = change.shown();
    let (sort, reasons): (_, Vec<String>) = match &change.sort {
        Sort::Plain => (CodexSort::Plain, Vec::new()),
        Sort::Marked(marks) => (
            CodexSort::Marked,
            marks.iter().map(ToString::to_string).collect(),
        ),
        Sort::Refused(stops) => (
            CodexSort::Refused,
            stops.iter().map(ToString::to_string).collect(),
        ),
    };
    let takable = sort != CodexSort::Refused;
    CodexChange {
        id: takable.then_some(change.path),
        shown,
        before: change.before.map(file),
        after: change.after.map(file),
        sort,
        reasons,
        lines: change.lines.filter(|_| takable).map(|lines| CodexLines {
            hunks: lines.hunks,
            additions: lines.additions,
            deletions: lines.deletions,
            truncated: lines.truncated,
            open_end_before: lines.open_end_before,
            open_end_after: lines.open_end_after,
        }),
    }
}

fn file(kind: Kind) -> CodexFile {
    match kind {
        Kind::File {
            exec,
            bytes,
            sha256,
        } => CodexFile::File {
            exec,
            bytes,
            sha256,
        },
        _ => CodexFile::Other,
    }
}
