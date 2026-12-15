//! サービスの PC の稼働状況（`GET /v2/host-status`）。
//!
//! Deck は作業用のセッション・統括 dot・CI を並べて動かすので、PC の負荷が上がりすぎていないかを
//! 画面で見られるようにする。CPU・メモリ・GPU・ディスクの使用量と、Deck が動かしているもの
//! （[`HostJob`]）ごとの使用量を返す。
//!
//! - 「Deck の使用」は、サービスのプロセスとその子孫（`claude` と、そこから動くツールやビルド）と、
//!   CI の runner の子孫の合計。全体からこれを引いた残りが「ほかの使用」になる。
//! - CPU の値は千分率で、使用率は PC 全体（全コア）を 1000 とする。ジョブの CPU は 1 コアを 1000 と
//!   する（4 コアを使い切っていれば 4000）。
//! - メモリとディスクの量は MiB（`u32` に収めるため）。
//! - 量を測れない値（温度、GPU のファンなど）は省く。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{HostId, ProjectId, SessionId, SessionRole, SessionState, Timestamp, TrackId};

/// サービスの PC の稼働状況。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostStatus {
    /// 測った時刻。CPU の使用率は、この直前の短い間の平均。
    pub generated_at: Timestamp,
    /// サービスの PC の ID（設定の `host_id`）。
    pub host: HostId,
    /// PC の名前（ホスト名）。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    pub cpu: CpuStatus,
    pub memory: MemoryStatus,
    /// NVIDIA の GPU。`nvidia-smi` がない PC では空。
    pub gpus: Vec<GpuStatus>,
    /// 中身のあるディスク（同じ装置は1つにまとめる）。並びはマウント先の順。
    pub disks: Vec<DiskStatus>,
    /// Deck が動かしているもの。動いているものを CPU の多い順に並べ、順番待ちのセッションを後ろに置く。
    pub jobs: Vec<HostJob>,
    /// Deck が持つ `claude` のプロセスのうち、いま動いているものの数。
    pub live_processes: u32,
    /// 同時に動かす `claude` のプロセスの上限（設定の `max_live_processes`）。設定がなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_live_processes: Option<u32>,
    /// 測れなかったものの説明（Linux 以外で動かしたときなど）。なければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Claude の5時間の利用枠のうち、この PC で使った量。Claude Code の記録の置き場がなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_usage: Option<ClaudeUsage>,
    /// Claude の5時間の利用枠を、アカウントごとに分けたもの（#646、docs/claude-accounts.md）。最初が既定の
    /// ログインで、そのあとが `claude-accounts.json` に書いたアカウント（名前の順）。枠はアカウントごとに
    /// 別なので、合計はしない。アカウントを書いていなければ空（省く）で、`claude_usage` だけを見る。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claude_accounts: Vec<ClaudeAccountUsage>,
}

/// Claude のアカウント1つの、5時間の利用枠（#646）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClaudeAccountUsage {
    /// `claude-accounts.json` に書いたアカウントの名前。既定のログイン（`~/.claude`）は省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// この PC にそのアカウントの記録の置き場がない（この PC では使っていない）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_records: bool,
    /// いまのブロック（金額と見込みを含む。内訳は入れない）。いまのブロックがなければ（始まりから5時間を
    /// 過ぎたか、最後に使ってから5時間あいたら）省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<ClaudeUsageBlock>,
    /// そのアカウントの終わったブロックのうち、合計のトークンが最も多かった量。上限の目安。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<I54>")]
    pub largest_finished_tokens: Option<i64>,
    /// 最後に使った時刻。数えた範囲（直近3日）に使っていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<Timestamp>,
}

/// Claude の5時間の利用枠のうち、サービスの PC で使った量（`GET /v2/host-status` の一部）。
///
/// Claude Code の会話の記録（JSONL）にある応答ごとのトークン数を、ccusage の `blocks` と同じ決まりで
/// 5時間のブロックに分けて数える。
///
/// - ブロックは、最初の使用の時刻を UTC の「時」に切り下げたところから5時間。終わった後か、前の使用から
///   5時間あいた後の最初の使用で、次のブロックが始まる。
/// - 利用枠はアカウントごとだが、数えるのはこの PC の記録だけ（ほかの PC や claude.ai の分は入らない）。
/// - Anthropic は上限の数を出していないので、終わったブロックのうち最も多く使った量を目安にする。
/// - トークン数は 5 時間で `u32` を超えうるので、[`UsageTotal`](crate::UsageTotal) と同じく `i64` を
///   54 ビットの範囲（`I54`）として書き出す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClaudeUsage {
    /// 数えた範囲の始まり。これより前の記録は読まない。
    pub counted_since: Timestamp,
    /// いまのブロック。直近の5時間に使っていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<ClaudeUsageBlock>,
    /// 数えた範囲の終わったブロック。新しい順。
    pub finished: Vec<ClaudeUsageBlock>,
    /// 終わったブロックのうち、合計のトークンが最も多かった量。上限の目安。終わったブロックがなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<I54>")]
    pub largest_finished_tokens: Option<i64>,
    /// 数えた範囲（`counted_since` から今まで）の合計と内訳。
    #[serde(default)]
    pub range: ClaudeUsageBreakdown,
}

/// 5時間のブロック1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClaudeUsageBlock {
    /// 始まり（最初の使用を UTC の「時」に切り下げた時刻）。
    pub started_at: Timestamp,
    /// 終わり（始まりの5時間後）。
    pub ends_at: Timestamp,
    /// ブロックの中の最初の使用。
    pub first_used_at: Timestamp,
    /// ブロックの中の最後の使用。
    pub last_used_at: Timestamp,
    pub tokens: ClaudeTokens,
    /// 数えた応答の数。
    pub requests: u32,
    /// 使ったモデル（記録の名前のまま、名前の順）。
    pub models: Vec<String>,
    /// 1分あたりの合計のトークン（最初と最後の使用の間で割る）。いまのブロックで、使用が2回以上
    /// あって時刻がずれているときだけ入れる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<I54>")]
    pub tokens_per_minute: Option<i64>,
    /// 今の速さが続いたら、ブロックの終わりまでに使う合計のトークン（見込み）。
    /// `tokens_per_minute` があるときだけ入れる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<I54>")]
    pub projected_tokens: Option<i64>,
    /// 金額の目安（100万分の1ドル）。API の単価に直した額で、サブスクリプションで払う額ではない。
    /// 記録に金額があればそれを、なければトークン数と単価表から出す。単価の分からない応答は入らない。
    #[serde(default)]
    #[typeshare(serialized_as = "I54")]
    pub cost_micro_usd: i64,
    /// 今の速さが続いたら、ブロックの終わりまでにかかる金額の目安（100万分の1ドル）。
    /// `projected_tokens` があるときだけ入れる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<I54>")]
    pub projected_cost_micro_usd: Option<i64>,
    /// 単価が分からず、金額に入れられなかった応答の数。
    #[serde(default)]
    pub unpriced_requests: u32,
    /// 内訳。いまのブロックだけに入れる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakdown: Option<ClaudeUsageBreakdown>,
}

/// 使った量の合計と、モデルごと・セッションごとの内訳。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClaudeUsageBreakdown {
    pub tokens: ClaudeTokens,
    /// 金額の目安（100万分の1ドル）。単価の分からない応答は入らない。
    #[typeshare(serialized_as = "I54")]
    pub cost_micro_usd: i64,
    pub requests: u32,
    /// 単価が分からず、金額に入れられなかった応答の数。
    pub unpriced_requests: u32,
    /// モデルごと（金額の多い順）。
    pub by_model: Vec<ClaudeUsageShare>,
    /// セッションごと（金額の多い順）。Deck の外のセッションは1行にまとめ、多すぎる分は「ほか」にまとめる。
    pub by_session: Vec<ClaudeUsageShare>,
}

/// 内訳の1行の種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeUsageShareKind {
    /// モデル1つ（`label` がモデルの名前）。
    Model,
    /// Deck のセッション1つ。
    Session,
    /// Deck の外のセッションをまとめたもの（記録はあるが、Deck が持っていないもの）。
    Outside,
    /// 行が多すぎて、まとめた残り。
    Rest,
}

/// 内訳の1行。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClaudeUsageShare {
    pub kind: ClaudeUsageShareKind,
    /// 画面に出す名前（モデルの名前、セッションの名前など）。
    pub label: String,
    /// Deck のセッションのとき、その ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// セッションを紐づけた企画。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// セッションを紐づけた Track。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
    pub tokens: ClaudeTokens,
    #[typeshare(serialized_as = "I54")]
    pub cost_micro_usd: i64,
    pub requests: u32,
    pub unpriced_requests: u32,
}

/// トークンの内訳。
#[typeshare]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClaudeTokens {
    #[typeshare(serialized_as = "I54")]
    pub input: i64,
    #[typeshare(serialized_as = "I54")]
    pub output: i64,
    /// キャッシュに書いた分。
    #[typeshare(serialized_as = "I54")]
    pub cache_creation: i64,
    /// キャッシュから読んだ分。
    #[typeshare(serialized_as = "I54")]
    pub cache_read: i64,
}

impl ClaudeTokens {
    /// 4つの合計（ccusage の合計と同じ）。
    pub fn total(&self) -> i64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_creation)
            .saturating_add(self.cache_read)
    }

    /// 足し合わせる。
    pub fn add(&mut self, other: &ClaudeTokens) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_creation = self.cache_creation.saturating_add(other.cache_creation);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
    }
}

impl ClaudeUsageBlock {
    /// ブロックの終わりまでの秒数（終わっていれば 0）。
    pub fn secs_left(&self, now: Timestamp) -> i64 {
        now.secs_until(self.ends_at).max(0)
    }
}

/// CPU。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CpuStatus {
    /// 論理コアの数。
    pub cores: u32,
    /// 全体の使用率（千分率。全コアを使い切って 1000）。
    pub used_permille: u32,
    /// そのうち Deck が使った分（千分率。`used_permille` を超えない）。
    pub deck_permille: u32,
    /// 1分の平均の負荷（load average）の 100 倍。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_1m_centi: Option<u32>,
    /// 温度（℃）。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<u32>,
    /// クロック（MHz、コアの平均）。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency_mhz: Option<u32>,
    /// CPU の型番。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// メモリ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryStatus {
    pub total_mib: u32,
    /// 使っている量（全体から、すぐ使える量を引いたもの）。
    pub used_mib: u32,
    /// そのうち Deck のプロセスが使っている量（RSS の合計。`used_mib` を超えない）。
    pub deck_mib: u32,
    pub swap_total_mib: u32,
    pub swap_used_mib: u32,
}

/// GPU 1つ（`nvidia-smi` で読む）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GpuStatus {
    pub index: u32,
    pub name: String,
    pub memory_total_mib: u32,
    pub memory_used_mib: u32,
    /// そのうち Deck のプロセスが使っている量。
    pub deck_memory_mib: u32,
    /// 稼働率（%）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utilization_percent: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<u32>,
    /// 電力（W）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_w: Option<u32>,
    /// クロック（MHz）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_mhz: Option<u32>,
    /// ファン（%）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fan_percent: Option<u32>,
}

/// ディスク1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiskStatus {
    /// マウント先。
    pub mount: String,
    pub total_mib: u32,
    pub used_mib: u32,
}

/// Deck が動かしているものの種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostJobKind {
    /// deck-service そのもの（子プロセスは含めない）。
    Service,
    /// Deck が動かしている Claude Code のセッション（子孫のプロセスを含む）。
    Session,
    /// GitHub Actions の self-hosted runner（子孫のプロセスを含む）。
    Ci,
    /// サービスが動かしているほかのもの（`gh`、SSH のトンネル、ほかのエージェントの窓口など）。
    Other,
}

/// Deck が動かしているもの1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostJob {
    pub kind: HostJobKind,
    /// 画面に出す名前（セッションの名前、コマンドの名前など）。
    pub label: String,
    /// 処理している（セッションならターンの途中、CI ならジョブを動かしている）。
    pub busy: bool,
    /// セッションのとき、その ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<SessionRole>,
    /// セッションの状態。順番待ち（`queued`）のセッションは、プロセスがなく使用量は 0。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_state: Option<SessionState>,
    /// セッションを紐づけた企画。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// セッションが動く端末。サービスの PC で動くものは省く。端末で動くセッションの使用量は、
    /// サービスの PC の SSH の分だけになる。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_host: Option<HostId>,
    /// 先頭のプロセスの pid。順番待ちのセッションは省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// 子孫を含めたプロセスの数。
    pub processes: u32,
    /// CPU（千分率。1 コアを使い切って 1000）。
    pub cpu_permille: u32,
    /// メモリ（RSS の合計、MiB）。
    pub memory_mib: u32,
    /// GPU のメモリ（MiB）。GPU を使っていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_memory_mib: Option<u32>,
    /// 子孫のうち CPU をいちばん使っているプロセスの名前（`cargo`、`node` など）。先頭のプロセス
    /// 自身のときは省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub busiest_command: Option<String>,
    /// 先頭のプロセスが始まった時刻。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
}

/// ホストごとの空き（`GET /v2/host-capacity`）。サービスの PC と、SSH で入れる端末（設定の `devices` の
/// `ssh` がある端末）を、サービスが定期的（約1分ごと）に測った値。作業用のセッションをどのホストで
/// 起こすかを、統括 bot と画面が判断するのに使う。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostCapacityList {
    /// この一覧を作った時刻（各ホストを測った時刻は [`HostCapacity::measured_at`]）。
    pub generated_at: Timestamp,
    /// サービスの PC を先に、あとは設定の順。
    pub hosts: Vec<HostCapacity>,
    /// 企画ごとに結びつけたホスト（`SetProjectHosts` で決めた作業の PC とデータの PC）。何も決めていない
    /// 企画は入らない。並びは企画の ID の順。
    pub projects: Vec<ProjectHostPool>,
}

/// 1台のホストの空き。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostCapacity {
    /// サービスの PC は設定の `host_id`、端末は devices の id。
    pub host: HostId,
    /// 画面に出す名前。
    pub name: String,
    /// サービスの PC（Deck の頭脳がある PC）。
    pub service: bool,
    /// 最後に測れた時刻。まだ一度も測れていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_at: Option<Timestamp>,
    /// 直近の測定でつながった。`false` のときの値は、最後に測れたときのもの。
    pub reachable: bool,
    /// CPU。測れていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<HostCpuLoad>,
    /// 作業フォルダ（worktree）を置くディスク。測れていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<HostDiskFree>,
    /// このホストで動いている、Deck の作業用のセッションの数（終わったものは数えない）。
    pub work_sessions: u32,
    /// GitHub Actions の self-hosted runner。測れていなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner: Option<RunnerState>,
    /// 直近の測定で失敗したわけ（SSH でつながらない、など）。なければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// ホストの CPU の負荷。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostCpuLoad {
    /// 論理コアの数。
    pub cores: u32,
    /// 全体の使用率（千分率。全コアを使い切って 1000）。測れない PC（macOS の端末など）では省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_permille: Option<u32>,
    /// 1分の平均の負荷（load average）の 100 倍。分からなければ省く。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_1m_centi: Option<u32>,
}

/// 作業フォルダを置くディスクの空き。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostDiskFree {
    /// マウント先。
    pub mount: String,
    pub total_mib: u32,
    /// 空き（ふつうの利用者が使える量）。
    pub free_mib: u32,
}

/// self-hosted runner の様子。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerState {
    /// runner が動いていない（入れていないか、止まっている）。
    Off,
    /// 動いていて、ジョブを待っている。
    Idle,
    /// ジョブを動かしている。
    Busy,
}

/// 企画に結びつけたホスト。2台を1つの置き場として扱う。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectHostPool {
    pub project: ProjectId,
    /// 作業の PC とデータの PC（重なりは1つ）。「サービスの PC」を選んだところはサービスの PC の ID、
    /// 「自動」は今の決まりで選ばれるホスト。並びはサービスの PC を先に、あとは設定の順。
    pub hosts: Vec<HostId>,
}

impl HostCapacityList {
    /// ホストを ID で探す。
    pub fn host(&self, id: &HostId) -> Option<&HostCapacity> {
        self.hosts.iter().find(|host| &host.host == id)
    }
}

impl HostStatus {
    /// CPU の「ほかの使用」（千分率）。
    pub fn cpu_others_permille(&self) -> u32 {
        self.cpu
            .used_permille
            .saturating_sub(self.cpu.deck_permille)
    }

    /// 動いているジョブと順番待ちのジョブの数。
    pub fn job_counts(&self) -> (usize, usize) {
        let queued = self
            .jobs
            .iter()
            .filter(|job| job.session_state == Some(SessionState::Queued))
            .count();
        (self.jobs.len() - queued, queued)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(state: Option<SessionState>) -> HostJob {
        HostJob {
            kind: HostJobKind::Session,
            label: "s".into(),
            busy: false,
            session: None,
            role: None,
            session_state: state,
            project: None,
            remote_host: None,
            pid: None,
            processes: 0,
            cpu_permille: 0,
            memory_mib: 0,
            gpu_memory_mib: None,
            busiest_command: None,
            started_at: None,
        }
    }

    #[test]
    fn counts_running_and_queued_jobs() {
        let status = HostStatus {
            generated_at: Timestamp::from_unix_secs(0).unwrap(),
            host: HostId("h".into()),
            host_name: None,
            cpu: CpuStatus {
                cores: 4,
                used_permille: 300,
                deck_permille: 400,
                load_1m_centi: None,
                temperature_c: None,
                frequency_mhz: None,
                model: None,
            },
            memory: MemoryStatus {
                total_mib: 1,
                used_mib: 1,
                deck_mib: 0,
                swap_total_mib: 0,
                swap_used_mib: 0,
            },
            gpus: vec![],
            disks: vec![],
            jobs: vec![
                job(Some(SessionState::Working)),
                job(Some(SessionState::Queued)),
                job(None),
            ],
            live_processes: 1,
            max_live_processes: None,
            note: None,
            claude_usage: None,
            claude_accounts: Vec::new(),
        };
        assert_eq!(status.job_counts(), (2, 1));
        assert_eq!(status.cpu_others_permille(), 0);
    }

    #[test]
    fn totals_tokens_and_time_left() {
        let mut tokens = ClaudeTokens {
            input: 1,
            output: 2,
            cache_creation: 3,
            cache_read: 4,
        };
        tokens.add(&ClaudeTokens {
            input: 10,
            ..ClaudeTokens::default()
        });
        assert_eq!(tokens.total(), 20);
        let at = |secs| Timestamp::from_unix_secs(secs).unwrap();
        let block = ClaudeUsageBlock {
            started_at: at(0),
            ends_at: at(18_000),
            first_used_at: at(60),
            last_used_at: at(120),
            tokens,
            requests: 2,
            models: vec![],
            tokens_per_minute: None,
            projected_tokens: None,
            cost_micro_usd: 0,
            projected_cost_micro_usd: None,
            unpriced_requests: 0,
            breakdown: None,
        };
        assert_eq!(block.secs_left(at(17_000)), 1_000);
        assert_eq!(block.secs_left(at(20_000)), 0);
    }
}
