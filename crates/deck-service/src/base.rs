//! deck-service の trait と値の型。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deck_api::{BindingTarget, Effort, ModelChoice, SessionRole, Timestamp};

/// 現在の時刻。Freshness の判定と応答の `generated_at` に使い、テストでは固定の時刻に差し替える。
pub trait Clock {
    fn now(&self) -> Timestamp;
}

/// OS の時計。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        let unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or(0);
        Timestamp::from_unix_secs(unix_secs).expect("OS の時計は RFC 3339 の範囲内")
    }
}

/// 固定の時刻を返す時計（テスト用）。
#[derive(Debug, Clone, Copy)]
pub struct FixedClock(pub Timestamp);

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        self.0
    }
}

/// サービスの設定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    /// 待ち受ける場所（複数）。Tailscale が割り当てたアドレス（100.64.0.0/10）か 127.0.0.1 にし、
    /// 0.0.0.0 にはしない。
    pub binds: Vec<SocketAddr>,
    /// SQLite・記憶の Markdown などを置く場所。
    pub data_dir: PathBuf,
}

/// 起動の要求にも、セッションと企画の設定にもモデルがないときの、役割ごとの既定
/// （`claude --model` に渡す値）。推論の強さには既定を置かず、指定がなければ `claude` に任せる。
/// 作業用のセッションの権限のモードもここに置く。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultModels {
    /// 普通の会話用。
    pub chat: String,
    /// 作業用。
    pub work: String,
    /// 統括（dot）。
    pub coordinator: String,
    /// 設定ファイルに書いてあった役割。ほかは組み込みの既定（画面で見分けるため、#407）。
    pub in_config: Vec<SessionRole>,
    /// 作業用のセッションに渡す `--permission-mode`（[`WORK_PERMISSION_MODES`] のどれか）。設定で
    /// 省くと [`DEFAULT_WORK_PERMISSION_MODE`]。`None` は渡さず、`claude` の既定にする（テスト用）。
    pub work_permission_mode: Option<String>,
    /// 作業用のセッションの権限の確認を、リスクの段階ごとにどう扱うか（設定の `risk_policy`）。
    /// 既定はすべて聞く（今までどおり）。`work_permission_mode` の CLI の判断が先で、CLI が Deck に
    /// 聞いてきた確認にだけ効く。
    pub risk_policy: deck_agent::RiskPolicy,
}

/// 作業用のセッションの権限のモードとして書ける値。`auto` は Claude Code が操作ごとに危なさを判断し、
/// 危ないものだけを止める。`default` は操作ごとに権限の確認を判断待ちに出す。`acceptEdits` は作業
/// フォルダの中の編集だけ聞かない。`bypassPermissions` は権限の確認をすべて省く（作業フォルダの外への
/// 操作も聞かない）。
pub const WORK_PERMISSION_MODES: [&str; 4] =
    ["auto", "default", "acceptEdits", "bypassPermissions"];

/// 設定で `work_permission_mode` を省いたときのモード。
pub const DEFAULT_WORK_PERMISSION_MODE: &str = "auto";

impl Default for DefaultModels {
    fn default() -> Self {
        Self {
            chat: "sonnet".into(),
            work: "sonnet".into(),
            coordinator: "opus".into(),
            in_config: Vec::new(),
            work_permission_mode: Some(DEFAULT_WORK_PERMISSION_MODE.into()),
            risk_policy: deck_agent::RiskPolicy::default(),
        }
    }
}

impl DefaultModels {
    pub fn for_role(&self, role: SessionRole) -> &str {
        match role {
            SessionRole::Chat => &self.chat,
            SessionRole::Work => &self.work,
            SessionRole::Coordinator => &self.coordinator,
        }
    }
}

/// 開発用の待ち受け。本番の入口の決まったポート（API 18765、クラウドの MCP 18766。
/// docs/release-switch.md）と重ならないポートにする。
pub const DEV_BIND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 18767);

/// 待ち受けてよい場所かを確かめる。認証を持たないので、このPCの中（loopback）と 100.64.0.0/10 の
/// アドレスだけを許す。100.64.0.0/10 は Tailscale がアドレスを割り当てる範囲だが、CGNAT（RFC 6598）と
/// 共用の範囲でもあり、ここではそのアドレスが Tailscale のものかを確かめない（tailnet だけに限るのでは
/// ない）。
pub fn check_bind(bind: SocketAddr) -> Result<(), String> {
    let allowed = match bind.ip() {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            ip.is_loopback() || (first == 100 && (64..128).contains(&second))
        }
        IpAddr::V6(ip) => ip.is_loopback(),
    };
    if allowed {
        Ok(())
    } else {
        Err(format!(
            "{bind} では待ち受けない（127.0.0.1 か Tailscale のアドレスにする）"
        ))
    }
}

/// 画面で選べるモデル。`claude --model` の別名で、版は Claude Code が決める。
/// 推論の強さは、どの別名の今の版も全部の段を受け付ける（受け付けない版では Claude Code が下の段にする）。
/// <https://code.claude.com/docs/en/model-config#adjust-effort-level>
pub fn model_choices() -> Vec<ModelChoice> {
    ["fable", "opus", "sonnet", "haiku"]
        .map(|model| ModelChoice {
            model: model.into(),
            efforts: Effort::ALL.to_vec(),
        })
        .into()
}

/// モデルの指定が `claude --model` の値として渡せる形かを確かめる。
pub fn check_model(model: &str) -> Result<(), String> {
    // `-` で始まる値は別の指定として読まれる。
    if model.is_empty() || model.starts_with('-') || model.contains(char::is_whitespace) {
        Err(format!("モデルの指定が不正: {model:?}"))
    } else {
        Ok(())
    }
}

/// 取得元を見に行く間隔。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Intervals {
    /// deck-agent の出来事を取り出す間隔。途中経過の文字はこの間隔でまとめて送る。
    pub runtime: Duration,
    /// セッションの `freshness` を判定し直す間隔。
    pub freshness: Duration,
    /// Agent のセッションを取得する間隔。`STALE_AFTER_SECS`（300秒）より短くする。
    pub agents: Duration,
    /// Deck が持つセッションを観測する間隔。`STALE_AFTER_SECS`（300秒）より短くする。
    pub owned: Duration,
    /// 企画と作業（GitHub）を取得する間隔。
    pub works: Duration,
    /// 統括 dot の定期整理を確かめる間隔。
    pub coordinators: Duration,
    /// 送る待ちになった列の変更を GitHub Projects へ送る間隔。
    pub outbox: Duration,
    /// GitHub Projects の Status を取得し、Issue・PR・CI の変化を調べる間隔。
    pub boards: Duration,
    /// マージキューを進める間隔。キューが空なら GitHub を呼ばない。
    pub merge_queue: Duration,
    /// 作業セッションが書いている開いた PR の CI を読み直す間隔。`None` なら読み直さない
    /// （CI は `works` の全件の取得と、`boards` の変化の調べで知る）。
    pub work_prs: Option<Duration>,
}

/// [`Intervals::work_prs`] の既定（秒）。
pub const DEFAULT_WORK_PR_INTERVAL_SECS: u64 = 60;

impl Default for Intervals {
    fn default() -> Self {
        Self {
            runtime: Duration::from_millis(250),
            freshness: Duration::from_secs(1),
            agents: Duration::from_secs(30),
            owned: Duration::from_secs(30),
            // GitHub の利用枠は同じアカウントの `gh` と共有するので、短くしない。急ぐときは
            // `POST /v2/sources/refresh` で取り直す。
            works: Duration::from_secs(1800),
            coordinators: Duration::from_secs(10),
            outbox: Duration::from_secs(10),
            merge_queue: Duration::from_secs(30),
            // Status の取得は項目 100 件につき GraphQL の 1 点。
            boards: Duration::from_secs(90),
            // 書いている作業セッションがいる開いた PR だけを、1件ずつ読む。CI の失敗を作業セッションへ
            // 早く知らせるため。そういう PR がなければ `gh` を呼ばない。
            work_prs: Some(Duration::from_secs(DEFAULT_WORK_PR_INTERVAL_SECS)),
        }
    }
}

/// 待っても直らない、作業を始める前の失敗の種類。失敗が続いた Track の数に入れる（`service/track_attempts.rs`）。
/// 種類は失敗の起きた所で付ける。文を読んで見分けない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkdirFailure {
    /// merge 先のブランチが GitHub にないと確かめられた。
    MissingBase,
    /// 作業フォルダ（worktree）や、その元の clone を用意できない。
    Worktree,
}

/// 作業フォルダを用意できないわけ。文は今までどおりで、待っても直らないと分かるものだけ種類を持つ。
/// 文字列として扱う所は変えずに済むように、文字列との変換と比較を持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkdirError {
    message: String,
    failure: Option<WorkdirFailure>,
}

impl WorkdirError {
    pub fn new(message: impl Into<String>, failure: WorkdirFailure) -> Self {
        Self {
            message: message.into(),
            failure: Some(failure),
        }
    }

    pub fn failure(&self) -> Option<WorkdirFailure> {
        self.failure
    }
}

impl From<String> for WorkdirError {
    /// 種類を付けない（数えない）。
    fn from(message: String) -> Self {
        Self {
            message,
            failure: None,
        }
    }
}

impl From<&str> for WorkdirError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

impl From<WorkdirError> for String {
    fn from(error: WorkdirError) -> Self {
        error.message
    }
}

impl std::ops::Deref for WorkdirError {
    type Target = str;

    fn deref(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for WorkdirError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl PartialEq<&str> for WorkdirError {
    fn eq(&self, other: &&str) -> bool {
        self.message == *other
    }
}

impl PartialEq<String> for WorkdirError {
    fn eq(&self, other: &String) -> bool {
        &self.message == other
    }
}

/// セッションを起動する作業フォルダを決める。第3引数は作業の手がかり（企画への紐づけでは空）。
/// 用意できなければ理由を返す（起動は 409 で断る）。
pub type WorkspaceResolver = Arc<
    dyn Fn(SessionRole, &BindingTarget, WorkHint<'_>) -> Result<PathBuf, WorkdirError>
        + Send
        + Sync,
>;

/// まだ Codex が使っているかもしれないフォルダ（#90、書いてあるパスと実体のパス）と、使おうとしたときの断り。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardedDirs {
    pub dirs: Vec<PathBuf>,
    pub refusal: String,
}

/// 作業用の worktree を初めて作るときの手がかり。会話用では使わない。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkHint<'a> {
    /// Issue のタイトル。新しいブランチの名前にする。
    pub title: Option<&'a str>,
    /// Issue に対応する開いた PR の番号。あれば、その PR のブランチで worktree を作る。
    pub pr: Option<u32>,
    /// 重なる所には用意しない。別の端末では使わない。
    pub guarded: &'a [GuardedDirs],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_is_limited_to_loopback_and_tailnet() {
        for ok in [
            "127.0.0.1:18767",
            "[::1]:18767",
            "100.64.1.2:18767",
            "100.64.0.1:1",
            "100.127.255.254:1",
        ] {
            assert!(check_bind(ok.parse().unwrap()).is_ok(), "{ok}");
        }
        for ng in [
            "0.0.0.0:18767",
            "[::]:18767",
            "192.168.1.10:18767",
            "100.63.255.255:1",
            "100.128.0.0:1",
            "8.8.8.8:80",
        ] {
            assert!(check_bind(ng.parse().unwrap()).is_err(), "{ng}");
        }
        assert!(check_bind(DEV_BIND).is_ok());
    }

    #[test]
    fn system_clock_is_after_2026() {
        assert!(SystemClock.now() > Timestamp::parse_rfc3339("2026-01-01T00:00:00Z").unwrap());
    }
}
