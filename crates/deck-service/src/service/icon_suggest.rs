//! 企画のアイコンの提案（#169、[`deck_api::ICON_SUGGESTIONS_PATH`]）。
//!
//! - 利用者が押したときだけ動かす。結果は返すだけで、企画のアイコンは変えず、どこにも残さない。決めた
//!   候補は、画面が PNG に描いて今ある登録の口（[`Service::set_project_icon`]）に送る。
//! - AI に渡すのは企画の概要（名前・種類・タグ・リポジトリの名前と説明）と README の頭だけ。README は、
//!   企画のリポジトリを順に見て、最初に見つかったものを `gh` で読む。秘密の形は伏せてから渡す。
//! - README がない・読めないときは、概要だけから選び、そのことを応答（[`IconSuggestions::readme`]）で返す。
//! - 選ぶ役は [`deck_agent::IconSuggester`]。本物は会話用の既定のモデルの使い捨ての `claude -p`
//!   （[`deck_agent::ClaudeIconSuggester`]）で、作業フォルダはデータの置き場の `drafts/icon-suggestions`
//!   （下書きと同じ置き場の中なので、セッションの一覧に出ない）。同時に動かすのは1つだけにする。
//! - 起動のときに [`Service::enable_icon_suggest`] で渡す。渡さなければ、提案は断る。

use std::path::Path;
use std::time::Duration;

use deck_agent::{ClaudeIconSuggester, IconSubject, IconSuggester, ProcessCliLauncher};
use deck_sources::SystemRunner;

use super::*;

/// README を探すリポジトリの数の上限。
const REPOS_MAX: usize = 3;
/// AI に渡す README の長さの上限（文字数）。何の企画かは頭に書いてあるので、頭だけでよい。
const README_CHARS: usize = 8_000;
/// AI に渡すリポジトリの説明の長さの上限（文字数）。
const DESCRIPTION_CHARS: usize = 300;

/// リポジトリの説明と README を読む。試験は偽物を使う。
pub trait RepoAbout: Send + Sync {
    /// リポジトリの一言の説明。書いていなければ `None`。
    fn description(&self, repo: &RepoRef) -> Result<Option<String>, SourceError>;
    /// 既定のブランチの README。なければ `None`。
    fn readme(&self, repo: &RepoRef) -> Result<Option<String>, SourceError>;
}

/// `gh api` で読む [`RepoAbout`]。owner ごとのアカウントを使う。
struct GhRepoAbout<R = SystemRunner> {
    accounts: GhAccounts,
    runner: R,
}

impl<R: CommandRunner + Clone> GhRepoAbout<R> {
    fn with_runner(accounts: GhAccounts, runner: R) -> Self {
        Self { accounts, runner }
    }

    /// 見つからない（404）なら `None`。
    fn read(&self, repo: &RepoRef, args: &[&str]) -> Result<Option<String>, SourceError> {
        let output = self
            .accounts
            .runner(self.runner.clone(), &repo.owner)
            .run("gh", args)?;
        if output.code == Some(0) {
            let text = output.stdout.trim();
            return Ok((!text.is_empty()).then(|| text.to_string()));
        }
        if output.stderr.contains("HTTP 404") {
            return Ok(None);
        }
        Err(SourceError::Failed(head(output.stderr.trim(), 300)))
    }
}

impl<R: CommandRunner + Clone> RepoAbout for GhRepoAbout<R> {
    fn description(&self, repo: &RepoRef) -> Result<Option<String>, SourceError> {
        let path = format!("repos/{}/{}", repo.owner, repo.name);
        self.read(repo, &["api", &path, "--jq", ".description // \"\""])
    }

    fn readme(&self, repo: &RepoRef) -> Result<Option<String>, SourceError> {
        let path = format!("repos/{}/{}/readme", repo.owner, repo.name);
        let raw = "Accept: application/vnd.github.raw";
        self.read(repo, &["api", &path, "-H", raw])
    }
}

/// アイコンの提案に使うもの。
pub struct IconSuggest {
    suggester: Arc<dyn IconSuggester>,
    about: Box<dyn RepoAbout>,
    /// 提案は同時に1つだけ作る（`claude` を何個も起動しない）。
    running: Mutex<()>,
}

impl IconSuggest {
    pub fn new(suggester: Arc<dyn IconSuggester>, about: Box<dyn RepoAbout>) -> Self {
        Self {
            suggester,
            about,
            running: Mutex::default(),
        }
    }

    /// 本物の `claude` と `gh` を使うもの。`model` は Idea の下書きと同じ、会話用の既定のモデルを渡す。
    pub fn system(data_dir: &Path, model: String, accounts: GhAccounts) -> Self {
        let cwd = data_dir.join("drafts").join("icon-suggestions");
        let suggester = ClaudeIconSuggester::new(ProcessCliLauncher::default(), cwd, model);
        // 読むだけなので、止めるときに途中で切ってよい。
        let runner = SystemRunner {
            timeout: Duration::from_secs(10),
            stop_running: true,
        };
        let about = GhRepoAbout::with_runner(accounts, runner);
        Self::new(Arc::new(suggester), Box::new(about))
    }

    /// 企画から、AI に渡す内容を作る。読めなかったものはログに残して、あるものだけで作る。
    fn subject(&self, project: &ProjectSummary) -> IconSubject {
        let mut overview = Vec::new();
        if !project.kinds.is_empty() {
            let kinds: Vec<_> = project.kinds.iter().map(|k| k.label()).collect();
            overview.push(format!("種類: {}", kinds.join("、")));
        }
        if !project.tags.is_empty() {
            let tags: Vec<_> = project.tags.iter().map(|t| t.0.as_str()).collect();
            overview.push(format!("タグ: {}", tags.join("、")));
        }
        let mut readme = None;
        for repo in project.repos.iter().take(REPOS_MAX) {
            let logged = |what: &str, read: Result<Option<String>, SourceError>| {
                read.unwrap_or_else(|error| {
                    eprintln!(
                        "deck-service: アイコンの提案: {}/{} の{what}を読めない: {error}",
                        repo.owner, repo.name
                    );
                    None
                })
            };
            let description = logged("説明", self.about.description(repo))
                .map(|text| format!("（{}）", hidden_head(&text, DESCRIPTION_CHARS)))
                .unwrap_or_default();
            overview.push(format!("リポジトリ: {}{description}", repo.name));
            if readme.is_none() {
                readme = logged(" README ", self.about.readme(repo))
                    .map(|text| hidden_head(&text, README_CHARS));
            }
        }
        IconSubject {
            name: project.name.clone(),
            overview,
            readme,
        }
    }
}

/// 秘密の形を伏せてから、頭の `max` 文字を取る（先に切ると、切れ目の鍵が形に合わず残るため）。
fn hidden_head(text: &str, max: usize) -> String {
    head(&crate::redact::redacted(text), max)
}

fn head(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

impl Service {
    /// アイコンの提案を使えるようにする。1回だけ呼べる。
    pub fn enable_icon_suggest(&self, icons: IconSuggest) -> Result<(), String> {
        self.icon_suggest
            .set(icons)
            .map_err(|_| "アイコンの提案はもう設定してある".to_string())
    }

    /// 止まる途中と版の切り替えの途中は断る（始めると、終わるまでサービスが止まるのを待たせる）。
    fn refuse_icons_while_stopping(&self) -> Result<(), ApiError> {
        if self.stopping.load(Ordering::SeqCst) {
            return Err(draining_refusal());
        }
        self.refuse_while_draining()
    }

    /// 企画のアイコンの候補を選ぶ（`POST /v2/project-icon-suggestions`）。企画は変えない。
    pub fn suggest_icons(
        &self,
        request: &SuggestIconsRequest,
    ) -> Result<IconSuggestions, ApiError> {
        // 取得と AI の呼び出しは長いので、`inner` のロックは企画を読む間だけ持つ。
        let project = stored_project(&lock(&self.inner), &request.project)?;
        self.refuse_icons_while_stopping()?;
        let Some(icons) = self.icon_suggest.get() else {
            return Err(conflict("この Deck では、アイコンの提案を使えない"));
        };
        let _one_at_a_time = match icons.running.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(conflict(
                    "ほかのアイコンの提案を作っている。終わってからもう一度押す",
                ));
            }
        };
        let subject = icons.subject(&project);
        // README を読んでいる間に止まり始めたら、`claude` は起動しない。
        self.refuse_icons_while_stopping()?;
        let items = icons.suggester.suggest(&subject).map_err(|error| {
            let error = agent_error(error);
            let message = format!("アイコンの候補を選べなかった（{}）", error.message);
            ApiError { message, ..error }
        })?;
        Ok(IconSuggestions {
            items,
            readme: subject.readme.is_some(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 呼ばれた引数を覚え、決めた結果を返す `gh`。
    #[derive(Clone, Default)]
    struct Gh {
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        output: CommandOutput,
    }

    use deck_sources::CommandOutput;

    impl CommandRunner for Gh {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
            assert_eq!(program, "gh");
            lock(&self.calls).push(args.iter().map(|a| a.to_string()).collect());
            Ok(self.output.clone())
        }
    }

    fn gh(code: i32, stdout: &str, stderr: &str) -> Gh {
        Gh {
            output: CommandOutput {
                code: Some(code),
                stdout: stdout.into(),
                stderr: stderr.into(),
            },
            ..Gh::default()
        }
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    #[test]
    fn reads_the_readme_and_tells_missing_from_failed() {
        let runner = gh(0, "# 題\n本文\n", "");
        let calls = runner.calls.clone();
        let about = GhRepoAbout::with_runner(GhAccounts::default(), runner);
        assert_eq!(about.readme(&repo()).unwrap().unwrap(), "# 題\n本文");
        assert_eq!(lock(&calls)[0][1], "repos/o/r/readme");

        let missing = gh(1, "", "gh: Not Found (HTTP 404)");
        let about = GhRepoAbout::with_runner(GhAccounts::default(), missing);
        assert_eq!(about.readme(&repo()).unwrap(), None);

        let failed = gh(1, "", "gh: Server Error (HTTP 500)");
        let about = GhRepoAbout::with_runner(GhAccounts::default(), failed);
        assert!(about.readme(&repo()).is_err());

        // 説明が空なら、ないものとして扱う。
        let empty = gh(0, "\n", "");
        let about = GhRepoAbout::with_runner(GhAccounts::default(), empty);
        assert_eq!(about.description(&repo()).unwrap(), None);
    }
}
