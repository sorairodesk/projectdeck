//! bot が作業セッションへ送る文の入口（#773）。
//!
//! Deck の知らせ（PR の節目、ぶつかりの見張り）、自動で始める Track、中断した作業の再開、dot の道具と窓口からの
//! 送信は、すべて [`Service::bot_post_to_session`] を通る。順番待ちに足す行は、PR の節目だけが再送の鍵と一緒に
//! 保存し（[`Service::once_bot_sending`]）、ほかは [`Service::bot_send_to_session`] が保存する。利用者の送信
//! （`sessions.rs`）は変えない。
//!
//! - 停止と保護の確認は、起動の門（[`super::bot_control::gate`]）の読み取りロックの中で行い、渡し終えるまで持つ。
//!   停止は門の書き込みロックの中でフェンスを閉じるので、送信は「閉じる前に済んだ」か「行われない」のどちらかに
//!   なる。
//! - bot の文を CLI に渡すのは [`Service::bot_deliver`] と、版の切り替えで止めた作業の続き（`update_pause.rs`）だけ。
//!   Codex へは、いつも順番待ちに入れてから `codex_messages.rs` が渡す（#90）。どれも、渡す前に、その実行を「bot の仕事を受けた」と停止ポートに記録するので、閉じる前に始まったターンは停止の確認対象に
//!   入る。
//! - すぐに渡せない文は `ProcessPool` にためず、`bot_outbox`（[`deck_store::BotOutboxStore`]）に入れる。渡すのは
//!   `send_queue.rs` の配送で、確認をやり直してから、同じ [`Service::bot_deliver`] で渡す。

use std::borrow::Cow;
use std::hash::BuildHasher;
use std::sync::atomic::Ordering;

use deck_agent::{AgentError, AgentRuntime, StartedBy};
use deck_api::*;
use deck_store::{BotMessage, NewBotMessage, QueueTarget, StoreError, StoredState};

use super::attention_stale::cloud_asker;
use super::bot_control::gate::{BotPermit, BotTarget};
use super::cloud::is_cloud_ask;
use super::dot_questions;
use super::dot_writes::{DotWrite, is_dot_write};
use super::revive::ended_session;
use super::send_queue::session_busy;
use super::{Service, agent_error, bot_control, conflict, is_ended, lock, new_id};

/// [`Service::bot_send_to_session`] の結果。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BotSent {
    /// 渡した。
    Sent(SendOutcome),
    /// 相手が今は受け取れないので、`bot_outbox` にためた。
    Queued(SendOutcome),
    /// bot が止まっているか、対象が保護中なので、渡さず、ためてもいない。
    Held,
    /// 書いたが、届いたか分からない（[`AgentError::DeliveryUnknown`]）。届いていれば2回になるので、送り直さない。
    Unconfirmed,
}

impl BotSent {
    /// 渡したか、ためた結果。渡せなければ、停止中か保護中か、届いたか分からないことのエラー（dot の道具と窓口用）。
    pub(crate) fn accepted(self, running: bool) -> Result<SendOutcome, ApiError> {
        match self {
            Self::Sent(outcome) | Self::Queued(outcome) => Ok(outcome),
            Self::Held if running => Err(bot_control::held()),
            Self::Held => Err(bot_control::fenced()),
            Self::Unconfirmed => Err(agent_error(AgentError::DeliveryUnknown)),
        }
    }
}

/// Track につないだ Issue・PR のリポジトリ（重なりを除く）。
pub(super) fn track_repos(track: &Track) -> Vec<RepoRef> {
    distinct(track.links.iter().filter_map(|link| match &link.item {
        TrackItem::Issue(item) | TrackItem::Pr(item) => Some(item.repo().clone()),
        TrackItem::Doc(_) => None,
    }))
}

pub(super) fn distinct(repos: impl IntoIterator<Item = RepoRef>) -> Vec<RepoRef> {
    let mut found: Vec<RepoRef> = Vec::new();
    for repo in repos {
        if !found.contains(&repo) {
            found.push(repo);
        }
    }
    found
}

/// 紐づけの Work のリポジトリ。なければ、つないだ Track の Issue・PR のリポジトリ。
fn repos_of<'a>(
    state: &StoredState,
    targets: impl Iterator<Item = &'a BindingTarget> + Clone,
) -> Vec<RepoRef> {
    let works = distinct(targets.clone().filter_map(|target| match target {
        BindingTarget::Work(work) => Some(work.repo.clone()),
        BindingTarget::Track(_) | BindingTarget::Project(_) => None,
    }));
    if !works.is_empty() {
        return works;
    }
    distinct(
        targets
            .filter_map(|target| match target {
                BindingTarget::Track(id) => state.tracks.iter().find(|t| &t.id == id),
                BindingTarget::Work(_) | BindingTarget::Project(_) => None,
            })
            .flat_map(track_repos),
    )
}

/// セッションの仕事のリポジトリ。
pub(super) fn session_repos(state: &StoredState, id: &SessionId) -> Vec<RepoRef> {
    repos_of(
        state,
        state
            .bindings
            .iter()
            .filter(|b| &b.session == id)
            .map(|b| &b.target),
    )
}

impl Service {
    /// 起動の紐づけ先のリポジトリ。Work にも Track にも決まらなければ、企画のリポジトリの全部。
    pub(super) fn repos_of_targets(
        &self,
        targets: &[BindingTarget],
    ) -> Result<Vec<RepoRef>, StoreError> {
        let state = lock(&self.inner).store.state()?;
        let found = repos_of(&state, targets.iter());
        if !found.is_empty() {
            return Ok(found);
        }
        Ok(distinct(targets.iter().flat_map(|target| {
            let project = match target {
                BindingTarget::Project(id) => state.projects.iter().find(|p| &p.id == id),
                BindingTarget::Track(_) | BindingTarget::Work(_) => None,
            };
            project.map_or_else(Vec::new, |project| project.repos.clone())
        })))
    }

    /// dot への知らせに付ける、セッションの仕事のリポジトリ。読めなければ、分からないとして空。
    pub(super) fn repos_of_session(&self, id: &SessionId) -> Vec<RepoRef> {
        let state = lock(&self.inner).store.state();
        state.map_or_else(|_| Vec::new(), |state| session_repos(&state, id))
    }

    /// dot への知らせに付ける、企画のリポジトリ（どのリポジトリの話かを1つに決められない知らせ用）。
    pub(super) fn repos_of_project(&self, id: &ProjectId) -> Vec<RepoRef> {
        let state = lock(&self.inner).store.state();
        let projects = state.map_or_else(|_| Vec::new(), |state| state.projects);
        projects
            .into_iter()
            .find(|p| &p.id == id)
            .map_or_else(Vec::new, |p| p.repos)
    }

    /// dot への知らせに付ける、判断待ちの対象のリポジトリ。
    pub(super) fn repos_of_attention(&self, item: &AttentionItem) -> Vec<RepoRef> {
        match (&item.work, &item.session) {
            (Some(work), _) => vec![work.repo.clone()],
            (None, Some(session)) => self.repos_of_session(session),
            (None, None) => Vec::new(),
        }
    }

    /// 送り先の対象。`repos` が空なら送り先から決め、それでも決まらなければ `Unknown`（有効な排他が1つでもあれば
    /// 渡さない）。
    pub(super) fn bot_target_of(
        &self,
        id: &SessionId,
        repos: &[RepoRef],
    ) -> Result<BotTarget, StoreError> {
        if !repos.is_empty() {
            return Ok(BotTarget::of(repos));
        }
        let found = session_repos(&lock(&self.inner).store.state()?, id);
        Ok(repos_or_unknown(found))
    }

    /// Deck が利用者の代わりに `item` へ答えてよいか（おやすみモードと、期限が来たときの推す案）。答えると bot の仕事が
    /// 先へ進むので、停止中と、その話のリポジトリの保護中は答えない。外した企画の話も、利用者が答えるまで待つ
    /// （#419）。門は取らない。
    pub(super) fn deck_may_answer(&self, item: &AttentionItem) -> bool {
        if self.waits_with_removed_project(item) {
            return false;
        }
        // 失敗が続いて止めている Track の作業も、先へ進めない（#1052）。
        if item
            .session
            .as_ref()
            .is_some_and(|id| self.session_stopped(id))
        {
            return false;
        }
        match self.deck_answer_target(item) {
            Ok(target) => self.bot.gate.allows(&target),
            Err(error) => {
                eprintln!(
                    "deck-service: 判断待ち {} の対象を読めないので、Deck からは答えない: {error}",
                    item.id
                );
                false
            }
        }
    }

    /// [`Self::deck_may_answer`] を、答えを渡し終えるまで持つ許可で確かめる。
    pub(super) fn deck_answer_permit(
        &self,
        item: &AttentionItem,
    ) -> Result<BotPermit<'_>, ApiError> {
        if self.waits_with_removed_project(item) {
            return Err(conflict(
                "今使っていない企画の判断待ちには、Deck からは答えない",
            ));
        }
        let target = self.deck_answer_target(item)?;
        self.bot
            .gate
            .permit(&target)
            .ok_or_else(|| self.bot_refusal())
    }

    /// 停止中か保護中で断るときのエラー。
    pub(super) fn bot_refusal(&self) -> ApiError {
        match self.bot_running() {
            true => bot_control::held(),
            false => bot_control::fenced(),
        }
    }

    /// 判断待ちに答えると進む仕事の対象。リポジトリが決まらなければ `Unknown`（有効な排他が1つでもあれば答えない）。
    fn deck_answer_target(&self, item: &AttentionItem) -> Result<BotTarget, StoreError> {
        // dot の書き込みの承認と dot の質問の `session` は dot の会話なので、仕事のセッションとして見ない。
        if is_dot_write(&item.id) {
            let preview = item.permission.as_ref().map(|p| p.input_preview.as_str());
            let write = preview.and_then(|text| serde_json::from_str::<DotWrite>(text).ok());
            let repos = match write {
                // Track を作る・動かすのは、Deck の中の記録だけ。
                Some(DotWrite::CreateTrack { .. } | DotWrite::MoveTrack { .. }) => {
                    return Ok(BotTarget::NoRepo);
                }
                Some(DotWrite::SendMessage { session, .. }) => {
                    return self.bot_target_of(&session, &[]);
                }
                Some(DotWrite::StartSession { work, .. }) => vec![work.repo],
                Some(DotWrite::EnqueuePr { pr, .. }) => vec![pr.repo().clone()],
                Some(
                    DotWrite::CreateIssue {
                        repo: Some(repo), ..
                    }
                    | DotWrite::ReportDeckIssue { repo, .. },
                ) => vec![repo],
                Some(DotWrite::CreateIssue {
                    repo: None,
                    project,
                    ..
                }) => self.repos_of_project(&project),
                Some(DotWrite::ReviewIdea { issues, .. }) => {
                    distinct(issues.iter().map(|issue| issue.repo().clone()))
                }
                None => Vec::new(),
            };
            return Ok(repos_or_unknown(repos));
        }
        if let Some(work) = &item.work {
            return Ok(BotTarget::repo(&work.repo));
        }
        if let Some(dot) = dot_questions::asker(&item.id) {
            let records = lock(&self.inner).store.coordinators()?;
            let project = records
                .into_iter()
                .find(|r| r.id == dot)
                .and_then(|r| r.project);
            let repos = project.map_or_else(Vec::new, |id| self.repos_of_project(&id));
            return Ok(repos_or_unknown(repos));
        }
        if let Some(session) = &item.session {
            return self.bot_target_of(session, &[]);
        }
        let track = is_cloud_ask(&item.id).then(|| cloud_asker(&item.id));
        let repos = match track.flatten() {
            Some(id) => {
                let state = lock(&self.inner).store.state()?;
                let track = state.tracks.iter().find(|t| t.id == id);
                track.map_or_else(Vec::new, track_repos)
            }
            None => Vec::new(),
        };
        Ok(repos_or_unknown(repos))
    }

    /// bot の文を作業セッションへ送る。`runtime` のロックを持ったまま呼ぶ。`repos` は文の対象（空なら送り先から
    /// 決める）。
    pub(crate) fn bot_send_to_session(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        text: &str,
        repos: &[RepoRef],
    ) -> Result<BotSent, ApiError> {
        let (sent, row) = self.bot_post_to_session(runtime, id, text, repos)?;
        if let Some(row) = row {
            lock(&self.inner).store.put_bot_messages(&[row])?;
        }
        Ok(sent)
    }

    /// [`Self::bot_send_to_session`] の、`bot_outbox` にためる行を保存せずに返す形（[`BotSent::Queued`] のとき
    /// だけ返す）。呼ぶ側が、再送の鍵と一緒に保存する（[`Service::once_bot_sending`]）。
    pub(crate) fn bot_post_to_session(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        text: &str,
        repos: &[RepoRef],
    ) -> Result<(BotSent, Option<NewBotMessage>), ApiError> {
        self.pump_locked(runtime);
        let session = self.owned_session(id)?;
        if is_ended(session.state) {
            return Err(ended_session());
        }
        self.ensure_codex_listens(&session)?;
        self.ensure_not_restoring(id)?;
        let target = self.bot_target_of(id, repos)?;
        // 渡せない相手のプロセスを、わざわざ起こし直さない。渡してよいかは、下の許可で決める。
        if !self.bot.gate.allows(&target) {
            return Ok((BotSent::Held, None));
        }
        // 失敗が続いて止めている Track の作業は、利用者が再開を選ぶまで進めない（#1052）。
        if self.session_stopped(id) {
            return Ok((BotSent::Held, None));
        }
        if session.provider == Provider::Codex {
            // 手の空いた Codex からは出来事が来ない。次の取り出しで渡せるように印を立てる。
            self.queue_dirty.store(true, Ordering::SeqCst);
            let queue = QueueTarget::Session(id.clone());
            let row = self.new_bot_message(queue, repos.to_vec(), text.to_owned());
            return Ok((BotSent::Queued(queued()), Some(row)));
        }
        let draining = self.draining();
        // 版の切り替えで止めた会話は、枠が空くまで起こさない。空いたら、続きの知らせと一緒に渡す（#1237）。
        let noted = lock(&self.dot_workers).paused(id).is_some();
        let later = draining || (noted && !runtime.can_run_now(id));
        if !later && let Err(error) = self.revive_if_unknown(runtime, id, StartedBy::Bot, false) {
            // 起こし直しは停止ポートのフェンスを通る。止まったために断られたのなら、失敗ではない。
            return if self.bot_running() {
                Err(error)
            } else {
                Ok((BotSent::Held, None))
            };
        }
        self.bot_boundary("bot_send");
        let Some(permit) = self.bot.gate.permit(&target) else {
            return Ok((BotSent::Held, None));
        };
        let queue = QueueTarget::Session(id.clone());
        let session = self.owned_session(id)?;
        let ready = !later
            && !session_busy(session.state)
            && !self.waits_for_folder(runtime, &session)
            && !self.has_deliverable(&queue)?
            && runtime.can_run_now(id);
        if !ready {
            let row = self.new_bot_message(queue, repos.to_vec(), text.to_owned());
            return Ok((BotSent::Queued(queued()), Some(row)));
        }
        let sent = self.bot_deliver(&permit, runtime, id, text);
        // `pump_locked` は順番待ちを起こすときに門を取るので、呼ぶ前に放す。
        drop(permit);
        self.pump_locked(runtime);
        let sent = match sent {
            Ok(outcome) => BotSent::Sent(outcome),
            Err(AgentError::Fenced(_)) => BotSent::Held,
            Err(AgentError::DeliveryUnknown) => BotSent::Unconfirmed,
            Err(error) => return Err(agent_error(error)),
        };
        Ok((sent, None))
    }

    /// 許可を持って、bot の文を動ける相手に渡す。渡す前に「bot の仕事を受けた」と記録し、渡せなくても消さない
    /// （停止の確認対象に入る側に倒す）。
    pub(super) fn bot_deliver(
        &self,
        _permit: &BotPermit<'_>,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        text: &str,
    ) -> Result<SendOutcome, AgentError> {
        self.refuse_unsendable(id)?;
        self.mark_for_bot(runtime, id)?;
        let noted = self.with_limit_note(id, false, text);
        let aside = matches!(noted, Cow::Borrowed(_)) && self.begin_aside(id, text);
        let sent = self.send_noting(runtime, id, &noted, &[]);
        if aside {
            self.note_aside_sent(id, &sent);
        }
        sent
    }

    /// Codex の会話なら断る。Codex へは `start_turn` だけで渡し、返事を待つ（`codex_messages.rs`）。ふつうは、その前に
    /// 分かれている。ここは、渡す直前の最後の守り。
    /// スレッドと版の切り替えの続きは、ここを通らない（Codex は会話用にならず、一時停止もしない）。
    pub(super) fn refuse_unsendable(&self, id: &SessionId) -> Result<(), AgentError> {
        let session = self.owned_session(id);
        match session.is_ok_and(|session| session.provider == Provider::Codex) {
            true => Err(AgentError::NotOwned(id.clone())),
            false => Ok(()),
        }
    }

    /// bot の文を `bot_outbox` に足す。保存だけで、渡すときに停止と保護を確かめる。
    pub(super) fn put_bot_message(
        &self,
        target: QueueTarget,
        repos: Vec<RepoRef>,
        text: &str,
    ) -> Result<(), StoreError> {
        let message = self.new_bot_message(target, repos, text.to_owned());
        lock(&self.inner).store.put_bot_messages(&[message])
    }

    pub(crate) fn new_bot_message(
        &self,
        target: QueueTarget,
        repos: Vec<RepoRef>,
        text: String,
    ) -> NewBotMessage {
        let now = self.clock.now();
        let random = std::hash::RandomState::new().hash_one(&text);
        NewBotMessage {
            id: QueuedMessageId(new_id("qb", now, random)),
            target,
            repos,
            text,
            queued_at: now,
        }
    }
}

/// 利用者の答えの ID の頭。知らせ（`qb`）と見分け、企画を使っているか分からない間も渡す（#2394）。前の版がためた答えには
/// 付いていない。
const ANSWER: &str = "qa";

/// 利用者の答えを dot に知らせる発言にする。
pub(crate) fn as_answer(mut message: NewBotMessage) -> NewBotMessage {
    message.id.0.replace_range(..ANSWER.len(), ANSWER);
    message
}

/// 利用者の答えを知らせる発言か。
pub(crate) fn is_answer(bot: &BotMessage) -> bool {
    bot.message.id.0.starts_with(ANSWER)
}

/// リポジトリが決まらなければ、対象は分からない。
pub(super) fn repos_or_unknown(repos: Vec<RepoRef>) -> BotTarget {
    if repos.is_empty() {
        BotTarget::Unknown
    } else {
        BotTarget::Repos(repos)
    }
}

/// 順番待ちにためた結果。
pub(crate) fn queued() -> SendOutcome {
    SendOutcome {
        turn_id: None,
        queued: true,
        duplicate: false,
    }
}
