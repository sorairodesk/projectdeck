//! 役割ごとの起動の設定。

use std::path::{Path, PathBuf};

use deck_api::{HostId, SessionRole};

use crate::{ExecutorRoute, LaunchSpec, StartFrom, StartedBy};

/// 普通の会話用のセッションで使えるツール。読み取りだけ。
///
/// [`crate::ProcessCliLauncher`] は役割が `chat` なら、`LaunchSpec::allowed_tools` のうち
/// ここに含まれるものだけを使えるようにする。呼ぶ側が書き換えのツールを入れても使えない。
pub const CHAT_TOOLS: [&str; 3] = ["Read", "Glob", "Grep"];

/// 統括 dot が使える MCP のツール。サービスの MCP サーバーの名前は [`DECK_MCP_SERVER`] にする。
///
/// `deck_state`・`deck_work`・`read_session`・`read_slack` は読むだけ（`read_slack` はサービスが Slack を
/// 設定しているときだけ出す）。`report_deck_issue` は、動いている版のリポジトリを持つ企画があるときだけ出す。`collect_release_material` は、マージキューを設定したリポジトリがあるときだけ出し、利用者への判断待ちを頼むだけ。`post_to_gateway` は窓口（Duet・Muse など）への質問と報告を残すだけで、
/// Deck の状態は変えない。残りは Deck への書き込みで、利用者の承認を挟むかは
/// サービスが企画の設定で決める（CLI の権限の確認では止めない）。
pub const COORDINATOR_MCP_TOOLS: [&str; 17] = [
    "mcp__deck__deck_state",
    "mcp__deck__deck_work",
    "mcp__deck__read_session",
    "mcp__deck__read_slack",
    "mcp__deck__create_track",
    "mcp__deck__move_track",
    "mcp__deck__start_track_session",
    "mcp__deck__send_to_session",
    "mcp__deck__create_issue",
    "mcp__deck__report_deck_issue",
    "mcp__deck__review_idea",
    "mcp__deck__ask_user",
    "mcp__deck__supersede_asks",
    "mcp__deck__request_go_ahead",
    "mcp__deck__enqueue_pr",
    "mcp__deck__post_to_gateway",
    "mcp__deck__collect_release_material",
];

/// 作業用のセッションで、権限の確認（分類器と Deck の判断待ち）を通さずに使ってよい開発のコマンド。
///
/// 作業用のセッションは `--permission-mode auto` で動き、分類器が通さなかったツールは Deck の判断待ちに
/// なる。答えられるのは利用者だけなので、利用者がいないと止まる。作業フォルダ（worktree）の中で毎回
/// 使う、ビルド・試験・手元の git・PR の読み書きは、ここで先に許して止まらないようにする。
///
/// 規則は前からの一致なので、`:*` を付けると後ろにどんな旗でも足せる。付けるのは、どの旗を足しても
/// 害が増えないものだけにし、残る旗は [`WORK_ASK_RULES`] で聞く（#842）。`cargo` と `git` は、まとめて許さずサブコマンドごとに書く。
///
/// - 入れないもの：外へ出ていくもの（`git push`、`gh api`）、任意のコードを動かす汎用のもの
///   （`python3`、`node`、`sh`）、作業フォルダの外を消せるもの（`rm`、`find`）、知らない部品を入れるもの
///   （`cargo install`・`add`・`update`）、commit していない変更やブランチを消せるもの（`git checkout`・
///   `switch`・`restore`・`branch`、`git stash drop`・`clear`）。
/// - 決まった形だけ許すもの：`git fetch`・`pull`（`--upload-pack`）と `git rebase`（`--exec`）は、旗で
///   任意のコマンドを動かせる。`just` は、名前を並べると別の手順も動き、`--command` で何でも動く。
/// - 書かないもの：`git diff`・`log`・`show`・`blame`（`--output` でどのファイルも上書きできる）、
///   `git branch` の一覧、`grep`。読むだけの形は CLI が自分で見分けて聞かずに動かす。
///
/// ビルドや試験のコマンドは作業フォルダの中身を実行しうるが、作業用セッションの前提として許す。それ以外は
/// 分類器に任せ、通らなければ判断待ちになる（待つ上限を過ぎたら Deck が断って先へ進ませる）。
///
/// `git push` だけは、Deck が作業のために用意して記録したブランチ（[`LaunchSpec::push_branch`]）を、
/// 起動のときにも checkout しているときに限り、名前で書いた決まった形を起動のときに足す
/// （[`crate::own_push_rules`]。サービスの PC で動くセッションだけ）。force の push、ほかのブランチ、
/// develop・main などの統合ブランチへの push は入らない。
pub const WORK_TOOLS: [&str; 59] = [
    "Bash(cargo build:*)",
    "Bash(cargo check:*)",
    "Bash(cargo clippy:*)",
    "Bash(cargo test:*)",
    "Bash(cargo bench:*)",
    "Bash(cargo run:*)",
    "Bash(cargo doc:*)",
    "Bash(cargo fmt:*)",
    "Bash(cargo tree:*)",
    "Bash(cargo metadata:*)",
    "Bash(cargo --version)",
    "Bash(just --list)",
    "Bash(just build)",
    "Bash(just check)",
    "Bash(just test)",
    "Bash(just lint)",
    "Bash(just fmt)",
    "Bash(just ci)",
    "Bash(rustup show:*)",
    "Bash(swift build:*)",
    "Bash(swift test:*)",
    "Bash(git status:*)",
    "Bash(git rev-parse:*)",
    "Bash(git ls-files:*)",
    "Bash(git add:*)",
    "Bash(git commit:*)",
    "Bash(git merge:*)",
    "Bash(git stash)",
    "Bash(git stash push:*)",
    "Bash(git stash apply:*)",
    "Bash(git stash pop:*)",
    "Bash(git fetch)",
    "Bash(git fetch origin)",
    "Bash(git fetch origin develop)",
    "Bash(git fetch origin main)",
    "Bash(git pull)",
    "Bash(git pull --ff-only)",
    "Bash(git pull origin develop)",
    "Bash(git pull origin main)",
    "Bash(git rebase develop)",
    "Bash(git rebase main)",
    "Bash(git rebase origin/develop)",
    "Bash(git rebase origin/main)",
    "Bash(git rebase --continue)",
    "Bash(git rebase --skip)",
    "Bash(git rebase --abort)",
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
];

/// 作業用のセッションで、権限のモードが `auto` でも必ず利用者に聞く操作（CLI の `permissions.ask`）。
///
/// [`WORK_TOOLS`] にないだけだと、`auto` では分類器が通すことがある。元に戻せないか、知らない部品を
/// 入れる操作のよくある書き方を、分類器に任せず判断待ちにする（#842）。書き方を変えたもの（引用符で
/// 分けるなど）までは当たらないので、守りの本体は [`WORK_TOOLS`] を狭く保つこと。
///
/// `git restore` は既定で変更を捨てるので、`--staged` だけの形も含めて聞く（`ask` は許可より強く、
/// 一部だけを除けない）。`git checkout` は、ファイルを戻す形と `--force` だけを聞く。
///
/// [`WORK_TOOLS`] で許した `cargo` のサブコマンドでも、フォルダの中身によらず旗だけで任意のコマンドを
/// 動かすもの（`--config` の `runner` や `rustc` の差し替え、clippy が rustc に渡す `-C linker`・
/// `link-arg`）と、任意のファイルを上書きするもの（試験の `--logfile`、rustfmt の `--print-config`、
/// rustc の `--emit`・`--print`・`-o`）は聞く。rustc の旗は `-vo` のようにまとめても `@ファイル` からも
/// 渡せるので、その形も聞く。
pub const WORK_ASK_RULES: [&str; 34] = [
    "Bash(cargo install:*)",
    "Bash(cargo -* install *)",
    "Bash(cargo +* install *)",
    "Bash(cargo add:*)",
    "Bash(cargo -* add *)",
    "Bash(cargo +* add *)",
    "Bash(cargo update:*)",
    "Bash(cargo publish:*)",
    "Bash(cargo *--config*)",
    "Bash(cargo *--logfile*)",
    "Bash(cargo *--emit*)",
    "Bash(cargo *--print*)",
    "Bash(cargo * -Z*)",
    "Bash(cargo clippy * -o*)",
    "Bash(cargo clippy * -C*)",
    "Bash(cargo clippy *--codegen*)",
    "Bash(cargo clippy *-- -v*)",
    "Bash(cargo clippy * @*)",
    "Bash(git branch -d:*)",
    "Bash(git branch -D:*)",
    "Bash(git branch --delete:*)",
    "Bash(git branch * -D*)",
    "Bash(git checkout --:*)",
    "Bash(git checkout * -- *)",
    "Bash(git checkout HEAD:*)",
    "Bash(git checkout .)",
    "Bash(git checkout -f:*)",
    "Bash(git checkout --force:*)",
    "Bash(git switch -f:*)",
    "Bash(git switch --force:*)",
    "Bash(git switch --discard-changes:*)",
    "Bash(git restore:*)",
    "Bash(git stash drop:*)",
    "Bash(git stash clear:*)",
];

/// Deck の MCP サーバーの名前。
pub const DECK_MCP_SERVER: &str = "deck";

impl LaunchSpec {
    /// bot の停止中も起こす起動か（[`crate::Fence::refuses`]）。画面の人の要求で、bot の仕事を受けておらず、統括
    /// dot でもないもの。
    pub fn passes_pause(&self) -> bool {
        self.by_person && self.is_users()
    }

    /// 利用者の実行として起こすか。
    pub(crate) fn is_users(&self) -> bool {
        self.started_by == StartedBy::Manual
            && !self.bot_work
            && self.role != SessionRole::Coordinator
    }

    fn new(role: SessionRole, cwd: PathBuf) -> Self {
        Self {
            role,
            route: ExecutorRoute::default(),
            started_by: crate::StartedBy::default(),
            bot_work: false,
            by_person: false,
            bot_repos: Vec::new(),
            cwd,
            run_dir: None,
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
            generation: None,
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
            autonomy: None,
        }
    }

    /// プログラムを動かすフォルダ（[`LaunchSpec::run_dir`]、なければ `cwd`）。
    pub fn run_dir(&self) -> &Path {
        self.run_dir.as_deref().unwrap_or(&self.cwd)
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

    /// 作業用。権限のモードは利用者の設定に従い、[`WORK_TOOLS`] は確認なしで使え、
    /// [`WORK_ASK_RULES`] とほかの確認が要る操作は判断待ちになる。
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
