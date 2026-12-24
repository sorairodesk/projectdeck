//! #773：プロセス内の停止ポート（設計書 §4「deck-agent の停止証拠」）。
//!
//! 単一の [`crate::AgentRuntime`] が起動時に [`StopPort`] へ接続し、実行を開始するたびに、子プロセス
//! （とそのプロセスグループ）の OS ハンドルを持つ監督者 [`Supervisor`] を登録する。停止要求
//! （[`BotStopRequest`]）は runtime の Mutex を取らず、登録表から引いた監督者へ直接届く。監督者が OS から
//! 観測した終了・回収だけが、内部の完了チャネルを通って型付きの証拠（[`BotStopEvidence`]）になる。
//!
//! - 証拠はデータ面（HTTP／SSE／MCP）や子の stdout からは作れない。この型を作れるのは deck-agent の中だけ
//!   （`BotStopEvidence` は `#[non_exhaustive]`）。
//! - 中断の受付（[`StopResult::InterruptAcknowledged`]）は安全の証拠ではない。
//! - 30 秒（[`STOP_DEADLINE`]）は要求受付からの総期限で、登録表の照会・監督通知・OS 観測・結果受領を
//!   すべて含む。処理の途中で時計をやり直さない。
//! - 登録表のロックは照会だけで放し、OS の待機中には持たない。

use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// 停止要求の総期限。
pub const STOP_DEADLINE: Duration = Duration::from_secs(30);

/// 要求の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopOp {
    /// 今のターンを打ち切る要求（プロセスが消えた証拠ではない）。
    Interrupt,
    /// プロセスの実終了と回収。
    Terminate,
    /// 書き込み能力が残っていないかの確認（観測だけ。止めない）。
    CapabilityCheck,
}

/// 実終了の証明。直接の子が回収済みなだけでは作れない（プロセスグループの全員が消えたことまで要る）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitProof {
    /// 子が頭だったプロセスグループの ID。
    pub process_group: u32,
    /// そのグループに、子孫を含むプロセスが1つも残っていないと確かめた。グループから抜けた子孫まで含めて言えるのは、
    /// [`Supervision::ExecutionUnit`] のときだけ。
    pub descendants_gone: bool,
    /// 子を一度も起こさなかった（ゲートのロックの下で確定している）。この場合だけ、監督の能力に関わらず
    /// 書き込み能力がないと言える。
    pub never_launched: bool,
}

/// 子孫の終了を、何を単位に確かめたか。書込み可能な引き渡しを許すのは `ExecutionUnit` だけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Supervision {
    /// 子を起こしていない。確かめる子孫がいない。
    NeverStarted,
    /// OS が帰属を保証する実行単位（実行ごとの cgroup v2）で、その実行の子孫だけを確かめた。
    ///
    /// 言えるのは、観測した時点で、割り当てた cgroup とその配下に生きたプロセスがいないこと（`setsid`・二重
    /// fork・信号の無視で離れたものを含む）。**言えないこと**：同じ利用者の権限で自分を別の cgroup に書いて
    /// 移ったもの、systemd（`systemd-run --user` など）・docker・cron・at などの常駐に頼んで起こしたもの、ssh で
    /// 別の PC に起こしたもの。防ぐには、cgroup の書き込みと常駐への口を子から見えなくする隔離が要る（#90）。
    ExecutionUnit,
    /// 実行単位では確かめられない。見られるのは、直接の子の終わりとプロセスグループの空まで（別の端末の実行は、
    /// 手元の ssh の終わりだけ）で、グループから抜けた子孫や接続先に残ったものは分からない。終わりを見ても、停止の
    /// 証拠にはしない。
    ProcessWide,
}

/// 監督者が OS から観測した、子の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation {
    /// まだ動いている、または終わりを子孫まで確かめられない（書き込み能力が残り得る）。
    Alive,
    /// 終了して回収した。プロセスグループと子孫の終了の確認結果を伴う。
    ExitedAndReaped(ExitProof),
    /// 終了していないが、書き込み能力の失効を監督側が証明できる（今の監督者は出さない。
    /// 子孫の確認がないので、これだけでは安全の証拠にしない）。
    WriteRevoked,
}

/// 子プロセスの OS ハンドルを持つ監督者。
pub trait Supervisor: Send + Sync {
    /// 今のターンを打ち切る。
    fn interrupt(&self) -> Result<(), String>;
    /// プロセスを終わらせて回収する。
    fn terminate_and_reap(&self) -> Result<(), String>;
    /// OS から見た今の状態。子・派生ジョブまで確かめられないときは `Alive` を返す。
    fn observe(&self) -> Observation;
    /// 直接の子を回収してから `after` たっても実行のまとまりに残っているものへ、終了を送る。送ったら `true`。直接の
    /// 子が動いている間と、残りにだけ安全に送れない監督者は、何もしない。終わったかは `observe` で確かめる。
    fn end_leftovers(&self, _after: Duration) -> bool {
        false
    }
    /// 別の端末（ssh）で動かす実行なら、手元の ssh が終わって回収したか。サービスの PC の実行では `None`。終わって
    /// いても、接続先のことは分からないので、停止の証拠にはしない。
    fn outside(&self) -> Option<bool> {
        None
    }
}

/// 実行を始めた側。停止の確認対象を選ぶのに使う。入れ忘れが対象に入る側に倒れるよう、既定は `Bot`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StartedBy {
    /// 統括 bot と、Deck の自動の処理（順番が来た Track の開始など）。
    #[default]
    Bot,
    /// 利用者が画面・API から直接始めた。
    Manual,
}

/// 登録の内容。名前や PID だけの予約は登録にならない。
#[derive(Clone)]
pub struct Registration {
    pub execution_id: String,
    /// 起動の役割（`dot`／`work` など）。所有範囲の判定は呼ぶ側が行う。
    pub role: String,
    /// 起動元。
    pub started_by: StartedBy,
    /// bot の仕事を受けた実行として起こした。起動元とは別で、あとからは [`StopPort::mark_bot_work`] で付ける。
    pub bot_work: bool,
    /// 対象区画の digest（作業フォルダなどから作る）。
    pub scope_digest: String,
    /// 子孫の終わりを何を単位に確かめるか。起動の前に決まる固定の値（[`crate::CliLauncher::supervision`]）。
    pub supervision: Supervision,
    pub supervisor: Arc<dyn Supervisor>,
}

/// 停止ポートが知っている実行のうち、終わりをまだ証明していない世代（登録、予約、未証明の旧世代）の1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnprovenExecution {
    pub execution_id: String,
    pub execution_generation: u64,
    /// 起動の役割。予約だけの間は、まだ分からない。
    pub role: Option<String>,
    pub started_by: StartedBy,
    /// bot の仕事を受けた。
    pub bot_work: bool,
}

/// 登録の結果。以後の要求はこの世代と照合する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub execution_id: String,
    pub execution_generation: u64,
    pub service_boot: u64,
}

/// 停止要求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotStopRequest {
    pub request_id: String,
    pub stop_generation: u64,
    pub execution_id: String,
    pub execution_generation: u64,
    pub service_boot: u64,
    pub scope_digest: String,
    pub op: StopOp,
}

/// 結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopResult {
    InterruptAcknowledged,
    ExitedAndReaped,
    WriteRevoked,
    Unknown,
}

/// 停止の証拠。作れるのは監督者の完了チャネルを経由した [`StopPort`] だけ。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BotStopEvidence {
    pub request_id: String,
    pub stop_generation: u64,
    pub execution_id: String,
    pub execution_generation: u64,
    pub service_boot: u64,
    pub scope_digest: String,
    pub op: StopOp,
    pub result: StopResult,
    /// 実終了の証明にあたるプロセスグループの ID（`ExitedAndReaped` のとき）。
    pub process_group: Option<u32>,
    /// 子孫を含む終了を、監督者が確かめた結果。
    pub children_checked: bool,
    /// 子孫の終了を確かめた単位。`ExecutionUnit`（か未起動）でなければ、実行単位の証拠にならない。
    pub supervision: Supervision,
    /// 残存能力・未確認の理由。
    pub unknown_reason: Option<String>,
}

impl BotStopEvidence {
    /// 書き込み能力がないと確認できた証拠か。実終了で、プロセスグループの ID と子孫を含む終了の確認結果が
    /// そろっているものだけ。`InterruptAcknowledged`・`WriteRevoked`・`Unknown` は含めない。
    pub fn proves_no_write(&self) -> bool {
        self.exit_observed() && self.supervision != Supervision::ProcessWide
    }

    /// 実終了とグループの消滅を観測したか（監督の単位は問わない）。これだけでは書込み可能な引き渡しを
    /// 許さない（[`Self::proves_no_write`] を使う）。診断と、未対応の配備の説明に使う。
    pub fn exit_observed(&self) -> bool {
        self.result == StopResult::ExitedAndReaped
            && self.process_group.is_some()
            && self.children_checked
    }

    /// 終了は観測したが、実行単位の監督能力がなく証拠にできない場合。
    pub fn supervision_unverified(&self) -> bool {
        self.exit_observed() && self.supervision == Supervision::ProcessWide
    }
}

/// 子を起こす前に取った席。[`Reservation::activate`] で監督者を登録するか、[`Reservation::cancel`]（または
/// drop）で取り下げる。
pub struct Reservation {
    port: StopPort,
    execution_id: String,
    generation: u64,
    done: bool,
}

impl Reservation {
    pub fn execution_generation(&self) -> u64 {
        self.generation
    }

    /// 監督者を登録して、席を登録に変える。フェンスが閉じていれば断る（子は呼び出し側が回収する）。
    pub fn activate(mut self, registration: Registration) -> Result<Registered, StopError> {
        self.done = true;
        self.port
            .activate(&self.execution_id, self.generation, registration)
    }

    /// 起動をやめて席を返す。
    pub fn cancel(mut self) {
        self.done = true;
        self.port.cancel(&self.execution_id, self.generation);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.done {
            self.port.cancel(&self.execution_id, self.generation);
        }
    }
}

/// 1つの実行（世代）が、子孫も含めて消えたことの証明。[`StopPort::reclaimed`] だけが作る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reclaimed {
    execution: Registered,
    proof: ExitProof,
}

impl Reclaimed {
    /// どの実行（ID・実行の世代・サービスの起動の世代）の証明か。
    pub(crate) fn execution(&self) -> &Registered {
        &self.execution
    }
}

/// 停止要求の失敗。いずれも安全の証拠にならない（Pausing を維持する）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopError {
    /// 登録がない・世代が違う（未登録）。
    NotRegistered(String),
    /// 期限内に証拠が届かない。
    Timeout,
    /// 届いた証拠の相関・世代・digest が要求と一致しない。
    Mismatch(String),
    /// ポートが閉じている（登録を受けない）。
    Closed,
    /// 停止のフェンスが閉じている（新しい実行の登録・開始を受けない）。
    Fenced,
}

struct Entry {
    registration: Registration,
    generation: u64,
    /// 別の端末の実行で、接続先で終わったことを所有者が確かめた。停止の証拠ではないので、照会の答えは変えない。
    owner_confirmed: bool,
}

/// 別の端末で動かした実行の1つの世代。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutsideGeneration {
    pub execution_generation: u64,
    /// 手元の ssh が終わって回収した。
    pub ssh_ended: bool,
    pub owner_confirmed: bool,
}

/// 別の端末で動かす実行について残すこと。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutsideNote {
    /// これから起こすか、動いているものが bot の仕事を受けた。
    Runs { bot: bool },
    /// 起こさなかったと確定した。
    NeverLaunched,
}

/// 実終了を確かめて登録を外した実行。同じ世代への後の確認には、この証明で答える。
struct Retired {
    generation: u64,
    role: Option<String>,
    started_by: StartedBy,
    bot_work: bool,
    scope_digest: String,
    proof: ExitProof,
    supervision: Supervision,
}

/// 停止のフェンス（#773・#1455）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fence {
    /// bot が動いている。どの起動も通す。
    Open,
    /// bot の停止中（止めている途中と、再開の途中を含む）。利用者が Deck の画面から始める起動だけを通す。
    Paused,
    /// 停止の状態をまだ復元していない。どの起動も通さない。
    Unknown,
}

impl Fence {
    /// 起動を断るか。フェンスを見る所は、どこもこの式で決める。`pass` は、利用者が Deck の画面から始める起動か
    /// （[`crate::LaunchSpec::passes_pause`]）。
    pub fn refuses(self, pass: bool) -> bool {
        match self {
            Self::Open => false,
            Self::Paused => !pass,
            Self::Unknown => true,
        }
    }
}

/// 監督者の登録を待っている予約。
struct Pending {
    generation: u64,
    started_by: StartedBy,
    bot_work: bool,
    /// 停止中も通す起動。登録するときに、もう一度フェンスを見る。
    pass: bool,
    scope_digest: String,
}

/// 子を一度も起こさなかった実行の証明。プロセスグループは存在しない（0）。
pub(crate) const NEVER_LAUNCHED: ExitProof = ExitProof {
    process_group: 0,
    descendants_gone: true,
    never_launched: true,
};

struct Registry {
    entries: HashMap<String, Entry>,
    retired: HashMap<String, Retired>,
    /// 登録になる前に終わった予約（取り下げた、登録を断った）。子を起こしていないことが確かなので、予約中に
    /// 走った停止の確認が、あとからこの世代で解消できる。同じ実行IDの前の世代の記録とは別に持つ。
    never_launched: HashMap<String, Retired>,
    /// 同じ実行IDが再登録されたとき、旧世代の「終了は観測したが実行単位の監督能力が未確認」の記録を
    /// 退避する場所。新世代の登録・起動前失敗・終了では消さない（旧世代の停止は未証明のまま）。
    superseded: Vec<(String, Retired)>,
    /// 同じ実行IDが再登録されたとき、旧世代の**まだ終わりを証明していない登録**（監督者ごと）を退避する場所。
    /// 自然に終わっただけで `retire` されていない世代は、ここで監督者を持ち続け、停止の照会に答える。
    /// 世代の一致する `retire` で初めて外れる（時間や件数では消さない）。
    displaced: Vec<Entry>,
    /// 実行IDごとに次の世代。登録を消しても使い回さない。
    next_generation: HashMap<String, u64>,
    closed: bool,
    /// 停止のフェンス。閉じている間は、利用者が画面から始める起動のほかは、予約も登録も受けない。
    fence: Fence,
    /// 予約済みで、監督者の登録がまだ済んでいない実行（実行ID → 世代）。予約が解決するまで、その実行の
    /// 書き込み能力は未確認として扱う。
    pending: HashMap<String, Pending>,
}

impl Registry {
    /// `execution_id` の、終わりを証明していない登録（旧世代の置き場にあるものを含む）。
    fn live_of<'a>(&'a self, execution_id: &'a str) -> impl Iterator<Item = &'a Entry> {
        self.entries
            .get(execution_id)
            .into_iter()
            .chain(self.displaced.iter())
            .filter(move |e| e.registration.execution_id == execution_id)
    }

    /// 登録表が閉じておらず、フェンスが断らないか（`pass` は [`Fence::refuses`]）。
    fn check_open(&self, pass: bool) -> Result<(), StopError> {
        if self.closed {
            Err(StopError::Closed)
        } else if self.fence.refuses(pass) {
            Err(StopError::Fenced)
        } else {
            Ok(())
        }
    }

    /// `generation` の予約を外す。その世代の予約がなければ `None`。
    fn take_pending(&mut self, execution_id: &str, generation: u64) -> Option<Pending> {
        if self.pending.get(execution_id)?.generation != generation {
            return None;
        }
        self.pending.remove(execution_id)
    }

    /// 予約を、子を起こさずに終わったものとして記録する。
    fn note_never_launched(&mut self, execution_id: &str, pending: Pending) {
        self.never_launched.insert(
            execution_id.to_string(),
            Retired {
                generation: pending.generation,
                role: None,
                started_by: pending.started_by,
                bot_work: pending.bot_work,
                scope_digest: pending.scope_digest,
                proof: NEVER_LAUNCHED,
                supervision: Supervision::NeverStarted,
            },
        );
    }

    /// 同じ実行IDの新しい登録の前に、旧世代の記録を外す。監督能力が未確認の記録と、終わりを証明していない
    /// 生存登録（監督者ごと）は消さずに退避する。
    fn supersede(&mut self, execution_id: &str) {
        self.never_launched.remove(execution_id);
        if let Some(old) = self.entries.remove(execution_id) {
            self.displaced.push(old);
        }
        if let Some(old) = self.retired.remove(execution_id)
            && old.supervision == Supervision::ProcessWide
        {
            self.superseded.push((execution_id.to_string(), old));
        }
    }
}

/// 最初の予約の前に1度だけ行う保存。
#[derive(Default)]
struct FirstRun {
    record: Option<Arc<FirstRunRecord>>,
    recorded: bool,
}

type FirstRunRecord = dyn Fn() -> Result<(), String> + Send + Sync;

/// 別の端末で動かす実行（実行 ID と世代）のことを残す処理。
type OutsideRecord = dyn Fn(&str, u64, OutsideNote) -> Result<(), String> + Send + Sync;

/// 停止ポート。複製しても同じ登録表を指す。
#[derive(Clone)]
pub struct StopPort {
    service_boot: Arc<std::sync::atomic::AtomicU64>,
    first: Arc<Mutex<FirstRun>>,
    outside: Arc<Mutex<Option<Arc<OutsideRecord>>>>,
    registry: Arc<Mutex<Registry>>,
}

impl StopPort {
    /// `service_boot` は Service の起動世代（実行の受付記録と同じ値を使う）。
    pub fn new(service_boot: u64) -> Self {
        Self {
            service_boot: Arc::new(std::sync::atomic::AtomicU64::new(service_boot)),
            first: Arc::default(),
            outside: Arc::default(),
            registry: Arc::new(Mutex::new(Registry {
                entries: HashMap::new(),
                retired: HashMap::new(),
                never_launched: HashMap::new(),
                superseded: Vec::new(),
                displaced: Vec::new(),
                next_generation: HashMap::new(),
                closed: false,
                fence: Fence::Open,
                pending: HashMap::new(),
            })),
        }
    }

    pub fn service_boot(&self) -> u64 {
        self.service_boot.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Service が起動世代を決めたあとに合わせる（ポートは Service より先に作るため）。
    pub fn set_service_boot(&self, boot: u64) {
        self.service_boot
            .store(boot, std::sync::atomic::Ordering::SeqCst);
    }

    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 最初の予約（手動の実行も含む）の前に、この起動で実行を起こすことを残す処理を渡す。登録表のロックの外で
    /// 呼ぶ。失敗すれば、どの予約も通さない（次の予約でやり直す）。
    pub fn set_first_run_record(
        &self,
        record: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) {
        *self.first.lock().unwrap_or_else(|e| e.into_inner()) = FirstRun {
            record: Some(Arc::new(record)),
            recorded: false,
        };
    }

    /// 同時に来た予約は、保存が終わるまでここで待つ。
    fn record_first_run(&self) -> Result<(), StopError> {
        let mut first = self.first.lock().unwrap_or_else(|e| e.into_inner());
        if first.recorded {
            return Ok(());
        }
        if let Some(record) = &first.record {
            record().map_err(|reason| {
                StopError::NotRegistered(format!("実行を起こすことを記録できない（{reason}）"))
            })?;
            first.recorded = true;
        }
        Ok(())
    }

    /// 別の端末で動かす実行を残す処理を渡す。手元の ssh の終わりは接続先の終わりを示さないので、起動し直したあとも
    /// 未確認として扱えるように、起こす前と、bot の仕事を受けたときと、起こさなかったと確定したときに呼ぶ。登録表の
    /// ロックの外で呼ぶ。
    pub fn set_outside_record(
        &self,
        record: impl Fn(&str, u64, OutsideNote) -> Result<(), String> + Send + Sync + 'static,
    ) {
        *self.outside.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(record));
    }

    pub fn record_outside(
        &self,
        execution_id: &str,
        generation: u64,
        note: OutsideNote,
    ) -> Result<(), StopError> {
        let record = self
            .outside
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        record
            .map_or(Ok(()), |record| record(execution_id, generation, note))
            .map_err(|reason| {
                StopError::NotRegistered(format!("別の端末で動かすことを記録できない（{reason}）"))
            })
    }

    /// `execution_id` の、終わりを証明していない世代のうち、別の端末で動かしたもの。
    pub fn outside_generations(&self, execution_id: &str) -> Vec<OutsideGeneration> {
        let entries: Vec<_> = self
            .lock()
            .live_of(execution_id)
            .map(|e| {
                let supervisor = Arc::clone(&e.registration.supervisor);
                (e.generation, e.owner_confirmed, supervisor)
            })
            .collect();
        // 監督者は、登録表のロックの外で見る。
        entries
            .into_iter()
            .filter_map(|(execution_generation, owner_confirmed, supervisor)| {
                Some(OutsideGeneration {
                    execution_generation,
                    ssh_ended: supervisor.outside()?,
                    owner_confirmed,
                })
            })
            .collect()
    }

    /// 接続先で終わったことを所有者が確かめた世代に印を付ける。付けるのは、別の端末の実行で、手元の ssh が終わった
    /// 世代だけ。あとから起こした世代には及ばない。
    pub fn confirm_outside(&self, execution_id: &str, generations: &[u64]) {
        let ended: Vec<u64> = self
            .outside_generations(execution_id)
            .into_iter()
            .filter(|g| g.ssh_ended && generations.contains(&g.execution_generation))
            .map(|g| g.execution_generation)
            .collect();
        let mut registry = self.lock();
        let Registry {
            entries, displaced, ..
        } = &mut *registry;
        for entry in entries
            .get_mut(execution_id)
            .into_iter()
            .chain(displaced.iter_mut())
        {
            if entry.registration.execution_id == execution_id && ended.contains(&entry.generation)
            {
                entry.owner_confirmed = true;
            }
        }
    }

    /// 終わりを証明していない `execution_id` の全部の世代で、直接の子の終わりから `after` たっても残っているものに
    /// 終了を送る（[`Supervisor::end_leftovers`]）。登録表のロックは、監督者を引く間だけ持つ。
    pub fn end_leftovers(&self, execution_id: &str, after: Duration) -> bool {
        let supervisors: Vec<_> = {
            let registry = self.lock();
            registry
                .live_of(execution_id)
                .map(|e| Arc::clone(&e.registration.supervisor))
                .collect()
        };
        let mut sent = false;
        for supervisor in supervisors {
            sent |= supervisor.end_leftovers(after);
        }
        sent
    }

    fn check_open(&self, pass: bool) -> Result<(), StopError> {
        self.lock().check_open(pass)
    }

    /// 登録を受けなくする（登録できない実行は起動を拒否する側の試験・停止用）。
    pub fn close(&self) {
        self.lock().closed = true;
    }

    /// 停止のフェンスを合わせる。Service が制御状態を保存・復元するたびに呼ぶ。
    pub fn set_fence(&self, fence: Fence) {
        self.lock().fence = fence;
    }

    /// フェンスが断らない間だけ `action` を行う（`pass` は [`Fence::refuses`]）。確認と `action` は登録表のロックの下で行うので、
    /// フェンスの更新（`set_fence`）とは直列になる。確認のあと `action` の前にフェンスが閉じることはない。
    /// 開始の許可（子の解放）はこれで出す。`action` の中でこのポートを呼ばないこと（ロックを持っている）。
    pub fn with_open_fence<R>(
        &self,
        pass: bool,
        action: impl FnOnce() -> R,
    ) -> Result<R, StopError> {
        let registry = self.lock();
        if registry.fence.refuses(pass) {
            return Err(StopError::Fenced);
        }
        let out = action();
        drop(registry);
        Ok(out)
    }

    /// 今のフェンス。
    pub fn fence(&self) -> Fence {
        self.lock().fence
    }

    /// 予約中で、監督者がまだ登録されていない実行のID。
    pub fn pending(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.lock().pending.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// 子プロセスを起こす**前**に、実行の席を予約する。ポートが閉じている・フェンスが閉じているときは断る
    /// （この場合は子を起こさない）。予約は、[`Reservation::activate`] で監督者を登録して初めて登録になり、
    /// 解決するまで未確認として表に残る。開始許可は、登録後にだけ出す。
    pub fn reserve(
        &self,
        execution_id: &str,
        scope_digest: &str,
        started_by: StartedBy,
    ) -> Result<Reservation, StopError> {
        self.reserve_for(execution_id, scope_digest, started_by, false, false)
    }

    /// [`Self::reserve`] に、bot の仕事を受けた実行として起こすかと、停止中も通すか（[`Fence::refuses`]）を添える。
    pub fn reserve_for(
        &self,
        execution_id: &str,
        scope_digest: &str,
        started_by: StartedBy,
        bot_work: bool,
        pass: bool,
    ) -> Result<Reservation, StopError> {
        if execution_id.is_empty() || scope_digest.is_empty() {
            return Err(StopError::NotRegistered(
                "実行IDまたは区画 digest が空".into(),
            ));
        }
        self.check_open(pass)?;
        self.record_first_run()?;
        let mut registry = self.lock();
        registry.check_open(pass)?;
        let next = registry
            .next_generation
            .entry(execution_id.to_string())
            .or_insert(1);
        let generation = *next;
        *next += 1;
        registry.pending.insert(
            execution_id.to_string(),
            Pending {
                generation,
                started_by,
                bot_work,
                pass,
                scope_digest: scope_digest.to_string(),
            },
        );
        Ok(Reservation {
            port: self.clone(),
            execution_id: execution_id.to_string(),
            generation,
            done: false,
        })
    }

    /// 実行を登録する。同じ実行IDの前の登録は新しい世代で置き換える。
    pub fn register(&self, registration: Registration) -> Result<Registered, StopError> {
        if registration.execution_id.is_empty() || registration.scope_digest.is_empty() {
            return Err(StopError::NotRegistered(
                "実行IDまたは区画 digest が空".into(),
            ));
        }
        self.check_open(false)?;
        self.record_first_run()?;
        let mut registry = self.lock();
        registry.check_open(false)?;
        let next = registry
            .next_generation
            .entry(registration.execution_id.clone())
            .or_insert(1);
        let generation = *next;
        *next += 1;
        let registered = Registered {
            execution_id: registration.execution_id.clone(),
            execution_generation: generation,
            service_boot: self.service_boot(),
        };
        registry.supersede(&registration.execution_id);
        registry.entries.insert(
            registration.execution_id.clone(),
            Entry {
                registration,
                generation,
                owner_confirmed: false,
            },
        );
        Ok(registered)
    }

    fn activate(
        &self,
        execution_id: &str,
        generation: u64,
        registration: Registration,
    ) -> Result<Registered, StopError> {
        let mut registry = self.lock();
        let Some(pending) = registry.take_pending(execution_id, generation) else {
            return Err(StopError::NotRegistered(
                "予約が解決済みまたは別の世代".into(),
            ));
        };
        // 予約から登録の間にフェンスが閉じた：登録しない。登録は子を起こす前に行うので、まだ子はいない
        // （呼び出し側は何も起動せずに断る）。
        if let Err(error) = registry.check_open(pending.pass) {
            registry.note_never_launched(execution_id, pending);
            return Err(error);
        }
        registry.supersede(execution_id);
        let registered = Registered {
            execution_id: execution_id.to_string(),
            execution_generation: generation,
            service_boot: self.service_boot(),
        };
        registry.entries.insert(
            execution_id.to_string(),
            Entry {
                registration,
                generation,
                owner_confirmed: false,
            },
        );
        Ok(registered)
    }

    /// 生きている登録の世代に「bot の仕事を受けた」と記録する。渡せなかったときも消さない（対象に入る側に
    /// 倒す）。その世代の登録がなければ `false`。
    pub fn mark_bot_work(&self, execution_id: &str, generation: u64) -> bool {
        let mut registry = self.lock();
        let Registry {
            entries, displaced, ..
        } = &mut *registry;
        let Some(entry) = entries
            .get_mut(execution_id)
            .into_iter()
            .chain(displaced.iter_mut())
            .find(|e| e.registration.execution_id == execution_id && e.generation == generation)
        else {
            return false;
        };
        entry.registration.bot_work = true;
        true
    }

    fn cancel(&self, execution_id: &str, generation: u64) {
        let mut registry = self.lock();
        if let Some(pending) = registry.take_pending(execution_id, generation) {
            registry.note_never_launched(execution_id, pending);
        }
    }

    /// 登録を消す（試験用。実終了の証明を残さない）。世代は使い回さない。
    pub fn forget(&self, execution_id: &str) {
        self.lock().entries.remove(execution_id);
    }

    /// 実終了（プロセスグループと子孫の消滅）を確かめて登録を外す。あとで同じ世代の確認が来たら、この証明で
    /// 答える。子孫まで確かめていない証明は受けない（登録を残す）。`generation` と一致する世代だけを外す。
    /// 旧世代の終了通知が新世代の登録を外すことはなく、旧世代の置き場にある登録も世代が一致すれば外れる。
    pub fn retire(&self, execution_id: &str, generation: u64, proof: ExitProof) -> bool {
        if !proof.descendants_gone {
            return false;
        }
        let mut registry = self.lock();
        let live = registry
            .entries
            .get(execution_id)
            .is_some_and(|entry| entry.generation == generation);
        if live {
            let entry = registry
                .entries
                .remove(execution_id)
                .expect("checked above");
            let supervision = Self::supervision_of(&entry, proof);
            registry.retired.insert(
                execution_id.to_string(),
                Retired {
                    generation,
                    role: Some(entry.registration.role),
                    started_by: entry.registration.started_by,
                    bot_work: entry.registration.bot_work,
                    scope_digest: entry.registration.scope_digest,
                    proof,
                    supervision,
                },
            );
            return true;
        }
        let Some(position) = registry.displaced.iter().position(|e| {
            e.registration.execution_id == execution_id && e.generation == generation
        }) else {
            return false;
        };
        let entry = registry.displaced.remove(position);
        let supervision = Self::supervision_of(&entry, proof);
        // 旧世代の終了を証明できた。監督能力が未確認なら、その記録を残す（`supersede` と同じ扱い）。
        if supervision == Supervision::ProcessWide {
            registry.superseded.push((
                execution_id.to_string(),
                Retired {
                    generation,
                    role: Some(entry.registration.role),
                    started_by: entry.registration.started_by,
                    bot_work: entry.registration.bot_work,
                    scope_digest: entry.registration.scope_digest,
                    proof,
                    supervision,
                },
            ));
        }
        true
    }

    /// `execution` が書き込めなくなったことを、停止の確認と同じ道で確かめる。止めない。`limit` までに証拠がそろわ
    /// なければ `None`（まだ分からないだけなので、また確かめる）。この runtime の中の確認なので、bot の停止の記録には
    /// 残さない（#90 設計 v2.9l 6.1）。
    pub(crate) fn reclaimed(
        &self,
        execution: &Registered,
        scope_digest: &str,
        limit: Duration,
    ) -> Option<Reclaimed> {
        let request = BotStopRequest {
            request_id: format!("reclaim-{}", execution.execution_generation),
            stop_generation: 0,
            execution_id: execution.execution_id.clone(),
            execution_generation: execution.execution_generation,
            service_boot: execution.service_boot,
            scope_digest: scope_digest.into(),
            op: StopOp::CapabilityCheck,
        };
        let evidence = self.request(request, Instant::now() + limit).ok()?;
        let process_group = evidence
            .process_group
            .filter(|_| evidence.proves_no_write())?;
        Some(Reclaimed {
            execution: execution.clone(),
            proof: ExitProof {
                process_group,
                descendants_gone: true,
                never_launched: evidence.supervision == Supervision::NeverStarted,
            },
        })
    }

    /// 消えたと証明した実行を、登録から外す。
    pub(crate) fn retire_reclaimed(&self, gone: &Reclaimed) -> bool {
        let execution = &gone.execution;
        self.retire(
            &execution.execution_id,
            execution.execution_generation,
            gone.proof,
        )
    }

    fn supervision_of(entry: &Entry, proof: ExitProof) -> Supervision {
        if proof.never_launched {
            Supervision::NeverStarted
        } else {
            entry.registration.supervision
        }
    }

    /// 実行IDと世代で、終わりを証明していない生存登録（現行の登録と、旧世代の置き場にある登録）を引く。
    /// 外した（retired）世代は含めない。強制操作の対象探しに使う。
    pub fn live_generation(
        &self,
        execution_id: &str,
        generation: u64,
    ) -> Option<(Registered, String, String)> {
        let registry = self.lock();
        registry
            .entries
            .get(execution_id)
            .into_iter()
            .chain(registry.displaced.iter())
            .find(|e| e.registration.execution_id == execution_id && e.generation == generation)
            .map(|e| self.describe(e))
    }

    fn describe(&self, entry: &Entry) -> (Registered, String, String) {
        (
            Registered {
                execution_id: entry.registration.execution_id.clone(),
                execution_generation: entry.generation,
                service_boot: self.service_boot(),
            },
            entry.registration.role.clone(),
            entry.registration.scope_digest.clone(),
        )
    }

    /// 登録されている実行（実行ID、世代、役割、区画 digest）。外した実行は含めない。
    pub fn registered(&self) -> Vec<(Registered, String, String)> {
        let registry = self.lock();
        let mut all: Vec<_> = registry
            .entries
            .values()
            .map(|e| self.describe(e))
            .collect();
        all.sort_by(|a, b| a.0.execution_id.cmp(&b.0.execution_id));
        all
    }

    /// 停止の確認（照会）に必ず残す実行ID。実終了は観測して登録を外したが実行単位の監督能力が未確認
    /// （`ProcessWide`）の実行と、再登録で旧世代の置き場に移った実行（終わりを証明していない登録を含む）。
    /// 終了表示だけで確認対象から外さないために使う。
    pub fn unverified_executions(&self) -> Vec<String> {
        let registry = self.lock();
        let mut ids: Vec<String> = registry
            .retired
            .iter()
            .filter(|(_, r)| r.supervision == Supervision::ProcessWide)
            .map(|(id, _)| id.clone())
            .chain(registry.superseded.iter().map(|(id, _)| id.clone()))
            .chain(
                registry
                    .displaced
                    .iter()
                    .map(|e| e.registration.execution_id.clone()),
            )
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// 終わりをまだ証明していない世代を、起動元と役割つきで全部返す（登録、予約、旧世代の置き場にある登録、
    /// 終了は観測したが実行単位の監督能力が未確認の世代）。停止の確認対象の選び出しの起点に使う。登録表の
    /// ロックを1回だけ取るので、予約から登録へ移る途中の実行を取りこぼさない。
    pub fn unproven(&self) -> Vec<UnprovenExecution> {
        let registry = self.lock();
        let retired = |id: &String, r: &Retired| UnprovenExecution {
            execution_id: id.clone(),
            execution_generation: r.generation,
            role: r.role.clone(),
            started_by: r.started_by,
            bot_work: r.bot_work,
        };
        let mut all: Vec<UnprovenExecution> = registry
            .entries
            .values()
            .chain(registry.displaced.iter())
            .map(|e| UnprovenExecution {
                execution_id: e.registration.execution_id.clone(),
                execution_generation: e.generation,
                role: Some(e.registration.role.clone()),
                started_by: e.registration.started_by,
                bot_work: e.registration.bot_work,
            })
            .collect();
        all.extend(registry.pending.iter().map(|(id, p)| UnprovenExecution {
            execution_id: id.clone(),
            execution_generation: p.generation,
            role: None,
            started_by: p.started_by,
            bot_work: p.bot_work,
        }));
        all.extend(
            registry
                .retired
                .iter()
                .filter(|(_, r)| r.supervision == Supervision::ProcessWide)
                .map(|(id, r)| retired(id, r)),
        );
        all.extend(registry.superseded.iter().map(|(id, r)| retired(id, r)));
        all.sort_by(|a, b| {
            (&a.execution_id, a.execution_generation)
                .cmp(&(&b.execution_id, b.execution_generation))
        });
        all
    }

    /// 登録中・旧世代の置き場にある登録と、実終了を確かめて外した実行・起動しなかった予約（役割は `retired`）。停止の確認の
    /// 相手の逆引き用。登録表のロックを1回だけ取って全部を読む。
    pub fn known(&self) -> Vec<(Registered, String, String)> {
        let registry = self.lock();
        let mut all: Vec<_> = registry
            .entries
            .values()
            .chain(registry.displaced.iter())
            .map(|e| self.describe(e))
            .collect();
        let retired = |id: &String, r: &Retired| {
            (
                Registered {
                    execution_id: id.clone(),
                    execution_generation: r.generation,
                    service_boot: self.service_boot(),
                },
                "retired".to_string(),
                r.scope_digest.clone(),
            )
        };
        all.extend(registry.retired.iter().map(|(id, r)| retired(id, r)));
        all.extend(registry.never_launched.iter().map(|(id, r)| retired(id, r)));
        all.extend(registry.superseded.iter().map(|(id, r)| retired(id, r)));
        all.sort_by(|a, b| {
            (&a.0.execution_id, a.0.execution_generation)
                .cmp(&(&b.0.execution_id, b.0.execution_generation))
        });
        all
    }

    /// 停止要求を出し、`deadline`（要求受付の時刻 + [`STOP_DEADLINE`]）までに届く証拠を待つ。
    ///
    /// runtime の Mutex は取らない。登録表のロックは監督者を引くあいだだけ持つ。監督者の操作は別のスレッドで
    /// 行い、結果は内部の完了チャネルで受ける。
    pub fn request(
        &self,
        request: BotStopRequest,
        deadline: Instant,
    ) -> Result<BotStopEvidence, StopError> {
        let (supervisor, supervision) = {
            let registry = self.lock();
            let old_generation = registry.superseded.iter().find(|(id, r)| {
                *id == request.execution_id && r.generation == request.execution_generation
            });
            let never_launched = registry
                .never_launched
                .get(&request.execution_id)
                .filter(|r| r.generation == request.execution_generation);
            let current_retired = registry
                .retired
                .get(&request.execution_id)
                .filter(|_| !registry.entries.contains_key(&request.execution_id));
            let displaced = registry.displaced.iter().find(|e| {
                e.registration.execution_id == request.execution_id
                    && e.generation == request.execution_generation
            });
            // 旧世代の置き場に生存登録が残っていれば、その監督者で答える（外した現行世代の記録より先に引く）。
            let stored = if displaced.is_some() {
                None
            } else {
                old_generation
                    .map(|(_, r)| r)
                    .or(never_launched)
                    .or(current_retired)
            };
            if let Some(retired) = stored {
                if retired.generation != request.execution_generation
                    || self.service_boot() != request.service_boot
                    || retired.scope_digest != request.scope_digest
                {
                    return Err(StopError::Mismatch(
                        "実行世代・起動世代・区画 digest が登録と違う".into(),
                    ));
                }
                if request.op == StopOp::Interrupt {
                    return Err(StopError::NotRegistered(request.execution_id.clone()));
                }
                // 総期限は例外なしの受理条件。保存済みの証拠も、期限を過ぎていれば返さない。
                if Instant::now() >= deadline {
                    return Err(StopError::Timeout);
                }
                return Ok(BotStopEvidence {
                    request_id: request.request_id,
                    stop_generation: request.stop_generation,
                    execution_id: request.execution_id,
                    execution_generation: request.execution_generation,
                    service_boot: request.service_boot,
                    scope_digest: request.scope_digest,
                    op: request.op,
                    result: StopResult::ExitedAndReaped,
                    process_group: Some(retired.proof.process_group),
                    children_checked: retired.proof.descendants_gone,
                    supervision: retired.supervision,
                    unknown_reason: None,
                });
            }
            let entry = displaced
                .or_else(|| registry.entries.get(&request.execution_id))
                .ok_or_else(|| StopError::NotRegistered(request.execution_id.clone()))?;
            if entry.generation != request.execution_generation
                || self.service_boot() != request.service_boot
                || entry.registration.scope_digest != request.scope_digest
            {
                return Err(StopError::Mismatch(
                    "実行世代・起動世代・区画 digest が登録と違う".into(),
                ));
            }
            (
                Arc::clone(&entry.registration.supervisor),
                entry.registration.supervision,
            )
        };
        if Instant::now() >= deadline {
            return Err(StopError::Timeout);
        }
        let (sender, completion) = mpsc::channel::<BotStopEvidence>();
        let sent = request.clone();
        thread::spawn(move || {
            let (result, proof, reason) = run(&*supervisor, sent.op);
            let evidence = BotStopEvidence {
                request_id: sent.request_id,
                stop_generation: sent.stop_generation,
                execution_id: sent.execution_id,
                execution_generation: sent.execution_generation,
                service_boot: sent.service_boot,
                scope_digest: sent.scope_digest,
                op: sent.op,
                result,
                process_group: proof.map(|p| p.process_group),
                children_checked: proof.is_some_and(|p| p.descendants_gone),
                supervision: match proof {
                    Some(p) if p.never_launched => Supervision::NeverStarted,
                    _ => supervision,
                },
                unknown_reason: reason,
            };
            // 受け手が期限で去っていれば送れないが、それでよい。
            let _ = sender.send(evidence);
        });
        // 残り時間は待つ直前に計算する（スレッドの起動までの時間も総期限に入れる）。
        let remaining = deadline.saturating_duration_since(Instant::now());
        let evidence = match completion.recv_timeout(remaining) {
            Ok(evidence) => evidence,
            Err(RecvTimeoutError::Timeout) => return Err(StopError::Timeout),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(StopError::Mismatch("完了チャネルが証拠なしで閉じた".into()));
            }
        };
        // 結果を受け取った時点で期限を過ぎていれば、証拠として受理しない。
        if Instant::now() >= deadline {
            return Err(StopError::Timeout);
        }
        if evidence.request_id != request.request_id
            || evidence.stop_generation != request.stop_generation
            || evidence.execution_id != request.execution_id
            || evidence.execution_generation != request.execution_generation
            || evidence.service_boot != request.service_boot
            || evidence.scope_digest != request.scope_digest
        {
            return Err(StopError::Mismatch("証拠の相関が要求と一致しない".into()));
        }
        Ok(evidence)
    }
}

type Outcome = (StopResult, Option<ExitProof>, Option<String>);

fn run(supervisor: &dyn Supervisor, op: StopOp) -> Outcome {
    match op {
        StopOp::Interrupt => match supervisor.interrupt() {
            Ok(()) => (
                StopResult::InterruptAcknowledged,
                None,
                Some("中断の受付だけで、書き込み能力の失効は未確認".into()),
            ),
            Err(error) => (StopResult::Unknown, None, Some(error)),
        },
        StopOp::Terminate => {
            if let Err(error) = supervisor.terminate_and_reap() {
                return (StopResult::Unknown, None, Some(error));
            }
            observed(supervisor.observe())
        }
        StopOp::CapabilityCheck => observed(supervisor.observe()),
    }
}

fn observed(observation: Observation) -> Outcome {
    match observation {
        Observation::ExitedAndReaped(proof) if proof.descendants_gone => {
            (StopResult::ExitedAndReaped, Some(proof), None)
        }
        Observation::ExitedAndReaped(proof) => (
            StopResult::Unknown,
            Some(proof),
            Some("直接の子は回収したが、子孫を含むグループの終了を確かめていない".into()),
        ),
        Observation::WriteRevoked => (StopResult::WriteRevoked, None, None),
        Observation::Alive => (
            StopResult::Unknown,
            None,
            Some("プロセスが生きていて（または子孫の終了を確かめられず）、書き込み能力の失効を証明できない".into()),
        ),
    }
}

/// 区画の digest（作業フォルダなど、実行が書き込める場所の識別から作る）。
pub fn scope_digest(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    hasher
        .finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 試験用の監督者が返す、子孫まで確かめた実終了の証明。
pub const FAKE_PROOF: ExitProof = ExitProof {
    process_group: 4242,
    descendants_gone: true,
    never_launched: false,
};

/// 試験用の監督者。実プロセスなしで、観測の結果と待ち時間を決められる。
pub struct FakeSupervisor {
    state: Mutex<FakeState>,
}

struct FakeState {
    observation: Observation,
    /// `terminate_and_reap` のあとに `observe` が返す状態。
    after_terminate: Observation,
    delay: Duration,
    interrupts: u32,
    terminations: u32,
}

impl FakeSupervisor {
    pub fn alive() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeState {
                observation: Observation::Alive,
                after_terminate: Observation::ExitedAndReaped(FAKE_PROOF),
                delay: Duration::ZERO,
                interrupts: 0,
                terminations: 0,
            }),
        })
    }

    pub fn exited() -> Arc<Self> {
        let fake = Self::alive();
        fake.set_observation(Observation::ExitedAndReaped(FAKE_PROOF));
        fake
    }

    pub fn set_observation(&self, observation: Observation) {
        self.state.lock().unwrap().observation = observation;
    }

    /// `terminate_and_reap` を呼んでも `observe` が変わらない（回収できない）ようにする。
    pub fn set_after_terminate(&self, observation: Observation) {
        self.state.lock().unwrap().after_terminate = observation;
    }

    /// 監督者の操作に時間がかかるようにする（期限の試験）。
    pub fn set_delay(&self, delay: Duration) {
        self.state.lock().unwrap().delay = delay;
    }

    pub fn interrupts(&self) -> u32 {
        self.state.lock().unwrap().interrupts
    }

    pub fn terminations(&self) -> u32 {
        self.state.lock().unwrap().terminations
    }

    fn pause(&self) {
        let delay = self.state.lock().unwrap().delay;
        if !delay.is_zero() {
            thread::sleep(delay);
        }
    }
}

impl Supervisor for FakeSupervisor {
    fn interrupt(&self) -> Result<(), String> {
        self.pause();
        self.state.lock().unwrap().interrupts += 1;
        Ok(())
    }

    fn terminate_and_reap(&self) -> Result<(), String> {
        self.pause();
        let mut state = self.state.lock().unwrap();
        state.terminations += 1;
        state.observation = state.after_terminate;
        Ok(())
    }

    fn observe(&self) -> Observation {
        self.pause();
        self.state.lock().unwrap().observation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registration(id: &str, supervisor: Arc<dyn Supervisor>) -> Registration {
        Registration {
            execution_id: id.into(),
            role: "work".into(),
            started_by: StartedBy::Bot,
            bot_work: false,
            scope_digest: scope_digest(&["/work", id]),
            supervision: Supervision::ExecutionUnit,
            supervisor,
        }
    }

    /// 実行ごとの監督の単位を持たない配備の登録。
    fn process_wide(id: &str, supervisor: Arc<dyn Supervisor>) -> Registration {
        Registration {
            supervision: Supervision::ProcessWide,
            ..registration(id, supervisor)
        }
    }

    fn request(registered: &Registered, digest: &str, op: StopOp) -> BotStopRequest {
        BotStopRequest {
            request_id: "req-1".into(),
            stop_generation: 3,
            execution_id: registered.execution_id.clone(),
            execution_generation: registered.execution_generation,
            service_boot: registered.service_boot,
            scope_digest: digest.into(),
            op,
        }
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    #[test]
    fn registration_gets_a_generation_and_the_boot() {
        let port = StopPort::new(7);
        let a = port
            .register(registration("s1", FakeSupervisor::alive()))
            .unwrap();
        assert_eq!((a.execution_generation, a.service_boot), (1, 7));
        let b = port
            .register(registration("s1", FakeSupervisor::alive()))
            .unwrap();
        assert_eq!(b.execution_generation, 2);
        port.forget("s1");
        // 消しても世代は使い回さない。
        let c = port
            .register(registration("s1", FakeSupervisor::alive()))
            .unwrap();
        assert_eq!(c.execution_generation, 3);
        assert_eq!(port.registered().len(), 1);
    }

    #[test]
    fn closed_port_or_empty_registration_is_refused() {
        let port = StopPort::new(1);
        port.close();
        assert_eq!(
            port.register(registration("s1", FakeSupervisor::alive())),
            Err(StopError::Closed)
        );
        let open = StopPort::new(1);
        let mut empty = registration("", FakeSupervisor::alive());
        assert!(matches!(
            open.register(empty.clone()),
            Err(StopError::NotRegistered(_))
        ));
        empty.execution_id = "s".into();
        empty.scope_digest.clear();
        assert!(matches!(
            open.register(empty),
            Err(StopError::NotRegistered(_))
        ));
    }

    #[test]
    fn terminate_with_reap_is_the_only_proof_of_exit() {
        let port = StopPort::new(1);
        let fake = FakeSupervisor::alive();
        let reg = port.register(registration("s1", fake.clone())).unwrap();
        let digest = scope_digest(&["/work", "s1"]);

        // 中断の受付だけでは安全の証拠にならない。
        let ack = port
            .request(request(&reg, &digest, StopOp::Interrupt), soon())
            .unwrap();
        assert_eq!(ack.result, StopResult::InterruptAcknowledged);
        assert!(!ack.proves_no_write());

        // 生きたままの能力確認は未確認。
        let alive = port
            .request(request(&reg, &digest, StopOp::CapabilityCheck), soon())
            .unwrap();
        assert_eq!(alive.result, StopResult::Unknown);
        assert!(!alive.proves_no_write());

        // 実終了と回収の観測で初めて証拠になる。
        let done = port
            .request(request(&reg, &digest, StopOp::Terminate), soon())
            .unwrap();
        assert_eq!(done.result, StopResult::ExitedAndReaped);
        assert!(done.proves_no_write());
        assert_eq!((fake.interrupts(), fake.terminations()), (1, 1));
    }

    /// 直接の子を回収しただけ（子孫の消滅を確かめていない）では、証拠にならない。
    #[test]
    fn a_reaped_child_without_the_descendant_check_is_not_proof() {
        let port = StopPort::new(1);
        let fake = FakeSupervisor::alive();
        let weak = Observation::ExitedAndReaped(ExitProof {
            process_group: 7,
            descendants_gone: false,
            never_launched: false,
        });
        fake.set_after_terminate(weak);
        let reg = port.register(registration("s1", fake)).unwrap();
        let digest = scope_digest(&["/work", "s1"]);
        let evidence = port
            .request(request(&reg, &digest, StopOp::Terminate), soon())
            .unwrap();
        assert_eq!(evidence.result, StopResult::Unknown);
        assert!(!evidence.proves_no_write());
        // 証明を持たない書込み失効も、単独では証拠にならない。
        let revoked = FakeSupervisor::exited();
        revoked.set_observation(Observation::WriteRevoked);
        let reg = port.register(registration("s2", revoked)).unwrap();
        let digest = scope_digest(&["/work", "s2"]);
        let evidence = port
            .request(request(&reg, &digest, StopOp::CapabilityCheck), soon())
            .unwrap();
        assert_eq!(evidence.result, StopResult::WriteRevoked);
        assert!(!evidence.proves_no_write());
        // 子孫を確かめていない証明では、登録を外さない。
        assert!(!port.retire(
            "s1",
            1,
            ExitProof {
                process_group: 7,
                descendants_gone: false,
                never_launched: false
            }
        ));
        assert_eq!(port.registered().len(), 2);
    }

    /// 実行単位の監督能力がない配備（プロセス全体の子孫走査しかない）では、実終了と子孫の消滅を観測しても、
    /// 書込み可能な引き渡しの証拠にしない。
    #[test]
    fn exit_without_execution_unit_supervision_is_not_proof() {
        let port = StopPort::new(1);
        let fake = FakeSupervisor::exited();
        let reg = port.register(process_wide("s1", fake)).unwrap();
        let digest = scope_digest(&["/work", "s1"]);
        let check = port
            .request(request(&reg, &digest, StopOp::CapabilityCheck), soon())
            .unwrap();
        assert!(check.exit_observed());
        assert!(check.supervision_unverified());
        assert!(!check.proves_no_write(), "{check:?}");
        // 実終了を確かめて登録を外したあとの照会も同じ（証明が残っても、監督の単位は引き継ぐ）。
        assert!(port.retire("s1", reg.execution_generation, FAKE_PROOF));
        let later = port
            .request(request(&reg, &digest, StopOp::CapabilityCheck), soon())
            .unwrap();
        assert!(later.supervision_unverified());
        assert!(!later.proves_no_write(), "{later:?}");
    }

    /// 消えたことの証明は、実行単位で確かめられ、世代も起動も同じ実行にだけ出る。
    #[test]
    fn a_reclaim_is_proven_only_for_the_same_execution_and_unit() {
        let port = StopPort::new(1);
        let (digest, limit) = (scope_digest(&["/work", "s1"]), Duration::from_millis(100));
        let fake = FakeSupervisor::alive();
        let reg = port.register(registration("s1", fake.clone())).unwrap();
        assert_eq!(port.reclaimed(&reg, &digest, limit), None, "動いている");
        fake.set_observation(Observation::ExitedAndReaped(FAKE_PROOF));
        let mut other = [reg.clone(), reg.clone()];
        other[0].execution_generation += 1;
        other[1].service_boot += 1;
        for other in &other {
            assert_eq!(port.reclaimed(other, &digest, limit), None);
        }
        fake.set_delay(limit * 3);
        assert_eq!(port.reclaimed(&reg, &digest, limit), None, "期限切れ");
        fake.set_delay(Duration::ZERO);
        let proof = port.reclaimed(&reg, &digest, limit).unwrap();
        assert_eq!(proof.execution(), &reg);
        assert!(port.retire_reclaimed(&proof) && port.registered().is_empty());
        assert_eq!(
            port.reclaimed(&reg, &digest, limit),
            Some(proof),
            "外した後"
        );

        let wide = process_wide("s2", FakeSupervisor::exited());
        let reg = port.register(wide).unwrap();
        let digest = scope_digest(&["/work", "s2"]);
        assert_eq!(port.reclaimed(&reg, &digest, limit), None);
    }

    /// 子を一度も起こさなかった実行は、監督の能力に関わらず証拠になる（確かめる子孫がいない）。
    #[test]
    fn never_launched_is_proof_even_without_supervision() {
        let port = StopPort::new(1);
        let fake = FakeSupervisor::alive();
        let reg = port.register(process_wide("s1", fake)).unwrap();
        let digest = scope_digest(&["/work", "s1"]);
        let never = ExitProof {
            process_group: 0,
            descendants_gone: true,
            never_launched: true,
        };
        assert!(port.retire("s1", reg.execution_generation, never));
        let later = port
            .request(request(&reg, &digest, StopOp::CapabilityCheck), soon())
            .unwrap();
        assert_eq!(later.supervision, Supervision::NeverStarted);
        assert!(later.proves_no_write(), "{later:?}");
    }

    #[test]
    fn terminate_that_cannot_reap_is_unknown() {
        let port = StopPort::new(1);
        let fake = FakeSupervisor::alive();
        fake.set_after_terminate(Observation::Alive);
        let reg = port.register(registration("s1", fake)).unwrap();
        let digest = scope_digest(&["/work", "s1"]);
        let evidence = port
            .request(request(&reg, &digest, StopOp::Terminate), soon())
            .unwrap();
        assert_eq!(evidence.result, StopResult::Unknown);
        assert!(!evidence.proves_no_write());
    }

    #[test]
    fn mismatched_generation_boot_or_digest_is_refused() {
        let port = StopPort::new(1);
        let reg = port
            .register(registration("s1", FakeSupervisor::exited()))
            .unwrap();
        let digest = scope_digest(&["/work", "s1"]);
        let mut stale = request(&reg, &digest, StopOp::CapabilityCheck);
        stale.execution_generation += 1;
        assert!(matches!(
            port.request(stale, soon()),
            Err(StopError::Mismatch(_))
        ));
        let mut boot = request(&reg, &digest, StopOp::CapabilityCheck);
        boot.service_boot = 99;
        assert!(matches!(
            port.request(boot, soon()),
            Err(StopError::Mismatch(_))
        ));
        assert!(matches!(
            port.request(request(&reg, "other", StopOp::CapabilityCheck), soon()),
            Err(StopError::Mismatch(_))
        ));
        let mut missing = request(&reg, &digest, StopOp::CapabilityCheck);
        missing.execution_id = "nope".into();
        assert!(matches!(
            port.request(missing, soon()),
            Err(StopError::NotRegistered(_))
        ));
    }

    #[test]
    fn deadline_covers_the_whole_request() {
        let port = StopPort::new(1);
        let fake = FakeSupervisor::exited();
        fake.set_delay(Duration::from_millis(400));
        let reg = port.register(registration("s1", fake)).unwrap();
        let digest = scope_digest(&["/work", "s1"]);
        let deadline = Instant::now() + Duration::from_millis(60);
        assert_eq!(
            port.request(request(&reg, &digest, StopOp::CapabilityCheck), deadline),
            Err(StopError::Timeout)
        );
        // 期限を過ぎた要求は、監督者に触れずに断る。
        let past = Instant::now() - Duration::from_secs(1);
        assert_eq!(
            port.request(request(&reg, &digest, StopOp::CapabilityCheck), past),
            Err(StopError::Timeout)
        );
    }

    /// 長い呼出しが登録表のロックを占有しない（ほかの登録・照会が進む）。
    #[test]
    fn slow_supervisor_does_not_hold_the_registry() {
        let port = StopPort::new(1);
        let slow = FakeSupervisor::exited();
        slow.set_delay(Duration::from_millis(500));
        let reg = port.register(registration("slow", slow)).unwrap();
        let digest = scope_digest(&["/work", "slow"]);
        let background = {
            let port = port.clone();
            let request = request(&reg, &digest, StopOp::CapabilityCheck);
            thread::spawn(move || port.request(request, Instant::now() + Duration::from_secs(3)))
        };
        thread::sleep(Duration::from_millis(50));
        let started = Instant::now();
        port.register(registration("other", FakeSupervisor::alive()))
            .unwrap();
        assert_eq!(port.registered().len(), 2);
        assert!(started.elapsed() < Duration::from_millis(300));
        assert!(background.join().unwrap().is_ok());
    }

    fn reserve_and_activate(
        port: &StopPort,
        id: &str,
        supervisor: Arc<dyn Supervisor>,
    ) -> Registered {
        port.reserve(id, &scope_digest(&["/work", id]), StartedBy::Bot)
            .unwrap()
            .activate(registration(id, supervisor))
            .unwrap()
    }

    fn activate_process_wide(
        port: &StopPort,
        id: &str,
        supervisor: Arc<dyn Supervisor>,
    ) -> Registered {
        port.reserve(id, &scope_digest(&["/work", id]), StartedBy::Bot)
            .unwrap()
            .activate(process_wide(id, supervisor))
            .unwrap()
    }

    const NEVER: ExitProof = ExitProof {
        process_group: 0,
        descendants_gone: true,
        never_launched: true,
    };

    /// 終わりを証明していない旧世代は、同じIDの reserve → activate でも register でも、監督者ごと残る。
    #[test]
    fn a_never_retired_generation_is_kept_with_its_supervisor_by_both_paths() {
        let port = StopPort::new(1);
        let old = FakeSupervisor::exited();
        let first = activate_process_wide(&port, "s1", old.clone());
        let second = reserve_and_activate(&port, "s1", FakeSupervisor::exited());
        assert_eq!(port.registered().len(), 1);
        assert_eq!(port.unverified_executions(), vec!["s1".to_string()]);
        let digest = scope_digest(&["/work", "s1"]);
        // 旧世代の照会は、残した監督者の observe で答える。
        let evidence = port
            .request(request(&first, &digest, StopOp::CapabilityCheck), soon())
            .unwrap();
        assert!(evidence.supervision_unverified(), "{evidence:?}");
        // register 経由の再登録でも同じ。
        let third = port
            .register(registration("s1", FakeSupervisor::exited()))
            .unwrap();
        let generations: Vec<u64> = port
            .known()
            .iter()
            .map(|(r, _, _)| r.execution_generation)
            .collect();
        assert_eq!(
            generations,
            vec![
                first.execution_generation,
                second.execution_generation,
                third.execution_generation
            ]
        );
    }

    /// retire は世代が一致するものだけを外す。旧世代の終了通知は新世代を外さず、逆も同じ。
    #[test]
    fn retire_matches_the_generation() {
        let port = StopPort::new(1);
        let old = FakeSupervisor::exited();
        let first = activate_process_wide(&port, "s1", old);
        let second = reserve_and_activate(&port, "s1", FakeSupervisor::exited());
        // 旧世代の番号で外しても、新世代の登録は残る。旧世代の記録は「外した」に変わる。
        assert!(port.retire("s1", first.execution_generation, FAKE_PROOF));
        assert_eq!(port.registered().len(), 1);
        assert_eq!(
            port.registered()[0].0.execution_generation,
            second.execution_generation
        );
        assert!(
            port.live_generation("s1", first.execution_generation)
                .is_none()
        );
        assert_eq!(port.unverified_executions(), vec!["s1".to_string()]);
        // 同じ世代はもう外れない。知らない世代も外れない。
        assert!(!port.retire("s1", first.execution_generation, FAKE_PROOF));
        assert!(!port.retire("s1", 99, FAKE_PROOF));
        assert_eq!(port.registered().len(), 1);

        // 逆：新世代の番号で外しても、旧世代の置き場の登録は残る。
        let port = StopPort::new(1);
        let old = FakeSupervisor::exited();
        let first = activate_process_wide(&port, "s1", old);
        let second = reserve_and_activate(&port, "s1", FakeSupervisor::exited());
        assert!(port.retire("s1", second.execution_generation, NEVER));
        assert!(port.registered().is_empty());
        assert!(
            port.live_generation("s1", first.execution_generation)
                .is_some()
        );
        let known: Vec<_> = port
            .known()
            .iter()
            .map(|k| k.0.execution_generation)
            .collect();
        assert_eq!(
            known,
            vec![first.execution_generation, second.execution_generation]
        );
    }

    /// 旧世代への強制操作は、旧世代の監督者にだけ届く。外した世代には送らない。
    #[test]
    fn a_force_request_for_the_prior_generation_reaches_only_its_supervisor() {
        let port = StopPort::new(1);
        let old = FakeSupervisor::alive();
        let current = FakeSupervisor::alive();
        let first = activate_process_wide(&port, "s1", old.clone());
        let second = reserve_and_activate(&port, "s1", current.clone());
        let digest = scope_digest(&["/work", "s1"]);
        let found = port
            .live_generation("s1", first.execution_generation)
            .unwrap();
        assert_eq!(found.0.execution_generation, first.execution_generation);
        let evidence = port
            .request(request(&first, &digest, StopOp::Terminate), soon())
            .unwrap();
        assert!(evidence.supervision_unverified());
        assert_eq!((old.terminations(), current.terminations()), (1, 0));
        port.request(request(&first, &digest, StopOp::Interrupt), soon())
            .unwrap();
        assert_eq!((old.interrupts(), current.interrupts()), (1, 0));
        // 外した世代は強制の対象（生存登録）ではなくなり、中断も受けない。
        assert!(port.retire("s1", second.execution_generation, NEVER));
        assert!(
            port.live_generation("s1", second.execution_generation)
                .is_none()
        );
        assert!(matches!(
            port.request(request(&second, &digest, StopOp::Interrupt), soon()),
            Err(StopError::NotRegistered(_))
        ));
        assert_eq!(current.interrupts(), 0);
    }

    /// 総期限は例外なしの受理条件。停止証明済みの世代でも、期限を過ぎていれば Timeout。新しい期限なら通る。
    #[test]
    fn an_expired_deadline_refuses_even_stored_proof() {
        let port = StopPort::new(1);
        let reg = reserve_and_activate(&port, "s1", FakeSupervisor::alive());
        assert!(port.retire("s1", reg.execution_generation, NEVER));
        let digest = scope_digest(&["/work", "s1"]);
        let past = Instant::now() - Duration::from_secs(1);
        assert_eq!(
            port.request(request(&reg, &digest, StopOp::CapabilityCheck), past),
            Err(StopError::Timeout)
        );
        let evidence = port
            .request(request(&reg, &digest, StopOp::CapabilityCheck), soon())
            .unwrap();
        assert!(evidence.proves_no_write());
    }

    /// 監督者の答えが総期限のあとに届いたら、受理しない。
    #[test]
    fn a_result_arriving_after_the_deadline_is_not_accepted() {
        let port = StopPort::new(1);
        let fake = FakeSupervisor::exited();
        fake.set_delay(Duration::from_millis(100));
        let reg = reserve_and_activate(&port, "s1", fake);
        let digest = scope_digest(&["/work", "s1"]);
        let deadline = Instant::now() + Duration::from_millis(30);
        assert_eq!(
            port.request(request(&reg, &digest, StopOp::CapabilityCheck), deadline),
            Err(StopError::Timeout)
        );
    }

    /// 取り下げた予約と、フェンスで登録を断った予約は、「起動しなかった」記録としてその世代で答える。前の世代の
    /// 登録は、そのまま残る。
    #[test]
    fn a_reservation_that_never_became_a_run_answers_as_never_launched() {
        for refuse in [false, true] {
            let port = StopPort::new(1);
            let digest = scope_digest(&["/work", "s1"]);
            let first = reserve_and_activate(&port, "s1", FakeSupervisor::alive());
            let reservation = port.reserve("s1", &digest, StartedBy::Bot).unwrap();
            let generation = reservation.execution_generation();
            if refuse {
                port.set_fence(Fence::Paused);
                assert_eq!(
                    reservation.activate(registration("s1", FakeSupervisor::alive())),
                    Err(StopError::Fenced)
                );
            } else {
                reservation.cancel();
            }
            assert!(port.pending().is_empty());
            let known: Vec<u64> = port
                .known()
                .iter()
                .map(|(r, _, _)| r.execution_generation)
                .collect();
            assert_eq!(known, [first.execution_generation, generation]);
            let never = Registered {
                execution_generation: generation,
                ..first.clone()
            };
            let evidence = port
                .request(request(&never, &digest, StopOp::CapabilityCheck), soon())
                .unwrap();
            assert_eq!(evidence.supervision, Supervision::NeverStarted);
            assert!(evidence.proves_no_write(), "{evidence:?}");
            // 前の世代は動いているまま。確認対象からも外れない。
            let old = port
                .request(request(&first, &digest, StopOp::CapabilityCheck), soon())
                .unwrap();
            assert!(!old.proves_no_write(), "{old:?}");
            let left: Vec<u64> = port
                .unproven()
                .iter()
                .map(|e| e.execution_generation)
                .collect();
            assert_eq!(left, [first.execution_generation]);
        }
    }

    /// 終わりを証明していない世代は、登録・予約・旧世代・監督能力が未確認の終了のどれでも、起動元つきで出る。
    /// 証明できた世代は出ない。
    #[test]
    fn unproven_lists_every_open_generation_with_its_origin() {
        let port = StopPort::new(1);
        let manual = |id: &str| Registration {
            started_by: StartedBy::Manual,
            ..process_wide(id, FakeSupervisor::exited())
        };
        // 同じ実行を手動で始めて、bot が続けた。
        port.register(manual("again")).unwrap();
        port.register(registration("again", FakeSupervisor::alive()))
            .unwrap();
        // 終了は観測したが、実行単位の監督能力がない。
        port.register(manual("wide")).unwrap();
        assert!(port.retire("wide", 1, FAKE_PROOF));
        // 実行単位で終わりを確かめた。
        port.register(registration("done", FakeSupervisor::exited()))
            .unwrap();
        assert!(port.retire("done", 1, FAKE_PROOF));
        let _reserved = port
            .reserve("reserved", &scope_digest(&["/work"]), StartedBy::Manual)
            .unwrap();
        let listed: Vec<(String, u64, Option<String>, StartedBy)> = port
            .unproven()
            .into_iter()
            .map(|e| (e.execution_id, e.execution_generation, e.role, e.started_by))
            .collect();
        let work = Some("work".to_string());
        assert_eq!(
            listed,
            [
                ("again".into(), 1, work.clone(), StartedBy::Manual),
                ("again".into(), 2, work.clone(), StartedBy::Bot),
                ("reserved".into(), 1, None, StartedBy::Manual),
                ("wide".into(), 1, work, StartedBy::Manual),
            ]
        );
    }

    /// 最初の予約の前に1度だけ保存する。終わるまで同時の予約は待ち、失敗ならどれも通さない。
    #[test]
    fn the_first_reservation_waits_for_its_record_and_a_failure_lets_none_through() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        let port = StopPort::new(1);
        let (calls, fail) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(true)));
        let saved = Arc::new(AtomicBool::new(false));
        {
            let (calls, fail, saved, inner) =
                (calls.clone(), fail.clone(), saved.clone(), port.clone());
            port.set_first_run_record(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                // 登録表のロックの外で呼ばれている。
                assert!(inner.registered().is_empty());
                thread::sleep(Duration::from_millis(50));
                if fail.load(Ordering::SeqCst) {
                    return Err("保存先が読み取り専用".into());
                }
                saved.store(true, Ordering::SeqCst);
                Ok(())
            });
        }
        let race = || {
            thread::scope(|scope| {
                let tries: Vec<_> = (0..4)
                    .map(|n| {
                        let (port, saved) = (&port, &saved);
                        scope.spawn(move || {
                            let id = format!("s{n}");
                            let got = port.reserve(&id, &scope_digest(&[&id]), StartedBy::Manual);
                            let ok = got.is_ok();
                            assert!(!ok || saved.load(Ordering::SeqCst), "保存の前に通った");
                            ok
                        })
                    })
                    .collect();
                tries
                    .into_iter()
                    .map(|t| t.join().unwrap())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(race(), [false; 4]);
        assert!(port.known().is_empty() && port.pending().is_empty());
        fail.store(false, Ordering::SeqCst);
        let before = calls.load(Ordering::SeqCst);
        assert_eq!(race(), [true; 4]);
        assert_eq!(calls.load(Ordering::SeqCst), before + 1);
    }
}
