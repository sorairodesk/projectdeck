//! 結果の分からない書き込みを、所有者が確かめて閉じる口（#1186）。`resolve_handoff` から呼ぶ。
//!
//! ラベルの付け外しのように、終わったと確かめる方法のない書き込みは、照合だけでは閉じられず、停止済みと保護の
//! 解除を妨げ続ける。Deck は、時間がたったことや望んだ状態を見たことだけでは閉じない。所有者が2回に分けて閉じる。
//!
//! 1. 見る（`operation_id` だけ）：照合し、まだ分からなければ、GitHub の今の状態を読んで見せる。
//! 2. 閉じる（`confirm` と `evidence_ref`）：読み直し、見せたものと同じときだけ閉じる。
//!
//! 閉じたあとに、前の送信が遅れて届くことはある。何が起きるかを、見せる文に書く（[`risk`]）。

use deck_api::{
    ApiError, ApiErrorKind, BotClosingView, BotControlCommand, BotControlResponse,
    BotControlStatus, BotSeenView, GitHubItem, IssueNumber, PrState, RepoRef, Timestamp,
};
use deck_sources::QueuePr;
use deck_store::BotTable;
use serde_json::json;

use super::ideas::end_request;
use super::issuance::{Verdict, ledger_item};
use super::ledger::{
    AUTO_MERGE_ON, AttemptState, HELD_LABEL_OFF, IDEA_COLUMN, ISSUE_COMMENT, ISSUE_LABEL,
    IssuanceKind, IssuanceRow, IssuanceState, OWNER_CLOSED, RequestEnd, Seen, UPDATE_BRANCH,
};
use super::machine::{self, Audit, Ctx};
use super::ops::{conflict, sha256_hex};
use super::state::BotState;
use super::writes::{elapsed, repo_ref, request_marker};
use crate::service::{Service, api_error, internal, lock};

/// 見せてから、閉じられる時間。
const SEEN_SECS: i64 = 600;
/// 最後に送ってから、閉じられるようになるまでの時間。送った直後の「まだない」を見て閉じないように待つ。
const WAIT_SECS: i64 = 300;
/// Issue の作成とコメントの、同じ時間。遅れて届くと二重になって公開の場所に残るので、長くする。
const WAIT_NEW_SECS: i64 = 3600;

type Docs = Vec<(BotTable, String, String)>;

/// `resolve_handoff` の要求と、その主体。
pub(super) struct Asked<'a> {
    pub actor: &'a str,
    pub origin: &'a str,
    pub command: &'a BotControlCommand,
    pub fingerprint: &'a str,
}

fn unresolved(why: impl Into<String>) -> ApiError {
    conflict("bot_pause_handoff_unresolved", why)
}

fn invalid(why: &str) -> ApiError {
    api_error(ApiErrorKind::Invalid, why)
}

impl Service {
    /// `operation` の回収で送った、まだ終わっていない子の行。
    fn bot_open_children(&self, operation: &str) -> Result<Vec<IssuanceRow>, ApiError> {
        let mut rows = self.bot_docs::<IssuanceRow>(BotTable::Issuance)?;
        rows.retain(|r| r.parent_operation_id.as_deref() == Some(operation) && r.state.open());
        Ok(rows)
    }

    /// 見る。照合し、まだ分からなければ、GitHub の今の状態を行に残して見せる。
    pub(super) fn bot_look_handoff(
        &self,
        row: IssuanceRow,
        asked: &Asked<'_>,
    ) -> Result<BotControlResponse, ApiError> {
        let children = self.bot_open_children(&row.operation_id)?;
        // 終わった行は照合しない（ラベルなどは終わっていても「分からない」が返り、項目ができてしまう）。
        let verdict = (row.state.open() || row.state == IssuanceState::RetainedInert)
            .then(|| self.bot_reconcile_row(&row));
        let unknown = match row.state.open() {
            true => matches!(verdict, Some(Verdict::Unresolved(_))),
            false => !children.is_empty(),
        };
        let seen = (unknown && row.kind != IssuanceKind::Unknown && !row.withdraws()).then(|| {
            let (text, failed) = match self.bot_observe(&row) {
                Ok(text) => (text, false),
                Err(why) => (why, true),
            };
            self.bot_boundary("observed:look");
            let at = self.clock.now();
            Seen { at, text, failed }
        });
        // 元の行が開いていれば、確認対象はそちらが持つ。
        let children = match row.state.open() {
            true => Vec::new(),
            false => children
                .into_iter()
                .map(|child| {
                    let verdict = self.bot_reconcile_row(&child);
                    (child, verdict)
                })
                .collect(),
        };
        self.bot_record_look(row, verdict, children, seen, asked)
    }

    /// 照合の結果と、見た状態を保存する。
    fn bot_record_look(
        &self,
        row: IssuanceRow,
        verdict: Option<Verdict>,
        children: Vec<(IssuanceRow, Verdict)>,
        seen: Option<Seen>,
        asked: &Asked<'_>,
    ) -> Result<BotControlResponse, ApiError> {
        let operation = row.operation_id.clone();
        let _serial = lock(&self.bot.lock);
        let (mut state, revision) = self.bot_read().map_err(internal)?;
        self.bot_expect_rev(asked.command, revision)?;
        let ctx = Ctx {
            now: self.clock.now(),
            revision,
            actor: asked.actor,
            origin: asked.origin,
        };
        let stop = state.stop_generation.unwrap_or(state.generation);
        let mut docs = Docs::new();
        let read = verdict
            .map(|v| (row.clone(), v))
            .into_iter()
            .chain(children);
        for (row, verdict) in read {
            self.bot_apply_ledger(&mut state, &ctx, stop, row, verdict, &mut docs);
        }
        let stored: Option<IssuanceRow> = self.bot_doc(BotTable::Issuance, &operation)?;
        let unchanged = stored.filter(|now| now.same_write(&row));
        if let (Some(seen), Some(unchanged)) = (seen, unchanged) {
            // 照合が書き直した行があれば、それに足す。見せただけなので、行を変えた時刻は動かさない。
            let written = docs.iter().position(|(_, id, _)| *id == operation);
            let mut now = match written.map(|at| docs.remove(at)) {
                Some((_, _, body)) => serde_json::from_str(&body).map_err(internal)?,
                None => unchanged,
            };
            now.seen = Some(seen);
            push(&mut docs, &now)?;
        }
        let now = docs.iter().find(|(_, id, _)| *id == operation);
        let finished = match now {
            Some((_, _, body)) => serde_json::from_str(body).map_err(internal)?,
            None => self
                .bot_doc::<IssuanceRow>(BotTable::Issuance, &operation)?
                .unwrap_or(row),
        };
        if !finished.state.open() {
            resolve_items(&mut state, &operation);
        }
        let audits = vec![Audit(json!({
            "event": "handoff_rechecked", "actor": asked.actor, "origin": asked.origin,
            "revision": revision, "detail": {"operation_id": operation},
        }))];
        self.bot_finish(
            revision,
            &state,
            audits,
            docs,
            asked.command,
            asked.fingerprint,
            (None, None),
        )
    }

    /// 閉じる。見せたものが今も同じで、送ってから時間がたっているときだけ、行と子の行を終わりにする。
    pub(super) fn bot_close_handoff(
        &self,
        row: IssuanceRow,
        asked: &Asked<'_>,
    ) -> Result<BotControlResponse, ApiError> {
        let checked = asked
            .command
            .evidence_ref
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| invalid("何を確かめたか（evidence_ref）が要る"))?;
        if row.kind == IssuanceKind::Unknown {
            return Err(invalid(
                "この版の知らない種類の書き込みなので閉じられない（書いた版で確かめる）",
            ));
        }
        if row.withdraws() {
            return Err(invalid(
                "外す操作は停止も保護も妨げないので、閉じなくてよい",
            ));
        }
        let operation = row.operation_id.clone();
        let children = self.bot_open_children(&operation)?;
        self.bot_closable(&row, &children)?;
        if row.state.open() {
            let verdict = self.bot_reconcile_row(&row);
            if matches!(
                verdict,
                Verdict::Closed { .. } | Verdict::Absent(_) | Verdict::Inert(_)
            ) {
                return self.bot_record_look(row, Some(verdict), Vec::new(), None, asked);
            }
        }
        let text = self
            .bot_observe(&row)
            .map_err(|why| unresolved(format!("今の状態を読めないので閉じられない: {why}")))?;
        self.bot_boundary("observed:close");
        if row.seen.as_ref().is_none_or(|seen| seen.text != text) {
            return Err(unresolved(format!(
                "今の状態が、見せたときと違うので閉じない。もう1度見てから閉じる（今：{text}）"
            )));
        }

        let _serial = lock(&self.bot.lock);
        let (mut state, revision) = self.bot_read().map_err(internal)?;
        self.bot_expect_rev(asked.command, revision)?;
        let current: Option<IssuanceRow> = self.bot_doc(BotTable::Issuance, &operation)?;
        if current.as_ref() != Some(&row) || self.bot_open_children(&operation)? != children {
            return Err(unresolved(
                "確かめている間に台帳の行が変わった。もう1度見てから閉じる",
            ));
        }
        self.bot_closable(&row, &children)?;
        let now = self.clock.now();
        let evidence = format!("{OWNER_CLOSED}（{checked}）。見た状態：{text}");
        let mut docs = Docs::new();
        let mut closed = Vec::new();
        for mut row in std::iter::once(row).chain(children) {
            if !row.state.open() {
                continue;
            }
            close(&mut row, &evidence, now);
            self.bot_link_idea(&mut row, &mut docs, now);
            self.bot_end_orphan(&mut row, now)?;
            push(&mut docs, &row)?;
            resolve_items(&mut state, &row.operation_id);
            lock(&self.bot.checked).remove(&row.operation_id);
            closed.push(row.operation_id);
        }
        let audits = vec![Audit(json!({
            "event": "ledger_closed_by_owner", "actor": asked.actor, "origin": asked.origin,
            "revision": revision,
            "detail": {"operations": closed, "seen": text, "evidence_ref": checked},
        }))];
        self.bot_finish(
            revision,
            &state,
            audits,
            docs,
            asked.command,
            asked.fingerprint,
            (None, None),
        )
    }

    /// 閉じてよいか（GitHub を読まずに分かる分）。
    fn bot_closable(&self, row: &IssuanceRow, children: &[IssuanceRow]) -> Result<(), ApiError> {
        let open = || {
            std::iter::once(row)
                .chain(children)
                .filter(|r| r.state.open())
        };
        let Some(sent) = open().map(IssuanceRow::last_sent).max() else {
            return Err(unresolved(
                "この書き込みはもう終わっているので、閉じるものがない",
            ));
        };
        if children.iter().any(|c| c.kind == IssuanceKind::RunCancel) {
            return Err(unresolved(
                "run の取り消しの結果が分からないまま残っているので閉じられない",
            ));
        }
        let inflight = lock(&self.bot.inflight);
        if open().any(|r| inflight.contains(&r.operation_id)) {
            return Err(unresolved("送信中なので閉じられない"));
        }
        drop(inflight);
        let now = self.clock.now();
        let wait = close_wait(row);
        if elapsed(sent, now) < wait {
            return Err(unresolved(format!(
                "最後に送ってから{}分たっていないので閉じられない",
                wait / 60
            )));
        }
        match &row.seen {
            Some(seen) if !seen.failed && seen.at > sent && elapsed(seen.at, now) <= SEEN_SECS => {
                Ok(())
            }
            _ => Err(unresolved(format!(
                "まだ見ていないか、見てから{}分たったので閉じられない。もう一度、今の状態を見てから閉じる（API では \
                 confirm を付けずに送る）",
                SEEN_SECS / 60
            ))),
        }
    }

    /// 所有者が閉じた Issue の要求を、待つ案がもうなければ「要らなくなった」にする。残すと、終わりのない要求に
    /// 見え、前の版に戻せなくなる（[`super::floor`]）。
    fn bot_end_orphan(&self, row: &mut IssuanceRow, now: Timestamp) -> Result<(), ApiError> {
        if row.kind == IssuanceKind::IssueCreate && !row.by_tool() && !self.bot_idea_waits(row)? {
            end_request(row, RequestEnd::Unneeded, now);
        }
        Ok(())
    }

    /// 書き込み先の今の状態を読み、人が読む文にする。閉じるときにもう1度読んで比べるので、同じ状態なら同じ文に
    /// なる。読めなければ、その理由。
    fn bot_observe(&self, row: &IssuanceRow) -> Result<String, String> {
        let repo = repo_ref(row.repo.as_deref()).ok_or("リポジトリを確定できない")?;
        if row.kind == IssuanceKind::IssueCreate {
            let found = self.bot_look_for_issue(row, &repo)?;
            return Ok(match found {
                Some(number) => format!("目印のある Issue #{number} がある"),
                None => "目印のある Issue は見つからない".into(),
            });
        }
        let number = row.pr.ok_or("番号を確定できない")?;
        match row.operation.as_deref() {
            Some(ISSUE_COMMENT) => {
                let found = self
                    .bot_look_for_comment(row, &repo)
                    .map_err(|e| e.to_string())?;
                Ok(match found {
                    Some(_) => format!("Issue #{number} に、目印のあるコメントがある"),
                    None => format!("Issue #{number} に、目印のあるコメントは見つからない"),
                })
            }
            Some(IDEA_COLUMN) => self.bot_observe_column(&repo, number),
            Some(operation) if operation.starts_with(ISSUE_LABEL) => {
                let labels = self
                    .issues
                    .labels(&repo, IssueNumber(number))
                    .map_err(|e| e.to_string())?;
                Ok(format!("Issue #{number} のラベル：{}", names(labels)))
            }
            _ => {
                let queue = self.merge_queue.get().ok_or(
                    "マージキューの設定がないので PR を読めない（設定を戻してから確かめる）",
                )?;
                let pr = queue
                    .github
                    .pr(&repo, number)
                    .map_err(|e| format!("PR を読めない: {e}"))?;
                Ok(pr_text(pr))
            }
        }
    }

    /// Issue が、リポジトリの企画の看板のどの列にあるか。
    fn bot_observe_column(&self, repo: &RepoRef, number: u32) -> Result<String, String> {
        let boards = self.issues.boards_of(repo);
        if boards.is_empty() {
            return Err("リポジトリの企画に看板の設定がないので読めない".into());
        }
        let item = GitHubItem::new(repo.clone(), IssueNumber(number));
        self.board_reader.check_quota().map_err(|e| e.to_string())?;
        let mut columns = Vec::new();
        for board in boards {
            let items = self
                .board_reader
                .fetch_items(&board)
                .map_err(|e| format!("看板を読めない: {e}"))?;
            let at = match items.iter().find(|i| i.item == item).map(|i| i.status) {
                Some(Some(column)) => format!("{column:?} の列"),
                Some(None) => "列の欄が空か、Deck の知らない列".into(),
                None => "入っていない".into(),
            };
            columns.push(format!("看板 {}/{}：{at}", board.owner, board.number));
        }
        Ok(format!("Issue #{number}（{}）", columns.join("、")))
    }
}

fn push(docs: &mut Docs, row: &IssuanceRow) -> Result<(), ApiError> {
    let body = serde_json::to_string(row).map_err(internal)?;
    docs.push((BotTable::Issuance, row.operation_id.clone(), body));
    Ok(())
}

fn resolve_items(state: &mut BotState, reference: &str) {
    while let Some(id) = ledger_item(state, reference) {
        machine::resolve_item(state, &id);
    }
}

/// 所有者が確かめた行を終わりにする。Issue の作成は「届いていない」にして、もう1度頼まれたら作れるようにする。
/// 1つの目印で2回は送らないので、目印も替える（前の目印は証拠に残す）。
fn close(row: &mut IssuanceRow, evidence: &str, now: Timestamp) {
    let creates = row.kind == IssuanceKind::IssueCreate;
    row.begin_attempts();
    for attempt in row.attempts.iter_mut().filter(|a| a.state.open()) {
        attempt.state = match creates {
            true => AttemptState::NotSent,
            false => AttemptState::Closed,
        };
        attempt.note = Some(OWNER_CLOSED.into());
    }
    let mut evidence = evidence.to_string();
    if let Some(before) = row.marker.take_if(|_| creates) {
        // 前にも閉じていれば、その目印も残す。
        let earlier = row.evidence.take().map(|e| format!("{e}\n"));
        evidence = format!(
            "{}{evidence}。前の目印：{before}",
            earlier.unwrap_or_default()
        );
        row.marker = Some(request_marker(&sha256_hex(&before)));
    }
    row.evidence = Some(evidence);
    row.seen = None;
    row.refresh(now);
}

/// 最後に送ってから閉じられるまでの秒。
fn close_wait(row: &IssuanceRow) -> i64 {
    match row.searched() {
        true => WAIT_NEW_SECS,
        false => WAIT_SECS,
    }
}

/// 閉じたあとに、前の送信が遅れて届いたら起きること。
fn risk(row: &IssuanceRow) -> &'static str {
    match (row.kind, row.operation.as_deref().unwrap_or("")) {
        (IssuanceKind::IssueCreate, _) if row.by_tool() => {
            "閉じると、bot は頼まれたときに作り直せる。前の分が遅れて届くと、Issue が二重になる"
        }
        (IssuanceKind::IssueCreate, _) => {
            "閉じると、案の採用が続いていれば Deck がすぐ作り直す。前の分が遅れて届くと、Issue が二重になる"
        }
        (IssuanceKind::MarkReady, _) => "閉じたあとに遅れて届くと、PR が Ready になる",
        (_, ISSUE_COMMENT) => "閉じたあとに遅れて届くと、書き直した分とコメントが二重になる",
        (_, IDEA_COLUMN) => "閉じたあとに遅れて届くと、カードが Idea の列に戻る",
        (_, AUTO_MERGE_ON) => {
            "閉じたあとに遅れて届くと、自動マージが有効になり得る。確実に止めるには、PR を Draft に戻す"
        }
        (_, UPDATE_BRANCH) => "閉じたあとに遅れて届くと、取り込みのコミットが増える",
        (IssuanceKind::LabelAdd, _) => {
            "閉じたあとに遅れて届くと、キューのラベルが付き、PR が merge され得る。確実に止めるには、PR を Draft に戻す"
        }
        (_, HELD_LABEL_OFF) => {
            "閉じたあとに遅れて届くと、止めている印（merge:held）が外れ、PR が自動マージで入り得る。確実に止めるには、PR を Draft に戻す"
        }
        _ => "閉じたあとに遅れて届くと、ラベルが変わる",
    }
}

/// ラベルの名前の一覧。読むたびに順番が変わっても同じ文にする。
fn names(mut labels: Vec<String>) -> String {
    if labels.is_empty() {
        return "なし".into();
    }
    labels.sort();
    labels.join("、")
}

fn pr_text(pr: QueuePr) -> String {
    let state = match pr.state {
        PrState::Draft => "Draft",
        PrState::Open => "開いている",
        PrState::Merged => "merge 済み",
        PrState::Closed => "閉じている",
    };
    let auto = match pr.auto_merge {
        true => "有効",
        false => "無効",
    };
    let head: String = pr.head_sha.chars().take(12).collect();
    format!(
        "PR #{}（{state}、head は {head}、自動マージは{auto}、ラベル：{}）",
        pr.number,
        names(pr.labels)
    )
}

/// 停止の状態の、所有者が確かめて閉じられる項目に、見た状態と、閉じられる間を足す。
pub(super) fn show(status: &mut BotControlStatus, rows: &[IssuanceRow]) {
    let find = |id: &str| rows.iter().find(|row| row.operation_id == id);
    for view in &mut status.unresolved {
        let Some(item) = find(&view.target).filter(|row| row.state.open()) else {
            continue;
        };
        let row = item.parent_operation_id.as_deref().and_then(find);
        let row = row.unwrap_or(item);
        if row.kind == IssuanceKind::Unknown || row.withdraws() {
            continue;
        }
        // 元の行と子の行を一緒に閉じるので、最後に送ったものから数える（[`Service::bot_closable`]）。
        let children: Vec<_> = rows
            .iter()
            .filter(|r| r.parent_operation_id.as_ref() == Some(&row.operation_id) && r.state.open())
            .collect();
        if children.iter().any(|c| c.kind == IssuanceKind::RunCancel) {
            continue;
        }
        let sent = children
            .iter()
            .map(|c| c.last_sent())
            .fold(row.last_sent(), Ord::max);
        view.closing = Some(BotClosingView {
            operation_id: row.operation_id.clone(),
            risk: risk(row).into(),
            not_before: later(sent, close_wait(row)),
            seen: row
                .seen
                .as_ref()
                .filter(|seen| seen.at > sent)
                .map(|seen| BotSeenView {
                    at: seen.at,
                    text: seen.text.clone(),
                    failed: seen.failed,
                    until: later(seen.at, SEEN_SECS),
                }),
        });
    }
}

fn later(at: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(at.unix_secs() + secs).unwrap_or(at)
}
