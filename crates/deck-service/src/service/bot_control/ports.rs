//! 外部（GitHub・ホスト）を読む・操作する口。本番の配線がない構成では、既定の `Unwired*` が必ず失敗し、
//! 「回収未確認」「証跡なし」のまま Pausing／保留を維持する（設計書 §3.2.1「初版で証拠を採取できない構成の
//! 既定表示は『回収未確認』」）。

use deck_agent::{
    ExecCgroup, ExecMode, ExecPaths, ProcessState, ServiceProcess, TreeState, observe_process,
    observe_tree,
};

/// GitHub 上のラベルの観測。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelObservation {
    Present,
    Absent,
}

/// 派生した Actions run の観測（1つの attempt）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunObservation {
    pub run_id: u64,
    pub attempt: u32,
    /// 終端（完了・取消済み）。
    pub terminal: bool,
    /// GitHub の run 履歴が保持期限切れで、終端を確認できない。
    pub history_expired: bool,
    /// 終端でなくても、書込み能力の失効が検証済み。
    pub write_revoked: bool,
}

/// `label_retained_inert` の3証拠のうち、外部から取る①②（③は Deck の永続除外記録で、サービスが作る）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InertProof {
    /// ①対象のworkflow・定義を解決したコミット・digest・使用権限・設定版を列挙できた。
    pub workflows_enumerated: bool,
    /// ①ラベルから書込みを開始できる連携が新規の `labeled` イベントのみに依存する（存在ポーリング・再起動時の
    /// 取込み・手動再実行・別workflowの連鎖で残存ラベルが再利用されない）。
    pub labeled_event_only: bool,
    /// ②元のラベルイベントに run／attempt・受信境界が相関づけられている。
    pub events_correlated: bool,
    /// ②全経路で終端、または初回実行・再実行を含む旧操作の書込み能力が継続的に失効している。
    pub write_capability_revoked: bool,
    /// ②遅着・再配信の扱いが示されている。
    pub late_delivery_handled: bool,
}

impl InertProof {
    pub fn complete(&self) -> bool {
        self.workflows_enumerated
            && self.labeled_event_only
            && self.events_correlated
            && self.write_capability_revoked
            && self.late_delivery_handled
    }
}

/// 引き渡し台帳の照合（読取り）と、所有者の別承認に基づく回収（書込み）。
pub trait HandoffPort: Send + Sync {
    fn read_label(&self, repo: &str, pr: u32, label: &str) -> Result<LabelObservation, String>;
    fn read_runs(&self, repo: &str, head_sha: &str) -> Result<Vec<RunObservation>, String>;
    /// 既送のイベントが後から書込みを始められないこと（遅着の発行要求が残らない）。
    fn late_events_excluded(&self, repo: &str, head_sha: &str) -> Result<bool, String>;
    /// Ready 化の操作（台帳の `operation_id`）が、もう作用しないか。その操作に紐づく終端の証拠（送信済みで
    /// 結果が確定した、または送信されず今後も送られない）がそろったときだけ `true`。repo・head の現在値や、
    /// 別の経路・別の操作の結果では `true` にしない。読めない・元の操作を識別できないときは `Err` か `false`。
    fn mark_ready_operation_settled(
        &self,
        repo: &str,
        pr: u32,
        head_sha: &str,
        operation_id: &str,
    ) -> Result<bool, String>;
    fn inert_proof(&self, repo: &str, pr: u32, label: &str) -> Result<InertProof, String>;
    fn remove_label(&self, repo: &str, pr: u32, label: &str) -> Result<(), String>;
    /// 取消が、承認した attempt だけに作用すると確認できる経路か。APIにその保証がなく再実行との競合を
    /// 排除できないときは `false`（承認を消費せず、送らない）。
    fn run_cancel_is_attempt_scoped(
        &self,
        repo: &str,
        run_id: u64,
        attempt: u32,
    ) -> Result<bool, String>;
    fn cancel_run(&self, repo: &str, run_id: u64, attempt: u32) -> Result<(), String>;
    /// PR の今の状態（`mark_ready` の結果不明の照合。読取りだけ）。読めた repo・番号・head をそのまま返す
    /// （呼ぶ側が、記録した対象と一致するかを確かめる）。
    fn read_pr_readiness(&self, repo: &str, pr: u32) -> Result<PrReadiness, String>;
}

/// 読み取った PR の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrReadiness {
    pub repo: String,
    pub pr: u32,
    pub head_sha: String,
    /// まだ Draft か。
    pub draft: bool,
}

/// 配線がない既定。すべて失敗する（照合も回収もできない）。
pub struct UnwiredHandoffPort;

const UNWIRED: &str = "GitHub の照合・回収の口が配線されていない";

impl HandoffPort for UnwiredHandoffPort {
    fn read_label(&self, _: &str, _: u32, _: &str) -> Result<LabelObservation, String> {
        Err(UNWIRED.into())
    }
    fn read_runs(&self, _: &str, _: &str) -> Result<Vec<RunObservation>, String> {
        Err(UNWIRED.into())
    }
    fn late_events_excluded(&self, _: &str, _: &str) -> Result<bool, String> {
        Err(UNWIRED.into())
    }
    fn mark_ready_operation_settled(
        &self,
        _: &str,
        _: u32,
        _: &str,
        _: &str,
    ) -> Result<bool, String> {
        Err(UNWIRED.into())
    }
    fn inert_proof(&self, _: &str, _: u32, _: &str) -> Result<InertProof, String> {
        Err(UNWIRED.into())
    }
    fn remove_label(&self, _: &str, _: u32, _: &str) -> Result<(), String> {
        Err(UNWIRED.into())
    }
    fn run_cancel_is_attempt_scoped(&self, _: &str, _: u64, _: u32) -> Result<bool, String> {
        Err(UNWIRED.into())
    }
    fn cancel_run(&self, _: &str, _: u64, _: u32) -> Result<(), String> {
        Err(UNWIRED.into())
    }
    fn read_pr_readiness(&self, _: &str, _: u32) -> Result<PrReadiness, String> {
        Err(UNWIRED.into())
    }
}

/// この起動の記録に残す、実行の動かし方と Service 自身の識別。
#[derive(Debug, Clone, Default)]
pub struct RunSetup {
    pub mode: Option<ExecMode>,
    /// 実行ごとの cgroup を使えない理由。
    pub reason: Option<String>,
    pub unit_cgroup: Option<String>,
    pub exec_root: Option<String>,
    pub process: Option<ServiceProcess>,
}

/// ホスト観測口（信頼済み）。ブートIDは入力欄やコマンド出力の貼付ではなく、カーネルから直接読む。
pub trait HostObserver: Send + Sync {
    /// 登録ホストの認証済み識別子。
    fn host_id(&self) -> String;
    /// `/proc/sys/kernel/random/boot_id`。
    fn current_boot_id(&self) -> Result<String, String>;
    /// 対象が、ローカル Linux ホスト内に閉じ、旧実行と全子孫のホスト束縛を確認できるか。
    fn execution_bound_to_host(&self, execution: &str) -> Result<bool, String>;
    /// 復元・自動再起動等で、対象が現世代へ継続していない（VM 復元や遠隔実行を除外できた）か。
    fn execution_not_continued(&self, execution: &str) -> Result<bool, String>;
    /// ブートID を読めなければサービスを起動しないか。
    fn boot_id_required(&self) -> bool {
        false
    }
    fn run_setup(&self) -> RunSetup {
        RunSetup::default()
    }
    /// 開始時刻 `started` のプロセス `pid` がまだあるか。
    fn process_state(&self, _pid: u32, _started: u64) -> ProcessState {
        ProcessState::Unreadable
    }
    /// cgroup `path` とその配下に、生きたプロセスがいるか。
    fn tree_state(&self, _path: &str) -> TreeState {
        TreeState::Unreadable
    }
}

/// 配線がない既定。ホスト再起動後の手動照合を使えない。
pub struct UnwiredHostObserver;

impl HostObserver for UnwiredHostObserver {
    fn host_id(&self) -> String {
        "unwired".into()
    }
    fn current_boot_id(&self) -> Result<String, String> {
        Err("ホスト観測口が配線されていない".into())
    }
    fn execution_bound_to_host(&self, _: &str) -> Result<bool, String> {
        Err("ホスト観測口が配線されていない".into())
    }
    fn execution_not_continued(&self, _: &str) -> Result<bool, String> {
        Err("ホスト観測口が配線されていない".into())
    }
}

/// Linux のカーネルから直接 boot_id を読む本番のホスト観測口（ローカルのホストだけ）。
pub struct LocalLinuxHost {
    host_id: String,
    exec: ExecCgroup,
}

impl LocalLinuxHost {
    /// `exec` は、起動時に1度だけ確かめた、実行ごとの cgroup の使い方（起動役と同じもの）。
    pub fn new(host_id: String, exec: ExecCgroup) -> Self {
        Self { host_id, exec }
    }
}

impl HostObserver for LocalLinuxHost {
    fn host_id(&self) -> String {
        self.host_id.clone()
    }
    fn current_boot_id(&self) -> Result<String, String> {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map(|text| text.trim().to_string())
            .map_err(|error| error.to_string())
    }
    // 子孫のホスト束縛と継続の否定は、ここでは確かめられない（受付記録の束縛が配線されるまで失敗側）。
    fn execution_bound_to_host(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn execution_not_continued(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn boot_id_required(&self) -> bool {
        cfg!(target_os = "linux")
    }
    fn run_setup(&self) -> RunSetup {
        RunSetup {
            mode: Some(self.exec.mode()),
            reason: self.exec.reason().map(str::to_string),
            unit_cgroup: self.exec.unit_cgroup().map(str::to_string),
            exec_root: self.exec.exec_root().map(str::to_string),
            process: self.exec.process().cloned(),
        }
    }
    fn process_state(&self, pid: u32, started: u64) -> ProcessState {
        observe_process(&ExecPaths::default(), pid, started)
    }
    fn tree_state(&self, path: &str) -> TreeState {
        observe_tree(&ExecPaths::default(), path)
    }
}
