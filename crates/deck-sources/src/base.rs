//! deck-sources の trait と値の型。

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;

use deck_api::{
    AgentSession, Column, GitHubItem, PrRef, ProjectSummary, RepoRef, Timestamp, WorkDetail,
    WorkRef, WorkSummary,
};

use crate::GitHubBoard;

/// 1回の取得の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct Fetched<T> {
    /// 取得を終えた時刻。
    pub at: Timestamp,
    pub items: Vec<T>,
    /// 一部だけ取れなかったときの失敗。`items` は取れた分だけで、取れなかった分は含まない
    /// （受け取る側は、取れなかった分の前回の値を消さずに残す）。
    pub problem: Option<SourceError>,
}

/// 取得の失敗。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceError {
    /// コマンド（`gh`、`claude`）が見つからない、起動できない、または相手に接続できない。何も届いていない。
    Unavailable(String),
    /// コマンドが失敗した、または応答が想定の形でない。
    Failed(String),
    /// 認証が切れている。
    Unauthorized(String),
    /// 書き込みが断られ、反映されないと分かっている（GitHub の 408 以外の 4xx、GraphQL の権限・対象なし・条件の
    /// 不成立、送る前の読み取りの失敗）。書き込みだけが返す。結果の分からない失敗は [`SourceError::Failed`]。
    Refused(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SourceError::Unavailable(message) => write!(f, "取得元を使えない: {message}"),
            SourceError::Failed(message) => write!(f, "取得に失敗した: {message}"),
            SourceError::Unauthorized(message) => write!(f, "認証が必要: {message}"),
            SourceError::Refused(message) => write!(f, "断られた: {message}"),
        }
    }
}

impl std::error::Error for SourceError {}

impl SourceError {
    /// 種類の前置きのない文。
    pub fn message(&self) -> &str {
        match self {
            SourceError::Unavailable(message)
            | SourceError::Failed(message)
            | SourceError::Unauthorized(message)
            | SourceError::Refused(message) => message,
        }
    }

    /// 種類はそのままで、文だけを変える（どのアカウントかを足すなど）。
    pub fn map_message(self, f: impl FnOnce(String) -> String) -> Self {
        match self {
            SourceError::Unavailable(message) => SourceError::Unavailable(f(message)),
            SourceError::Failed(message) => SourceError::Failed(f(message)),
            SourceError::Unauthorized(message) => SourceError::Unauthorized(f(message)),
            SourceError::Refused(message) => SourceError::Refused(f(message)),
        }
    }
}

/// 企画と作業の取得元（GitHub）。テストで偽物に差し替える。
pub trait WorkSource: Send + Sync {
    fn fetch_projects(&self) -> Result<Fetched<ProjectSummary>, SourceError>;
    fn fetch_works(&self) -> Result<Fetched<WorkSummary>, SourceError>;
    /// 作業1つの詳細。取得した時刻は `WorkDetail::fetched_at` に入れる。
    fn fetch_work_detail(&self, work: &WorkRef) -> Result<WorkDetail, SourceError>;

    /// PR 1つの今の状態・head・CI。作業セッションが書いている PR の CI を、全件の取得
    /// （[`WorkSource::fetch_works`]）より短い間隔で見るために使う。CI は開いている PR にだけ入れる。
    ///
    /// 既定は読めないことを返す（PR を1つずつ読めない取得元。呼ぶ側はログに残すだけにする）。
    fn fetch_pr(&self, repo: &RepoRef, number: u32) -> Result<PrRef, SourceError> {
        Err(SourceError::Unavailable(format!(
            "この取得元は {}/{}#{number} の PR を1つずつ読めない",
            repo.owner, repo.name
        )))
    }
}

/// Idea の判定（#163）に渡す、Issue 1つの材料。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdeaMaterial {
    pub body: String,
    /// Deck の名義のコメント（古い順、新しい方から決まった数まで）。外の人のコメントは入れない。
    pub comments: Vec<String>,
    /// 読んだ範囲が外の人のコメントで埋まり、Deck の名義のコメントが1つも見えなかった。範囲の外に利用者の
    /// 答えがあるかもしれないので、前の判定があれば読み直さない。
    pub crowded: bool,
    /// この Issue に触れた、同じリポジトリのマージ済みの PR（番号と題）。
    pub merged_prs: Vec<(u32, String)>,
}

/// Idea の判定の材料の取得元（GitHub）。テストは [`crate::fake::FakeIdeaMaterials`]。
pub trait IdeaMaterialSource: Send + Sync {
    /// 番号ごとの材料。読めなかった Issue は入れない。1つも読めない失敗だけを `Err` にする。
    fn idea_materials(
        &self,
        repo: &RepoRef,
        numbers: &[u32],
    ) -> Result<HashMap<u32, IdeaMaterial>, SourceError>;
}

/// Agent のセッションを観測する取得元。`claude agents --json`、hooks、会話の記録（JSONL）と
/// 実装が複数あり、テストでも差し替える。
///
/// 返すセッションはすべて観測しているだけのもの（`Ownership::External`）で、`freshness` は
/// `Freshness::classify(observed.at, now)` で決める。Deck が起動したセッション（`Owned`）は
/// deck-agent が持つ。準拠テストは [`crate::conformance::check_agent_source`]。
pub trait AgentSource: Send + Sync {
    fn fetch_sessions(&self, now: Timestamp) -> Result<Fetched<AgentSession>, SourceError>;

    /// セッションを見つけた Claude のアカウントの名前（#646）。既定のアカウントで見つけたもの、
    /// 見つけていないもの、アカウントを分けない取得元は `None`。API には出さない。
    fn account_of(&self, _id: &deck_api::SessionId) -> Option<String> {
        None
    }
}

/// 終了したコマンドの結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutput {
    /// 終了コード。シグナルで終わったときは `None`。
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// コマンドを実行して、終了まで待つ。終了コードが 0 でなくても `Ok` を返す。
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError>;

    /// `env` の環境変数を足して実行する（`gh` のアカウントを選ぶ `GH_CONFIG_DIR` など）。
    ///
    /// 既定は `env` を使わずに [`CommandRunner::run`] を呼ぶ。環境を見ないテストの偽物は
    /// `run` だけを書けばよい。本物の [`crate::SystemRunner`] は子プロセスに渡す。
    fn run_env(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &OsStr)],
    ) -> Result<CommandOutput, SourceError> {
        let _ = env;
        self.run(program, args)
    }

    /// `input` を標準入力に流して実行する。引数は `ps` などでほかの利用者からも見えるので、
    /// 知らせの本文のように引数に出したくないものを渡すときに使う。
    ///
    /// 既定は渡せないとして失敗にする（入力を黙って捨てて、空の本文で送らないため）。
    /// 本物の [`crate::SystemRunner`] は子プロセスの標準入力に書く。
    fn run_input(
        &self,
        program: &str,
        args: &[&str],
        input: &[u8],
    ) -> Result<CommandOutput, SourceError> {
        let _ = (args, input);
        Err(SourceError::Unavailable(format!(
            "{program} に標準入力を渡せない"
        )))
    }
}

impl<T: CommandRunner + ?Sized> CommandRunner for &T {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        (**self).run(program, args)
    }

    fn run_input(
        &self,
        program: &str,
        args: &[&str],
        input: &[u8],
    ) -> Result<CommandOutput, SourceError> {
        (**self).run_input(program, args, input)
    }

    fn run_env(
        &self,
        program: &str,
        args: &[&str],
        env: &[(&str, &OsStr)],
    ) -> Result<CommandOutput, SourceError> {
        (**self).run_env(program, args, env)
    }
}

/// GitHub Projects の項目1つ（Issue か PR）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectItem {
    pub item: GitHubItem,
    /// Project の項目の ID（GraphQL の node ID）。
    pub project_item_id: String,
    /// Status の値。Deck の列に当たらない値と空欄は `None`。
    pub status: Option<Column>,
    /// Status を変えた時刻。空欄なら項目を更新した時刻。
    pub updated_at: Timestamp,
}

/// GitHub Projects へ Track の列を書く。本物は [`crate::GitHubBoards`]、テストは
/// [`crate::fake::FakeBoard`]。
pub trait BoardWriter: Send + Sync {
    /// Issue・PR を Project に足し（もう入っていれば足さない）、Status を列に当たる値にする。
    /// 何度呼んでも同じ結果になる。Project に列に当たる選択肢がなければ失敗する。
    fn set_column(
        &self,
        board: &GitHubBoard,
        item: &GitHubItem,
        column: Column,
    ) -> Result<ProjectItem, SourceError>;

    /// Issue にラベルを付ける（`present`）か外す。今の状態を読み、違うときだけ書くので、何度呼んでも
    /// 同じ結果になる。PR なら何もしない。リポジトリの持ち主のアカウントで書く。
    fn set_label(&self, item: &GitHubItem, label: &str, present: bool) -> Result<(), SourceError>;
}

/// GitHub 側の変化を読む。本物は [`crate::GitHubBoards`]、テストは [`crate::fake::FakeBoard`]。
pub trait BoardReader: Send + Sync {
    /// GraphQL の利用枠の残りが少なければ失敗にする。読み書きの前に呼ぶ。
    fn check_quota(&self) -> Result<(), SourceError>;
    /// Project に入っている Issue と PR の全部。
    fn fetch_items(&self, board: &GitHubBoard) -> Result<Vec<ProjectItem>, SourceError>;
    /// 前に呼んだときから、設定のリポジトリの Issue・PR か、`heads`（開いている PR の head）の
    /// CI が変わったか。最初の呼び出しは `false`。一部の URL を調べられなくても、ほかの URL で変化が
    /// 見つかれば `true` を返す。何も変わらず調べられない URL があったときだけ失敗にする。
    fn poll_changes(&self, heads: &[(RepoRef, String)]) -> Result<bool, SourceError>;
}
