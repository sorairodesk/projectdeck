//! deck-agent の trait と値の型。

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use deck_api::{
    AttentionId, DeckEvent, Effort, HostId, Rev, SendOutcome, SessionId, SessionRole, SessionSkill,
    TimelineEntry, TimelineKind, Timestamp, UsageTotal,
};

/// 順番待ちから渡した発言が届いたか分からない（[`AgentError::DeliveryUnknown`]）ことを、利用者に知らせる
/// 出来事（全体の流れの1行、#773）。送り直すと同じ発言が2回届き得るので、順番待ちからは消し、送り直すかは
/// 利用者が決める。`head` は発言の頭（伏字にしたもの）。
pub fn unconfirmed_delivery(
    session: Option<&SessionId>,
    head: Option<&str>,
    at: Timestamp,
) -> DeckEvent {
    let said = head.map_or(String::new(), |head| format!("「{head}」"));
    DeckEvent::TimelineAppended(TimelineEntry {
        rev: Rev(0),
        at,
        kind: TimelineKind::MessageSummary,
        summary: format!(
            "順番待ちの発言{said}が届いたか分からない。二重に届くのを避けるため、送り直していない\
             （会話に出ていなければ、もう1度送る）"
        ),
        work: None,
        session: session.cloned(),
    })
}

use crate::{
    ApprovalAnswer, ApprovalAnswerError, ApprovalAnswerErrorKind, ApprovalAnswerOutcome,
    ApprovalChoice, ApprovalExpiry, ApprovalExpiryOutcome, ApprovalStamp, ApprovalValidationError,
    ExecutorRoute, ExpireApprovalError, ExpireApprovalErrorKind, LaunchGeneration,
};

/// どこからセッションを始めるか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartFrom {
    /// 新しいセッション。
    New,
    /// Deck が前に起動したセッションを続ける（サービスを再起動したあとなど）。
    Resume(SessionId),
    /// 既存のセッションから fork した新しいセッション（`--resume <id> --fork-session`）。
    /// 観測しているだけのセッションに続けて送るときは、必ずこれを使う。
    Fork(SessionId),
}

/// 発言に添える画像。stream-json の画像ブロック（base64）にして送る。
#[derive(Clone, PartialEq, Eq)]
pub struct ImageInput {
    /// `image/png` か `image/jpeg`。
    pub media_type: String,
    pub bytes: Vec<u8>,
}

// 画像の中身はログやテストの失敗の表示に出さない。
impl fmt::Debug for ImageInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ImageInput {{ {}, {} bytes }}",
            self.media_type,
            self.bytes.len()
        )
    }
}

/// 子プロセスの起動の設定。
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchSpec {
    pub role: SessionRole,
    /// 動かす実行役の経路。違う実行役の runtime は、起動を断る。
    pub route: ExecutorRoute,
    /// 起動元（#773）。既定は `Bot` で、利用者が画面・API から直接始める入口だけが `Manual` を入れる。
    pub started_by: crate::StartedBy,
    /// bot が仕事を送った実行として起こす（#773）。起動元とは別で、手動で始めたセッションにも付く。
    pub bot_work: bool,
    /// Deck の画面を開いている人の要求で、この1回だけ起こす（#1455）。bot の停止中も起こせるのは、これが付いた
    /// 起動だけ（[`LaunchSpec::passes_pause`]）。会話には残さない。
    pub by_person: bool,
    /// bot が始めた実行の対象のリポジトリ。枠の順番待ちから起こすときに、保護中でないかを確かめるのに使う
    /// （[`crate::StartPermit`]）。リポジトリに属さないものは `None`。
    pub bot_repos: Vec<deck_api::RepoRef>,
    /// 作業フォルダ。作業用はその Issue の worktree。
    pub cwd: PathBuf,
    /// プログラムを動かす場所が `cwd` と違うとき（Codex の専用の写し、#90）。会話に残すのは `cwd` のまま。
    /// 読むのは [`LaunchSpec::run_dir`] で、Codex の実行役と Pool の守りだけが使う。
    pub run_dir: Option<PathBuf>,
    pub start: StartFrom,
    /// 起動してすぐ送る最初の発言。
    pub prompt: Option<String>,
    pub model: Option<String>,
    /// 推論の強さ（`--effort`）。`None` は `claude` の既定。
    pub effort: Option<Effort>,
    pub permission_mode: Option<String>,
    /// 権限の確認（`can_use_tool`）をリスクの段階ごとにどう扱うか。CLI が `permission_mode` と
    /// 許可の規則で聞かないと決めた操作は Deck に届かないので、ここは届いた確認にだけ効く。既定は
    /// すべて聞く（今までの動き）。作業用のセッションだけが使う（会話用と統括 dot は確認をすべて断る）。
    /// `auto` は CLI の権限のモードが `default`・`acceptEdits` のときだけ効く（[`crate::RiskPolicy::action_in`]）。
    pub risk_policy: crate::RiskPolicy,
    /// 使ってよいツール。普通の会話用では読み取りのツールだけにする。
    pub allowed_tools: Vec<String>,
    /// 起動時にシステムプロンプトの末尾に足すファイル（dot の記憶など）。中身を読んで
    /// `--append-system-prompt` で渡す。
    pub system_prompt_files: Vec<PathBuf>,
    /// [`LaunchSpec::system_prompt_files`] の後ろに足す文（Deck が組み立てた短い案内。作業セッションに
    /// 渡す AI の構成の skill の名前など）。
    pub system_prompt_texts: Vec<String>,
    /// 新しいセッションと fork で使うセッション ID。`claude -p` は最初の入力まで ID を出さないので、
    /// Deck が決めて `--session-id` で渡す。呼ぶ側は `None` にし、[`AgentRuntime::start`] が埋める。
    /// [`crate::ProcessPool`] だけは、順番待ちの前に決めた ID を入れて中の runtime に渡す。
    pub session_id: Option<SessionId>,
    /// この起動の世代（[`LaunchGeneration`] の UUID）。起動の前に保存できるように、呼ぶ側が起動ごとに作る。Codex は
    /// これがなければ起動を断る。Claude は使わない。
    pub generation: Option<String>,
    /// このセッションで次に出す発言の `seq`。新しいセッションと fork は 1。`Resume` では、
    /// 呼ぶ側が保存済みの最後の `seq` の次を入れる（同じ `seq` は保存で断られる）。
    pub first_seq: u32,
    /// 統括 dot で、追加で読ませるフォルダ（リポジトリの clone）。ほかの役割では使わない。
    pub add_dirs: Vec<PathBuf>,
    /// `--mcp-config` に渡す値。統括 dot は Deck の窓口の JSON、作業用のセッションは利用者が足した
    /// MCP サーバーを書き出したファイルのパス（#88。サービスの PC で動くときだけ）。会話用では使わない。
    pub mcp_config: Option<String>,
    /// 作業用のセッションに `mcp_config` で渡した MCP サーバーの名前（起動の記録に入れる。値は入れない）。
    pub mcp_server_names: Vec<String>,
    /// `false` なら会話の記録を残さない（`--no-session-persistence`）。使い捨てのセッションで使う。
    pub persist_session: bool,
    /// `Resume` と `Fork` で、元のセッションの保存済みの累計。CLI の費用の累計は再開先と fork 先に
    /// 引き継がれるので、これがないと最初のターンの費用を 0 として扱い、トークンの累計は 0 から数え直す。
    pub prior_usage: Option<UsageTotal>,
    /// 別の端末で動かすとき、その端末（SSH で入って `claude` を起動する）。`None` はサービスの PC。
    /// 作業用のセッションと統括 dot が使う。`cwd` はその端末のパスになる。
    pub remote: Option<RemoteHost>,
    /// 別の端末で動かすとき、`claude` を起動する前に、その端末の `127.0.0.1` で開くのを待つポート。
    /// サービスの PC へ戻るトンネル（統括 dot の MCP）を待つのに使う。待ちきれなくても起動する。
    pub wait_ports: Vec<u16>,
    /// `claude` に足す環境変数（セッションの中の `gh` のアカウントを選ぶ `GH_CONFIG_DIR` など）。
    /// サービスの PC で動かすときだけ渡し、別の端末（`remote`）では渡さない。
    pub env: Vec<(String, String)>,
    /// 作業用のセッションが確認なしに origin へ push してよいブランチ。Deck が作業フォルダを用意した
    /// ときに作るか選んで記録したもの（`feature/<slug>` か、開いている PR のブランチ）。セッションが
    /// 起動のときに checkout しているのがこのブランチのときだけ使う（[`crate::launch_push_branch`]）。
    /// `None` なら push はいつも確認する。別の端末で動くセッションでは使わない。
    pub push_branch: Option<String>,
    /// 作業用のセッションにだけ `--plugin-dir` で渡すプラグインのフォルダ（絶対パス）。AI の構成
    /// （docs/agent-config.md）の commit ごとのフォルダの中を指す。呼ぶ側が起動の時点の `current` を
    /// 実際のフォルダに解いて渡すので、起動のあとに `current` が変わっても、このセッションの skill は
    /// 変わらない。会話用と統括 dot（skill を読まない）と、別の端末で動くセッション（パスがその端末にない）
    /// には渡さない。
    pub plugin_dirs: Vec<PathBuf>,
    /// 作業のセッションを動かす Claude のアカウント（#646）。`None` はその端末の既定のログイン（今まで
    /// どおり）。あれば `CLAUDE_CONFIG_DIR` にそのフォルダを渡し、環境のトークン
    /// （[`crate::CLAUDE_TOKEN_VARS`]）を外す。サービスの PC でも別の端末でも渡す（フォルダの道のりは、
    /// 呼ぶ側がその端末のものを入れる）。
    pub claude_account: Option<crate::ClaudeAccount>,
    /// 戻せる操作を聞かずに進める決まり（#810）。作業用のセッションで、サービスの PC で動くときだけ使う。
    /// `None` なら今までどおり（`permission_mode`・`allowed_tools`・`risk_policy` で決まる）。
    pub autonomy: Option<crate::WorkAutonomy>,
}

/// セッションを動かす別の端末。[`crate::ProcessCliLauncher`] は
/// `ssh <ssh> -- cd <cwd> && exec env … <program> <引数>` で起動し、stdin と stdout を SSH でつなぐ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHost {
    /// 端末の ID。セッションの `host` になる。
    pub host: HostId,
    /// SSH の接続先（`user@host` か `~/.ssh/config` の名前）。
    pub ssh: String,
    /// 端末の `claude` のパス。SSH のログインでは PATH が短いことがあるので、絶対パスで渡す。
    pub program: String,
    /// この端末に入る鍵と known_hosts。どちらも省くと `ssh` の既定（`~/.ssh`）に任せる。
    pub keys: SshKeys,
}

/// `ssh` に渡す鍵と known_hosts のファイル（設定の `identity_file` と `known_hosts`）。
/// 指定がなければ何も足さず、`ssh` の既定の動きのままにする。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshKeys {
    /// 秘密鍵。指定すると `-i <鍵> -o IdentitiesOnly=yes` を渡し、ほかの鍵や agent を試さない。
    pub identity_file: Option<std::path::PathBuf>,
    /// known_hosts のファイル。指定すると `-o UserKnownHostsFile=<ファイル>` を渡す。
    pub known_hosts: Option<std::path::PathBuf>,
}

impl SshKeys {
    /// 鍵と known_hosts のパスを `ssh` に渡してよいか確かめる。`-o` の値は ssh が設定の1行として読み、
    /// 空白で区切り、`%h` などのトークンと先頭の `~` を展開するので、絶対パス（先頭が `~` にならない）で、
    /// 空白・制御文字・引用符・`#` `%` `\` を含まないものだけを通す。設定の検証と同じ決まりを、引数を作る
    /// 側でも守る。
    pub fn check(&self) -> Result<(), String> {
        for (key, path) in [
            ("identity_file", &self.identity_file),
            ("known_hosts", &self.known_hosts),
        ] {
            let Some(path) = path else { continue };
            let Some(text) = path.to_str() else {
                return Err(format!("{key} のパスが UTF-8 でない"));
            };
            let bad = !path.is_absolute()
                || text
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || "\"'#%\\".contains(c));
            if bad {
                return Err(format!(
                    "{key} は空白・引用符・# % \\ を含まない絶対パスで書く: {text:?}"
                ));
            }
        }
        Ok(())
    }

    /// `ssh` に足す引数。指定がなければ空。先に [`SshKeys::check`] で確かめる。
    pub fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(file) = &self.identity_file {
            args.extend(["-i".to_string(), file.display().to_string()]);
            args.extend(["-o".to_string(), "IdentitiesOnly=yes".to_string()]);
        }
        if let Some(file) = &self.known_hosts {
            args.extend([
                "-o".to_string(),
                format!("UserKnownHostsFile={}", file.display()),
            ]);
        }
        args
    }
}

/// 起動したセッション。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedSession {
    pub id: SessionId,
    pub pid: u32,
    /// 起動する前に読めた CLI の版（#225 の③）。起動の記録（[`crate::launch_stamp`]）に入れる（#671）。
    /// 別の端末で動かすときと、読めなかったときは `None`。
    pub cli_version: Option<String>,
}

/// 権限の確認への答え。deck-service が `AttentionAnswer` の `allow`・`deny` から作る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow {
        remember: bool,
        /// 「修正して許可」で利用者が直した入力（JSON のオブジェクト）。CLI には元の入力の代わりに
        /// これを `updatedInput` で返す。`None` は見せた入力のとおり。
        updated_input: Option<serde_json::Value>,
    },
    Deny {
        message: String,
    },
    /// 期限（`deadline`）が来たので Deck が断る。CLI には deny を返し、判断待ちは期限切れ
    /// （`AttentionResolution::Expired`）として閉じる。
    Expire {
        message: String,
    },
}

/// 今は起こせない理由。bot の停止のフェンス（#1455）か、終わる途中の Codex（#90）。画面と CLI に出す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FencedWhy {
    /// bot か Deck の起動。
    Paused,
    /// 利用者の起動だが、Deck の画面からの要求ではない。
    NotScreen,
    /// bot が始めたか、bot が仕事を頼んだ会話。
    BotSession,
    /// 停止の状態を、まだ復元していない。
    Restoring,
    /// 作業フォルダを、まだ消えたと確かめていない Codex が使っている。
    Reclaiming,
}

impl fmt::Display for FencedWhy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Paused => {
                "bot の一時停止中なので、bot の作業は始められない。画面の上の「bot の一時停止」か deck-cli bot で再開してから、もう一度始める"
            }
            Self::NotScreen => {
                "bot の一時停止中に作業を始めたり、止まっている会話を起こしたりするには、Deck の画面の「作業用を始める」か、会話の発言欄を使う（API のトークンを設定した Deck に限る）。ほかの方法では、bot を再開してから、もう一度始める"
            }
            Self::BotSession => {
                "bot が始めたか、bot が仕事を頼んだ会話なので、bot の一時停止中は起こせない。bot の再開を待つか、新しい作業を始める"
            }
            Self::Restoring => {
                "Deck が起動したばかりで、bot の停止の状態をまだ読み込んでいない。少し待ってから、もう一度始める"
            }
            Self::Reclaiming => {
                "この作業フォルダを使っていた Codex を終わらせている途中なので、まだ始められない。少し待つと始められる"
            }
        })
    }
}

/// deck-agent の失敗。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentError {
    /// `claude` を起動できなかった。
    Spawn(String),
    /// 子プロセスとのやり取り（stdin・stdout）が失敗した。
    Io(String),
    /// stream-json の行を解釈できなかった。
    Protocol(String),
    /// 子プロセスが終わっている。
    Exited { code: Option<i32> },
    /// deck-agent が持っていないセッション（観測しているだけのもの、終わったもの）。
    NotOwned(SessionId),
    /// その権限の確認はもう答え済みか、存在しない。
    UnknownRequest(String),
    /// Idea の下書きを作れなかった。画面に出すので、理由だけを持つ。
    Draft(String),
    /// PR のレビューができなかった。理由だけを持つ。
    Review(String),
    /// 別の目のレビュー（[`crate::AntigravityPrReviewer`]）を、失敗でなく飛ばした（CLI がない、ログインして
    /// いない、利用の枠が切れた）。理由だけを持つ。呼ぶ側は「別の目のレビューなし（理由）」として残す。
    ReviewSkipped(String),
    /// 修正して許可した入力を受けられない（断る段階か、見せた入力より上の段階）。権限の確認は開いたまま。
    EditRefused(String),
    /// 子プロセスは終わったが、その子孫（同じプロセスグループ）の停止を確認できない。作業フォルダと実行枠は、
    /// 停止を確認できるまで再利用しない。
    DescendantsRunning,
    /// 止める信号を送っても、子プロセスの終わりを上限の時間までに確かめられない（ディスク待ちなど）。終わったと
    /// 確かめるまで、そのプロセスを手放さず、同じセッションも起こさない（[`AgentRuntime::unreaped`]）。
    NotReaped,
    /// 子を起こしたあとに、入出力の準備などが失敗した。子は存在した（あるいはまだいるかもしれない）ので、
    /// 「起動しなかった」とは扱わない。`group` は子が頭のプロセスグループ、`reaped` は止めて回収し、子孫まで
    /// いなくなったと確かめられたか（確かめられないなら登録を外さない。#773）。
    LaunchedThenFailed {
        reason: String,
        group: Option<u32>,
        reaped: bool,
    },
    /// bot の一時停止のフェンスが閉じている（#773）。実行役は動かしていない（起こした子は回収を確かめた）。
    /// 再開したあとなら、同じ起動をやり直せる。
    Fenced(FencedWhy),
    /// bot の仕事を頼んだことを保存できないので、渡さなかった（#1455）。理由だけを持つ。
    BotWorkUnrecorded(String),
    /// 標準入力への書き込みが時間の上限（[`crate::WRITE_LIMIT`]）を過ぎた。遅れて届くことがあるので、同じ発言を
    /// 自動では送り直さない（#773）。
    DeliveryUnknown,
    /// 前の書き込みが届いたか分からないままなので、書かなかった。この発言は届いていない（#773）。
    InputStuck,
    /// Codex の起動の枠が空いていない。順番待ちにはしない（#90）。
    NoSlot,
    /// Codex の枠を、手の空いているセッションか、本人の答えを待つセッションだけが持っている。Deck は止めないので、待っても空くとは
    /// 限らない。
    SlotHeldIdle(Vec<SessionId>),
    /// Codex の枠が1つもない設定。待っても起こせない。
    CodexDisabled,
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentError::Spawn(message) => write!(f, "claude を起動できない: {message}"),
            AgentError::Io(message) => write!(f, "子プロセスとのやり取りに失敗した: {message}"),
            AgentError::Protocol(message) => write!(f, "stream-json を解釈できない: {message}"),
            AgentError::Exited { code: Some(code) } => {
                write!(f, "子プロセスが終了コード {code} で終わった")
            }
            AgentError::Exited { code: None } => f.write_str("子プロセスがシグナルで終わった"),
            AgentError::NotOwned(session) => write!(f, "{session} は Deck が持つセッションでない"),
            AgentError::UnknownRequest(id) => write!(f, "権限の確認 {id} は答えられない"),
            AgentError::Draft(reason)
            | AgentError::Review(reason)
            | AgentError::EditRefused(reason) => f.write_str(reason),
            AgentError::DescendantsRunning => f.write_str(
                "子プロセスの子孫の停止を確認できない（作業フォルダと実行枠は再利用しない）",
            ),
            AgentError::NotReaped => f.write_str(
                "前のプロセスがまだ残っている（終わりを確かめるまで実行枠は空けない）。少し待ってからやり直す",
            ),
            AgentError::ReviewSkipped(reason) => write!(f, "レビューを飛ばした（{reason}）"),
            AgentError::LaunchedThenFailed { reason, .. } => {
                write!(f, "claude を起こしたあとの準備に失敗した: {reason}")
            }
            AgentError::Fenced(why @ FencedWhy::Reclaiming) => why.fmt(f),
            AgentError::Fenced(why) => write!(f, "bot_pause_fenced: {why}"),
            AgentError::BotWorkUnrecorded(reason) => {
                write!(f, "bot の仕事を頼んだことを記録できないので、渡さなかった: {reason}")
            }
            AgentError::DeliveryUnknown => f.write_str(
                "claude が入力を読まないまま時間の上限を過ぎた。届いたかは分からない（送り直していない）",
            ),
            AgentError::InputStuck => f.write_str(
                "前の入力が claude に届いたか分からないままなので、送らなかった。続けるなら、このセッションを止める",
            ),
            AgentError::NoSlot => {
                f.write_str("Codex の実行枠が空いていない。ほかの作業が終わってからやり直す")
            }
            AgentError::SlotHeldIdle(held) => {
                let held: Vec<&str> = held.iter().map(|id| id.0.as_str()).collect();
                write!(
                    f,
                    "Codex の実行枠を、発言か答えを待っているセッションが持っている（{}）。続けるか、終わらせてからやり直す",
                    held.join("、")
                )
            }
            AgentError::CodexDisabled => f.write_str("Codex の実行枠がない設定になっている"),
        }
    }
}

impl std::error::Error for AgentError {}

/// 起動を待たない実行役（Codex）が、起動のあとに知らせること。どれも、1つの世代のもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutorSignal {
    /// 準備ができた。
    Ready {
        session: SessionId,
        generation: LaunchGeneration,
        /// 提供元の会話の ID。再開に使う。
        thread_id: String,
        /// 最初の発言を渡し始めた。`false` は、なかったか、準備の途中の中断で取り消した。
        prompted: bool,
    },
    /// 準備ができなかった。最初の発言は渡していない。このあと、消えたと確かめてから `Failed` になる。Deck が
    /// 閉じ始めたあとの失敗は、知らせない。
    Refused {
        session: SessionId,
        generation: LaunchGeneration,
        reason: String,
    },
    /// 準備ができたあとに、頼まれていないのに会話を片付けることになった。`reason` は「…ので」に続く文。このあと、
    /// 消えたと確かめてから `Failed` になる。
    Broken {
        session: SessionId,
        generation: LaunchGeneration,
        reason: String,
    },
    /// [`AgentRuntime::start_turn`] の発言が受け付けられた。発言の出来事は、もう出している。
    TurnAccepted {
        session: SessionId,
        generation: LaunchGeneration,
        attempt: String,
    },
    /// [`AgentRuntime::start_turn`] の発言が断られた。始まっていないと言えるときだけ出す。会話は続けられる。
    TurnRejected {
        session: SessionId,
        generation: LaunchGeneration,
        attempt: String,
        /// 相手の文。秘密を伏せていないので、残す前に伏せる。
        reason: String,
    },
    /// 開いている承認の、選べる答えが変わった。安全な側に遅れることがある（減ったことを知らせる前でも、選べない答えは
    /// 送らない）。
    ApprovalChoices {
        attention: AttentionId,
        generation: LaunchGeneration,
        choices: Vec<ApprovalChoice>,
    },
}

/// deck-service が呼ぶ窓口。Deck が起動したセッション（Owned）だけを扱う。
///
/// 出来事（状態の変化、発言、途中経過、ターンの終わり、権限の確認）は [`AgentRuntime::drain_events`] で
/// 受け取り、deck-service が `MessageDelta` 以外を deck-store に記録する。権限の確認は
/// `AttentionOpened`（`kind = permission`）として届く。deck-service のテストは
/// [`crate::fake::FakeAgentRuntime`] に差し替える。
pub trait AgentRuntime: Send {
    /// `claude -p` は最初の入力まで何も出さない（`system init` も出ない）ので、セッション ID は
    /// Deck が決めて `--session-id` で渡す。`Resume` では元の ID をそのまま使う。Codex は、準備ができるのを待たずに
    /// 戻る。できたか、断られたかは [`AgentRuntime::drain_signals`] で知らせる。
    fn start(&mut self, spec: LaunchSpec) -> Result<StartedSession, AgentError>;
    /// 作業中に送ると、今のターンのあとに処理する（`SendOutcome::queued`）。Codex は、作業中なら断る。
    fn send(&mut self, session: &SessionId, text: &str) -> Result<SendOutcome, AgentError>;
    /// 手の空いた Codex の会話で、次のターンを始める。`attempt` は、呼ぶ側が決めたこの試行の ID。
    ///
    /// `Err` は、何も渡していないと言えるときだけ返す（準備の前、手が空いていない、終わる途中）。`Ok` の後の結果は
    /// [`ExecutorSignal::TurnAccepted`] か [`ExecutorSignal::TurnRejected`] で返る。どちらも出ないまま会話が
    /// `Interrupted` になれば、届いたか分からない（閉じる途中だけは、その後に届くことがある）。応答が期限までに
    /// 来なければ、会話を終わらせる。
    fn start_turn(
        &mut self,
        session: &SessionId,
        _text: &str,
        _attempt: &str,
    ) -> Result<(), AgentError> {
        Err(AgentError::NotOwned(session.clone()))
    }
    /// [`AgentRuntime::start_turn`] を今呼べるか。子が終わったばかりのときは、`true` でも `Err` になることがある。
    fn can_start_turn(&self, _session: &SessionId) -> bool {
        false
    }
    /// 画像を添えて送る。ほかは [`AgentRuntime::send`] と同じ。
    fn send_with_images(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError>;
    /// [`AgentRuntime::send_with_images`] を、標準入力への書き込みを待つ上限を決めて行う（続けて渡す発言を合計で
    /// 抑えるため、#773）。上限を持たない実装は、同じに送る。
    fn send_within(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
        _limit: Duration,
    ) -> Result<SendOutcome, AgentError> {
        self.send_with_images(session, text, images)
    }
    /// 「今すぐ伝える」（#487）。作業中なら、今の操作を終わらせて、この発言に答えさせる。まだプロセスへ
    /// 渡していない発言があっても、追い越す。動いているプロセスがないか、空いていれば [`AgentRuntime::send_with_images`] と同じ。
    /// 作業中に呼ぶのは、[`AgentRuntime::can_send_now`] が `true` のときだけにする。
    fn send_now(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.send_with_images(session, text, images)
    }
    /// 作業中のセッションへ、今 [`AgentRuntime::send_now`] で割り込めるか。割り込む渡し方を持たない実装は `false`
    /// で、呼ぶ側は順番待ちに並べる（実装へ直接渡すと、順番待ちの一覧に出ず、取り消せない）。
    fn can_send_now(&self, _session: &SessionId) -> bool {
        false
    }
    /// 動いている作業の会話の CLI が持つ技能と独自のコマンド（組み込みは除く、#2431）。終わった会話、
    /// 起こしていない会話、CLI の答えがまだか読めなかった会話は `None`。
    fn skills(&self, _session: &SessionId) -> Option<Vec<SessionSkill>> {
        None
    }
    /// Deck の画面を開いている人の発言を渡す（#1455）。`now` なら [`AgentRuntime::send_now`]、ほかは
    /// [`AgentRuntime::send`] と同じで、違うのは、止まっている会話を bot の停止中も起こせることだけ。
    /// 順番待ちを持たない実装は、同じに送る。
    fn send_by_person(
        &mut self,
        session: &SessionId,
        text: &str,
        now: bool,
    ) -> Result<SendOutcome, AgentError> {
        match now {
            true => self.send_now(session, text, &[]),
            false => self.send(session, text),
        }
    }
    /// 画面の人のものではない利用者の発言を渡す。呼ぶ側が、その後ろに画面の人の発言を持っているので、bot の停止中も
    /// 起こす（#1455）。すぐ起こせずに待つ間は、[`Self::note_person_waits`] で知らせたのと同じに扱う。
    fn send_before_person(
        &mut self,
        session: &SessionId,
        text: &str,
    ) -> Result<SendOutcome, AgentError> {
        self.send_by_person(session, text, false)
    }
    /// 起きる順番か、前のプロセスが消えるのを待っている会話に、呼ぶ側が画面の人の発言を持っている（`waits`）か、もう
    /// 持っていないかを知らせる（#1455）。持っている間は、bot の停止中も順番が来たら起こす。画面の人の発言か作業を
    /// プールが持って並んでいる会話と、並んでいない会話では、何も変えない。
    fn note_person_waits(&mut self, _session: &SessionId, _waits: bool) {}
    /// 前の書き込みが届いたか分からないまま（[`AgentError::DeliveryUnknown`]）の実行か。その実行には書かず、待機に
    /// よる終了の対象にもしない（#773）。あとから出来事が届いても戻らない。
    fn write_unknown(&self, _session: &SessionId) -> bool {
        false
    }
    /// セッションの実行に「bot の仕事を受けた」と記録する（#773）。bot の文を渡す直前に呼ぶ。停止の確認対象に
    /// 入り、その世代の実行が終わったと確かめるまで消えない。プロセスが止まっていれば、次に起こす実行に付く。
    /// 停止ポートにつながない実装は何もしない。
    fn mark_bot_work(&mut self, _session: &SessionId) -> Result<(), AgentError> {
        Ok(())
    }
    /// 待機中で、最後の動きから `min_idle_secs` たっていれば、プロセスだけを終わらせる（#773）。終わらせたら
    /// `true`。セッションは残り、次の送信で続きから起きる。処理中・確認待ち・答え待ち・届いたか分からない
    /// 書き込みのある実行は終わらせない。結果は停止の証拠にしない（証拠は停止ポートから取る）。
    ///
    /// Codex はプロセスだけを止められないので、会話に終わりを頼み、待たずに `false` を返す（#90）。
    fn stop_if_idle(
        &mut self,
        _session: &SessionId,
        _min_idle_secs: u32,
    ) -> Result<bool, AgentError> {
        Ok(false)
    }
    /// 順番待ちから bot の実行を起こしてよいかを聞く先を決める（#773）。順番待ちを持たない実装は何もしない。
    fn set_start_permit(&mut self, _permit: std::sync::Arc<dyn crate::StartPermit>) {}
    fn answer_permission(
        &mut self,
        session: &SessionId,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), AgentError>;
    /// 答えを待っている権限の確認を、答えがなければ保留にして、あとから通してよいか（#841）。コマンドの動く
    /// フォルダが分かり、Deck が中身を読めたものだけ。
    fn may_hold(&self, _session: &SessionId, _request_id: &str) -> bool {
        false
    }
    /// 今のターンを止める。セッションは続けて使える。
    fn interrupt(&mut self, session: &SessionId) -> Result<(), AgentError>;
    /// プロセスを終わらせ、終わりを回収する。
    ///
    /// 権限の確認の `AttentionResolved` は deck-agent が出す（答えたとき、中断やプロセスの終了で
    /// 取り下げたとき）。deck-service は自分で `AttentionResolved` を作らず、この出来事を記録する。
    /// [`ApprovalSender`] で答えた分と期限にした分は出ない（答えを保存した側が記録する）。
    ///
    /// [`crate::ProcessPool`] の Codex では、`Ok` は「終わりを頼んだ」（[`Self::begin_close`]）。
    fn close(&mut self, session: &SessionId) -> Result<(), AgentError>;
    /// `spec` の Codex を、今起こせるか。起こさずに、[`Self::start`] が子を起こす前に見ることを全部見て、枠を空ける。
    /// 作業フォルダは、まだ決まっていなくてよい。
    fn codex_room(&mut self, _spec: &LaunchSpec) -> Result<(), AgentError> {
        Err(AgentError::CodexDisabled)
    }
    /// 終わりを頼むだけで、待たない。終わったことは、出来事（`Done`・`Failed`）で知らせる。待たない終わらせ方を持たない
    /// 実装（Claude）は、[`Self::close`] と同じ。
    fn begin_close(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.close(session)
    }
    /// いくつかのセッションをまとめて終わらせる。穏やかな終わりを待つ時間を分け合うので、裏の作業があって自分で
    /// 終わらないプロセスが多くても、その時間は1つ分で済む（#1237）。CLI の runtime は、いくつあっても約20秒までに戻る。
    /// それまでに終わりを確かめられなかったものは `Err` で、「回収待ち」（[`Self::unreaped`]）に残る。返す値は、渡した順の
    /// 結果。
    fn close_all(&mut self, sessions: &[SessionId]) -> Vec<Result<(), AgentError>> {
        sessions.iter().map(|session| self.close(session)).collect()
    }
    /// 版を切り替える前に、操作の切れ目で一時停止するように頼む・やめる（#1237）。何度付けても同じ。プロセスを
    /// 持たないセッション（止めたもの、順番待ち）では何もしない。
    fn set_pausing(&mut self, _session: &SessionId, _pausing: bool) -> Result<(), AgentError> {
        Ok(())
    }
    /// 今の様子。プロセスを持たないセッションは `None`。
    fn pause_view(&self, _session: &SessionId) -> Option<crate::PauseView> {
        None
    }
    /// 前に呼んでから、一時停止で止まった知らせを全部取り出す。プロセスを終わらせたあとも、取り出すまで残る。
    fn take_stops(&mut self) -> Vec<crate::PauseStop> {
        Vec::new()
    }
    /// 順番待ちのうち、発言がまだメモリにしかないセッション（新しい会話の最初の指示と、止めた会話への発言）。
    /// サービスを止めると、[`AgentRuntime::take_waiting`] で取り出せるもののほかは失われる。
    fn unstarted_sessions(&self) -> Vec<SessionId> {
        Vec::new()
    }
    /// 止めた会話に渡そうとして、順番を待っている発言を取り出す。会話は止めたままに戻る。続きから起こせない
    /// 新しい会話の最初の指示、許可と一緒に持つ bot の発言、起こしたが渡しきれていない発言は、取り出さない。
    /// 会話の記録の状態は変えないので、サービスを止める直前にだけ使う。
    fn take_waiting(&mut self) -> Vec<crate::WaitingMessages> {
        Vec::new()
    }
    /// 利用者が終わらせたが、プロセスが消えるのを待っている会話を、待たずに終わったものとして出す（次の
    /// [`AgentRuntime::drain_events`] で出る）。もう持っている会話に数えない。プロセスは止め続ける。サービスを
    /// 止める直前にだけ使う（次の版が、続きのある会話と取り違えないように）。
    fn finish_closing(&mut self) {}
    /// 上限に届いて待っているものがあるとき、置き忘れの裏の作業を持つプロセスを1つ止める。止めたら `true`。上限を
    /// 持たない実装は `false`。
    fn stop_leftover(&mut self) -> bool {
        false
    }
    /// 最後に終わらせたプロセスの子孫が、裏の作業も含めて1つも残っていないと確かめたか（実行ごとの cgroup がある
    /// ときだけ言える。#1237）。動いているセッションでは `false`。
    fn left_nothing(&self, _session: &SessionId) -> bool {
        false
    }
    /// 前に呼んでから届いた出来事を、届いた順に取り出す。呼ぶ間隔は deck-service が決める
    /// （途中経過をまとめる間隔もこれで決まる）。記録の時刻は deck-service が `commit` に渡す時刻になる。
    fn drain_events(&mut self) -> Vec<DeckEvent>;
    /// 前に呼んでから届いた実行の記録（スパン、#160）。出来事とは別に保存する。記録を作らない実装は空。
    fn drain_spans(&mut self) -> Vec<deck_api::TraceSpan> {
        Vec::new()
    }
    /// 前に呼んでから届いた、Claude の利用枠の知らせ（#1223）。[`AgentRuntime::drain_events`] のあとに呼べば、
    /// 取り出した出来事より前に届いた知らせがそろう。プロセスを終わらせたあとも、取り出すまで残る。知らせない
    /// 実装は空。
    fn drain_limits(&mut self) -> Vec<crate::LimitSeen> {
        Vec::new()
    }
    /// 前に呼んでから届いた、実行役からの合図（#90 設計 v2.9l 7.4）。[`AgentRuntime::drain_events`] のあとに呼ぶ：
    /// 合図より前に出た出来事を取り出すまで、その合図は出ない。知らせない実装は空。
    fn drain_signals(&mut self) -> Vec<ExecutorSignal> {
        Vec::new()
    }
    /// 子プロセスが動いているセッションと、起こす順番を待っているセッション（終わったものは含まない）。
    /// 待機中のセッションは出来事を出さないので、deck-service はこの一覧と
    /// [`AgentRuntime::parked_sessions`] を定期的に観測して `freshness` を保つ。
    fn live_sessions(&self) -> Vec<SessionId>;
    /// プロセスを止めてあり、次の送信で続きから起こすセッション。
    fn parked_sessions(&self) -> Vec<SessionId> {
        Vec::new()
    }
    /// ターンの外で裏の作業（コマンド、サブエージェント）が動いているセッション（#807）。プロセスを
    /// 終わらせると裏の作業が失われる。数えない実装は空。
    fn background_sessions(&self) -> Vec<SessionId> {
        Vec::new()
    }
    /// 待機しているセッションのプロセスだけを、無操作の上限を待たずに止める（#807）。会話は残り、次の送信で続きから
    /// 起こす。ターンの途中か裏の作業が動いているとき、プロセスを止めて再開できない実装では、何もせず
    /// `false`。
    fn park(&mut self, _session: &SessionId) -> bool {
        false
    }
    /// 止めたか起動に失敗したが、プロセスが終わったと確かめられていないセッション（[`AgentError::NotReaped`]・
    /// [`AgentError::DescendantsRunning`]）。終わりの出来事があるときは、[`AgentRuntime::drain_events`] で渡し終える
    /// まで外さない。プロセスを持たない実装は空。
    fn unreaped(&self) -> Vec<SessionId> {
        Vec::new()
    }
    /// セッションを動かす実行役の名前（[`crate::Executor::name`]）。起動の記録に残す。包む runtime は
    /// 中のものに任せる（既定を持たせないのは、包むときに任せ忘れて別の名前を残さないため）。
    fn executor_name(&self) -> &'static str;
    /// bot の一時停止のフェンス（#773）。包む runtime は中のものに任せる。停止ポートにつながない実装は、いつも
    /// 開いている。
    fn fence(&self) -> crate::Fence {
        crate::Fence::Open
    }
    /// このセッションに送ると、順番を待たずに処理が始まる。持っていないセッションなら、新しく起こしても
    /// 順番を待たない。
    fn can_run_now(&self, _session: &SessionId) -> bool {
        true
    }
    /// 承認の答えの送り口を取る（Codex 用。`answer_permission` は Claude 互換経路として変えない）。取った後は、
    /// この runtime のロックを放してから送れる。既定は、この経路を持たない実行役への誤配線なので断る。
    fn approval_sender(
        &mut self,
        _route: ExecutorRoute,
        _session: &SessionId,
        _generation: LaunchGeneration,
    ) -> Result<Box<dyn ApprovalSender>, ApprovalAnswerErrorKind> {
        Err(ApprovalAnswerErrorKind::WrongRoute)
    }
    /// 人の承認の回答（v2.9 §3.1）。返信を書き終えるまで待つので、runtime のロックを持つ呼び出しは
    /// [`Self::approval_sender`] を使う。
    fn answer_approval(
        &mut self,
        answer: ApprovalAnswer,
    ) -> Result<ApprovalAnswerOutcome, ApprovalAnswerError> {
        self.approval_sender(answer.route, &answer.session, answer.generation)
            .map_err(ApprovalAnswerError::not_needed)?
            .answer(answer)
    }
    /// 承認の期限処理（v2.9 §3.3）。待ち方は [`Self::answer_approval`] と同じ。Claude の期限は既存の
    /// `answer_permission(Expire)`。
    fn expire_approval(
        &mut self,
        expiry: ApprovalExpiry,
    ) -> Result<ApprovalExpiryOutcome, ExpireApprovalError> {
        self.approval_sender(expiry.route, &expiry.session, expiry.generation)
            .map_err(|kind| {
                ExpireApprovalError::not_needed(match kind {
                    ApprovalAnswerErrorKind::WrongRoute => ExpireApprovalErrorKind::WrongRoute,
                    _ => ExpireApprovalErrorKind::StaleGeneration,
                })
            })?
            .expire(expiry)
    }
    /// 承認要求の操作指紋と、消費済み印の件数の観測。持たない実行役は `None`。
    fn approval_fingerprint(&self, _session: &SessionId, _request_id: &str) -> Option<String> {
        None
    }
    /// いま動いている起動世代。持たない実行役は `None`。
    fn generation(&self, _session: &SessionId) -> Option<LaunchGeneration> {
        None
    }
}

/// 1つの起動世代の、承認の答えの送り口（#90 設計 v2.9l 4.1）。取った時の世代にだけ送る。後で同じセッションを起こし
/// 直しても、新しい世代には届かない。
pub trait ApprovalSender: Send {
    /// 答えを保存する前の検査。状態を変えない。返す証票は [`ApprovalAnswer::stamp`] に入れる。
    fn validate(&self, answer: &ApprovalAnswer) -> Result<ApprovalStamp, ApprovalValidationError>;
    /// いま選べる答え。空は、答え終えたか、知らない要求。混んでいて見られなければ `Unavailable`。
    fn choices(&self, request_id: &str) -> Result<Vec<ApprovalChoice>, ApprovalValidationError>;
    /// 人の答えを送る。書き終えるか、待つ上限まで戻らない。
    fn answer(&self, answer: ApprovalAnswer) -> Result<ApprovalAnswerOutcome, ApprovalAnswerError>;
    /// 期限になった要求を断る。待ち方は [`Self::answer`] と同じ。
    fn expire(&self, expiry: ApprovalExpiry) -> Result<ApprovalExpiryOutcome, ExpireApprovalError>;
}

/// 1フレームの書込み結果。承認の送達を `written` / `not_sent` / `unknown` に分けるための情報。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameWrite {
    /// 対象フレーム全体を書き終えた。
    Complete,
    /// 0バイトであることが確定している（書込み経路の障害）。
    ZeroBytes,
    /// 一部だけ書いた。
    Partial,
    /// 0バイトも完全書込みも証明できない。
    Unknown,
}

/// 起動した子プロセス。stdin 側と stdout 側を別の値にして、出力を読んで待っているあいだも、
/// 別のスレッドから中断や権限への答えを書けるようにする。
pub struct CliChild<W, R> {
    pub pid: u32,
    pub stdin: W,
    pub stdout: R,
}

/// 子プロセスの終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessExit {
    /// 終了コード。シグナルで終わったときは `None`。
    pub code: Option<i32>,
}

/// 子プロセスの標準入力。1行が stream-json の1件。捨てると閉じ、CLI は入力の終わりを受けて、今のターンのあとに
/// 終わる（穏やかな終わらせ方）。子が読まないと書き込みは止まるので、書くのは専用のスレッドだけにする（#773）。
pub trait CliInput: Send {
    fn write_line(&mut self, line: &str) -> Result<(), AgentError>;
    /// 承認の返信用。書込みの結果を、0バイト確定・一部・不明に分けて返す。既定は、成功なら `Complete`、
    /// 失敗なら 0バイトを証明できないので `Unknown`（0バイトと仮定しない）。
    fn write_frame(&mut self, line: &str) -> FrameWrite {
        match self.write_line(line) {
            Ok(()) => FrameWrite::Complete,
            Err(_) => FrameWrite::Unknown,
        }
    }
}

/// 子プロセスそのもの（終わらせる・終わりを待つ）と、まだ渡していない標準入力。
///
/// 本物の実装は `std::process::Child` をここに持つ。`Child` は drop しても終わりを待たないので、
/// 終わったプロセスは必ず [`CliWriter::try_wait`] で回収する（ゾンビを残さない）。
pub trait CliWriter: Send {
    /// 標準入力を取り出す。1度だけ渡し、あとは `None`。監督（下の操作）と別のロックで持てるように分ける。
    fn take_input(&mut self) -> Option<Box<dyn CliInput>>;
    /// プロセスをすぐ終わらせる。終わりの回収は `try_wait` で行う。
    fn kill(&mut self) -> Result<(), AgentError>;
    /// 終わっていればその終わり方、まだ動いていれば `None`。待たない。
    fn try_wait(&mut self) -> Result<Option<ProcessExit>, AgentError>;
    /// 終わるまで、上限なく待つ。止める信号でも消えない子で止まるので、runtime は使わず `try_wait` を繰り返す。
    fn wait(&mut self) -> Result<ProcessExit, AgentError>;
    /// 子孫（子プロセスが始めたプロセス）が、この実行に1つも残っていないと確かめたか。確かめられなければ `false`
    /// （止まったと仮定しない）。まとまりを持たない実行（別の端末の ssh）は、手元で確かめる相手がいないので `true`。
    ///
    /// 子孫が消えるまで待つ実行役（[`crate::Executor::supervise_descendants`]）の、終わりと実行枠の解放に使う。
    /// 停止の証拠（[`ExitProof`](crate::ExitProof)）は、これではなく [`CliWriter::group_empty`] だけが作る。
    fn descendants_gone(&mut self) -> bool {
        self.process_group().is_none() || self.group_empty() == Some(true)
    }
    /// 子が頭のプロセスグループ（起動時に自分のグループにしたもの）。持たない実装は `None`
    /// （子孫の終了を確かめられないので、停止の証拠は作れない。#773）。
    fn process_group(&self) -> Option<u32> {
        None
    }
    /// 実行の全員（子孫を含む）をすぐ終わらせる。まとまりを持たない実装は直接の子だけ。直接の子を回収した
    /// あとで、残りに安全に送れない実装は `Err` を返す（番号の使い回しで、別の実行に届くため）。
    fn kill_group(&mut self) -> Result<(), AgentError> {
        self.kill()
    }
    /// これから終わらせる。このあとに直接の子を回収するときは、その前に残りの子孫も止める（直接の子が自分で
    /// 終わるのは待つ）。まとまりを持たない実装は何もしない。
    fn begin_stop(&mut self) {}
    /// 実行に生きたプロセスが1つも残っていないか。`None` は確かめられない。
    fn group_empty(&self) -> Option<bool> {
        None
    }
    /// 停止状態で起こした子（[`CliLauncher::launch_held`]）の開始を許可する。実行役のプログラムはここから
    /// 動き出す。最初から動いている子は何もしない。
    fn release(&mut self) -> Result<(), AgentError> {
        Ok(())
    }
}

/// [`CliLauncher::launch_held`] の失敗。
#[derive(Debug)]
pub struct LaunchFailure<W> {
    pub error: AgentError,
    /// 起こしたが、止めて回収したと確かめられなかった子。呼ぶ側が持ち続けて確かめ直す（番号だけで見張ると、
    /// 使い回された別のプロセスを見る）。
    pub child: Option<Box<W>>,
}

/// [`CliLauncher::launch_held`] の結果。
pub type HeldChild<W, R> = Result<CliChild<W, R>, LaunchFailure<W>>;

impl<W> From<AgentError> for LaunchFailure<W> {
    fn from(error: AgentError) -> Self {
        Self { error, child: None }
    }
}

/// 子プロセスの stdout。
pub trait CliReader: Send {
    /// 次の1行。プロセスが stdout を閉じたら `Ok(None)`。
    fn read_line(&mut self) -> Result<Option<String>, AgentError>;
}

/// 子プロセスを起動する。本物は実行役（既定は `claude`）を起動し、deck-agent のテストでは
/// [`crate::fake::FakeCliLauncher`] に差し替える。
pub trait CliLauncher: Send + Sync {
    type Writer: CliWriter;
    type Reader: CliReader;
    /// [`CliLauncher::launch`] が起動する実行役（[`crate::Executor`]）。[`crate::ClaudeRuntime`] は
    /// これでセッションの状態（出力の読み方）を作るので、`launch` と同じ実行役を返すこと。
    /// 別の起動役を包むものは、中身の `executor()` をそのまま返す。
    fn executor(&self) -> &dyn crate::Executor;
    fn launch(&self, spec: &LaunchSpec)
    -> Result<CliChild<Self::Writer, Self::Reader>, AgentError>;
    /// 実行役のプログラムを動かさずに、OS の監督下（プロセスグループの頭で、停止した状態）へ置いた子を返す。
    /// 呼ぶ側は、フェンスの確認など開始してよいかの確定をしてから [`CliWriter::release`] で動かす。止められない
    /// 起動役は、最初から動いている子を返す（既定は [`CliLauncher::launch`] と同じ）。
    fn launch_held(&self, spec: &LaunchSpec) -> HeldChild<Self::Writer, Self::Reader> {
        Ok(self.launch(spec)?)
    }
    /// 検査を通った内容（[`crate::PreparedLaunch`]）だけから、[`CliLauncher::launch_held`] と同じく止めたまま起こす。
    /// 引数も環境も `spec` と親からは取らない。`spec` から組み立てる道に黙って戻らないよう、できない起動役は断る（既定）。
    fn launch_prepared(
        &self,
        _spec: &LaunchSpec,
        _prepared: &crate::PreparedLaunch,
    ) -> HeldChild<Self::Writer, Self::Reader> {
        let error = "この起動役は、検査を通った内容だけからは起こせない";
        Err(AgentError::Spawn(error.into()).into())
    }
    /// `spec` の子を、開始を許可するまで動かさずに OS の監督下へ置けるか。置けない起動役（別の端末の ssh、
    /// unix でない環境）は `false`。その起動は、停止のフェンスが開いていると確かめる区間の中で行い、停止の証拠は
    /// 出せない実行として登録する。既定は `true`（試験用の起動役）。
    fn can_hold(&self, _spec: &LaunchSpec) -> bool {
        true
    }
    /// `spec` の子の終わりを、何を単位に確かめられるか。起動の前に決まり、変わらない。停止ポートへの登録に
    /// 渡す（#773）。別の起動役を包むものは、中身の `supervision()` をそのまま返す。
    fn supervision(&self, _spec: &LaunchSpec) -> crate::Supervision {
        crate::Supervision::ProcessWide
    }
    /// `spec` を起動する実行役の CLI の版（#225 の③）。分からなければ `None`（起動は止めない）。
    /// 別の起動役を包むものは、中身の `cli_version()` をそのまま返す。
    fn cli_version(&self, _spec: &LaunchSpec) -> Option<String> {
        None
    }
}
