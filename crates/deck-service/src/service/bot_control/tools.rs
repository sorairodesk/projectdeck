//! 統括 bot の道具（`create_issue`・`report_deck_issue`・`review_idea`）が GitHub に書くときの入口（#1186）。
//!
//! 定期の処理（[`super::writes`]）と同じ台帳に、送る前に着手を残す。停止中と保護中は送らず、送った結果の
//! 分からないものが残る間は停止済みにしない。違うのは、次の回に自動でやり直すものがなく、bot か利用者が
//! もう1度頼んだときだけ続きを行うこと。
//!
//! - Issue の作成とコメントは、目印で探して届いたかを確かめる。確かめられない間は送り直さない（二重に書かない）。
//! - ラベルと看板の列は、何度書いても同じなので、間をあけて送り直せる。終わったと確かめる方法はないので、分から
//!   ないままになったら、所有者が確かめて閉じる（[`super::close`]）。

use deck_api::{ApiError, IdeaId, IdeaIssue, IssueNumber, RepoRef, Timestamp};
use deck_sources::{PostedComment, SourceError, write_mark};
use deck_store::BotTable;

use super::issuance::{IssueResult, IssueTicket, Verdict};
use super::ledger::{
    Attempt, AttemptState, IDEA_COLUMN, ISSUE_COMMENT, ISSUE_LABEL, IssuanceKind, IssuanceRow,
    TOOL_REQUEST, fingerprint,
};
use super::ops::{conflict, held, sha256_hex};
use super::writes::{
    NewIssue, NotCreated, RETRY_SECS, SEARCH_MARGIN_SECS, attempt, elapsed, repo_id,
};
use super::{fenced, scope};
use crate::service::{Service, lock, upstream};

const UNSURE_ISSUE: &str = "Issue ができたか分からない。二重に作らないよう、できたかを確かめるまで作り直さない（もう1度行うと、できた Issue を探して使う）";
const UNSURE_COMMENT: &str = "コメントが届いたか分からない。二重に書かないよう、届いたかを確かめるまで書き直さない（同じ内容でもう1度頼むと、届いたコメントを探して使う）";
const UNSURE_SET: &str = "GitHub に届いたか分からない";

/// 書き込む Issue。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ToolTarget<'a> {
    pub repo: &'a RepoRef,
    pub issue: IssueNumber,
    /// 道具が動き始めたときの世代。停止をまたいだ許可は使えない。
    pub permit: u64,
}

/// コメントでない、何度書いても同じ書き込み。
#[derive(Debug, Clone, Copy)]
pub(crate) enum ToolSet<'a> {
    Label(&'a str),
    /// 企画のボードの Idea の列に入れる。
    IdeaColumn,
}

impl ToolSet<'_> {
    fn name(&self) -> String {
        match self {
            ToolSet::Label(name) => format!("{ISSUE_LABEL}{name}"),
            ToolSet::IdeaColumn => IDEA_COLUMN.into(),
        }
    }
}

fn request_of(idea: &IdeaId) -> String {
    format!("{TOOL_REQUEST}{idea}")
}

fn issue_of(repo: &RepoRef, number: u32) -> IdeaIssue {
    IdeaIssue {
        number: IssueNumber(number),
        url: format!(
            "https://github.com/{}/{}/issues/{number}",
            repo.owner, repo.name
        ),
    }
}

/// 失敗を返す文にする。結果が分からないときは、`unsure` を先に書く。
fn failed(error: SourceError, unsure: &str) -> ApiError {
    match error {
        SourceError::Failed(why) => upstream(SourceError::Failed(format!("{unsure}: {why}"))),
        error => upstream(error),
    }
}

/// 道具が頼んだ Issue の作成の失敗。
pub(crate) fn issue_failed(error: SourceError) -> ApiError {
    failed(error, UNSURE_ISSUE)
}

impl Service {
    /// 統括 bot の道具が `repo` に書いてよいか。台帳に残すときにもう1度確かめるので、ここで通っても断られ得る。
    pub(crate) fn bot_tool_ready(&self, repo: &RepoRef) -> Result<(), ApiError> {
        if !self.bot_running() {
            return Err(fenced());
        }
        match self.bot_repo_writable(repo) {
            true => Ok(()),
            false => Err(held()),
        }
    }

    // ---- Issue の作成 ----

    /// Idea `idea` の Issue の作成を、前に送ったことがあれば、その結果。作った Issue の番号が決まっていれば
    /// リポジトリと一緒に返し、結果が分からなければ断る。リポジトリが違っても、同じ Idea から2つ目を作らない。
    pub(crate) fn bot_tool_issue_sent(
        &self,
        idea: &IdeaId,
    ) -> Result<Option<(RepoRef, IdeaIssue)>, ApiError> {
        let request = request_of(idea);
        let rows: Vec<IssuanceRow> = self
            .bot_docs::<IssuanceRow>(BotTable::Issuance)?
            .into_iter()
            .filter(|row| {
                row.kind == IssuanceKind::IssueCreate
                    && row.request.as_deref() == Some(request.as_str())
            })
            .collect();
        let made = rows.iter().find_map(|row| {
            let repo = super::writes::repo_ref(row.repo.as_deref())?;
            let issue = issue_of(&repo, row.issue?);
            Some((repo, issue))
        });
        match made {
            Some(made) => Ok(Some(made)),
            None if rows.iter().any(|row| row.state.open()) => {
                Err(conflict("bot_pause_handoff_unresolved", UNSURE_ISSUE))
            }
            None => Ok(None),
        }
    }

    /// Idea `idea` の Issue を、台帳を通して作る。`send` は、本文に入れる、この要求だけの目印を受け取る。
    /// 着手を断られたら [`NotCreated::Held`] で、何も送っていない。
    pub(crate) fn bot_tool_create_issue(
        &self,
        idea: &IdeaId,
        repo: &RepoRef,
        permit: u64,
        send: impl FnOnce(&str) -> Result<IdeaIssue, SourceError>,
    ) -> Result<IdeaIssue, NotCreated> {
        let request = request_of(idea);
        let new = NewIssue {
            repo,
            request: &request,
            idea: None,
            permit,
            paced: false,
        };
        let mut made = None;
        let number = self.bot_try_create(&new, |marker| {
            let issue = send(marker)?;
            made = Some(issue.clone());
            Ok(issue)
        })?;
        Ok(made.unwrap_or_else(|| issue_of(repo, number)))
    }

    // ---- コメント ----

    /// Issue のコメントを、台帳を通して書く。同じ内容を前に書いて結果が分からなければ、届いたコメントを探して
    /// 返し、見つからない間は書かない。
    pub(crate) fn bot_tool_comment(
        &self,
        target: &ToolTarget<'_>,
        body: &str,
    ) -> Result<PostedComment, ApiError> {
        let print = tool_print(target, &format!("{ISSUE_COMMENT}|{}", sha256_hex(body)));
        let unsure = || conflict("bot_pause_handoff_unresolved", UNSURE_COMMENT);
        // 届いたと分かっても、まだ道具に答えていない行（`Closed`）も見る。答えた行（`Applied`）は見ないので、
        // 同じ内容をわざともう1度書くことはできる。
        let before = self
            .bot_docs::<IssuanceRow>(BotTable::Issuance)?
            .into_iter()
            .filter(|row| row.is_op(ISSUE_COMMENT) && row.fingerprint == print)
            .filter(|row| !row.never_sent())
            .max_by_key(|row| (row.created_at, row.operation_id.clone()))
            .filter(|row| !row.has_attempt(AttemptState::Applied));
        if let Some(row) = before {
            match self.bot_look_for_comment(&row, target.repo) {
                Ok(Some(comment)) => {
                    self.bot_tool_answered(&row.operation_id)?;
                    return Ok(comment);
                }
                Ok(None) if row.state.open() => return Err(unsure()),
                Ok(None) => {}
                Err(error) => return Err(upstream(error)),
            }
        }
        self.bot_boundary("write:issue-comment");
        let ticket = self.bot_tool_begin(target, ISSUE_COMMENT, print)?;
        self.bot_boundary("sending:issue-comment");
        let body = format!("{body}\n\n{}", mark_of(&ticket.operation_id));
        let sent = self.issues.comment(target.repo, target.issue, &body);
        self.bot_tool_finish(&ticket, &sent);
        sent.map_err(|error| failed(error, UNSURE_COMMENT))
    }

    pub(super) fn bot_look_for_comment(
        &self,
        row: &IssuanceRow,
        repo: &RepoRef,
    ) -> Result<Option<PostedComment>, SourceError> {
        let since = Timestamp::from_unix_secs(row.created_at.unix_secs() - SEARCH_MARGIN_SECS)
            .ok_or_else(|| SourceError::Failed("コメントを探す起点の時刻が範囲外".into()))?;
        let number = IssueNumber(row.pr.unwrap_or_default());
        let mark = mark_of(&row.operation_id);
        self.issues.find_comment(repo, number, &mark, since)
    }

    /// 結果の分からないコメントを、目印で探す（停止の途中の照合）。
    pub(super) fn bot_reconcile_comment(&self, row: &IssuanceRow, repo: &RepoRef) -> Verdict {
        let what = format!("Issue #{} のコメント", row.pr.unwrap_or_default());
        match self.bot_look_for_comment(row, repo) {
            Ok(Some(_)) => Verdict::Closed {
                evidence: "この書き込みの目印のあるコメントを見つけた".into(),
                issue: None,
            },
            Ok(None) => Verdict::Unresolved(format!(
                "{what}: 届いたか分からない（目印のあるコメントがまだ見つからない）。書き直さない"
            )),
            Err(error) => Verdict::Unresolved(format!("{what}: 書いたものを探せない: {error}")),
        }
    }

    /// 届いていたコメントを、道具の答えとして返す。行を「済み」にし、次の同じ内容は新しい書き込みにする。
    fn bot_tool_answered(&self, operation_id: &str) -> Result<(), ApiError> {
        let _serial = lock(&self.bot.lock);
        let Some(mut row) = self.bot_doc::<IssuanceRow>(BotTable::Issuance, operation_id)? else {
            return Ok(());
        };
        row.close_attempts("この書き込みの目印のあるコメントを見つけた");
        row.turn(
            AttemptState::Closed,
            AttemptState::Applied,
            "目印で見つけた",
        );
        row.refresh(self.clock.now());
        self.bot_save_row(&row)
    }

    // ---- ラベルと列 ----

    /// ラベルか列の書き込みを、台帳を通して送る。
    pub(crate) fn bot_tool_set(
        &self,
        target: &ToolTarget<'_>,
        what: ToolSet<'_>,
        send: impl FnOnce() -> Result<(), SourceError>,
    ) -> Result<(), ApiError> {
        let operation = what.name();
        self.bot_boundary(&format!("write:{operation}"));
        let ticket = self.bot_tool_begin(target, &operation, tool_print(target, &operation))?;
        self.bot_boundary(&format!("sending:{operation}"));
        let sent = send();
        self.bot_tool_finish(&ticket, &sent);
        sent.map_err(|error| failed(error, UNSURE_SET))
    }

    // ---- 台帳 ----

    /// 送る前に、試行を台帳へ保存する。同じ書き込みの行が開いているか、送られないまま終わっていれば、同じ行に
    /// 足す。
    fn bot_tool_begin(
        &self,
        target: &ToolTarget<'_>,
        operation: &str,
        print: String,
    ) -> Result<IssueTicket, ApiError> {
        let _serial = lock(&self.bot.lock);
        let repo = repo_id(target.repo);
        let generation = self.bot_write_gate(&scope::item_scope(Some(&repo)), target.permit)?;
        let now = self.clock.now();
        let same = self
            .bot_docs::<IssuanceRow>(BotTable::Issuance)?
            .into_iter()
            .filter(|row| row.kind == IssuanceKind::Maintenance && row.fingerprint == print)
            .find(|row| row.state.open() || row.never_sent());
        let row = match same {
            Some(mut row) => {
                self.bot_settle_lost_sending(&mut row);
                let unknown = |last: &Attempt| {
                    row.state.open()
                        && (operation == ISSUE_COMMENT || elapsed(last.at, now) < RETRY_SECS)
                };
                if row.has_attempt(AttemptState::Sending)
                    || row.attempts.last().is_some_and(unknown)
                {
                    return Err(conflict(
                        "bot_pause_handoff_unresolved",
                        "同じ書き込みの結果がまだ分からないので、今は送らない",
                    ));
                }
                row.attempts.retain(|a| a.state != AttemptState::NotSent);
                row.attempts.push(attempt(generation, now));
                row
            }
            None => IssuanceRow {
                kind: IssuanceKind::Maintenance,
                pr: Some(target.issue.0),
                operation: Some(operation.to_string()),
                ..self.bot_new_row(repo, print, generation, now)
            },
        };
        self.bot_start(row, Vec::new(), generation, now)
    }

    fn bot_tool_finish<T>(&self, ticket: &IssueTicket, sent: &Result<T, SourceError>) {
        let result = match sent {
            Ok(_) => IssueResult::Applied,
            Err(error) => IssueResult::of(error),
        };
        self.bot_issue_finish(ticket, result);
    }
}

/// 台帳の行 `operation_id` のコメントの目印。
fn mark_of(operation_id: &str) -> String {
    write_mark(&sha256_hex(operation_id)[..32])
}

fn tool_print(target: &ToolTarget<'_>, operation: &str) -> String {
    fingerprint(
        IssuanceKind::Maintenance,
        Some(&repo_id(target.repo)),
        Some(target.issue.0),
        None,
        Some(operation),
        None,
    )
}
