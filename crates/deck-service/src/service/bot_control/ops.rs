//! `Service` への組み込み。読み込み・フェンスの覚え・コマンド・停止の進行（drive）。
//!
//! ロックの順序：`bot.lock`（コマンドと台帳の短い書き込みを直列にする）→ `inner`。OS の待機・外部通信・
//! 30 秒の停止要求の間は、どちらも持たない。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deck_agent::{BotStopRequest, STOP_DEADLINE, StartedBy, StopError, StopOp, StopPort};
use deck_api::{
    AgentSession, ApiError, ApiErrorKind, AttentionItem, BOT_PAUSE_CODEX_OPEN,
    BOT_PAUSE_HOLD_CODEX_OPEN, BotApprovalKind, BotControlCommand, BotControlResponse,
    BotControlStatus, BotHandoffMode, BotOperation, BotPhase, BotScope, DeckEvent, Ownership,
    Provider, SessionId, SessionRole, SessionState, Timestamp, without_code,
};
use deck_store::{BootRewrite, BotControlCommit, BotTable, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::boots::{PRIOR_BOOT, PriorBoots, Verdict, prior_boot};
use super::gate::{BotGate, BotTarget, PHASE_UNKNOWN, phase_code};
use super::ledger::{
    Approval, ApprovalStatus, AttemptState, Grant, IssuanceKind, IssuanceRow, IssuanceState,
    READ_DELEGATION_SCOPE, READ_DELEGATION_TTL_SECS, ReadDelegation,
};
use super::machine::{self, Audit, CancelInput, Ctx, Finalize, PauseInput, Reject, RejectKind};
use super::ports::{HandoffPort, HostObserver, UnwiredHandoffPort, UnwiredHostObserver};
use super::scope::{self, PartitionRegistry};
use super::state::{
    BotState, ExclusionSource, Item, ItemKind, ItemStatus, PriorBootsSeen, Release,
};
use crate::service::user_run::RunPermit;
use crate::service::{Service, api_error, internal, lock};

/// 停止の途中に、待機中の bot のプロセスを終えるまでの秒数。
const IDLE_STOP_SECS: u32 = 60;

/// [`Service::bot_open_attention`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opening {
    Opened,
    /// 同じ ID の判断待ちがもうある（開いているか、閉じている）。
    Exists,
    /// 停止中か、リポジトリが保護中。
    Held,
    /// もう聞く必要がない。
    Moot,
}

type RestoreHook = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// 停止の実行時の覚えと口。`Service` が1つ持つ。
pub(crate) struct BotRuntime {
    /// コマンドと台帳の短い書き込みを直列にする。
    pub(super) lock: Mutex<()>,
    /// 起動の門と、局面・保護範囲の写し。`ProcessPool` の順番待ちと共有する（[`BotGate`]）。
    pub(crate) gate: Arc<BotGate>,
    generation: AtomicU64,
    pub(super) partitions: Mutex<PartitionRegistry>,
    pub(super) stop_port: Mutex<Option<StopPort>>,
    pub(super) handoff: Mutex<Arc<dyn HandoffPort>>,
    pub(in crate::service) host: Mutex<Arc<dyn HostObserver>>,
    restore: Mutex<Option<RestoreHook>>,
    /// 送信中（結果の記録待ち）の台帳の操作ID。再起動で消えるので、残った `Sending` は結果不明になる。
    pub(super) inflight: Mutex<HashSet<String>>,
    pub(super) counter: AtomicU64,
    pub(super) boot: AtomicU64,
    /// この起動の記録の番号と、保存先にある本文。
    pub(super) record: Mutex<Option<(u64, String)>>,
    /// 台帳の行を最後に照合した時刻と、そのときの説明。GitHub を読み過ぎないように間隔をあける。
    pub(super) checked: Mutex<HashMap<String, (Timestamp, String)>>,
    /// 試験用：この名前の境界を通るときに、本物の停止（所有者の `pause`）を差し込む。
    #[cfg(test)]
    pub(super) test_pause_at: Mutex<Option<String>>,
    /// 試験用：この名前の境界で落ちる（panic）。
    #[cfg(test)]
    pub(super) test_crash_at: Mutex<Option<String>>,
    /// 試験用：この名前の境界で1回だけ行うこと。
    #[cfg(test)]
    pub(super) test_run_at: Mutex<Option<(String, TestStep)>>,
}

#[cfg(test)]
type TestStep = Box<dyn FnOnce(&Service) + Send>;

impl Default for BotRuntime {
    fn default() -> Self {
        Self {
            lock: Mutex::new(()),
            gate: Arc::new(BotGate::default()),
            generation: AtomicU64::new(0),
            partitions: Mutex::new(PartitionRegistry::default()),
            stop_port: Mutex::new(None),
            handoff: Mutex::new(Arc::new(UnwiredHandoffPort)),
            host: Mutex::new(Arc::new(UnwiredHostObserver)),
            restore: Mutex::new(None),
            inflight: Mutex::new(HashSet::new()),
            counter: AtomicU64::new(0),
            boot: AtomicU64::new(0),
            record: Mutex::new(None),
            checked: Mutex::new(HashMap::new()),
            #[cfg(test)]
            test_pause_at: Mutex::new(None),
            #[cfg(test)]
            test_crash_at: Mutex::new(None),
            #[cfg(test)]
            test_run_at: Mutex::new(None),
        }
    }
}

/// 操作者。HTTP の入口は、トークンで認証できた要求と、Tailscale の利用者が Deck の画面から送った停止・再開・
/// 取り消し・書き込みを閉じること・保護を解くことを `Owner` にする。
/// 運用管理者（`Operator`）は、所有者が発行した grant の範囲だけ操作できる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotActor {
    Owner(String),
    Operator(String),
}

impl BotActor {
    pub(super) fn label(&self) -> String {
        match self {
            BotActor::Owner(name) => format!("owner:{name}"),
            BotActor::Operator(name) => format!("operator:{name}"),
        }
    }
}

pub(super) fn reject(reject: Reject) -> ApiError {
    let kind = match reject.kind {
        RejectKind::Conflict => ApiErrorKind::Conflict,
        RejectKind::Invalid => ApiErrorKind::Invalid,
        RejectKind::Forbidden => ApiErrorKind::Forbidden,
    };
    api_error(kind, reject.shown())
}

const FENCED: &str = "bot_pause_fenced";
const HELD: &str = "bot_pause_handoff_scope_held";

/// フェンスが閉じているときの標準の拒否（`bot_pause_fenced`）。
pub(crate) fn fenced() -> ApiError {
    conflict(
        FENCED,
        "bot は停止中（またはまだ状態を復元していない）ので、統括 bot の新規の起動・指示・判断・書き込みは受けない",
    )
}

pub(super) fn forbidden(message: impl Into<String>) -> ApiError {
    api_error(ApiErrorKind::Forbidden, message)
}

pub(super) fn conflict(code: &str, message: impl Into<String>) -> ApiError {
    api_error(
        ApiErrorKind::Conflict,
        format!("{code}: {}", message.into()),
    )
}

fn store_error(error: StoreError) -> ApiError {
    match error {
        StoreError::Conflict(message) => conflict(
            "bot_pause_fenced",
            format!("制御の版が古い（再読して、新しい expected_revision で送る）: {message}"),
        ),
        other => internal(other),
    }
}

/// 一度だけ返す不透明な値の元。OS の乱数から作る。
pub(super) fn random_hex(bytes: usize) -> Result<String, ApiError> {
    let mut buffer = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut buffer))
        .map_err(|error| internal(format!("乱数を読めない: {error}")))?;
    Ok(buffer.iter().map(|b| format!("{b:02x}")).collect())
}

pub(super) fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 保存する要求の記録（冪等）。
#[derive(Serialize, Deserialize)]
struct RequestRecord {
    fingerprint: String,
    response: BotControlResponse,
}

/// 対象のリポジトリが保護中のときの標準の拒否。
pub(crate) fn held() -> ApiError {
    conflict(
        HELD,
        "対象のリポジトリは保護中なので、bot の起動・指示は受けない",
    )
}

/// bot の停止か、リポジトリの保護で断られただけか。解ければ始められる。
pub(crate) fn is_pause_refusal(message: &str) -> bool {
    message.starts_with(FENCED) || message.starts_with(HELD)
}

impl Service {
    // ---- 読み込み・書き込み・覚え ----

    pub(super) fn bot_read(&self) -> Result<(BotState, i64), StoreError> {
        let inner = lock(&self.inner);
        match inner.store.bot_control_load()? {
            None => Ok((BotState::default(), 0)),
            Some(row) => {
                let state = serde_json::from_str(&row.body).map_err(|error| {
                    StoreError::Io(format!("bot 制御の状態を読めない: {error}"))
                })?;
                Ok((state, row.revision))
            }
        }
    }

    fn bot_remember(&self, state: &BotState) {
        *lock(&self.bot.gate.exclusions) = state
            .exclusions
            .iter()
            .filter(|e| e.active)
            .map(|e| e.scope.clone())
            .collect();
        self.bot
            .generation
            .store(state.generation, Ordering::SeqCst);
        self.bot
            .gate
            .phase
            .store(phase_code(state.phase), Ordering::SeqCst);
        self.bot_sync_fence();
    }

    /// 停止ポートのフェンスを、いまの局面（Running 以外で閉じる）に合わせる。ポートは、閉じている間、
    /// 子を起こす前の予約を断る（利用者が画面から始める起動だけは、停止中も通す。#1455）。
    fn bot_sync_fence(&self) {
        if let Some(port) = self.bot_port() {
            port.set_fence(self.bot.gate.fence());
        }
    }

    /// 制御状態・監査・各表の行を、版の比較更新で1回に書く。成功したらフェンスの覚えを更新する。
    pub(super) fn bot_write(
        &self,
        revision: i64,
        state: &BotState,
        audits: &[Audit],
        docs: Vec<(BotTable, String, String)>,
    ) -> Result<i64, ApiError> {
        self.bot_write_all(revision, state, audits, docs, vec![])
    }

    /// [`Self::bot_write`] に、起動の記録の書き直しを足したもの。
    fn bot_write_all(
        &self,
        revision: i64,
        state: &BotState,
        audits: &[Audit],
        docs: Vec<(BotTable, String, String)>,
        boots: Vec<BootRewrite>,
    ) -> Result<i64, ApiError> {
        let now = self.clock.now();
        let body = serde_json::to_string(state).map_err(internal)?;
        let commit = BotControlCommit {
            at: now,
            expected_revision: revision,
            control: Some(body),
            audit: audits
                .iter()
                .map(|audit| {
                    let mut value = audit.0.clone();
                    value["at"] = json!(now.unix_secs());
                    value.to_string()
                })
                .collect(),
            docs,
            remove: vec![],
            boots,
        };
        let next = lock(&self.inner)
            .store
            .bot_control_commit(&commit)
            .map_err(store_error)?;
        self.bot_remember(state);
        Ok(next)
    }

    /// `session` の停止の確認が、まだ終わっていないか。
    pub(in crate::service) fn bot_confirming(
        &self,
        session: &SessionId,
    ) -> Result<bool, StoreError> {
        let (state, _) = self.bot_read()?;
        Ok(state.items.iter().any(|item| {
            item.kind == ItemKind::Execution
                && item.status == ItemStatus::Open
                && item.reference == session.0
        }))
    }

    /// セッションの起動元（bot か手動か）を1行書く。制御状態は触らない。
    pub(in crate::service) fn bot_write_session_origin(
        &self,
        session: &str,
        body: String,
    ) -> Result<(), ApiError> {
        self.bot_write_docs(
            &[],
            vec![(BotTable::SessionOrigins, session.to_string(), body)],
        )
    }

    /// 制御状態は触らず、表の行だけを書く（台帳の送信着手・結果、承認の発行など）。
    pub(super) fn bot_write_docs(
        &self,
        audits: &[Audit],
        docs: Vec<(BotTable, String, String)>,
    ) -> Result<(), ApiError> {
        self.bot_write_rows(audits, docs, vec![], vec![])
    }

    /// 行を消すことと、その監査だけを書く。
    pub(super) fn bot_remove_docs(
        &self,
        audits: &[Audit],
        remove: Vec<(BotTable, String)>,
    ) -> Result<(), ApiError> {
        self.bot_write_rows(audits, vec![], remove, vec![])
    }

    /// 起動の記録の書き直しと、その監査だけを書く。
    pub(super) fn bot_write_boots(
        &self,
        audits: &[Audit],
        boots: Vec<BootRewrite>,
    ) -> Result<(), ApiError> {
        self.bot_write_rows(audits, vec![], vec![], boots)
    }

    fn bot_write_rows(
        &self,
        audits: &[Audit],
        docs: Vec<(BotTable, String, String)>,
        remove: Vec<(BotTable, String)>,
        boots: Vec<BootRewrite>,
    ) -> Result<(), ApiError> {
        let now = self.clock.now();
        let commit = BotControlCommit {
            at: now,
            expected_revision: 0,
            control: None,
            audit: audits
                .iter()
                .map(|audit| {
                    let mut value = audit.0.clone();
                    value["at"] = json!(now.unix_secs());
                    value.to_string()
                })
                .collect(),
            docs,
            remove,
            boots,
        };
        lock(&self.inner)
            .store
            .bot_control_commit(&commit)
            .map(|_| ())
            .map_err(store_error)
    }

    pub(super) fn bot_doc<T: serde::de::DeserializeOwned>(
        &self,
        table: BotTable,
        id: &str,
    ) -> Result<Option<T>, ApiError> {
        let body = lock(&self.inner).store.bot_doc(table, id)?;
        body.map(|text| serde_json::from_str(&text).map_err(internal))
            .transpose()
    }

    pub(super) fn bot_docs<T: serde::de::DeserializeOwned>(
        &self,
        table: BotTable,
    ) -> Result<Vec<T>, ApiError> {
        lock(&self.inner)
            .store
            .bot_docs(table)?
            .into_iter()
            .map(|(_, text)| serde_json::from_str(&text).map_err(internal))
            .collect()
    }

    /// 起動時に、制御状態を復元してからスケジューラを開く。読めなければサービスを起動しない
    /// （フェンスの状態が分からないまま新規起動を許さない）。Service の起動世代を記録し、前の実行から残った
    /// 送信中の台帳は結果不明にする。
    pub(crate) fn bot_open(&self) -> Result<(), StoreError> {
        let (state, _) = self.bot_read()?;
        let now = self.clock.now();
        lock(&self.inner)
            .store
            .set_bot_reader_rule(super::floor::needs_bot_tables);
        // 自分の起動の記録を確定してから、前の記録を読む。
        let boot = self.bot_open_boot()?;
        self.bot.boot.store(boot, Ordering::SeqCst);
        let mut docs = Vec::new();
        // 前の実行が送信に着手したまま結果を記録していない台帳は、結果不明として扱う。
        let rows = lock(&self.inner).store.bot_docs(BotTable::Issuance)?;
        for (id, body) in rows {
            let Ok(mut row) = serde_json::from_str::<IssuanceRow>(&body) else {
                continue;
            };
            if row.state == IssuanceState::Sending && row.kind != IssuanceKind::Unknown {
                let why = "サービスの再起動で送信の結果が不明になった";
                row.turn(AttemptState::Sending, AttemptState::Indeterminate, why);
                row.state = IssuanceState::Unresolved;
                row.updated_at = now;
                row.note = Some(why.into());
                docs.push((
                    BotTable::Issuance,
                    id,
                    serde_json::to_string(&row).unwrap_or(body),
                ));
            }
        }
        lock(&self.inner)
            .store
            .bot_control_commit(&BotControlCommit {
                at: now,
                expected_revision: 0,
                control: None,
                audit: vec![],
                docs,
                remove: vec![],
                boots: vec![],
            })?;
        self.bot_remember(&state);
        // 前の Service が終わったばかりだと、まだ残りが見えることがある。そのときは定期の処理と停止の進行が見直す。
        let prior = self.bot_clear_prior_boots()?;
        let unknown = prior.unknown();
        if !unknown.is_empty() {
            eprintln!(
                "deck-service: 出所の分からない過去の起動がある（実行が残っているかは確かめていない）: {unknown:?}"
            );
        }
        lock(&self.inner).store.refresh_min_reader(now)?;
        Ok(())
    }

    /// 起動世代（実行の受付記録・停止ポートに付ける）。
    pub fn bot_boot_generation(&self) -> u64 {
        self.bot.boot.load(Ordering::SeqCst)
    }

    pub fn set_bot_stop_port(self: &Arc<Self>, port: StopPort) {
        port.set_service_boot(self.bot_boot_generation());
        let service = Arc::downgrade(self);
        port.set_first_run_record(move || {
            let service = service.upgrade().ok_or("サービスが終わっている")?;
            service.bot_record_first_run()
        });
        let service = Arc::downgrade(self);
        port.set_outside_record(move |run, generation, note| {
            let service = service.upgrade().ok_or("サービスが終わっている")?;
            service.bot_record_outside(run, generation, note)
        });
        lock(&self.runtime).set_start_permit(Arc::new(RunPermit {
            gate: self.bot.gate.clone(),
            service: Arc::downgrade(self),
        }));
        *lock(&self.bot.stop_port) = Some(port);
        self.bot_sync_fence();
    }

    pub fn set_bot_partitions(&self, registry: PartitionRegistry) {
        *lock(&self.bot.partitions) = registry;
    }

    pub fn set_bot_handoff_port(&self, port: Arc<dyn HandoffPort>) {
        *lock(&self.bot.handoff) = port;
    }

    /// 再開のとき、手動 OFF だった機能・設定を復元する処理。停止は設定を変えないので、既定は何もしない。
    pub fn set_bot_restore_hook(&self, hook: Option<RestoreHook>) {
        *lock(&self.bot.restore) = hook;
    }

    pub(super) fn bot_registry(&self) -> PartitionRegistry {
        lock(&self.bot.partitions).clone()
    }

    pub(super) fn bot_port(&self) -> Option<StopPort> {
        lock(&self.bot.stop_port).clone()
    }

    // ---- フェンス ----

    /// 統括 bot 所有の新規起動・再開・指示・判断・書き込みを始めてよいか（Running のときだけ）。
    pub fn bot_running(&self) -> bool {
        self.bot.gate.running()
    }

    /// `by` が始める作業のことを、判断待ちで聞いてよいか。利用者が始めたものは、bot の停止中でも聞く。`inner` を
    /// 取ったあとに見る（停止も `inner` の内側でフェンスを閉じるので、停止が先なら1件も開かない）。
    pub(crate) fn may_ask_for(&self, by: StartedBy) -> bool {
        by == StartedBy::Manual || self.bot_running()
    }

    /// 今の稼働世代。旧世代の起点は新規確定できない。
    pub fn bot_generation(&self) -> u64 {
        self.bot.generation.load(Ordering::SeqCst)
    }

    /// bot 所有の起動・送信の入口で取る。フェンスが閉じていれば `bot_pause_fenced`。取っている間、停止のフェンス
    /// 切替は待つので、起動は「登録済みで排出対象になる」か「開始されない」かのどちらかになる。
    ///
    /// ロックの順は `runtime` → これ → (`dots`) → `inner`。重ねて取らない（停止の書き込みの待ちがあると止まる
    /// ため）。持っている間に `launch`・`pump_locked`・`deliver_queued`・`send_to_dot` を呼ばない。
    pub(crate) fn bot_launch_guard(&self) -> Result<std::sync::RwLockReadGuard<'_, ()>, ApiError> {
        let guard = self.bot.gate.enter();
        if !self.bot_running() {
            return Err(conflict(
                "bot_pause_fenced",
                "bot は停止中（またはまだ状態を復元していない）ので、新規起動しない",
            ));
        }
        Ok(guard)
    }

    /// `scope` が保護範囲（個別排他）に重なる、または停止中なら、理由つきで断る（bot の書込み用）。
    pub(crate) fn bot_scope_gate(&self, scope: &BotScope) -> Result<(), ApiError> {
        if !self.bot_running() {
            return Err(conflict("bot_pause_fenced", "bot は停止中"));
        }
        self.bot_exclusion_gate(scope)
    }

    /// `scope` が保護範囲（個別排他）に重なるなら断る。停止の局面は問わない（利用者の操作など、フェンスとは
    /// 別に、保護中の範囲への書込みだけを止める入口用）。状態を読めないときは、書込みを通さない。
    pub(crate) fn bot_exclusion_gate(&self, scope: &BotScope) -> Result<(), ApiError> {
        let (state, _) = self.bot_read().map_err(internal)?;
        if let Some(held) = machine::write_blocked(&state, scope) {
            return Err(conflict(
                "bot_pause_handoff_scope_held",
                format!(
                    "{} は保護中の範囲 {} と重なる（排他を伴う場合は repo 全体が読取り専用）",
                    scope::label(scope),
                    scope::label(&held.scope)
                ),
            ));
        }
        Ok(())
    }

    /// merge／review 系の bot 作業が、この repo に書いてよいか。Running で、repo が保護中の範囲と重ならない
    /// ときだけ真（確かめられないときは偽）。
    pub(crate) fn bot_repo_writable(&self, repo: &deck_api::RepoRef) -> bool {
        self.bot_scope_gate(&scope::repo_all(&format!("{}/{}", repo.owner, repo.name)))
            .is_ok()
    }

    /// [`Self::bot_repo_writable`] と同じ判定を、永続状態を読まずに（`inner` のロックを取らずに）行う版。
    /// `inner` のロックの内側から呼ぶための入口で、Running の確認と保護範囲の写しだけを見る。
    pub(crate) fn bot_repo_writable_unlocked(&self, repo: &deck_api::RepoRef) -> bool {
        self.bot.gate.allows(&BotTarget::repo(repo))
    }

    /// 定期の処理が判断待ちを開く入口。`inner` の同じロックの中で、`repo` に書けるか、同じ ID の判断待ちがもう
    /// ないか、まだ聞く必要があるか（`still`）を確かめてから保存する。停止も `inner` の内側でフェンスを閉じるので、
    /// 停止が先なら1件も開かない。`runtime` は要らず、`inner` を持たずに呼ぶ。
    pub(crate) fn bot_open_attention(
        &self,
        repo: &deck_api::RepoRef,
        item: AttentionItem,
        still: impl FnOnce(&dyn deck_store::DeckStore) -> Result<bool, StoreError>,
    ) -> Result<Opening, StoreError> {
        self.bot_boundary("open-attention");
        let mut inner = lock(&self.inner);
        if !self.bot_repo_writable_unlocked(repo) {
            return Ok(Opening::Held);
        }
        match inner.store.attention(&item.id) {
            Ok(_) => return Ok(Opening::Exists),
            Err(StoreError::NotFound) => {}
            Err(error) => return Err(error),
        }
        if !still(inner.store.as_ref())? {
            return Ok(Opening::Moot);
        }
        let now = item.created_at;
        self.record(&mut inner, now, DeckEvent::AttentionOpened(item))?;
        Ok(Opening::Opened)
    }

    /// 利用者の merge／review 系の書込み（キューへの投入・取り外し）の入口用。保護中の範囲への書込みだけ断る。
    pub(crate) fn bot_repo_exclusion_gate(&self, repo: &deck_api::RepoRef) -> Result<(), ApiError> {
        self.bot_exclusion_gate(&scope::repo_all(&format!("{}/{}", repo.owner, repo.name)))
    }

    /// 試験用：外部発行台帳の行を `(種類, 状態)` で返す。
    #[cfg(test)]
    pub(crate) fn bot_test_issuance(
        &self,
    ) -> Vec<(super::ledger::IssuanceKind, super::ledger::IssuanceState)> {
        self.bot_docs::<super::ledger::IssuanceRow>(BotTable::Issuance)
            .unwrap()
            .into_iter()
            .map(|row| (row.kind, row.state))
            .collect()
    }

    /// 副作用の境界の目印。試験では、`bot_test_pause_at` で選んだ境界で本物の停止を差し込む（本番では何もしない）。
    #[cfg(not(test))]
    #[inline(always)]
    pub(crate) fn bot_boundary(&self, _point: &str) {}

    #[cfg(test)]
    pub(crate) fn bot_boundary(&self, point: &str) {
        let crash = lock(&self.bot.test_crash_at).take_if(|at| at == point);
        assert!(crash.is_none(), "{point} で落ちる（試験）");
        let step = lock(&self.bot.test_run_at).take_if(|(at, _)| at == point);
        if let Some((_, step)) = step {
            step(self);
        }
        let hit = {
            let mut at = lock(&self.bot.test_pause_at);
            if at.as_deref() == Some(point) {
                at.take()
            } else {
                None
            }
        };
        if hit.is_some() {
            self.bot_test_pause_now();
        }
    }

    /// 試験用：次に通る境界 `point` で停止（`pause`、引き渡しなし）を差し込む。
    #[cfg(test)]
    pub(crate) fn bot_test_pause_at(&self, point: &str) {
        *lock(&self.bot.test_pause_at) = Some(point.to_string());
    }

    /// 試験用：次に通る境界 `point` で落ちる。
    #[cfg(test)]
    pub(crate) fn bot_test_crash_at(&self, point: &str) {
        *lock(&self.bot.test_crash_at) = Some(point.to_string());
    }

    /// 試験用：次に通る境界 `point` で、`step` を差し込む。
    #[cfg(test)]
    pub(crate) fn bot_test_run_at(
        &self,
        point: &str,
        step: impl FnOnce(&Service) + Send + 'static,
    ) {
        *lock(&self.bot.test_run_at) = Some((point.to_string(), Box::new(step)));
    }

    /// 試験用：所有者として `pause`（引き渡しなし）を今すぐ出す。
    #[cfg(test)]
    pub(crate) fn bot_test_pause_now(&self) {
        self.bot_test_command(BotOperation::Pause);
    }

    /// 試験用：所有者として、引き渡しのない停止・再開・停止の取り消しを出す。
    #[cfg(test)]
    pub(crate) fn bot_test_command(&self, op: BotOperation) {
        let (state, revision) = self.bot_read().unwrap();
        let cancel = op == BotOperation::CancelPause;
        let command = BotControlCommand {
            op,
            request_id: format!("boundary-{revision}"),
            expected_revision: revision,
            stop_generation: state.stop_generation.filter(|_| cancel),
            reason: None,
            note: None,
            handoff_mode: (op == BotOperation::Pause).then_some(BotHandoffMode::Without),
            scopes: Vec::new(),
            handoff_id: None,
            operation_id: None,
            hold_id: None,
            execution_id: None,
            execution_generation: None,
            run_id: None,
            run_attempt: None,
            approval_id: None,
            approval_kind: None,
            evidence_ref: None,
            link: None,
            confirm: op != BotOperation::Pause,
            grant_operation: None,
            subject: None,
        };
        self.bot_command(&BotActor::Owner("test".into()), "test", command)
            .unwrap();
    }

    /// 試験用：サービスが落ちて起動し直したことにする（送信中の覚えを失い、台帳と状態を読み直す）。
    #[cfg(test)]
    pub(crate) fn bot_test_restart(&self) {
        lock(&self.bot.inflight).clear();
        lock(&self.bot.checked).clear();
        self.bot_open().unwrap();
    }

    /// 試験用：制御状態を復元する前（起動の途中）に戻す。[`Self::bot_test_restart`] で復元する。
    #[cfg(test)]
    pub(crate) fn bot_test_forget_state(&self) {
        self.bot.gate.phase.store(PHASE_UNKNOWN, Ordering::SeqCst);
    }

    /// 試験用：作業を別の持ち主に引き渡したときの排他を有効にする。
    #[cfg(test)]
    pub(crate) fn bot_test_handoff(&self, scope: BotScope) {
        self.bot_test_exclusion(scope, true);
        let (mut state, revision) = self.bot_read().unwrap();
        state.exclusions.last_mut().unwrap().source = ExclusionSource::Handoff;
        self.bot_write(revision, &state, &[], vec![]).unwrap();
    }

    /// 試験用：保護範囲（個別排他）を1つ有効にして保存する。`active=false` で外す。
    #[cfg(test)]
    pub(crate) fn bot_test_exclusion(&self, scope: BotScope, active: bool) {
        let (mut state, revision) = self.bot_read().unwrap();
        let id = state.next_id("excl");
        state.exclusions.push(super::state::Exclusion {
            id,
            scope,
            origin_generation: state.generation,
            source: ExclusionSource::Ledger,
            item_ids: vec![],
            handoff_id: None,
            created_revision: revision,
            active,
        });
        self.bot_write(revision, &state, &[], vec![]).unwrap();
    }

    /// 試験用：保存してある排他をすべて失効させる。
    #[cfg(test)]
    pub(crate) fn bot_test_clear_exclusions(&self) {
        self.bot_test_set_exclusions(false);
    }

    /// 試験用：保存してある排他のすべてを、有効か失効にする。
    #[cfg(test)]
    pub(crate) fn bot_test_set_exclusions(&self, active: bool) {
        let (mut state, revision) = self.bot_read().unwrap();
        state.exclusions.iter_mut().for_each(|e| e.active = active);
        self.bot_write(revision, &state, &[], vec![]).unwrap();
    }

    // ---- 状態の読み出し ----

    pub fn bot_status(&self) -> Result<BotControlStatus, ApiError> {
        let (state, revision) = self.bot_read().map_err(internal)?;
        Ok(self.bot_status_of(&state, revision))
    }

    /// 制御状態に、台帳から作る表示（停止中に外したもの、遅れて自動マージが入り得る PR）と、マージキューがまだ
    /// 外せていない PR を足す。台帳を読めないときも、停止の操作は止めず、読めないことを出す。
    pub(super) fn bot_status_of(&self, state: &BotState, revision: i64) -> BotControlStatus {
        self.bot_status_with(state, revision, &[])
    }

    /// これから書く行（`docs`）を当てた [`Self::bot_status_of`]。
    fn bot_status_with(
        &self,
        state: &BotState,
        revision: i64,
        docs: &[(BotTable, String, String)],
    ) -> BotControlStatus {
        let mut status = machine::status(state, revision, self.clock.now());
        // 引き渡したリポジトリには外す操作を送らないので、出さない。
        let left = self.queue_not_withdrawn(state.generation, |repo| {
            let repo = scope::repo_all(&format!("{}/{}", repo.owner, repo.name));
            let over = || {
                let active = state.exclusions.iter().filter(|e| e.active);
                active.filter(|e| scope::conflicts(&e.scope, &repo))
            };
            (state.phase != BotPhase::Running || over().next().is_some())
                && over().all(|e| e.source != ExclusionSource::Handoff)
        });
        let rows = {
            let inner = lock(&self.inner);
            super::ideas::overlaid::<IssuanceRow>(inner.store.as_ref(), BotTable::Issuance, docs)
        };
        match rows {
            Ok(rows) => {
                super::writes::show(&mut status, state, &rows, &left);
                super::close::show(&mut status, &rows);
            }
            Err(_) => status.conditions.push("ledger_unreadable".into()),
        }
        status.not_withdrawn = left.into_iter().map(|left| left.view).collect();
        self.bot_show_runs(&mut status, state);
        status
    }

    /// 実行の項目に、どの会話か、別の端末で動かして残っている実行を足す。見せるためだけで、保護を外してよいかは
    /// [`Item::outside`] と判定で決める。OS は見ない。利用者が終わらせないと進まない Codex の会話なら、そう伝える（#90）。
    fn bot_show_runs(&self, status: &mut BotControlStatus, state: &BotState) {
        let runs: HashMap<&str, &Item> = state
            .items
            .iter()
            .filter(|i| {
                matches!(i.kind, ItemKind::Execution | ItemKind::LocalHold)
                    && i.status == ItemStatus::Open
            })
            .map(|i| (i.id.as_str(), i))
            .collect();
        if runs.is_empty() {
            return;
        }
        let port = self.bot_port();
        let earlier = self.bot_outside_by_boot();
        // 読めなければ、会話へのリンクを出さないだけにする。
        let sessions: HashMap<String, AgentSession> = lock(&self.inner)
            .store
            .state()
            .map(|state| {
                let sessions = state.sessions.into_iter();
                sessions.map(|s| (s.id.0.clone(), s)).collect()
            })
            .unwrap_or_default();
        for view in &mut status.unresolved {
            let Some(item) = view.item_id.as_deref().and_then(|id| runs.get(id)) else {
                continue;
            };
            let run = &item.reference;
            view.outside = match (prior_boot(run), item.service_boot) {
                (Some(boot), _) => earlier.get(&boot).cloned().unwrap_or_default(),
                (None, from) => {
                    // 項目に残した分は、サービスの PC の実行が一緒に残っていると付かないので、今の登録と記録も見る。
                    let now = port
                        .iter()
                        .flat_map(|port| port.outside_generations(run))
                        .any(|g| !g.owner_confirmed);
                    let before = from.is_some_and(|from| {
                        let mut boots = earlier.range(from..).map(|(_, runs)| runs);
                        boots.any(|runs| runs.contains(run))
                    });
                    let far = item.outside || now || before;
                    far.then(|| run.clone()).into_iter().collect()
                }
            };
            view.sessions = std::iter::once(run)
                .filter(|run| !view.outside.contains(run))
                .chain(&view.outside)
                .filter(|id| sessions.contains_key(*id))
                .map(|id| SessionId(id.clone()))
                .collect();
            let held = item.kind == ItemKind::LocalHold;
            if (view.code == EVIDENCE_TIMEOUT || (held && view.outside.is_empty()))
                && let Some(session) = sessions.get(run)
                && self.left_to_the_user(port.as_ref(), session)
            {
                let name = conversation(session);
                (view.code, view.detail) = if held {
                    (BOT_PAUSE_HOLD_CODEX_OPEN.into(), codex_hold_remedy(&name))
                } else {
                    let detail = format!(
                        "{name}が終わるまで、停止中になりません。Codex は終わると続きができないので、Deck からは終わらせません。この会話を終わらせると、停止が進みます。"
                    );
                    (BOT_PAUSE_CODEX_OPEN.into(), detail)
                };
            }
        }
    }

    /// 利用者が始めて、まだ終わり始めていない Codex か。停止の間も、Deck からは終わらせない。
    fn left_to_the_user(&self, port: Option<&StopPort>, session: &AgentSession) -> bool {
        if session.provider != Provider::Codex
            || super::super::is_ended(session.state)
            || self.is_ending(&session.id)
        {
            return false;
        }
        let mut left = port.map_or_else(Vec::new, StopPort::unproven);
        left.retain(|run| run.execution_id == session.id.0);
        // 世代が2つ残っていれば、この会話を終わらせても進むとは言えない。
        matches!(&left[..], [only] if only.started_by == StartedBy::Manual)
    }

    /// 保留の元の実行が、利用者が開いたままの Codex なら、その会話の呼び名。
    fn codex_holding(&self, hold: &Item) -> Option<String> {
        let state = lock(&self.inner).store.state().ok()?;
        let session = state.sessions.iter().find(|s| s.id.0 == hold.reference)?;
        self.left_to_the_user(self.bot_port().as_ref(), session)
            .then(|| conversation(session))
    }

    /// 制御状態を復元したか（起動の途中と、読めなかったときは偽）。
    pub(super) fn bot_restored(&self) -> bool {
        self.bot.gate.phase.load(Ordering::SeqCst) != PHASE_UNKNOWN
    }

    // ---- 認可 ----

    /// 運用者の grant が、主体・操作に加えて、要求された対象範囲のすべてを包含しているか。
    fn bot_grant(
        &self,
        subject: &str,
        operation: &str,
        required: &[BotScope],
    ) -> Result<bool, ApiError> {
        let now = self.clock.now();
        Ok(self
            .bot_docs::<Grant>(BotTable::Grants)?
            .iter()
            .any(|grant| grant.valid_for(subject, operation, now) && grant.covers_all(required)))
    }

    /// 運用者の操作が必要とする対象範囲。停止・解放は要求の範囲（なければインスタンス全体）。ほかの操作
    /// （再開・取消・強制操作）は、実行の範囲を確かめられないので、インスタンス全体を要する（狭い grant は通さない）。
    fn bot_required_scopes(&self, command: &BotControlCommand) -> Result<Vec<BotScope>, ApiError> {
        if matches!(
            command.op,
            BotOperation::Pause | BotOperation::ReleaseHandoff
        ) && !command.scopes.is_empty()
        {
            let registry = self.bot_registry();
            return command
                .scopes
                .iter()
                .map(|s| scope::normalize(s, &registry))
                .collect::<Result<_, _>>()
                .map_err(|e| api_error(ApiErrorKind::Invalid, e.to_string()));
        }
        Ok(vec![scope::instance_all()])
    }

    /// 所有者は全操作。運用管理者は、所有者が発行した grant の範囲（pause／force_*）だけ。
    /// 再開・取消・局所保留の解消・回収の承認と実行・承認や grant の発行は、所有者だけ。
    fn bot_authorize(&self, actor: &BotActor, command: &BotControlCommand) -> Result<(), ApiError> {
        let BotActor::Operator(subject) = actor else {
            return Ok(());
        };
        let needed = match command.op {
            // 再開は pause の grant では認めない（全体の再開・取消は所有者だけ。委任するなら別の
            // instance_all resume grant を設計側で承認する案で、初版には入れない）。
            BotOperation::Pause | BotOperation::ReleaseHandoff => "pause",
            BotOperation::ForceInterrupt => "force_interrupt",
            BotOperation::ForceTerminate => "force_terminate",
            _ => {
                return Err(forbidden(
                    "この操作は Deck の所有者だけができる（運用管理者・MCP・実行役は不可）",
                ));
            }
        };
        let required = self.bot_required_scopes(command)?;
        if self.bot_grant(subject, needed, &required)? {
            Ok(())
        } else {
            Err(forbidden(format!(
                "運用管理者に、この対象範囲の {needed} の権限（所有者が発行する grant）がない"
            )))
        }
    }

    // ---- コマンド ----

    /// 操作を受ける。同じ `request_id` と同じ内容の再送は、最初の結果を返すだけ。
    pub fn bot_command(
        &self,
        actor: &BotActor,
        origin: &str,
        command: BotControlCommand,
    ) -> Result<BotControlResponse, ApiError> {
        if command.request_id.trim().is_empty() {
            return Err(api_error(ApiErrorKind::Invalid, "request_id が空"));
        }
        // 記録する指紋は「元の主体＋要求の内容」。再送は、元の主体と今の権限を確かめてから応答を返す。
        let body = serde_json::to_string(&command).map_err(internal)?;
        let fingerprint = format!("{}\n{body}", actor.label());
        if let Some(record) =
            self.bot_doc::<RequestRecord>(BotTable::Requests, &command.request_id)?
        {
            let (original, original_body) = record
                .fingerprint
                .split_once('\n')
                .unwrap_or(("", &record.fingerprint));
            if original != actor.label() {
                return Err(forbidden(
                    "この request_id は別の主体の要求に使われた（保存した応答は返さない）",
                ));
            }
            self.bot_authorize(actor, &command)?;
            if original_body != body {
                return Err(api_error(
                    ApiErrorKind::Invalid,
                    "この request_id は別の要求に使われた",
                ));
            }
            return Ok(record.response);
        }
        self.bot_authorize(actor, &command)?;
        let response = match command.op {
            BotOperation::Pause => self.bot_do_pause(actor, origin, &command, &fingerprint),
            BotOperation::Resume => self.bot_do_resume(actor, origin, &command, &fingerprint),
            BotOperation::CancelPause => self.bot_do_cancel(actor, origin, &command, &fingerprint),
            BotOperation::ReleaseHandoff => {
                self.bot_do_release(actor, origin, &command, &fingerprint)
            }
            BotOperation::ResolveLocalHold | BotOperation::RetireLocalHold => {
                self.bot_do_hold(actor, origin, &command, &fingerprint)
            }
            BotOperation::ForceInterrupt | BotOperation::ForceTerminate => {
                self.bot_do_force(actor, origin, &command, &fingerprint)
            }
            BotOperation::ResolveHandoff => {
                self.bot_do_resolve_handoff(actor, origin, &command, &fingerprint)
            }
            BotOperation::IssueApproval
            | BotOperation::RevokeApproval
            | BotOperation::IssueGrant
            | BotOperation::RevokeGrant
            | BotOperation::IssueReadDelegation
            | BotOperation::RevokeReadDelegation => {
                self.bot_do_issue(actor, origin, &command, &fingerprint)
            }
        }?;
        Ok(response)
    }

    /// 制御状態の版と一致するか。
    fn bot_expect(&self, command: &BotControlCommand, revision: i64) -> Result<(), ApiError> {
        if command.expected_revision != revision {
            return Err(conflict(
                "bot_pause_fenced",
                format!(
                    "expected_revision が古い（今は {revision}、要求は {}）",
                    command.expected_revision
                ),
            ));
        }
        Ok(())
    }

    /// 状態を書き、要求の記録（冪等）を同じ取引で残して、応答を作る。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn bot_finish(
        &self,
        revision: i64,
        state: &BotState,
        audits: Vec<Audit>,
        mut docs: Vec<(BotTable, String, String)>,
        command: &BotControlCommand,
        fingerprint: &str,
        issued: (Option<String>, Option<String>),
    ) -> Result<BotControlResponse, ApiError> {
        let next = revision + 1;
        let response = BotControlResponse {
            status: self.bot_status_with(state, next, &docs),
            issued_id: issued.0,
            issued_token: issued.1,
        };
        let mut stored = response.clone();
        // 秘密は記録に残さない（再送で同じトークンを返さない）。
        stored.issued_token = None;
        let record = RequestRecord {
            fingerprint: fingerprint.to_string(),
            response: stored,
        };
        docs.push((
            BotTable::Requests,
            command.request_id.clone(),
            serde_json::to_string(&record).map_err(internal)?,
        ));
        self.bot_write(revision, state, &audits, docs)?;
        Ok(response)
    }

    fn bot_do_pause(
        &self,
        actor: &BotActor,
        origin: &str,
        command: &BotControlCommand,
        fingerprint: &str,
    ) -> Result<BotControlResponse, ApiError> {
        // 起動の「Running の確認から監督の登録まで」と同じ世代境界で、フェンスを先に閉じる。
        let _launches = self.bot.gate.close();
        let _serial = lock(&self.bot.lock);
        let (mut state, revision) = self.bot_read().map_err(internal)?;
        self.bot_expect(command, revision)?;
        let label = actor.label();
        let ctx = Ctx {
            now: self.clock.now(),
            revision,
            actor: &label,
            origin,
        };
        let registry = self.bot_registry();
        let audits = machine::pause(
            &mut state,
            &ctx,
            PauseInput {
                reason: command.reason.as_deref(),
                note: command.note.as_deref(),
                mode: command.handoff_mode,
                scopes: &command.scopes,
            },
            &registry,
        )
        .map_err(reject)?;
        // 先にフェンスを閉じ、書けなかったら戻す（書く前に起動が通らないように）。
        let before = {
            // 起票・外部発行のコミットは `inner` のロックの内側でフェンスを確かめる。同じロックの内側で閉じて、
            // 確認とコミットの間に割り込まないようにする。
            let _inner = lock(&self.inner);
            self.bot
                .gate
                .phase
                .swap(phase_code(BotPhase::Pausing), Ordering::SeqCst)
        };
        self.bot_sync_fence();
        match self.bot_finish(
            revision,
            &state,
            audits,
            vec![],
            command,
            fingerprint,
            (None, None),
        ) {
            Ok(response) => Ok(response),
            Err(error) => {
                self.bot.gate.phase.store(before, Ordering::SeqCst);
                self.bot_sync_fence();
                Err(error)
            }
        }
    }

    fn bot_do_cancel(
        &self,
        actor: &BotActor,
        origin: &str,
        command: &BotControlCommand,
        fingerprint: &str,
    ) -> Result<BotControlResponse, ApiError> {
        // 個別の保護を足して Running に戻す。起動・送信の門を先に閉じ、保護の写しを更新してから開く（`bot_remember` が
        // 写しを先に、局面を後に書く）。保護の外れた一瞬に、bot の起動・送信が通らないようにする。
        let _launches = self.bot.gate.close();
        let _serial = lock(&self.bot.lock);
        let (mut state, revision) = self.bot_read().map_err(internal)?;
        self.bot_expect(command, revision)?;
        let label = actor.label();
        let ctx = Ctx {
            now: self.clock.now(),
            revision,
            actor: &label,
            origin,
        };
        let mut docs = Vec::new();
        self.bot_hold_open_rows(&mut state, &ctx, &mut docs)?;
        let audits = machine::cancel_pause(
            &mut state,
            &ctx,
            CancelInput {
                stop_generation: command.stop_generation,
                confirm: command.confirm,
            },
        )
        .map_err(reject)?;
        self.bot_finish(
            revision,
            &state,
            audits,
            docs,
            command,
            fingerprint,
            (None, None),
        )
    }

    fn bot_do_release(
        &self,
        actor: &BotActor,
        origin: &str,
        command: &BotControlCommand,
        fingerprint: &str,
    ) -> Result<BotControlResponse, ApiError> {
        let _serial = lock(&self.bot.lock);
        let (mut state, revision) = self.bot_read().map_err(internal)?;
        self.bot_expect(command, revision)?;
        if !command.confirm {
            return Err(api_error(
                ApiErrorKind::Invalid,
                "外部作業の終了と、今後の書込みがないことの明示確認（confirm）が要る",
            ));
        }
        let handoff_id = command
            .handoff_id
            .as_deref()
            .ok_or_else(|| api_error(ApiErrorKind::Invalid, "handoff_id が要る"))?;
        let label = actor.label();
        let now = self.clock.now();
        let ctx = Ctx {
            now,
            revision,
            actor: &label,
            origin,
        };
        let registry = self.bot_registry();
        let audits = machine::release_handoff(
            &mut state,
            &ctx,
            command.stop_generation,
            handoff_id,
            &command.scopes,
            Release {
                actor: label.clone(),
                at: now,
                link: command.link.clone(),
                evidence_ref: command.evidence_ref.clone(),
                // Deck 管理外は利用者確認。自動検知と混同しない。
                kind: "user_confirmed".into(),
            },
            &registry,
        )
        .map_err(reject)?;
        self.bot_finish(
            revision,
            &state,
            audits,
            vec![],
            command,
            fingerprint,
            (None, None),
        )
    }

    fn bot_do_resume(
        &self,
        actor: &BotActor,
        origin: &str,
        command: &BotControlCommand,
        fingerprint: &str,
    ) -> Result<BotControlResponse, ApiError> {
        let label = actor.label();
        // Paused → Resuming
        let (revision, started) = {
            let _serial = lock(&self.bot.lock);
            let (mut state, revision) = self.bot_read().map_err(internal)?;
            self.bot_expect(command, revision)?;
            let ctx = Ctx {
                now: self.clock.now(),
                revision,
                actor: &label,
                origin,
            };
            let audits =
                machine::begin_resume(&mut state, &ctx, command.confirm).map_err(reject)?;
            let next = self.bot_write(revision, &state, &audits, vec![])?;
            (next, ())
        };
        let () = started;
        // 手動 OFF だった機能・設定の復元（フェンスを開ける前）。ロックの外で行う。
        let restore = lock(&self.bot.restore).clone();
        let restored = restore.map_or(Ok(()), |hook| hook());
        // Resuming → Running（失敗なら Paused に戻り、フェンスは開けない）。
        // ロックの取得順は「起動の門（`BotGate`）→ 直列化（bot.lock）」に統一する（`bot_do_pause` と同じ）。
        // 逆順で取ると、停止と再開が重なったときに互いを待ってデッドロックする。
        let launches = self.bot.gate.close();
        let _serial = lock(&self.bot.lock);
        let (mut state, current) = self.bot_read().map_err(internal)?;
        if current != revision {
            return Err(conflict(
                "bot_pause_fenced",
                "再開の途中で制御状態が変わった",
            ));
        }
        let ctx = Ctx {
            now: self.clock.now(),
            revision,
            actor: &label,
            origin,
        };
        let outcome = machine::finish_resume(&mut state, &ctx, restored);
        let audits = match outcome {
            machine::Resumed::Running(audits) => audits,
            machine::Resumed::BackToPaused(reason) => {
                let audits = vec![Audit(json!({
                    "event": "resume_failed",
                    "actor": label,
                    "origin": origin,
                    "revision": revision,
                    "detail": {"reason": reason},
                }))];
                let response =
                    self.bot_finish_after(revision, &state, audits, command, fingerprint)?;
                drop(launches);
                return Err(conflict(
                    "bot_pause_handoff_unresolved",
                    format!(
                        "再開できず Paused に戻った（フェンスは開けない）: {reason}（revision {}）",
                        response.status.revision
                    ),
                ));
            }
        };
        let response = self.bot_finish_after(revision, &state, audits, command, fingerprint)?;
        drop(launches);
        Ok(response)
    }

    /// `bot_finish` と同じだが、すでに1つ書いたあと（版が進んでいる）の続き。
    fn bot_finish_after(
        &self,
        revision: i64,
        state: &BotState,
        audits: Vec<Audit>,
        command: &BotControlCommand,
        fingerprint: &str,
    ) -> Result<BotControlResponse, ApiError> {
        self.bot_finish(
            revision,
            state,
            audits,
            vec![],
            command,
            fingerprint,
            (None, None),
        )
    }

    fn bot_do_hold(
        &self,
        actor: &BotActor,
        origin: &str,
        command: &BotControlCommand,
        fingerprint: &str,
    ) -> Result<BotControlResponse, ApiError> {
        let resolving = command.op == BotOperation::ResolveLocalHold;
        let hold_id = command
            .hold_id
            .clone()
            .ok_or_else(|| api_error(ApiErrorKind::Invalid, "hold_id が要る"))?;
        let evidence_ref = command
            .evidence_ref
            .clone()
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| api_error(ApiErrorKind::Invalid, "証跡の参照（evidence_ref）が要る"))?;
        // 観測（ホスト）は取引の外で行う。
        let (state0, _) = self.bot_read().map_err(internal)?;
        let item0 = state0
            .items
            .iter()
            .find(|i| i.id == hold_id && i.kind == ItemKind::LocalHold)
            .cloned()
            .ok_or_else(|| api_error(ApiErrorKind::NotFound, format!("保留 {hold_id} がない")))?;
        let observed = if resolving {
            Some(self.bot_observe_hold(&item0)?)
        } else {
            None
        };
        let _serial = lock(&self.bot.lock);
        let (mut state, revision) = self.bot_read().map_err(internal)?;
        self.bot_expect(command, revision)?;
        let label = actor.label();
        let at = state
            .items
            .iter()
            .position(|i| i.id == hold_id && i.kind == ItemKind::LocalHold)
            .ok_or_else(|| api_error(ApiErrorKind::NotFound, format!("保留 {hold_id} がない")))?;
        if state.items[at].origin_generation != command.stop_generation.unwrap_or(0) {
            return Err(conflict(
                "bot_pause_fenced",
                "元の停止世代が保留の記録と違う",
            ));
        }
        match state.items[at].status {
            ItemStatus::Open => {}
            ItemStatus::RetiredReadOnly => {
                return Err(conflict(
                    "bot_pause_retired_read_only",
                    "読取り専用で終結した保留は、後日証跡が揃っても解除できない（終端）",
                ));
            }
            ItemStatus::Resolved => {
                return Err(conflict("bot_pause_fenced", "この保留はもう解除済み"));
            }
        }
        let mut audit_detail = json!({
            "hold_id": hold_id,
            "origin_generation": state.items[at].origin_generation,
            "evidence_ref": evidence_ref,
            "reference": state.items[at].reference,
        });
        #[allow(clippy::needless_late_init)]
        let event;
        if resolving {
            // 対象範囲に重なる active な引き渡しがあれば 409（保留を維持する）。
            let hold_scope = state.items[at].scope.clone();
            if state.handoffs.iter().any(|h| {
                h.state == super::state::HandoffState::Active
                    && scope::conflicts(&h.scope, &hold_scope)
            }) {
                return Err(conflict(
                    "bot_pause_handoff_scope_held",
                    "保留の範囲に重なる active な引き渡しがある",
                ));
            }
            // 外部発行がある場合は §3.2.1 の解消証跡もすべて確認する。
            if let Some(open) = state.items.iter().find(|i| {
                i.kind == ItemKind::Ledger
                    && i.status != ItemStatus::Resolved
                    && scope::conflicts(&i.scope, &hold_scope)
            }) {
                return Err(conflict(
                    "bot_pause_handoff_unresolved",
                    format!("外部発行 {} の解消証跡が揃っていない", open.reference),
                ));
            }
            audit_detail["observed"] = observed.as_ref().map_or(json!(null), HoldEvidence::audit);
            machine::resolve_item(&mut state, &hold_id);
            event = "local_hold_released";
        } else {
            state.items[at].status = ItemStatus::RetiredReadOnly;
            state.items[at].code = "bot_pause_retired_read_only".into();
            audit_detail["reason"] = json!(evidence_ref);
            event = "local_hold_retired_read_only";
        }
        let audits = vec![Audit(json!({
            "event": event,
            "actor": label,
            "origin": origin,
            "revision": revision,
            "detail": audit_detail,
        }))];
        let response = self.bot_finish(
            revision,
            &state,
            audits,
            vec![],
            command,
            fingerprint,
            (None, None),
        )?;
        // 監査と一緒に解除を保存したあとで印を付ける。途中で落ちても、もう一度聞くだけで済む。
        if let Some(HoldEvidence::Owner { generations, .. }) = observed {
            match (prior_boot(&item0.reference), item0.service_boot) {
                (Some(boot), _) => self.bot_confirm_outside(None, boot, boot + 1),
                (None, Some(from)) => {
                    let run = &item0.reference;
                    self.bot_confirm_outside(Some(run), from, self.bot_boot_generation());
                    self.bot_confirm_outside_now(run, &generations);
                }
                (None, None) => {}
            }
        }
        Ok(response)
    }

    /// 保留の元になった実行に、書き込めるプロセスが残っていないことの証拠。今の Service の停止の証拠と、前の Service の
    /// 判定を見て、だめならホスト再起動の証跡を見る。どれもなければ失敗して保留を維持する。残っているのが別の端末の
    /// 実行だけなら、接続先のことは観測できないので、所有者が見て確かめたことを根拠にする。
    fn bot_observe_hold(&self, hold: &Item) -> Result<HoldEvidence, ApiError> {
        let current = self.bot_boot_generation();
        let prior = self.bot_clear_prior_boots().map_err(internal)?;
        if let Some(boot) = prior_boot(&hold.reference) {
            if prior.ended(boot) {
                return Ok(HoldEvidence::Observed(json!({"prior_boots_ended": [boot]})));
            }
            if prior.only_outside(hold, boot) {
                return Ok(HoldEvidence::Owner {
                    runs: prior.outside(boot).to_vec(),
                    generations: vec![],
                });
            }
        } else if let Some(from) = hold.service_boot.filter(|boot| *boot <= current)
            && (from..current).all(|boot| prior.only_outside(hold, boot))
            && let Some(now) = self.bot_observe_current(hold)?
        {
            let ended = prior.run_ended(&hold.reference, from, current);
            if now.outside || !ended {
                return Ok(HoldEvidence::Owner {
                    runs: vec![hold.reference.clone()],
                    generations: now.generations,
                });
            }
            // 項目を作ったのが今の Service なら、世代がなければ証拠がない。
            if now.known || from < current {
                return Ok(HoldEvidence::Observed(json!({
                    "stop_evidence": now.known,
                    "prior_boots_ended": (from..current).collect::<Vec<_>>(),
                })));
            }
        }
        let booted = self.bot_observe_boot(hold).map_err(|error| {
            if let Some(name) = self.codex_holding(hold) {
                return conflict(
                    "bot_pause_manual_hold_required",
                    format!("まだ動いているので解けない。{}", codex_hold_remedy(&name)),
                );
            }
            conflict(
                "bot_pause_manual_hold_required",
                format!(
                    "まだ動いているか、終わったと確かめられないので解けない。終わってからもう一度解くか、PC を再起動して\
                     から解く（{}）",
                    without_code(&error.message)
                ),
            )
        })?;
        Ok(HoldEvidence::Observed(booted))
    }

    /// 保留の元の実行の、今の Service での様子。サービスの PC の世代に証拠のないものがあれば `None`。別の端末の世代は、
    /// 手元の ssh が終わっていなければ断る。
    fn bot_observe_current(&self, hold: &Item) -> Result<Option<CurrentRuns>, ApiError> {
        let mut now = CurrentRuns::default();
        let Some(port) = self.bot_port() else {
            return Ok(Some(now));
        };
        let run = &hold.reference;
        now.known = port.known().iter().any(|(r, _, _)| r.execution_id == *run);
        if !now.known {
            return Ok(Some(now));
        }
        // 読む順は、世代が先。あとから起こした世代は、下の確認で証拠がないと分かるか、確認の対象に入らない。
        let far = port.outside_generations(run);
        let deadline = Instant::now() + STOP_DEADLINE;
        let probe = self.bot_probe(Some(&port), run, hold.origin_generation, deadline);
        if matches!(probe, Probe::Unproven { .. }) {
            return Ok(None);
        }
        if far.iter().any(|g| !g.owner_confirmed && !g.ssh_ended) {
            return Err(conflict(
                "bot_pause_manual_hold_required",
                format!(
                    "別の端末で動かした実行 {run} の、手元の ssh が終わったことを確かめられない。会話を終わらせて\
                     から、接続先で終わりを確かめる"
                ),
            ));
        }
        now.outside = !far.is_empty();
        now.generations = far.iter().map(|g| g.execution_generation).collect();
        Ok(Some(now))
    }

    /// ホスト OS 再起動後の手動照合（観測は信頼済みの口だけ）。条件がそろわなければ失敗して保留を維持する。
    fn bot_observe_boot(&self, hold: &Item) -> Result<serde_json::Value, ApiError> {
        let host = lock(&self.bot.host).clone();
        let fail = |why: &str| {
            conflict(
                "bot_pause_manual_hold_required",
                format!("ホスト再起動の証跡を確認できない: {why}"),
            )
        };
        let boot = hold
            .service_boot
            .ok_or_else(|| fail("旧実行の受付記録に起動世代がない（移行前の実行は照合不能）"))?;
        let record = lock(&self.inner)
            .store
            .bot_doc(BotTable::ServiceBoots, &deck_store::boot_id(boot))?
            .ok_or_else(|| fail("旧ブートの記録（bot_service_boots）がない"))?;
        let record: serde_json::Value = serde_json::from_str(&record).map_err(internal)?;
        let old_boot = record["boot_id"]
            .as_str()
            .ok_or_else(|| fail("旧ブートID が記録されていない"))?
            .to_string();
        if record["host_id"].as_str() != Some(host.host_id().as_str()) {
            return Err(fail("登録ホストが一致しない"));
        }
        let new_boot = host.current_boot_id().map_err(|e| fail(&e))?;
        if new_boot == old_boot {
            return Err(fail("新旧のブートIDが同じ（ホストは再起動していない）"));
        }
        if !host
            .execution_bound_to_host(&hold.reference)
            .map_err(|e| fail(&e))?
        {
            return Err(fail("旧実行と子孫のホスト束縛を確認できない"));
        }
        if !host
            .execution_not_continued(&hold.reference)
            .map_err(|e| fail(&e))?
        {
            return Err(fail(
                "VM 復元・自動再起動等で現世代へ継続していないと言えない",
            ));
        }
        Ok(json!({"host_id": host.host_id(), "old_boot_id": old_boot, "new_boot_id": new_boot}))
    }

    // ---- 停止の進行 ----

    /// bot の実行のうち、書込み能力がないとまだ確かめていないもの（実行 ID と範囲）。
    ///
    /// 停止ポートの登録・予約・未証明の世代を起点にする。保存済みのセッションだけから選ぶと、セッションを
    /// 保存する前に失敗して残った登録を取りこぼすため。対象は、起動元が bot のもの、統括 dot の役割のもの、
    /// dot に割り当てられているもの（手動で始めて、あとから割り当てたものを含む）。利用者が直接始めただけの
    /// 作業は入れない。保存済みのセッションからも選び、監督に登録のない実行を見落とさない。
    ///
    /// Codex の会話は、停止ポートに未証明の世代があれば、割り当てを見ない（#90）。bot の発言は、並んでから渡るまでに
    /// 時間があり、渡る直前に `bot_work` が付く。割り当てで選ぶと、まだ何も渡っていない利用者の会話の終わりまで待つ。
    pub(super) fn bot_executions(&self) -> Result<Vec<(String, BotScope)>, ApiError> {
        let unproven = self.bot_port().map(|port| port.unproven());
        let (sessions, bindings) = {
            let inner = lock(&self.inner);
            let state = inner.store.state()?;
            (state.sessions, state.bindings)
        };
        let workers = lock(&self.dot_workers);
        let assigned = |id: &SessionId| {
            let codex = |s: &AgentSession| s.id == *id && s.provider == Provider::Codex;
            let mut runs = unproven.iter().flatten();
            workers.dot_of(id).is_some()
                && !(sessions.iter().any(codex) && runs.any(|run| run.execution_id == id.0))
        };
        let mut found: BTreeSet<String> = BTreeSet::new();
        for execution in unproven.iter().flatten() {
            if execution.started_by == StartedBy::Bot
                || execution.bot_work
                || execution.role.as_deref() == Some("coordinator")
                || assigned(&SessionId(execution.execution_id.clone()))
            {
                found.insert(execution.execution_id.clone());
            }
        }
        for session in &sessions {
            let live = !super::super::is_ended(session.state)
                && session.state != SessionState::Unknown
                && matches!(session.ownership, Ownership::Owned(_));
            let bot_owned = session.role == Some(SessionRole::Coordinator) || assigned(&session.id);
            if !live || !bot_owned {
                continue;
            }
            // 起こす順番を待っているだけで、停止ポートにどの世代も残っていなければ、起動していない。フェンスを
            // 閉じたあとにポートを読むので、読んだあとに予約が増えることはない。
            let never_started = session.state == SessionState::Queued
                && unproven
                    .as_ref()
                    .is_some_and(|all| all.iter().all(|e| e.execution_id != session.id.0));
            if !never_started {
                found.insert(session.id.0.clone());
            }
        }
        Ok(found
            .into_iter()
            .map(|id| {
                let repo = bindings.iter().find_map(|binding| match &binding.target {
                    deck_api::BindingTarget::Work(work) if binding.session.0 == id => {
                        Some(format!("{}/{}", work.repo.owner, work.repo.name))
                    }
                    _ => None,
                });
                (id, scope::item_scope(repo.as_deref()))
            })
            .collect())
    }

    /// 停止の進行：Pausing の確認対象を実測で更新し、そろえば `Paused` に確定する。Resuming が残っていれば
    /// 続きを行う。登録表の待ちや OS の観測の間は、制御のロックを持たない。
    pub fn bot_drive(&self) -> Result<BotPhase, ApiError> {
        let (state, _) = self.bot_read().map_err(internal)?;
        match state.phase {
            BotPhase::Pausing => self.bot_drive_pausing(),
            BotPhase::Resuming => self.bot_drive_resuming(),
            other => Ok(other),
        }
    }

    fn bot_drive_resuming(&self) -> Result<BotPhase, ApiError> {
        // 再開の途中でサービスが落ちた場合：Paused に戻して、所有者が改めて再開する（フェンスは開けない）。
        let _serial = lock(&self.bot.lock);
        let (mut state, revision) = self.bot_read().map_err(internal)?;
        if state.phase != BotPhase::Resuming {
            return Ok(state.phase);
        }
        state.phase = BotPhase::Paused;
        state.blocked = Some("再開の途中で中断した（再度、再開を確認する）".into());
        let audits = vec![Audit(json!({
            "event": "resume_interrupted",
            "actor": "service",
            "origin": "service",
            "revision": revision,
            "detail": {},
        }))];
        self.bot_write(revision, &state, &audits, vec![])?;
        Ok(BotPhase::Paused)
    }

    fn bot_drive_pausing(&self) -> Result<BotPhase, ApiError> {
        let (state0, _) = self.bot_read().map_err(internal)?;
        let stop = state0.stop_generation.unwrap_or(state0.generation);
        let now = self.clock.now();
        let deadline = Instant::now() + STOP_DEADLINE;

        // 1. 実行：登録表の逆引きで、書込み能力の失効（実終了）を実測する。runtime の Mutex は使わない。
        // 対象は、bot の実行（`bot_executions`）と、前の確認で未確認のまま残った項目の実行。保存上の状態が
        // 「終わり」になったこと（ライブ一覧から消えたこと）では確定しない。
        let mut facts: Vec<Fact> = Vec::new();
        let port = self.bot_port();
        let mut targets = self.bot_executions()?;
        for item in &state0.items {
            if item.kind == ItemKind::Execution
                && item.status == ItemStatus::Open
                && item.origin_generation == stop
                && prior_boot(&item.reference).is_none()
                && !targets.iter().any(|(id, _)| *id == item.reference)
            {
                targets.push((item.reference.clone(), item.scope.clone()));
            }
        }
        for (execution, scope) in &targets {
            let outcome = self.bot_probe(port.as_ref(), execution, stop, deadline);
            facts.push(Fact::Execution {
                reference: execution.clone(),
                scope: scope.clone(),
                outcome,
            });
        }
        // 前の Service の実行は、停止ポートでは分からない。起動の記録と観測で決める。
        let prior = self.bot_judge_prior_boots().map_err(internal)?;
        // 2. 台帳：送信中・結果不明の外部発行を読み取り専用で照合する。
        let rows = self.bot_issuance_open_rows()?;
        let mut ledger = Vec::new();
        for row in rows {
            let every = super::writes::pausing_wait(&row, state0.since, now);
            let verdict = self.bot_recheck_row(&row, every);
            ledger.push((row, verdict));
        }

        // 3. 反映（版の比較更新）。
        let _serial = lock(&self.bot.lock);
        let (mut state, revision) = self.bot_read().map_err(internal)?;
        if state.phase != BotPhase::Pausing || state.stop_generation != Some(stop) {
            return Ok(state.phase);
        }
        let before = serde_json::to_string(&state).map_err(internal)?;
        let ctx = Ctx {
            now,
            revision,
            actor: "service",
            origin: "service",
        };
        let mut docs: Vec<(BotTable, String, String)> = Vec::new();
        // 実行の確認対象。いま動いていない実行の項目は解消する。
        for fact in facts {
            let Fact::Execution {
                reference,
                scope,
                outcome,
            } = fact;
            let outside = matches!(outcome, Probe::Outside);
            let left = match outcome {
                Probe::Proven => None,
                Probe::Outside => Some((OUTSIDE_CODE, OUTSIDE_RUN.to_string())),
                Probe::Unproven { code, detail } => Some((code, detail)),
            };
            match left {
                None => {
                    if let Some(id) = open_item_id(&state, ItemKind::Execution, &reference, stop) {
                        machine::resolve_item(&mut state, &id);
                    }
                }
                Some((code, detail)) => {
                    let detail_now = detail.clone();
                    let id = machine::add_item(
                        &mut state,
                        Item {
                            id: String::new(),
                            kind: ItemKind::Execution,
                            scope,
                            origin_generation: stop,
                            status: ItemStatus::Open,
                            code: code.into(),
                            detail,
                            reference,
                            service_boot: Some(self.bot_boot_generation()),
                            outside,
                            created_at: now,
                        },
                    );
                    if let Some(item) = state.items.iter_mut().find(|i| i.id == id)
                        && item.service_boot == Some(self.bot_boot_generation())
                    {
                        // 残っている実行が変わると、理由も変わる（サービスの PC の実行が終わって、別の端末の
                        // 実行だけが残ったとき、など）。
                        item.code = code.into();
                        item.detail = detail_now;
                        item.outside = outside;
                    }
                }
            }
        }
        self.bot_apply_prior_boots(&mut state, &prior, stop, now);
        for (row, verdict) in ledger {
            self.bot_apply_ledger(&mut state, &ctx, stop, row, verdict, &mut docs);
        }
        self.bot_resolve_finished_items(&mut state)?;
        let finalize = machine::try_finalize(&mut state, &ctx);
        let mut audits = match finalize {
            Finalize::Paused(audits) => audits,
            Finalize::Blocked => Vec::new(),
        };
        // 今の起動だけを確かめた停止と、過去の起動まで確かめた停止を分けて残す。
        for audit in audits.iter_mut().filter(|a| a.0["event"] == "paused") {
            audit.0["detail"]["prior_boots"] =
                json!({"ended": prior.counts().0, "unknown": prior.unknown()});
        }
        audits.extend(prior.audits);
        let after = serde_json::to_string(&state).map_err(internal)?;
        if before != after || !docs.is_empty() || !prior.cleared.is_empty() {
            self.bot_write_all(revision, &state, &audits, docs, prior.cleared)?;
        }
        Ok(state.phase)
    }

    /// 前の Service の判定を、確認対象の項目に反映する。
    fn bot_apply_prior_boots(
        &self,
        state: &mut BotState,
        prior: &PriorBoots,
        stop: u64,
        now: Timestamp,
    ) {
        let current = self.bot_boot_generation();
        let (ended, unknown) = prior.counts();
        state.prior_boots =
            (!prior.verdicts.is_empty()).then_some(PriorBootsSeen { ended, unknown });
        for (boot, verdict) in &prior.verdicts {
            let reference = format!("{PRIOR_BOOT}{boot}");
            let outside = matches!(verdict, Some(Verdict::Outside { .. }));
            let (code, detail) = match verdict {
                Some(Verdict::Alive(why)) => ("bot_pause_prior_boot_alive", why.clone()),
                Some(Verdict::Unverified(why)) => ("bot_pause_prior_boot_unverified", why.clone()),
                Some(Verdict::Outside { runs, .. }) => (
                    "bot_pause_prior_boot_unverified",
                    format!(
                        "別の端末（ssh）で動かした bot の実行が、接続先で終わったかを確かめられない: {}",
                        runs.join("、")
                    ),
                ),
                _ => continue,
            };
            let id = machine::add_item(
                state,
                Item {
                    id: String::new(),
                    kind: ItemKind::Execution,
                    scope: scope::instance_all(),
                    origin_generation: stop,
                    status: ItemStatus::Open,
                    code: code.into(),
                    detail: detail.clone(),
                    reference,
                    service_boot: Some(*boot),
                    outside,
                    created_at: now,
                },
            );
            // 残っている・確かめられないは、見るたびに変わり得る。
            if let Some(item) = state.items.iter_mut().find(|i| i.id == id) {
                item.code = code.into();
                item.detail = detail.clone();
                // サービスの PC の実行が残っていた項目は、あとから別の端末だけの項目にしない。
                item.outside &= outside;
            }
        }
        // 前の Service の実行の項目。停止の途中で再起動すると、今の停止ポートには登録がなく、証拠が出ない。その番号から
        // 今の1つ前までの起動が全部終わっていれば、その実行も終わっている。
        let known: BTreeSet<String> = self
            .bot_port()
            .map(|port| port.known().into_iter().map(|(r, _, _)| r.execution_id))
            .into_iter()
            .flatten()
            .collect();
        let ended: Vec<String> = state
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Execution && i.status == ItemStatus::Open)
            .filter(|i| match (prior_boot(&i.reference), i.service_boot) {
                // 別の端末だけの項目が、出所の分からない起動に戻ったのは、所有者が全部確かめたとき。
                (Some(boot), _) => prior.outside(boot).is_empty() && prior.only_outside(i, boot),
                (None, Some(from)) => {
                    from < current
                        && !known.contains(&i.reference)
                        && prior.run_ended(&i.reference, from, current)
                }
                (None, None) => false,
            })
            .map(|i| i.id.clone())
            .collect();
        for id in ended {
            machine::resolve_item(state, &id);
        }
    }

    /// 停止の途中に、待機中の bot のプロセスを終える。確認対象と同じ実行（[`Self::bot_executions`]）を選ぶ。終えた
    /// ことは証拠にしない（証拠は停止ポートから取る）。`runtime` のロックを持ったまま、`inner` は持たずに呼ぶ。
    pub(crate) fn bot_stop_idle_runs(&self, runtime: &mut dyn deck_agent::AgentRuntime) {
        if self.bot.gate.phase.load(Ordering::SeqCst) != phase_code(BotPhase::Pausing) {
            return;
        }
        let runs = match self.bot_executions() {
            Ok(runs) => runs,
            Err(error) => {
                eprintln!(
                    "deck-service: 待機中の bot の実行を選べない: {}",
                    error.message
                );
                return;
            }
        };
        let port = self.bot_port();
        for (id, _) in runs {
            if let Err(error) = runtime.stop_if_idle(&SessionId(id.clone()), IDLE_STOP_SECS) {
                eprintln!("deck-service: 待機中の bot の実行 {id} を終えられない: {error}");
            }
            // 直接の子が終わったあとに残った子孫は、会話の一覧にいないので、停止ポートの側から終える。
            if let Some(port) = &port {
                port.end_leftovers(&id, Duration::from_secs(IDLE_STOP_SECS.into()));
            }
        }
    }

    /// 1つの実行の停止証拠を取る。未登録・期限超過・照合不一致・生存のまま、は証拠にしない。
    fn bot_probe(
        &self,
        port: Option<&StopPort>,
        execution: &str,
        stop: u64,
        deadline: Instant,
    ) -> Probe {
        let Some(port) = port else {
            return Probe::Unproven {
                code: "bot_pause_stop_registration_missing",
                detail: "停止ポートが未配線で、対象の停止証拠を得られない".into(),
            };
        };
        // 実終了を確かめて外した実行（証明を残してある）も引く。同じ実行IDの旧世代で未証明のものが残って
        // いれば、その世代すべてを確かめる（新世代の登録・終了で旧世代を落とさない）。
        let generations: Vec<_> = port
            .known()
            .into_iter()
            .filter(|(registered, _, _)| registered.execution_id == execution)
            .collect();
        if generations.is_empty() {
            return Probe::Unproven {
                code: "bot_pause_stop_registration_missing",
                detail:
                    "監督に登録されていない実行（外部作業開始不可。所有者の停止取消の入口を使える）"
                        .into(),
            };
        }
        let outside = port.outside_generations(execution);
        let mut left = Probe::Proven;
        for (registered, _, digest) in generations {
            let generation = registered.execution_generation;
            let far = outside
                .iter()
                .find(|g| g.execution_generation == generation);
            // 所有者が接続先で確かめた世代は、もう聞かない。証拠とは別の扱いで、監査にもそう残してある。
            if far.is_some_and(|g| g.owner_confirmed) {
                continue;
            }
            let probe = self.bot_probe_generation(
                port,
                execution,
                stop,
                deadline,
                (generation, registered.service_boot),
                digest,
            );
            match probe {
                Probe::Proven => {}
                _ if far.is_some() => left = Probe::Outside,
                // サービスの PC の実行が残っていれば、そちらの理由を出す。
                _ => return probe,
            }
        }
        left
    }

    /// 実行ごとの cgroup を使っていない理由（分かっていれば）。
    fn bot_unsupported_reason(&self) -> String {
        let setup = lock(&self.bot.host).run_setup();
        match (setup.mode, setup.reason) {
            (Some(mode), Some(reason)) => format!("（{}: {reason}）", mode.as_str()),
            _ => String::new(),
        }
    }

    fn bot_probe_generation(
        &self,
        port: &StopPort,
        execution: &str,
        stop: u64,
        deadline: Instant,
        (execution_generation, service_boot): (u64, u64),
        digest: String,
    ) -> Probe {
        let request = BotStopRequest {
            request_id: format!("probe-{stop}-{execution}-{execution_generation}"),
            stop_generation: stop,
            execution_id: execution.to_string(),
            execution_generation,
            service_boot,
            scope_digest: digest,
            op: StopOp::CapabilityCheck,
        };
        match port.request(request, deadline) {
            Ok(evidence) if evidence.proves_no_write() => Probe::Proven,
            // 終了は観測したが、実行単位の監督能力がない配備。プロセス全体の子孫走査だけでは、書込み可能な
            // 引き渡しを許さない。
            Ok(evidence) if evidence.supervision_unverified() => Probe::Unproven {
                code: "bot_pause_supervision_unsupported",
                detail: format!(
                    "この配備は実行単位の停止証拠（cgroup など）を持たず、プロセス全体の走査だけでは書込み可能な引き渡しを許可できない{}",
                    self.bot_unsupported_reason()
                ),
            },
            Ok(evidence) => Probe::Unproven {
                code: EVIDENCE_TIMEOUT,
                detail: evidence
                    .unknown_reason
                    .unwrap_or_else(|| "書込み能力の失効を確認できない".into()),
            },
            Err(StopError::Timeout) => Probe::Unproven {
                code: EVIDENCE_TIMEOUT,
                detail: "30 秒の総期限内に停止証拠が届かない".into(),
            },
            Err(StopError::NotRegistered(_)) | Err(StopError::Closed) | Err(StopError::Fenced) => {
                Probe::Unproven {
                    code: "bot_pause_stop_registration_missing",
                    detail: "監督に登録されていない実行".into(),
                }
            }
            Err(StopError::Mismatch(why)) => Probe::Unproven {
                code: EVIDENCE_TIMEOUT,
                detail: format!("証拠の照合が一致しない: {why}"),
            },
        }
    }

    // ---- 強制中断・実終了（別承認、1実行1承認） ----

    fn bot_do_force(
        &self,
        actor: &BotActor,
        origin: &str,
        command: &BotControlCommand,
        fingerprint: &str,
    ) -> Result<BotControlResponse, ApiError> {
        let terminate = command.op == BotOperation::ForceTerminate;
        let approval_id = command
            .approval_id
            .clone()
            .ok_or_else(|| api_error(ApiErrorKind::Invalid, "別承認の approval_id が要る"))?;
        let execution = command
            .execution_id
            .clone()
            .ok_or_else(|| api_error(ApiErrorKind::Invalid, "execution_id が要る"))?;
        let exec_generation = command
            .execution_generation
            .ok_or_else(|| api_error(ApiErrorKind::Invalid, "execution_generation が要る"))?;
        let port = self
            .bot_port()
            .ok_or_else(|| conflict("bot_pause_stop_registration_missing", "停止ポートが未配線"))?;
        // ID と世代の組で探す。旧世代の置き場に残る（終わりを証明していない）登録も対象にする。外した
        // （retired）世代には送らない。世代が合う登録がなければ、現行の登録を引いて承認の照合で断る。
        let registered = port
            .live_generation(&execution, exec_generation)
            .or_else(|| {
                port.registered()
                    .into_iter()
                    .find(|(r, _, _)| r.execution_id == execution)
            })
            .ok_or_else(|| {
                conflict(
                    "bot_pause_stop_registration_missing",
                    "監督に登録されていない実行は、強制操作の対象にできない",
                )
            })?;
        let digest = registered.2.clone();
        // 承認を消費する（同じ取引で、中断の要求を受理した監査を残す）。送信はその後。
        let (revision, stop, approval_for_log) = {
            let _serial = lock(&self.bot.lock);
            let (state, revision) = self.bot_read().map_err(internal)?;
            self.bot_expect(command, revision)?;
            if state.phase != BotPhase::Pausing {
                return Err(conflict(
                    "bot_pause_not_running",
                    "強制中断・実終了は Pausing のときだけ",
                ));
            }
            let stop = state.stop_generation.unwrap_or(state.generation);
            if command.stop_generation != Some(stop) {
                return Err(conflict("bot_pause_fenced", "停止世代が違う"));
            }
            let mut approval: Approval = self
                .bot_doc(BotTable::Approvals, &approval_id)?
                .ok_or_else(|| forbidden("その承認はない"))?;
            let wanted = if terminate {
                BotApprovalKind::ForceTerminate
            } else {
                BotApprovalKind::ForceInterrupt
            };
            let now = self.clock.now();
            let valid = approval.kind == wanted
                && approval.status == ApprovalStatus::Issued
                && !approval.expired(now)
                && approval.stop_generation == Some(stop)
                && approval.execution_id.as_deref() == Some(execution.as_str())
                && approval.execution_generation == Some(exec_generation)
                && registered.0.execution_generation == exec_generation;
            if !valid {
                return Err(forbidden(
                    "承認が使えない（種類・対象・世代が違う、失効、または消費済み）",
                ));
            }
            approval.status = ApprovalStatus::Consumed;
            approval.consumed_by = Some(command.request_id.clone());
            let label = actor.label();
            let audits = vec![Audit(json!({
                "event": if terminate { "force_terminate_requested" } else { "force_interrupt_requested" },
                "actor": label, "origin": origin, "revision": revision,
                "detail": {"execution_id": execution, "execution_generation": exec_generation,
                           "stop_generation": stop, "approval_id": approval_id},
            }))];
            let doc = (
                BotTable::Approvals,
                approval_id.clone(),
                serde_json::to_string(&approval).map_err(internal)?,
            );
            // 制御状態は触らず、承認の消費と監査だけを書く（版は進めない）。
            self.bot_write_docs(&audits, vec![doc])?;
            (revision, stop, approval_id.clone())
        };
        let _ = approval_for_log;
        // 送信（ロックの外）。要求受付からの総期限は 30 秒。
        let request = BotStopRequest {
            request_id: command.request_id.clone(),
            stop_generation: stop,
            execution_id: execution.clone(),
            execution_generation: exec_generation,
            service_boot: registered.0.service_boot,
            scope_digest: digest,
            op: if terminate {
                StopOp::Terminate
            } else {
                StopOp::Interrupt
            },
        };
        let result = port.request(request, Instant::now() + STOP_DEADLINE);
        // 結果の記録。
        let _serial = lock(&self.bot.lock);
        let (mut state, current) = self.bot_read().map_err(internal)?;
        let now = self.clock.now();
        let label = actor.label();
        let outside = port
            .outside_generations(&execution)
            .iter()
            .any(|g| g.execution_generation == exec_generation);
        let (code, detail, proven) = match &result {
            Ok(evidence) if terminate && evidence.proves_no_write() => (
                "bot_pause_process_terminated",
                "実終了と回収を監督者が観測した".to_string(),
                true,
            ),
            Ok(_) if terminate && outside => (OUTSIDE_CODE, OUTSIDE_RUN.into(), false),
            Ok(evidence) if terminate && evidence.supervision_unverified() => (
                "bot_pause_supervision_unsupported",
                format!(
                    "終了は観測したが、実行単位の停止証拠（cgroup など）がない配備なので、書込み可能な引き渡しを許可しない{}",
                    self.bot_unsupported_reason()
                ),
                false,
            ),
            Ok(evidence) => (
                if terminate {
                    EVIDENCE_TIMEOUT
                } else {
                    "bot_pause_force_interrupt"
                },
                evidence
                    .unknown_reason
                    .clone()
                    .unwrap_or_else(|| "中断の受付だけで、書込み能力の失効は未確認".into()),
                false,
            ),
            Err(StopError::Timeout) => (
                EVIDENCE_TIMEOUT,
                "30 秒の総期限内に証拠が届かない（再送・自動昇格はしない）".to_string(),
                false,
            ),
            Err(other) => (
                EVIDENCE_TIMEOUT,
                format!("停止要求が通らない: {other:?}"),
                false,
            ),
        };
        if state.phase == BotPhase::Pausing && state.stop_generation == Some(stop) {
            if proven {
                if let Some(id) = open_item_id(&state, ItemKind::Execution, &execution, stop) {
                    machine::resolve_item(&mut state, &id);
                }
            } else {
                machine::add_item(
                    &mut state,
                    Item {
                        id: String::new(),
                        kind: ItemKind::Execution,
                        scope: self.bot_scope_of(&execution),
                        origin_generation: stop,
                        status: ItemStatus::Open,
                        code: code.into(),
                        detail: detail.clone(),
                        reference: execution.clone(),
                        service_boot: Some(registered.0.service_boot),
                        // ほかの世代は見ていない。次の確認で決める。
                        outside: false,
                        created_at: now,
                    },
                );
            }
        }
        let audits = vec![Audit(json!({
            "event": "force_result",
            "actor": label, "origin": origin, "revision": current,
            "detail": {"code": code, "execution_id": execution, "proven": proven, "reason": detail},
        }))];
        let _ = revision;
        self.bot_finish(
            current,
            &state,
            audits,
            vec![],
            command,
            fingerprint,
            (None, None),
        )
    }

    fn bot_scope_of(&self, execution: &str) -> BotScope {
        self.bot_executions()
            .ok()
            .and_then(|all| all.into_iter().find(|(id, _)| id == execution))
            .map(|(_, scope)| scope)
            .unwrap_or_else(scope::instance_all)
    }

    // ---- 承認・grant・委任の発行（所有者のみ） ----

    fn bot_do_issue(
        &self,
        actor: &BotActor,
        origin: &str,
        command: &BotControlCommand,
        fingerprint: &str,
    ) -> Result<BotControlResponse, ApiError> {
        let BotActor::Owner(owner) = actor else {
            return Err(forbidden(
                "承認・grant・委任の発行と撤回は Deck の所有者だけ",
            ));
        };
        let _serial = lock(&self.bot.lock);
        let (state, revision) = self.bot_read().map_err(internal)?;
        self.bot_expect(command, revision)?;
        let now = self.clock.now();
        let label = actor.label();
        let mut docs: Vec<(BotTable, String, String)> = Vec::new();
        let mut issued: (Option<String>, Option<String>) = (None, None);
        #[allow(clippy::needless_late_init)]
        let event;
        match command.op {
            BotOperation::IssueApproval => {
                let kind = command
                    .approval_kind
                    .ok_or_else(|| api_error(ApiErrorKind::Invalid, "approval_kind が要る"))?;
                let approval = self.bot_new_approval(&state, owner, kind, command, now)?;
                issued.0 = Some(approval.approval_id.clone());
                docs.push((
                    BotTable::Approvals,
                    approval.approval_id.clone(),
                    serde_json::to_string(&approval).map_err(internal)?,
                ));
                event = "approval_issued";
            }
            BotOperation::RevokeApproval => {
                let id = command
                    .approval_id
                    .clone()
                    .ok_or_else(|| api_error(ApiErrorKind::Invalid, "approval_id が要る"))?;
                let mut approval: Approval = self
                    .bot_doc(BotTable::Approvals, &id)?
                    .ok_or_else(|| api_error(ApiErrorKind::NotFound, "その承認はない"))?;
                if approval.status == ApprovalStatus::Issued {
                    approval.status = ApprovalStatus::Revoked;
                }
                docs.push((
                    BotTable::Approvals,
                    id.clone(),
                    serde_json::to_string(&approval).map_err(internal)?,
                ));
                issued.0 = Some(id);
                event = "approval_revoked";
            }
            BotOperation::IssueGrant => {
                let subject = command
                    .subject
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| api_error(ApiErrorKind::Invalid, "subject が要る"))?;
                let operation = command.grant_operation.clone().unwrap_or_default();
                // 回収の種別は grant に持たせない（運用管理者は回収の承認を発行・代理実行できない）。
                if !matches!(
                    operation.as_str(),
                    "pause" | "force_interrupt" | "force_terminate"
                ) {
                    return Err(api_error(
                        ApiErrorKind::Invalid,
                        "grant_operation は pause／force_interrupt／force_terminate のどれか",
                    ));
                }
                // 運用者の grant は対象範囲に結び付ける。範囲のない要求は断る（暗黙に全体へ広げない）。
                if command.scopes.is_empty() {
                    return Err(api_error(
                        ApiErrorKind::Invalid,
                        "grant の対象範囲（scopes）が要る。全体なら instance_all を明示する",
                    ));
                }
                let registry = self.bot_registry();
                let scopes = command
                    .scopes
                    .iter()
                    .map(|s| scope::normalize(s, &registry))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| api_error(ApiErrorKind::Invalid, e.to_string()))?;
                let grant = Grant {
                    scopes,
                    grant_id: self.bot_next_id("grant"),
                    subject,
                    operation,
                    issued_by: label.clone(),
                    issued_at: now,
                    expires_at: Timestamp::from_unix_secs(now.unix_secs() + 24 * 60 * 60)
                        .unwrap_or(now),
                    revoked: false,
                };
                issued.0 = Some(grant.grant_id.clone());
                docs.push((
                    BotTable::Grants,
                    grant.grant_id.clone(),
                    serde_json::to_string(&grant).map_err(internal)?,
                ));
                event = "grant_issued";
            }
            BotOperation::RevokeGrant => {
                let id = command.approval_id.clone().ok_or_else(|| {
                    api_error(ApiErrorKind::Invalid, "grant の ID（approval_id）が要る")
                })?;
                let mut grant: Grant = self
                    .bot_doc(BotTable::Grants, &id)?
                    .ok_or_else(|| api_error(ApiErrorKind::NotFound, "その grant はない"))?;
                grant.revoked = true;
                docs.push((
                    BotTable::Grants,
                    id.clone(),
                    serde_json::to_string(&grant).map_err(internal)?,
                ));
                issued.0 = Some(id);
                event = "grant_revoked";
            }
            BotOperation::IssueReadDelegation => {
                let token = random_hex(24)?;
                let delegation = ReadDelegation {
                    delegation_id: self.bot_next_id("delegation"),
                    issuer: label.clone(),
                    target: "this-instance".into(),
                    scope: READ_DELEGATION_SCOPE.into(),
                    token_digest: sha256_hex(&token),
                    issued_at: now,
                    expires_at: Timestamp::from_unix_secs(
                        now.unix_secs() + READ_DELEGATION_TTL_SECS,
                    )
                    .unwrap_or(now),
                    revoked_at: None,
                };
                issued = (Some(delegation.delegation_id.clone()), Some(token));
                docs.push((
                    BotTable::ReadDelegations,
                    delegation.delegation_id.clone(),
                    serde_json::to_string(&delegation).map_err(internal)?,
                ));
                event = "read_delegation_issued";
            }
            BotOperation::RevokeReadDelegation => {
                let id = command.approval_id.clone().ok_or_else(|| {
                    api_error(ApiErrorKind::Invalid, "委任の ID（approval_id）が要る")
                })?;
                let mut delegation: ReadDelegation = self
                    .bot_doc(BotTable::ReadDelegations, &id)?
                    .ok_or_else(|| api_error(ApiErrorKind::NotFound, "その委任はない"))?;
                delegation.revoked_at.get_or_insert(now);
                docs.push((
                    BotTable::ReadDelegations,
                    id.clone(),
                    serde_json::to_string(&delegation).map_err(internal)?,
                ));
                issued.0 = Some(id);
                event = "read_delegation_revoked";
            }
            _ => unreachable!("発行系の操作だけが来る"),
        }
        let audits = vec![Audit(json!({
            "event": event, "actor": label, "origin": origin, "revision": revision,
            "detail": {"id": issued.0},
        }))];
        // 制御状態は変えず、版も進めない。応答の版は今のまま。
        let response = BotControlResponse {
            status: self.bot_status_of(&state, revision),
            issued_id: issued.0.clone(),
            issued_token: issued.1.clone(),
        };
        let mut stored = response.clone();
        stored.issued_token = None;
        docs.push((
            BotTable::Requests,
            command.request_id.clone(),
            serde_json::to_string(&RequestRecord {
                fingerprint: fingerprint.to_string(),
                response: stored,
            })
            .map_err(internal)?,
        ));
        self.bot_write_docs(&audits, docs)?;
        Ok(response)
    }

    pub(super) fn bot_next_counter(&self) -> u64 {
        self.bot.counter.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// 承認・grant・委任の ID。連番は再起動で 0 に戻るので、再起動ごとに必ず増える起動世代（`bot_service_boots`）を
    /// 含める。再起動の前後で同じ ID にならず、SQLite の上書き（`ON CONFLICT`）で既存行を壊さない。
    pub(super) fn bot_next_id(&self, prefix: &str) -> String {
        format!(
            "{prefix}-{:012}-{}",
            self.bot_boot_generation(),
            self.bot_next_counter()
        )
    }

    /// 閲覧委任のトークンを、ツール呼出しごとに照合する（`/mcp-duet` の `bot_control_status`）。
    /// 平文は保存していないので、ダイジェスト・対象・範囲・期限・撤回を見る。
    pub fn bot_verify_read_token(&self, token: &str) -> Result<(), ApiError> {
        let digest = sha256_hex(token);
        let now = self.clock.now();
        let found = self
            .bot_docs::<ReadDelegation>(BotTable::ReadDelegations)?
            .into_iter()
            .find(|d| d.token_digest == digest);
        let Some(delegation) = found else {
            return Err(forbidden("状態閲覧の委任が確認できない"));
        };
        let ok = delegation.scope == READ_DELEGATION_SCOPE
            && delegation.target == "this-instance"
            && delegation.revoked_at.is_none()
            && now.unix_secs() < delegation.expires_at.unix_secs();
        if ok {
            Ok(())
        } else {
            Err(forbidden("状態閲覧の委任が失効または撤回されている"))
        }
    }
}

enum Fact {
    Execution {
        reference: String,
        scope: BotScope,
        outcome: Probe,
    },
}

enum Probe {
    /// 証拠がそろった（所有者が確かめた、別の端末の世代は除く）。
    Proven,
    /// 残っているのは、接続先で終わったかを確かめられない、別の端末の世代だけ。
    Outside,
    Unproven {
        code: &'static str,
        detail: String,
    },
}

/// 保留を解除してよい根拠。
enum HoldEvidence {
    /// Deck が観測した。
    Observed(serde_json::Value),
    /// 別の端末の実行 `runs` が接続先で終わったことを、所有者が確かめた。`generations` は、そのうち今の起動のもの。
    Owner {
        runs: Vec<String>,
        generations: Vec<u64>,
    },
}

impl HoldEvidence {
    fn audit(&self) -> serde_json::Value {
        match self {
            HoldEvidence::Observed(observed) => observed.clone(),
            HoldEvidence::Owner { runs, generations } => {
                json!({"owner_confirmed_outside": runs, "execution_generations": generations})
            }
        }
    }
}

/// 1つの実行の、今の Service での様子（[`Service::bot_observe_current`]）。
#[derive(Default)]
struct CurrentRuns {
    known: bool,
    /// 別の端末で動かした世代がある。
    outside: bool,
    generations: Vec<u64>,
}

/// 会話の呼び名。
fn conversation(session: &AgentSession) -> String {
    match &session.name {
        Some(name) => format!("会話「{name}」"),
        None => format!("会話（ID {}）", session.id),
    }
}

/// 取り消したあとに、開いたままの Codex で残った保護の解き方（#2174）。
fn codex_hold_remedy(name: &str) -> String {
    format!(
        "{name}を終わらせてから、解いてください。Codex の会話は、手が空いてもひとりでには終わらないので、\
         待っていても解けません（終わらせると、続きはできません）。"
    )
}

/// 動いているか、終わったと確かめられない。
const EVIDENCE_TIMEOUT: &str = "bot_pause_stop_evidence_timeout";
const OUTSIDE_CODE: &str = "bot_pause_supervision_unsupported";
const OUTSIDE_RUN: &str = "別の端末（ssh）で動かした実行は、接続先で終わったかを確かめられない";

fn open_item_id(state: &BotState, kind: ItemKind, reference: &str, stop: u64) -> Option<String> {
    state
        .items
        .iter()
        .find(|i| {
            i.kind == kind
                && i.reference == reference
                && i.status == ItemStatus::Open
                && i.origin_generation == stop
        })
        .map(|i| i.id.clone())
}

#[allow(dead_code)]
fn _unused(_: ExclusionSource, _: BotHandoffMode) {}
