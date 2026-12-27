//! Agent のセッション（Claude Code など）と、企画・作業への紐づけ。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    Freshness, HostId, IdempotencyKey, ProjectId, SessionId, SessionObservation, Timestamp,
    TrackId, WorkRef,
};

/// セッションの提供元。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    ClaudeCode,
    /// 設定で入れたときだけ、利用者が始められる。始めた後の会話は、起こし直せない。
    Codex,
}

/// セッションの役割。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionRole {
    /// 作業用。Issue の worktree で実装・調査する。
    Work,
    /// 普通の会話用。相談・壁打ちに使い、ツールを絞ってリポジトリを書き換えない。
    Chat,
    /// 統括 dot。
    Coordinator,
}

/// セッションの状態。`idle` は完了ではない。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// 同時に動かせるプロセスの上限に達していて、起こす順番を待っている。
    Queued,
    /// ターンを処理している（stream-json の `running`）。
    Working,
    /// 権限の確認を待っている（`requires_action`）。判断待ちが1つ以上開いている。
    WaitingPermission,
    /// 利用者の入力を待っている（質問への回答など）。
    WaitingInput,
    /// 次の送信を待っている（`idle`）。作業の完了を意味しない。
    Idle,
    /// 中断でターンを止めた。セッションは続けて使える。
    Interrupted,
    /// プロセスが正常に終わった。
    Done,
    /// エラーで終わった。
    Failed,
    /// 観測がない、または解釈できない。
    Unknown,
}

/// 観測しているだけのセッションの観測元。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExternalSource {
    AgentsCli,
    Hook,
    Transcript,
}

/// Deck が起動して持っているプロセス。無操作や上限で止めたあとは、止める前の `pid` のまま持つ。
/// まだ起こしていない順番待ちでは、`pid` が 0。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OwnedProcess {
    pub pid: u32,
}

/// Deck が観測しているだけのセッション。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalSession {
    pub source: ExternalSource,
}

/// セッションを誰が持っているか。送信できるのは `owned` だけ。
///
/// `external`（ターミナルや Remote Control で開いているもの）に送ると会話が枝分かれするので、
/// サービスは送信を `forbidden` で断る。続けて送るときは fork した新しいセッションにする。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Ownership {
    Owned(OwnedProcess),
    External(ExternalSession),
}
crate::adjacent::adjacent_deserialize!(Ownership, content = "data", {
    "owned" => Owned(OwnedProcess),
    "external" => External(ExternalSession),
});

impl Ownership {
    pub fn accepts_send(&self) -> bool {
        matches!(self, Ownership::Owned(_))
    }
}

/// 1ターン分のトークンと費用（stream-json の `result` から）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Usage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cache_read_tokens: u32,
    pub cost_usd: f64,
}

/// セッションの累計のトークンと費用。ターンを重ねると `u32` を超えうるので、[`crate::Rev`] と同じく
/// `i64` を 54 ビットの範囲（`I54`）として書き出す。
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageTotal {
    #[typeshare(serialized_as = "I54")]
    pub input_tokens: i64,
    #[typeshare(serialized_as = "I54")]
    pub output_tokens: i64,
    #[typeshare(serialized_as = "I54")]
    pub cache_read_tokens: i64,
    pub cost_usd: f64,
}

/// Agent のセッション。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentSession {
    pub id: SessionId,
    pub provider: Provider,
    /// Deck が起動していない外部のセッションでは分からないことがある。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<SessionRole>,
    pub ownership: Ownership,
    pub state: SessionState,
    /// 最後の観測。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<SessionObservation>,
    /// サービスが応答を作った時刻（`generated_at`）で判定した新しさ（[`Freshness::classify`]）。
    /// `stale` と `unobserved` の `state` は、画面で未確認として出す。
    ///
    /// クライアントは古い応答を表示し続けることがある（省データのモード、オフライン）。
    /// 表示するときは [`Freshness::for_display`] に応答の `generated_at`（出来事なら
    /// [`crate::EventEnvelope::at`]）と今の時刻を渡し、応答が古ければ `fresh` を下げる。
    /// そのため `AgentSession` は単独で返さず、必ず時刻を持つ応答に入れて返す。
    pub freshness: Freshness,
    pub host: HostId,
    /// 作業フォルダ（サービスの PC か端末の絶対パス）。サービスの中でだけ使い、HTTP の応答（状態・
    /// 出来事・セッション）には入れない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Deck が起動するときに `claude --effort` に渡した値。省くのは、指定せず Claude Code の既定で
    /// 起動したセッション、観測しているだけのセッション、この欄を保存する前のセッションである。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<crate::Effort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    /// fork・引き継ぎの元のセッション。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<SessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageTotal>,
    /// 今のコンテキストの大きさ（引き継ぎの判定に使う）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u32>,
    /// 最後の発言の先頭。一覧に出すための短い文。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message_preview: Option<String>,
    /// Deck がこのセッションを初めて記録した時刻。ふつうは、Deck が起こしたセッションなら起こした時刻、
    /// 見つけたセッションなら初めて見つけた時刻になる（トランスクリプトの最初の時刻ではない。同じ ID で
    /// 再開しても、先に見つけてから Deck が起こし直しても、最初に記録した時刻のまま）。保存先が版の
    /// 記録から埋めるので、記録するときに渡した値は使わない。この欄を足す前の版の応答では省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// サービスの再起動や版の切り替えのあと、Deck がこの作業セッションをどう扱ったか（最後に扱いを決めた
    /// 再起動の分。そのあとの再起動で扱わなかったセッションには前の扱いが残るので、時期は `at` で見る）。
    /// 保存先が記録から埋める。記録するときは扱いを決めたときだけ新しい値を渡し、それまでの扱いより古い
    /// 値は使わない。扱いを記録していないセッションと、この欄を足す前の版の応答では省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_handling: Option<RestartHandling>,
    /// Deck の更新のために一時停止していて、更新のあと続きを頼む予定の作業なら、一時停止した時刻。更新が
    /// 済んで続きに返事が来るまで入る。画面は「中断」のかわりに「更新のため一時停止中」と出すために使う。
    /// 保存せず、サービスが返すときに埋めるので、記録するときに渡した値は使わない。一時停止していない
    /// セッションと、この欄を足す前の版の応答では省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_for_update: Option<Timestamp>,
    /// 一時停止した作業の続きを、更新が済んでもまだ頼めないわけ。`paused_for_update` と同じく、保存せず、
    /// サービスが返すときに埋める。更新が済めば頼めるときと、枠や前のプロセスを待つだけのとき、この欄を足す
    /// 前の版の応答では省く。この版が知らないわけも、省いたものとして読む。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_paused_hold"
    )]
    #[typeshare(skip)]
    pub paused_hold: Option<PausedHold>,
}

/// 更新のために一時停止した作業の続きを、まだ頼めないわけ（#1237）。どちらも、利用者が解けば Deck が続きを頼む。
// アプリは使わないので、Swift の型に出さない（知らない値が来ると、アプリが状態の全体を読めなくなる、#2176）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PausedHold {
    /// bot を停止している。
    BotStopped,
    /// 作業のリポジトリを保護している。
    RepoProtected,
}

/// サービスの再起動のあと、Deck が作業セッションをどう扱ったか（#491）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct RestartHandling {
    /// 扱いを決めた時刻（再起動のあと）。
    pub at: Timestamp,
    pub action: RestartAction,
    /// 扱いの理由。画面と統括 dot にそのまま出す1行。
    pub reason: String,
}

/// 再起動のあとの扱い。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RestartAction {
    /// 同じ会話を起こし直して、続きを頼んだ。
    Resumed,
    /// 統括 dot に止まったことを知らせ、続きは dot に任せた。
    DotNotified,
    /// 開いた PR の結果を待っている。PR の知らせで起き直す。
    AwaitingPr,
    /// 権限の確認を待っていたので、作業を再開するかを利用者の判断待ちにした。
    AskedUser,
    /// 何もしなかった（作業が済んでいる、知らせる先がない、など）。
    Left,
}

/// セッション1つの応答（`GET /v2/sessions/{session}`、起動・中断・fork の応答）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionResponse {
    /// この応答を作った時刻。`session.freshness` はこの時刻で判定した。
    pub generated_at: Timestamp,
    pub session: AgentSession,
    /// 作業セッションの起動に渡した AI の構成。起動の古い順。渡していないセッションと、この記録を
    /// 足す前の版で起動したセッションでは空（省く）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_configs: Vec<AgentConfigUse>,
    /// 起動したときの実行役と主な設定（出所の記録、#225）。起動の古い順で、前と変わったときだけ
    /// 足す。この記録を足す前の版で起動したセッションでは空（省く）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launches: Vec<LaunchStamp>,
}

/// セッションを起動したときの実行役と主な設定（出所の記録、#225）。起動・fork・起こし直しのたびに
/// 見て、前の記録と変わったときだけ足す（上書きしない）。鍵・トークン・環境変数の値・プロンプトの
/// 中身は持たない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchStamp {
    /// 実行役の名前（`claude_code` など）。
    pub executor: String,
    /// 起動に渡したモデル（別名のこともある。実際に解いたモデルは `AgentSession::model`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<crate::Effort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// 起動の主な設定（使ってよいツール、権限の扱い、渡したプラグインや案内など）のハッシュ
    /// （SHA-256 の先頭16桁）。中身は持たず、同じかどうかだけを見分ける。
    pub settings_hash: String,
    /// この設定で起動した時刻。
    pub at: Timestamp,
    /// モデルを決めた層（#613）。層を残す前の版の記録（統括 dot・スレッドの会話は #407 より前）は持たない。
    /// この版が知らない層も持たない扱いにする。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_model_source"
    )]
    #[schemars(with = "Option<ModelSource>")]
    pub model_source: Option<ModelSource>,
    /// `model_source` が `role_default` で、そのモデルが画面で保存した既定（#407）。`false` なら設定ファイルか
    /// 組み込みの既定。層の名前を増やすと、前に配ったアプリが応答ごと読めなくなるので、欄を分ける。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[typeshare(skip)]
    pub role_model_saved: bool,
    /// 予算の決まり（#223）でモデルを下げたときの、下げる前のモデル（#721）。`model_source` は元の層のままで、
    /// `model` が下げたあとのモデル。下げていない起動と、この欄を足す前の版の記録は持たない。層の名前を
    /// 増やすと、前に配ったアプリが応答ごと読めなくなるので、欄を分ける。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_downgraded_from: Option<String>,
    /// 起動した実行役の CLI の版（`claude --version` の版、#671）。起動の前に読めたときだけ持つ。別の
    /// 端末で動かすセッションと、読めなかった起動と、この欄を足す前の版の記録は持たない（そのときの版は
    /// `AgentSession::cli_version` にあることがある）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    /// 作業セッションを起こした Claude のアカウントの名前（#646、docs/claude-accounts.md）。フォルダの
    /// 道のりは持たない。その端末の既定のログインで起こしたときと、この欄を足す前の版の記録は持たない。
    /// 再開と fork は、最後の記録のこの名前で起こす。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_account: Option<String>,
    /// 作業セッションを、アカウントを使わずその端末の既定のログインで起こした（#646）。名前を残す前の版の
    /// 記録（`false` で `claude_account` もない）と分けるための印。再開と fork は、企画のアカウントが
    /// 後で変わっても既定のログインで起こす（会話の記録は既定のフォルダにあるため）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claude_default_login: bool,
}

/// [`ModelSource`] を読む。後の版が足した、この版の知らない層は `None` にする（行や応答ごと
/// 読めなくしない）。
pub fn known_model_source<'de, D>(deserializer: D) -> Result<Option<ModelSource>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    known(deserializer)
}

/// [`PausedHold`] を読む。知らない値は `None` にする（[`known_model_source`] と同じ）。
fn known_paused_hold<'de, D>(deserializer: D) -> Result<Option<PausedHold>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    known(deserializer)
}

fn known<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    use serde::de::IntoDeserializer;
    let text = Option::<String>::deserialize(deserializer)?;
    Ok(text.and_then(|text| {
        let value: serde::de::value::StrDeserializer<'_, serde::de::value::Error> =
            text.as_str().into_deserializer();
        T::deserialize(value).ok()
    }))
}

/// 起動のモデルを決めた層。上から順に見て、最初に決まっていた層。振り分けの提案（#247 の④・⑤）は、
/// 手で決めた層（`request`・`track`・`project`・`parent`）を上書きしない。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    /// 起動の要求か、そのセッションに保存した設定。
    Request,
    /// 紐づけた Track のモデル。
    Track,
    /// 企画の設定。
    Project,
    /// fork した元のセッションのモデル。
    Parent,
    /// 企画が選んだハーネスの `work_model`。
    Harness,
    /// 役割の既定。
    RoleDefault,
}

/// 作業セッションの起動に渡した AI の構成（skill のプラグインを置いた別リポジトリ、設定の
/// `agent_repos`）の commit。起動・fork・前の実行から起こし直すたびに1つずつ足す。中身・URL・パスは
/// 持たない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentConfigUse {
    /// 設定の `agent_repos` の名前。
    pub name: String,
    /// 使った commit の ID（16進）。
    pub commit: String,
    /// その commit で起動した時刻。
    pub at: Timestamp,
}

/// セッションを紐づける先。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum BindingTarget {
    Project(ProjectId),
    Work(WorkRef),
    Track(TrackId),
}
crate::adjacent::adjacent_deserialize!(BindingTarget, content = "data", {
    "project" => Project(ProjectId),
    "work" => Work(WorkRef),
    "track" => Track(TrackId),
});

/// 企画・作業とセッションの紐づけ。1つのセッションを複数の先に紐づけてよい（統括 dot など）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct WorkBinding {
    pub target: BindingTarget,
    pub session: SessionId,
}

/// 紐づけを足す・外す（`POST /v2/bindings`、`POST /v2/bindings/remove`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BindingRequest {
    pub binding: WorkBinding,
    pub idempotency_key: IdempotencyKey,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 後の版が足したわけを、この版の画面が読んでも、応答ごと読めなくしない。
    #[test]
    fn an_unknown_paused_hold_reads_as_none() {
        let read = |hold: serde_json::Value| -> Option<PausedHold> {
            let session = serde_json::json!({
                "id": "s", "provider": "claude_code", "ownership": { "kind": "owned", "data": { "pid": 1 } },
                "state": "interrupted", "freshness": "fresh", "host": "h", "paused_hold": hold,
            });
            serde_json::from_value::<AgentSession>(session)
                .unwrap()
                .paused_hold
        };
        assert_eq!(read("bot_stopped".into()), Some(PausedHold::BotStopped));
        assert_eq!(read("added_later".into()), None);
        assert_eq!(read(serde_json::Value::Null), None);
    }

    /// 後の版が足した、この版の知らない層は、応答ごと読めなくせず `None` にする（#613）。
    #[test]
    fn an_unknown_model_source_reads_as_none() {
        let stamp = |source: &str| {
            serde_json::json!({
                "executor": "claude_code",
                "settings_hash": "0123456789abcdef",
                "at": "2026-12-01T09:29:00Z",
                "model_source": source,
            })
        };
        let known: LaunchStamp = serde_json::from_value(stamp("role_default")).unwrap();
        assert_eq!(known.model_source, Some(ModelSource::RoleDefault));
        let later: LaunchStamp = serde_json::from_value(stamp("later")).unwrap();
        assert_eq!(later.model_source, None);
        let missing = serde_json::json!({
            "executor": "claude_code", "settings_hash": "0123456789abcdef", "at": "2026-12-01T09:29:00Z",
        });
        let older: LaunchStamp = serde_json::from_value(missing).unwrap();
        assert_eq!(older.model_source, None);
    }
}
