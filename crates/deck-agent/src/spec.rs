//! 役割ごとの起動の設定。

use std::path::PathBuf;

use deck_api::{HostId, SessionRole};

use crate::{LaunchSpec, StartFrom};

/// 普通の会話用のセッションで使えるツール。読み取りだけ。
///
/// [`crate::ProcessCliLauncher`] は役割が `chat` なら、`LaunchSpec::allowed_tools` のうち
/// ここに含まれるものだけを使えるようにする。呼ぶ側が書き換えのツールを入れても使えない。
pub const CHAT_TOOLS: [&str; 3] = ["Read", "Glob", "Grep"];

/// 統括 dot が使える MCP のツール。サービスの MCP サーバーの名前は [`DECK_MCP_SERVER`] にする。
///
/// `deck_state`・`deck_work`・`read_session`・`read_slack` は読むだけ（`read_slack` はサービスが Slack を
/// 設定しているときだけ出す）。`post_to_gateway` は窓口（Duet・Muse など）への質問と報告を残すだけで、
/// Deck の状態は変えない。残りは Deck への書き込みで、利用者の承認を挟むかは
/// サービスが企画の設定で決める（CLI の権限の確認では止めない）。
pub const COORDINATOR_MCP_TOOLS: [&str; 15] = [
    "mcp__deck__deck_state",
    "mcp__deck__deck_work",
    "mcp__deck__read_session",
    "mcp__deck__read_slack",
    "mcp__deck__create_track",
    "mcp__deck__move_track",
    "mcp__deck__start_track_session",
    "mcp__deck__send_to_session",
    "mcp__deck__create_issue",
    "mcp__deck__review_idea",
    "mcp__deck__ask_user",
    "mcp__deck__supersede_asks",
    "mcp__deck__request_go_ahead",
    "mcp__deck__enqueue_pr",
    "mcp__deck__post_to_gateway",
];

/// 作業用のセッションで、権限の確認（分類器と Deck の判断待ち）を通さずに使ってよい開発のコマンド。
///
/// 作業用のセッションは `--permission-mode auto` で動き、分類器が通さなかったツールは Deck の判断待ちに
/// なる。答えられるのは利用者だけなので、利用者がいないと止まる。作業フォルダ（worktree）の中で毎回
/// 使う、ビルド・試験・手元の git・PR の読み書きは、ここで先に許して止まらないようにする。
///
/// 外へ出ていくもの（`git push`、`gh api`）と、任意のコードを動かす汎用のもの（`python3`、`node`、
/// `sh`）、作業フォルダの外を消せるもの（`rm`、`find`）は入れない。ビルドや試験のコマンド（`cargo`、
/// `just`）は作業フォルダの中身を実行しうるが、作業用セッションの前提として許す。それ以外は分類器に任せ、通らなければ
/// 判断待ちになる（待つ上限を過ぎたら Deck が断って先へ進ませる）。
///
/// `git push` だけは、Deck が作業のために用意して記録したブランチ（[`LaunchSpec::push_branch`]）を、
/// 起動のときにも checkout しているときに限り、名前で書いた決まった形を起動のときに足す
/// （[`crate::own_push_rules`]。サービスの PC で動くセッションだけ）。force の push、ほかのブランチ、
/// develop・main などの統合ブランチへの push は入らない。
pub const WORK_TOOLS: [&str; 37] = [
    "Bash(cargo:*)",
    "Bash(just:*)",
    "Bash(rustup show:*)",
    "Bash(swift build:*)",
    "Bash(swift test:*)",
    "Bash(git status:*)",
    "Bash(git diff:*)",
    "Bash(git log:*)",
    "Bash(git show:*)",
    "Bash(git blame:*)",
    "Bash(git rev-parse:*)",
    "Bash(git ls-files:*)",
    "Bash(git branch:*)",
    "Bash(git add:*)",
    "Bash(git commit:*)",
    "Bash(git restore:*)",
    "Bash(git stash:*)",
    "Bash(git fetch:*)",
    "Bash(git pull:*)",
    "Bash(git rebase:*)",
    "Bash(git merge:*)",
    "Bash(git checkout:*)",
    "Bash(git switch:*)",
    "Bash(gh pr view:*)",
    "Bash(gh pr list:*)",
    "Bash(gh pr diff:*)",
    "Bash(gh pr checks:*)",
    "Bash(gh pr create:*)",
    "Bash(gh pr edit:*)",
    "Bash(gh pr comment:*)",
    "Bash(gh issue view:*)",
    "Bash(gh issue list:*)",
    "Bash(gh run view:*)",
    "Bash(gh run list:*)",
    "Bash(ls:*)",
    "Bash(wc:*)",
    "Bash(grep:*)",
];

/// Deck の MCP サーバーの名前。
pub const DECK_MCP_SERVER: &str = "deck";

impl LaunchSpec {
    fn new(role: SessionRole, cwd: PathBuf) -> Self {
        Self {
            role,
            started_by: crate::StartedBy::default(),
            bot_work: false,
            bot_repos: Vec::new(),
            cwd,
            start: StartFrom::New,
            prompt: None,
            model: None,
            effort: None,
            permission_mode: None,
            risk_policy: crate::RiskPolicy::default(),
            allowed_tools: Vec::new(),
            system_prompt_files: Vec::new(),
            system_prompt_texts: Vec::new(),
            session_id: None,
            first_seq: 1,
            add_dirs: Vec::new(),
            mcp_config: None,
            mcp_server_names: Vec::new(),
            persist_session: true,
            prior_usage: None,
            remote: None,
            wait_ports: Vec::new(),
            env: Vec::new(),
            push_branch: None,
            plugin_dirs: Vec::new(),
            claude_account: None,
        }
    }

    /// セッションが動く端末。別の端末で動かすならその端末、そうでなければ `local`。
    pub fn host_or(&self, local: &HostId) -> HostId {
        self.remote
            .as_ref()
            .map_or_else(|| local.clone(), |remote| remote.host.clone())
    }

    /// 統括 dot 用。[`CHAT_TOOLS`] と Deck の MCP のツール（[`COORDINATOR_MCP_TOOLS`]）だけを持つ。
    /// ファイルと GitHub を直接は書き換えられない。
    pub fn coordinator(cwd: impl Into<PathBuf>) -> Self {
        let mut spec = Self::new(SessionRole::Coordinator, cwd.into());
        spec.allowed_tools = CHAT_TOOLS.iter().map(|tool| tool.to_string()).collect();
        spec
    }

    /// 作業用。権限のモードは利用者の設定に従い、[`WORK_TOOLS`] は確認なしで使え、ほかの確認が要る
    /// 操作は判断待ちになる。
    pub fn work(cwd: impl Into<PathBuf>) -> Self {
        let mut spec = Self::new(SessionRole::Work, cwd.into());
        spec.allowed_tools = WORK_TOOLS.iter().map(|tool| tool.to_string()).collect();
        spec
    }

    /// 普通の会話用。[`CHAT_TOOLS`] だけを持ち、リポジトリを書き換えない。
    pub fn chat(cwd: impl Into<PathBuf>) -> Self {
        let mut spec = Self::new(SessionRole::Chat, cwd.into());
        spec.allowed_tools = CHAT_TOOLS.iter().map(|tool| tool.to_string()).collect();
        spec
    }
}
