//! 作業のチェックポイント（#100）。`GET/POST /v2/sessions/{session}/checkpoints` と
//! `POST /v2/sessions/{session}/checkpoints/{checkpoint}/restore`。git の扱いは
//! [`crate::worktree_checkpoint`]、使えるセッション（Deck が持つ、サービスの PC で動く作業用の
//! セッションで、worktree が Deck の置き場所の中にあるもの）は変更（diff）と同じ（[`Service::work_dir`]）。
//!
//! # 戻すもの・戻さないもの
//!
//! - 戻す：worktree のファイル。追跡しているファイルの中身（コミットしていない変更も）と、git が無視しない
//!   追跡していないファイル（チェックポイントになかったものは消し、あったものは書き戻す）。
//! - 戻さない：git が無視するファイル（`target/` など。消しも書き換えもしない。ぶつかるときは断る）、
//!   `HEAD`・ブランチ（エージェントが後で積んだコミットはそのまま残り、`git status` には、その
//!   コミットからチェックポイントの中身へ戻す変更として見える）、利用者の索引（ステージ）、会話（Claude
//!   は戻したことを知らない。続けるときは、戻したことを発言で伝える）。
//! - 戻す前に、今の状態を「戻す前」のチェックポイントとして残す。それへ戻せば取り消せる。
//!
//! # まだないもの：チェックポイントから分ける（fork）
//!
//! チェックポイントの時点のファイルを新しい worktree（新しいブランチ）に置き、会話もその時点から分けて
//! 新しいセッションで続けることは、まだできない。調べたこと：
//!
//! - 会話を分けるのは、既存の fork（`POST /v2/sessions/{session}/fork`、`claude --resume <id>
//!   --fork-session`）でできる。Claude Code の CLI（2.1 系）には、隠れた指定 `--resume-session-at
//!   <返答の uuid>`（`-p` のときだけ。Agent SDK の `resumeSessionAt`）があり、会話をある返答のところまでで
//!   切って再開できる。そのためにチェックポイントに返答の uuid（[`deck_api::Checkpoint::message_uuid`]）を
//!   残している。
//! - 残る問題：CLI は会話の記録を作業フォルダごとの場所に置くので、別の worktree から `--resume` したとき
//!   に元の会話を見つけられるかを、まだ確かめていない。新しい worktree を同じ Issue にもう1つ作る仕組み
//!   （[`crate::Workspaces`] は Issue ごとに1つのフォルダを使い回し、片付けもその前提）もまだない。
use super::diff::refuse_copies;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use deck_api::*;

use super::send_queue::session_busy;
use super::worktree_hooks::setup_running;
use super::{MAX_PAGE, Service, api_error, conflict, invalid, is_ended, lock};
use crate::worktree_checkpoint::{
    self, CheckpointError, ErrorKind, Meta, Restored, UserExcludes, clean_label, parse_number,
};
use crate::worktree_diff::Limits;

/// 何ができるかを、断るときの文に入れる。
const WHAT: &str = "チェックポイントを使える";

/// 戻している worktree のセッションに、ターンを始めさせないときの文。
pub(super) const RESTORING: &str = "この worktree のファイルをチェックポイントへ戻している途中なので、今は始められない。戻し終わってからもう一度送る";
/// Codex の変更を取り込んでいる worktree の、同じ断り。
pub(super) const IMPORTING: &str = "この worktree に Codex の変更を取り込んでいる途中なので、今は始められない。取り込み終わってからもう一度送る";

/// worktree のファイルを、まとめて書き換えるわけ。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Rewrite {
    /// チェックポイントへ戻す。
    Restore,
    /// Codex の変更を取り込む（`codex_import.rs`）。
    Import,
}

impl Rewrite {
    /// 断りの文に入れる、「できない」と「する」。
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Restore => ("戻せない", "戻す"),
            Self::Import => ("取り込めない", "取り込む"),
        }
    }
}

/// ファイルを書き換えている worktree の印（[`Service::restoring`] か [`Service::importing`]）。書き終わったら
/// （失敗しても）外し、待たせた発言を渡し直させる。
pub(super) struct RestoringMark<'a> {
    service: &'a Service,
    dir: PathBuf,
    why: Rewrite,
}

impl Drop for RestoringMark<'_> {
    fn drop(&mut self) {
        lock(self.service.rewriting(self.why)).remove(&self.dir);
        self.service.queue_dirty.store(true, Ordering::SeqCst);
    }
}

fn checkpoint_error(id: &SessionId, error: CheckpointError) -> ApiError {
    eprintln!(
        "deck-service: セッション {} のチェックポイント: {}: {}",
        id.0, error.shown, error.detail
    );
    let kind = match error.kind {
        ErrorKind::NotFound => ApiErrorKind::NotFound,
        ErrorKind::Conflict => ApiErrorKind::Conflict,
        ErrorKind::Git => ApiErrorKind::Upstream,
    };
    api_error(kind, error.shown)
}

/// パスの `{checkpoint}`（番号）を読む。
fn checkpoint_number(raw: &str) -> Result<u32, ApiError> {
    parse_number(raw).ok_or_else(|| invalid(format!("チェックポイントの番号が不正: {raw:?}")))
}

/// セッションの作業フォルダ `cwd` が、worktree の一番上 `dir`（実体のパス）か、その中か。
pub(super) fn uses_dir(cwd: &str, dir: &Path) -> bool {
    let cwd = Path::new(cwd);
    if cwd.as_os_str().is_empty() || !cwd.is_absolute() {
        return false;
    }
    cwd.starts_with(dir) || std::fs::canonicalize(cwd).is_ok_and(|real| real.starts_with(dir))
}

impl Service {
    /// チェックポイントの一覧（新しい順）。
    pub fn checkpoints(&self, id: &SessionId) -> Result<CheckpointList, ApiError> {
        let (dir, _) = self.work_dir(id, WHAT)?;
        let listed =
            worktree_checkpoint::list(&dir, &id.0).map_err(|error| checkpoint_error(id, error))?;
        Ok(CheckpointList {
            generated_at: self.clock.now(),
            session: id.clone(),
            checkpoints: listed.iter().map(|found| found.to_api()).collect(),
            max_checkpoints: MAX_CHECKPOINTS_PER_SESSION,
        })
    }

    /// `checkpoint` から、`query.to` のチェックポイント（省くと今の worktree）までの変更。読むだけなので、
    /// 作業中でも読め、worktree ごとの鍵も取らない。
    pub fn checkpoint_diff(
        &self,
        id: &SessionId,
        checkpoint: &str,
        query: CheckpointDiffQuery,
    ) -> Result<CheckpointDiff, ApiError> {
        let number = checkpoint_number(checkpoint)?;
        let (dir, _) = self.work_dir(id, WHAT)?;
        let found = worktree_checkpoint::compare(
            &dir,
            &id.0,
            number,
            query.to,
            Limits::default(),
            &UserExcludes::from_env(),
        )
        .map_err(|error| checkpoint_error(id, error))?;
        let mut files = found.files;
        // 変更（diff）と同じく、鍵らしい文字列は返す前に伏せる（#228）。
        let hidden = crate::redact::redact_diff(&mut files);
        if !hidden.is_empty() {
            eprintln!(
                "deck-service: セッション {} のチェックポイントの差分に秘密の形の文字列があったので伏せた（{hidden}）",
                id.0
            );
        }
        Ok(CheckpointDiff {
            generated_at: self.clock.now(),
            session: id.clone(),
            from: found.from.to_api(),
            to: found.to.map(|to| to.to_api()),
            files,
            omitted_files: found.omitted_files,
            truncated: found.truncated,
        })
    }

    /// 今の worktree のファイルを残す。作業中でも残せる（そのときの書きかけのファイルもそのまま残る）。
    pub fn create_checkpoint(
        &self,
        id: &SessionId,
        request: CreateCheckpointRequest,
    ) -> Result<Checkpoint, ApiError> {
        let print = Self::fingerprint(SessionRoute::CreateCheckpoint, &id.0, &request);
        let key = request.idempotency_key.clone();
        // 同じ要求の再送も、先のものが終わってから（記録した結果を返す。同じセッションなので同じ
        // worktree の鍵で待つ）。
        let slot = self.checkpoint_slot(id);
        let _writes = slot.as_deref().map(lock);
        let (checkpoint, _) = self.once(&key, print, || {
            let (dir, _) = self.work_dir(id, WHAT)?;
            let meta = self.checkpoint_meta(
                id,
                request.label.as_deref().and_then(clean_label),
                CheckpointKind::Manual,
            )?;
            let found = worktree_checkpoint::create(
                &dir,
                &id.0,
                &meta,
                MAX_CHECKPOINTS_PER_SESSION as usize,
            )
            .map_err(|error| checkpoint_error(id, error))?;
            Ok((found.to_api(), Vec::new()))
        })?;
        Ok(checkpoint)
    }

    /// worktree のファイルを `checkpoint` の時点へ戻す。先に今の状態を「戻す前」として残す。同じ
    /// worktree を使うセッション（fork した兄弟も同じフォルダで動く）のどれかが作業中なら断る。
    ///
    /// プロセスの操作の鍵（`runtime`）は、作業中かを確かめる間だけ持ち、`git` を動かす間は持たない
    /// （ほかのセッションの操作を止めないため）。確かめは、今の状態を読んで書き換えを試す前と、
    /// 書き換える直前の2回。2回目の確かめと同じ鍵の中で、その worktree に「戻している」印を付け、
    /// 書き換え終わるまで（失敗しても）その中を作業フォルダにするセッションにはターンを始めさせない
    /// （送る・起こし直す・fork などは断り、順番待ちの発言は戻し終わってから渡す）。
    pub fn restore_checkpoint(
        &self,
        id: &SessionId,
        checkpoint: &str,
        request: RestoreCheckpointRequest,
    ) -> Result<RestoreCheckpointOutcome, ApiError> {
        let number = checkpoint_number(checkpoint)?;
        if !request.confirm {
            return Err(invalid(
                "戻すと worktree のファイルが書き換わる。確かめたら confirm を true にして送る",
            ));
        }
        let target = format!("{}/{number}", id.0);
        let print = Self::fingerprint(SessionRoute::RestoreCheckpoint, &target, &request);
        let key = request.idempotency_key.clone();
        // 同じ要求の再送も、先のものが終わってから（記録した結果を返す）。
        let slot = self.checkpoint_slot(id);
        let _writes = slot.as_deref().map(lock);
        let (outcome, _) = self.once(&key, print, || {
            let (dir, _) = self.work_dir(id, WHAT)?;
            self.ensure_worktree_idle(id, &dir, Rewrite::Restore, false)?;
            let plan =
                worktree_checkpoint::plan_restore(&dir, &id.0, number, &UserExcludes::from_env())
                    .map_err(|error| checkpoint_error(id, error))?;
            // 確かめている間に始まったターンがあれば、書き換えない。なければ、書き換え終わるまで
            // ターンを始めさせない。
            let _restoring = self.ensure_worktree_idle(id, &dir, Rewrite::Restore, true)?;
            let before = self.checkpoint_meta(id, None, CheckpointKind::BeforeRestore)?;
            let Restored { target, kept } = plan
                .apply(&before, MAX_CHECKPOINTS_PER_SESSION as usize)
                .map_err(|error| checkpoint_error(id, error))?;
            let outcome = RestoreCheckpointOutcome {
                session: id.clone(),
                restored: target.to_api(),
                kept: kept.to_api(),
            };
            Ok((outcome, Vec::new()))
        })?;
        Ok(outcome)
    }

    /// `id` の worktree の、チェックポイントの操作の鍵（[`Service::checkpoint_writes`]）。worktree が
    /// 分からなければ `None`（鍵なしで進め、再送なら記録した結果を返し、そうでなければ断る）。
    pub(super) fn checkpoint_slot(&self, id: &SessionId) -> Option<Arc<Mutex<()>>> {
        let (dir, _) = self.work_dir(id, WHAT).ok()?;
        Some(self.dir_slot(dir))
    }

    /// worktree `dir`（実体のパス）の、同じ鍵。
    pub(super) fn dir_slot(&self, dir: PathBuf) -> Arc<Mutex<()>> {
        let mut slots = lock(&self.checkpoint_writes);
        // 誰も持っていない鍵は片付ける（持っている間は、表のほかに数が増える）。
        slots.retain(|_, slot| Arc::strong_count(slot) > 1);
        slots.entry(dir).or_default().clone()
    }

    fn rewriting(&self, why: Rewrite) -> &Mutex<HashSet<PathBuf>> {
        match why {
            Rewrite::Restore => &self.restoring,
            Rewrite::Import => &self.importing,
        }
    }

    /// `dir`（worktree の一番上の実体のパス）に、書き換えている印を付ける。落とすと外れる。
    pub(super) fn mark_rewriting(&self, dir: &Path, why: Rewrite) -> RestoringMark<'_> {
        lock(self.rewriting(why)).insert(dir.to_path_buf());
        RestoringMark {
            service: self,
            dir: dir.to_path_buf(),
            why,
        }
    }

    /// セッション `id` の作業フォルダの worktree を戻している途中（取り込んでいる途中も）なら断る。ターンを始める前（送る・
    /// 起こし直す前）に、`runtime` を持ったまま、`inner` を持たずに呼ぶ。
    pub(super) fn ensure_not_restoring(&self, id: &SessionId) -> Result<(), ApiError> {
        if lock(&self.restoring).is_empty() && lock(&self.importing).is_empty() {
            return Ok(());
        }
        match self.owned_session(id).ok().and_then(|session| session.cwd) {
            Some(cwd) => self.ensure_dir_not_restoring(&cwd),
            None => Ok(()),
        }
    }

    /// 作業フォルダ `cwd` で新しくプロセスを起こしてよいか。チェックポイントへ戻している途中か、前の Codex が残って
    /// いるかもしれなければ断る（`executor_guard.rs`）。起こす前に、`runtime` を持ったまま呼ぶ。
    pub(super) fn ensure_dir_free(&self, cwd: &str) -> Result<(), ApiError> {
        self.ensure_dir_not_restoring(cwd)?;
        refuse_copies(Path::new(cwd))?;
        self.ensure_reclaimed(Path::new(cwd))
    }

    /// 作業フォルダ `cwd` が、戻している途中の worktree か、その中なら断る。
    pub(super) fn ensure_dir_not_restoring(&self, cwd: &str) -> Result<(), ApiError> {
        for (why, message) in [(Rewrite::Restore, RESTORING), (Rewrite::Import, IMPORTING)] {
            let marked: Vec<PathBuf> = lock(self.rewriting(why)).iter().cloned().collect();
            if marked.iter().any(|dir| uses_dir(cwd, dir)) {
                return Err(conflict(message).with_hint(ApiErrorHint::RetryLater));
            }
        }
        Ok(())
    }

    /// `dir`（worktree の一番上の実体のパス）を作業フォルダにしているセッションが、どれも作業中でなく、
    /// 送る順番を待つ発言もないことを確かめる。`id` のほか、同じ worktree を使う fork なども見る。
    /// `mark` なら、確かめた同じ鍵の中で、書き換えている印を付けて返す（落とすと外れる）。
    ///
    /// 取り込みでは、手の空いた会話の裏の作業と、動いている setup も断り、worktree の片付けと入れ違わないように
    /// する。戻すときは、どちらも見ない。
    pub(super) fn ensure_worktree_idle(
        &self,
        id: &SessionId,
        dir: &Path,
        why: Rewrite,
        mark: bool,
    ) -> Result<Option<RestoringMark<'_>>, ApiError> {
        let (cannot, then) = why.words();
        let mut runtime = lock(&self.runtime);
        // 今の状態で決める。
        self.pump_locked(runtime.as_mut());
        self.owned_session(id)?;
        self.ensure_reclaimed(dir)?;
        // 起動してから続きを書き終えるまでの取り込みは、`checkpoint_slot` を待つだけでは避けられない。印は
        // フォルダごとに1つなので、重ねると、先に終わった方が外してしまう。
        if self
            .ensure_dir_not_restoring(&dir.to_string_lossy())
            .is_err()
        {
            return Err(conflict(format!(
                "この worktree のファイルを、別の操作が書き換えている途中なので{cannot}。終わってからもう一度{then}"
            ))
            .with_hint(ApiErrorHint::RetryLater));
        }
        let live = runtime.live_sessions();
        // 止めている途中の会話は `Idle` に見えるが、プロセスがまだ書けるし、消えたら待っている発言で起き直す。
        let unreaped = runtime.unreaped();
        let unstarted = runtime.unstarted_sessions();
        let background = match why {
            Rewrite::Restore => Vec::new(),
            Rewrite::Import => runtime.background_sessions(),
        };
        if why == Rewrite::Import && setup_running(dir) {
            return Err(conflict(
                "この worktree の setup が動いているので取り込めない。終わってからもう一度取り込む",
            )
            .with_hint(ApiErrorHint::RetryLater));
        }
        let sessions = lock(&self.inner).store.state()?.sessions;
        for session in sessions.iter().filter(|session| {
            &session.id == id || session.cwd.as_deref().is_some_and(|cwd| uses_dir(cwd, dir))
        }) {
            let other = &session.id != id;
            let busy = session_busy(session.state)
                || (session.state == SessionState::Unknown && live.contains(&session.id));
            if busy {
                return Err(conflict(if other {
                    format!(
                        "同じ worktree を使う別のセッション（{}）が作業中なので{cannot}。ターンが終わるのを待つか、止めてから{then}",
                        session.id.0
                    )
                } else {
                    format!("作業中は{cannot}。ターンが終わるのを待つか、止めてから{then}")
                }));
            }
            if unreaped.contains(&session.id) {
                return Err(conflict(format!(
                    "この worktree を使っていたプロセスがまだ消えていないので{cannot}。少し待ってからもう一度{then}"
                )).with_hint(ApiErrorHint::RetryLater));
            }
            if background.contains(&session.id) {
                return Err(conflict(format!(
                    "同じ worktree を使う会話（{}）の裏の作業が動いているので取り込めない。終わるのを待つか、止めてから取り込む",
                    session.id.0
                )));
            }
            // 終わった Codex に残った発言は、もう渡らない。
            if session.provider == Provider::Codex && is_ended(session.state) {
                continue;
            }
            let target = deck_store::QueueTarget::Session(session.id.clone());
            // 待っても渡らないので、「送り終わるか」とは言わない。
            if self.has_rejected(&target)? {
                return Err(conflict(if other {
                    format!(
                        "同じ worktree を使う別のセッション（{}）に受け付けられなかった発言があるので{cannot}。もう一度送るか取り消してから{then}",
                        session.id.0
                    )
                } else {
                    format!(
                        "受け付けられなかった発言があるので{cannot}。もう一度送るか取り消してから{then}"
                    )
                }));
            }
            if unstarted.contains(&session.id) || self.has_queued(&target)? {
                return Err(conflict(if other {
                    format!(
                        "同じ worktree を使う別のセッション（{}）に送る順番を待っている発言があるので{cannot}。送り終わるか取りやめてから{then}",
                        session.id.0
                    )
                } else {
                    format!(
                        "送る順番を待っている発言があるので{cannot}。送り終わるか取りやめてから{then}"
                    )
                }));
            }
        }
        if !mark {
            return Ok(None);
        }
        // 片付けは、この鍵の中で確かめてから外す。
        let _tidying = (why == Rewrite::Import).then(crate::workspace::handed_out);
        Ok(Some(self.mark_rewriting(dir, why)))
    }

    /// 残すときの中身。会話の位置は、保存にある最新の発言の `seq` と、Claude の最新の返答（サブエージェント
    /// の中のものを除く）の UUID。
    fn checkpoint_meta(
        &self,
        id: &SessionId,
        label: Option<String>,
        kind: CheckpointKind,
    ) -> Result<Meta, ApiError> {
        let query = MessagePageQuery {
            before: None,
            after: None,
            limit: MAX_PAGE,
            detail: Detail::Summary,
        };
        let page = lock(&self.inner).store.messages(id, &query)?;
        let message_seq = page.messages.iter().map(|m| m.seq).max();
        let message_uuid = page
            .messages
            .iter()
            .rev()
            .filter(|m| m.role == MessageRole::Assistant && m.parent_tool_use_id.is_none())
            .find_map(|m| m.uuid.clone())
            .filter(|uuid| is_plain_id(uuid));
        Ok(Meta {
            label,
            kind,
            created_at: self.clock.now(),
            message_seq,
            message_uuid,
        })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::process::{Command, Stdio};

    use deck_agent::StartFrom;
    use deck_agent::fake::{FakeAgentRuntime, FakeIdeaDrafter};
    use deck_sources::fake::{FakeAgentSource, FakeBoard, FakeWorkSource};
    use deck_sources::{GitHubIssueWriter, SystemRunner, TranscriptReader};
    use deck_store::fake::MemoryStore;
    use deck_store::{IconStore, IdeaStore};

    use super::*;
    use crate::{DefaultModels, Deps, DotSettings, SystemClock};

    pub(in crate::service) fn service(home: &Path) -> Service {
        service_over(home, Box::new(MemoryStore::default()))
    }

    /// 保存先を指定する版（本物の SQLite で確かめるときに使う）。
    pub(in crate::service) fn service_over(
        home: &Path,
        store: Box<dyn deck_store::DeckStore>,
    ) -> Service {
        let board = Arc::new(FakeBoard::default());
        Service::new(Deps {
            store,
            runtime: Box::new(FakeAgentRuntime::default()),
            drafter: Arc::new(FakeIdeaDrafter::default()),
            picker: Arc::new(deck_agent::FakeWeeklyPicker::default()),
            work_source: Arc::new(FakeWorkSource::default()),
            agent_source: Arc::new(FakeAgentSource::default()),
            transcripts: Arc::new(TranscriptReader::for_home(home)),
            clock: Arc::new(SystemClock),
            workspaces: Arc::new(|_, _, _| Ok(PathBuf::from("/tmp/ws"))),
            models: DefaultModels::default(),
            host_names: Vec::new(),
            devices: crate::Devices::none(),
            dots: DotSettings {
                dir: home.join("coordinators"),
                ..Default::default()
            },
            ideas: IdeaStore::new(home.join("ideas")),
            issues: GitHubIssueWriter::new(Vec::new()),
            reports_dir: home.join("reports"),
            reports_limit_bytes: 1 << 30,
            media_runner: Arc::new(SystemRunner::default()),
            icons: IconStore::new(home.join("icons")),
            boards: Default::default(),
            board_writer: board.clone(),
            board_reader: board,
            github_projects_write: false,
            vault_exclude_names: Vec::new(),
            gh_accounts: Default::default(),
            host: Arc::new(crate::UnwiredHostObserver),
            standby: false,
        })
        .unwrap()
    }

    /// 作業用のセッションを起こし（偽の実行環境が持つ）、作業フォルダを `cwd` にして記録する。
    pub(in crate::service) fn work_session(service: &Service, cwd: &Path) -> SessionId {
        let spec =
            crate::service::launch_spec(SessionRole::Work, cwd.to_path_buf(), StartFrom::New, None);
        let started = lock(&service.runtime).start(spec).unwrap();
        let session = AgentSession {
            id: started.id.clone(),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: started.pid }),
            state: SessionState::Idle,
            observed: None,
            freshness: Freshness::Fresh,
            host: HostId("h".into()),
            cwd: Some(cwd.display().to_string()),
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        };
        let mut inner = lock(&service.inner);
        service
            .record(
                &mut inner,
                service.clock.now(),
                DeckEvent::SessionUpdated(session),
            )
            .unwrap();
        started.id
    }

    fn send(service: &Service, id: &SessionId, key: &str) -> Result<SendOutcome, ApiError> {
        service.send_message(
            id,
            SendRequest {
                text: "続けて".into(),
                attachments: Vec::new(),
                interrupt: false,
                idempotency_key: IdempotencyKey(key.into()),
            },
            false,
        )
    }

    /// 戻している worktree のセッション（同じ worktree の中で動く fork なども）には、戻し終わるまで
    /// 送れず、ほかの worktree のセッションには送れる。印は落とすと外れる。
    #[test]
    fn sessions_on_a_worktree_being_restored_cannot_start_turns() {
        let home = tempfile::tempdir().unwrap();
        let places = tempfile::tempdir().unwrap();
        let repo = places.path().join("repo");
        let elsewhere = places.path().join("other");
        for dir in [&repo, &elsewhere] {
            fs_dir(dir);
        }
        let service = service(home.path());
        service
            .enable_session_diff(super::super::diff::DiffPlaces {
                roots: vec![places.path().to_path_buf()],
                bases: Default::default(),
            })
            .unwrap();
        let id = work_session(&service, &repo);
        let inside = work_session(&service, &repo.join("src"));
        let other = work_session(&service, &elsewhere);
        let (dir, _) = service.work_dir(&id, WHAT).unwrap();

        // 同じ worktree の操作は同じ鍵で待ち、ほかの worktree は別の鍵。
        let slot = service.checkpoint_slot(&id).unwrap();
        assert!(Arc::ptr_eq(&slot, &service.checkpoint_slot(&id).unwrap()));
        assert!(!Arc::ptr_eq(
            &slot,
            &service.checkpoint_slot(&other).unwrap()
        ));
        drop(slot);
        service.checkpoint_slot(&other).unwrap();
        assert_eq!(lock(&service.checkpoint_writes).len(), 1);

        let mark = service
            .ensure_worktree_idle(&id, &dir, Rewrite::Restore, true)
            .unwrap();
        assert!(mark.is_some());
        for target in [&id, &inside] {
            let refused = send(&service, target, &format!("k-{}", target.0)).unwrap_err();
            assert_eq!(refused.kind, ApiErrorKind::Conflict);
            assert_eq!(refused.message, RESTORING);
            assert_eq!(refused.hint, Some(ApiErrorHint::RetryLater));
        }
        send(&service, &other, "k-other").unwrap();
        drop(mark);
        assert!(lock(&service.restoring).is_empty());
        send(&service, &id, "k-after").unwrap();
        // 断った要求は覚えていないので、同じ鍵でやり直せる。
        send(&service, &inside, &format!("k-{}", inside.0)).unwrap();
    }

    fn fs_dir(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["init", "-q", "-b", "main"])
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::create_dir_all(dir.join("src")).unwrap();
    }

    #[test]
    fn checkpoint_numbers_are_plain_digits() {
        assert_eq!(checkpoint_number("12").unwrap(), 12);
        assert_eq!(checkpoint_number("4294967295").unwrap(), u32::MAX);
        for odd in ["", "0", "01", "-1", "1a", "4294967296", "../1"] {
            assert!(checkpoint_number(odd).is_err(), "{odd}");
        }
    }
}
