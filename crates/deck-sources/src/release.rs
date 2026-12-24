//! main へ入れる前の材料を集め、main への Draft の PR を作る（`gh`、#252）。呼んでよいのは deck-service の
//! `release_candidate.rs` だけで、PR は利用者が判断待ちで選んだときにだけ作る。
//!
//! 材料の集め方は `.github/scripts/release_material.py`（docs/release-material.md）だけに置く。その中身を
//! ここに組み込み、`python3` で動かす。決まりを Rust に書き写すと、CI や手元で出す材料とずれていくため。
//!
//! 書き込むのは、材料を集めたコミットを指す新しい枝と、そこからの Draft の PR だけ。merge・Ready・自動マージは
//! ここに置かない。main へ入れるのは、利用者が GitHub で行う。

use std::collections::BTreeMap;
use std::time::Duration;

use deck_api::RepoRef;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::command::{SystemRunner, http_status, stderr_excerpt, write_failure};
use crate::{CommandOutput, CommandRunner, GhAccounts, SourceError};

/// 材料を集めるスクリプト。
const SCRIPT: &str = include_str!("../../../.github/scripts/release_material.py");
/// 材料は出したが、読めなかったものがあるときの終わりの値（スクリプトの `PARTIAL`）。
const PARTIAL: i32 = 1;
/// 材料を集める上限。PR 120 件で API を250回ほど呼び、20秒ほどかかる。
const MATERIAL_TIMEOUT: Duration = Duration::from_secs(300);
/// PR を出す枝の頭。材料を集めたコミットを指したまま動かさない。
const BRANCH_PREFIX: &str = "release/";

/// 集めた材料。数は、画面と判断待ちの1行に使う。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseMaterial {
    pub base_sha: String,
    pub head_sha: String,
    /// main にまだないコミットと PR の数。
    pub commits: u32,
    pub prs: u32,
    /// 本文に「確かめていない」「main の前に」などと書いた PR とコミットの数。
    pub to_check: u32,
    /// 確かめる場所に触れているが、要るかどうかを読み取れない行のある PR とコミットの数。
    pub unsure: u32,
    /// 読めなかったものの数。0 なら材料は欠けていない。
    pub unread: u32,
    /// 必須の検査の名前と結果（`success`・`failure`・`running`・`missing` など）。`None` は読めなかった。
    pub checks: Option<BTreeMap<String, String>>,
    /// 材料の全部（Markdown）。
    pub markdown: String,
    /// PR の本文に入れる材料。Issue を閉じる語と人への呼びかけを、効かない形にしてある。
    pub pr_body: String,
}

/// 作る PR。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseDraft {
    pub base: String,
    /// 材料を集めたコミット。枝はこれを指す。
    pub head_sha: String,
    pub title: String,
    pub body: String,
}

/// 作った（か、もうあった）PR。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReleasePr {
    pub number: u32,
    #[serde(rename = "html_url")]
    pub url: String,
}

/// 材料を読み、main への Draft の PR を作る相手。
pub trait ReleaseGitHub: Send + Sync {
    /// リポジトリの既定のブランチ（入れる先）。
    fn default_branch(&self, repo: &RepoRef) -> Result<String, SourceError>;
    /// ブランチの今のコミット。
    fn branch_sha(&self, repo: &RepoRef, branch: &str) -> Result<String, SourceError>;
    /// `base` に `head` を入れる前の材料。数十秒かかる。
    fn material(
        &self,
        repo: &RepoRef,
        base: &str,
        head: &str,
    ) -> Result<ReleaseMaterial, SourceError>;
    /// `head_sha` の材料から作った、開いている PR。前に作れたのに返事を受け取れなかったものを見つける。
    fn find_draft(
        &self,
        repo: &RepoRef,
        base: &str,
        head_sha: &str,
    ) -> Result<Option<ReleasePr>, SourceError>;
    /// Draft の PR を作る。枝がもうあれば、それを使う。先に [`ReleaseGitHub::find_draft`] で、もうないかを見る。
    fn open_draft(&self, repo: &RepoRef, draft: &ReleaseDraft) -> Result<ReleasePr, SourceError>;
}

/// 材料の PR を出す枝の名前。
pub fn release_branch(head_sha: &str) -> String {
    format!("{BRANCH_PREFIX}{head_sha}")
}

/// `gh` と `python3` を使う [`ReleaseGitHub`]。
pub struct GitHubRelease {
    /// 材料を集める runner と、ほかの読み書きの runner。
    reader: Box<dyn CommandRunner>,
    runner: Box<dyn CommandRunner>,
    accounts: GhAccounts,
}

impl Default for GitHubRelease {
    fn default() -> Self {
        Self::with_runners(
            Box::new(SystemRunner {
                timeout: MATERIAL_TIMEOUT,
                ..SystemRunner::reads()
            }),
            Box::new(SystemRunner::default()),
        )
    }
}

/// スクリプトの JSON のうち、使うもの。
#[derive(Deserialize)]
struct RawMaterial {
    base_sha: String,
    head_sha: String,
    total_commits: u32,
    prs: Vec<RawChange>,
    unnumbered: Vec<RawChange>,
    checks: Option<RawChecks>,
    unread: Vec<String>,
    markdown: String,
    pr_body: String,
}

#[derive(Deserialize)]
struct RawChange {
    todo: Option<Vec<String>>,
    unsure: Vec<String>,
}

#[derive(Deserialize)]
struct RawChecks {
    required: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct ApiRepo {
    default_branch: String,
}

#[derive(Deserialize)]
struct ApiGitRef {
    object: ApiObject,
}

#[derive(Deserialize)]
struct ApiObject {
    sha: String,
}

#[derive(Deserialize)]
struct ApiPull {
    head: ApiObject,
    #[serde(flatten)]
    pr: ReleasePr,
}

fn moved(head_sha: &str) -> SourceError {
    SourceError::Refused(format!(
        "枝 {} が、材料と違うコミットを指している",
        release_branch(head_sha)
    ))
}

fn count<T>(items: impl IntoIterator<Item = T>) -> u32 {
    u32::try_from(items.into_iter().count()).unwrap_or(u32::MAX)
}

impl From<RawMaterial> for ReleaseMaterial {
    fn from(raw: RawMaterial) -> Self {
        let changes = || raw.prs.iter().chain(&raw.unnumbered);
        let to_check = changes().filter(|c| c.todo.as_ref().is_some_and(|t| !t.is_empty()));
        Self {
            commits: raw.total_commits,
            prs: count(&raw.prs),
            to_check: count(to_check),
            unsure: count(changes().filter(|c| !c.unsure.is_empty())),
            unread: count(&raw.unread),
            checks: raw.checks.map(|c| c.required),
            base_sha: raw.base_sha,
            head_sha: raw.head_sha,
            markdown: raw.markdown,
            pr_body: raw.pr_body,
        }
    }
}

impl GitHubRelease {
    pub fn with_runners(reader: Box<dyn CommandRunner>, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            reader,
            runner,
            accounts: GhAccounts::default(),
        }
    }

    /// `gh` を GitHub の owner ごとのアカウントで動かす。省くと、すべてサービスの環境の `gh`。
    pub fn with_accounts(mut self, accounts: GhAccounts) -> Self {
        self.accounts = accounts;
        self
    }

    fn gh(&self, repo: &RepoRef, args: &[&str]) -> Result<CommandOutput, SourceError> {
        let mut full = vec!["api"];
        full.extend_from_slice(args);
        self.accounts
            .runner(&*self.runner, &repo.owner)
            .run("gh", &full)
    }

    /// 読み取り。なければ `None`。
    fn find<T: DeserializeOwned>(
        &self,
        repo: &RepoRef,
        path: &str,
    ) -> Result<Option<T>, SourceError> {
        let output = self.gh(repo, &[path])?;
        if output.code == Some(0) {
            return parse(&output, path).map(Some);
        }
        if http_status(&output.stderr) == Some(404) {
            return Ok(None);
        }
        let message = format!("gh api {path}: {}", stderr_excerpt(&output));
        Err(match output.stderr.contains("HTTP 401") {
            true => SourceError::Unauthorized(message),
            false => SourceError::Failed(message),
        })
    }

    fn read<T: DeserializeOwned>(&self, repo: &RepoRef, path: &str) -> Result<T, SourceError> {
        self.find(repo, path)?
            .ok_or_else(|| SourceError::Failed(format!("gh api {path}: 見つからない")))
    }

    fn write<T: DeserializeOwned>(
        &self,
        repo: &RepoRef,
        path: &str,
        fields: &[&str],
    ) -> Result<T, SourceError> {
        let mut args = vec!["-X", "POST", path];
        args.extend_from_slice(fields);
        let output = self.gh(repo, &args)?;
        match output.code {
            Some(0) => parse(&output, path),
            // 回数の制限は、時間を置けば通る。403 でも来る。
            _ if output.stderr.to_ascii_lowercase().contains("rate limit") => Err(
                SourceError::Failed(format!("gh api {path}: {}", stderr_excerpt(&output))),
            ),
            _ => Err(write_failure(&output, &format!("gh api {path}"))),
        }
    }
}

fn parse<T: DeserializeOwned>(output: &CommandOutput, path: &str) -> Result<T, SourceError> {
    serde_json::from_str(&output.stdout).map_err(|error| {
        SourceError::Failed(format!("gh api {path} の応答の形が想定と違う: {error}"))
    })
}

fn repo_path(repo: &RepoRef) -> String {
    format!("repos/{}/{}", repo.owner, repo.name)
}

impl ReleaseGitHub for GitHubRelease {
    fn default_branch(&self, repo: &RepoRef) -> Result<String, SourceError> {
        self.read::<ApiRepo>(repo, &repo_path(repo))
            .map(|r| r.default_branch)
    }

    fn branch_sha(&self, repo: &RepoRef, branch: &str) -> Result<String, SourceError> {
        self.read::<ApiGitRef>(repo, &format!("{}/git/ref/heads/{branch}", repo_path(repo)))
            .map(|r| r.object.sha)
    }

    fn material(
        &self,
        repo: &RepoRef,
        base: &str,
        head: &str,
    ) -> Result<ReleaseMaterial, SourceError> {
        let name = format!("{}/{}", repo.owner, repo.name);
        let args = [
            // -I：置き場所や環境変数の Python のファイルを読ませない。
            "-I", "-c", SCRIPT, "--repo", &name, "--base", base, "--head", head, "--json",
        ];
        let output = self
            .accounts
            .runner(&*self.reader, &repo.owner)
            .run("python3", &args)
            .map_err(|error| error.map_message(|m| format!("材料を集められない: {m}")))?;
        if !matches!(output.code, Some(0 | PARTIAL)) {
            return Err(SourceError::Failed(format!(
                "材料を集められない: {}",
                stderr_excerpt(&output)
            )));
        }
        // Python が途中で落ちたときの終わりの値も 1 なので、JSON を読めるかで見分ける。
        serde_json::from_str::<RawMaterial>(&output.stdout)
            .map(ReleaseMaterial::from)
            .map_err(|error| {
                SourceError::Failed(format!(
                    "材料の形が想定と違う: {error}（{}）",
                    stderr_excerpt(&output)
                ))
            })
    }

    fn find_draft(
        &self,
        repo: &RepoRef,
        base: &str,
        head_sha: &str,
    ) -> Result<Option<ReleasePr>, SourceError> {
        let path = format!(
            "{}/pulls?state=open&head={}:{}&base={base}",
            repo_path(repo),
            repo.owner,
            release_branch(head_sha)
        );
        let found: Vec<ApiPull> = self.read(repo, &path)?;
        match found.into_iter().next() {
            Some(pull) if pull.head.sha != head_sha => Err(moved(head_sha)),
            pull => Ok(pull.map(|pull| pull.pr)),
        }
    }

    fn open_draft(&self, repo: &RepoRef, draft: &ReleaseDraft) -> Result<ReleasePr, SourceError> {
        let root = repo_path(repo);
        let branch = release_branch(&draft.head_sha);
        let made: Option<ApiGitRef> = self.find(repo, &format!("{root}/git/ref/heads/{branch}"))?;
        match made {
            // 枝の名前はコミットなので、違うものを指していたら、だれかが動かしている。
            Some(found) if found.object.sha != draft.head_sha => {
                return Err(moved(&draft.head_sha));
            }
            Some(_) => {}
            None => {
                let name = format!("ref=refs/heads/{branch}");
                let sha = format!("sha={}", draft.head_sha);
                self.write::<ApiGitRef>(
                    repo,
                    &format!("{root}/git/refs"),
                    &["-f", &name, "-f", &sha],
                )?;
            }
        }
        self.write(
            repo,
            &format!("{root}/pulls"),
            &[
                "-f",
                &format!("title={}", draft.title),
                "-f",
                &format!("head={branch}"),
                "-f",
                &format!("base={}", draft.base),
                "-F",
                "draft=true",
                "-f",
                &format!("body={}", draft.body),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::testing::FakeRunner;

    const SHA: &str = "abc123";

    fn repo() -> RepoRef {
        RepoRef {
            owner: "example".into(),
            name: "deck".into(),
        }
    }

    fn draft() -> ReleaseDraft {
        ReleaseDraft {
            base: "main".into(),
            head_sha: SHA.into(),
            title: "題".into(),
            body: "本文".into(),
        }
    }

    fn failed(stderr: &str) -> Result<CommandOutput, SourceError> {
        Ok(CommandOutput {
            code: Some(1),
            stdout: String::new(),
            stderr: stderr.into(),
        })
    }

    fn github(fake: &Arc<FakeRunner>) -> GitHubRelease {
        GitHubRelease::with_runners(Box::new(fake.clone()), Box::new(fake.clone()))
    }

    const REF: &str = "gh api repos/example/deck/git/ref/heads/release/abc123";
    const LIST: &str =
        "gh api repos/example/deck/pulls?state=open&head=example:release/abc123&base=main";
    const MAKE_REF: &str =
        "gh api -X POST repos/example/deck/git/refs -f ref=refs/heads/release/abc123 -f sha=abc123";
    const MAKE_PR: &str = "gh api -X POST repos/example/deck/pulls -f title=題 -f head=release/abc123 -f base=main -F draft=true -f body=本文";
    const PR: &str = r#"{"number":9,"html_url":"https://github.com/example/deck/pull/9"}"#;

    fn nine() -> ReleasePr {
        ReleasePr {
            number: 9,
            url: "https://github.com/example/deck/pull/9".into(),
        }
    }

    #[test]
    fn makes_a_branch_at_the_commit_and_a_draft_pr() {
        let fake = Arc::new(
            FakeRunner::default()
                .respond(REF, failed("gh: Not Found (HTTP 404)"))
                .ok(MAKE_REF, r#"{"object":{"sha":"abc123"}}"#)
                .ok(MAKE_PR, PR),
        );
        assert_eq!(github(&fake).open_draft(&repo(), &draft()), Ok(nine()));
    }

    #[test]
    fn finds_the_open_pr_of_the_same_commit() {
        let find = |list: &str| {
            let fake = Arc::new(FakeRunner::default().ok(LIST, list));
            github(&fake).find_draft(&repo(), "main", SHA)
        };
        let pull =
            |sha: &str| PR.replacen('{', &format!(r#"[{{"head":{{"sha":"{sha}"}},"#), 1) + "]";
        assert_eq!(find("[]"), Ok(None));
        assert_eq!(find(&pull(SHA)), Ok(Some(nine())));
        // 枝が動いていたら、見て決めたものと PR の中身が違う。
        assert!(matches!(find(&pull("other")), Err(SourceError::Refused(_))));
    }

    #[test]
    fn a_moved_branch_is_refused() {
        let fake = Arc::new(FakeRunner::default().ok(REF, r#"{"object":{"sha":"other"}}"#));
        let result = github(&fake).open_draft(&repo(), &draft());
        assert!(matches!(result, Err(SourceError::Refused(_))), "{result:?}");
    }

    #[test]
    fn a_refused_pr_is_told_from_an_unknown_result() {
        for (stderr, refused) in [
            ("HTTP 422: no", true),
            ("HTTP 502: bad", false),
            ("You have exceeded a secondary rate limit (HTTP 403)", false),
        ] {
            let fake = Arc::new(
                FakeRunner::default()
                    .ok(REF, r#"{"object":{"sha":"abc123"}}"#)
                    .respond(MAKE_PR, failed(stderr)),
            );
            let result = github(&fake).open_draft(&repo(), &draft());
            assert_eq!(matches!(result, Err(SourceError::Refused(_))), refused);
        }
    }

    #[test]
    fn reads_the_branches_with_the_account_of_the_owner() {
        let fake = Arc::new(
            FakeRunner::default()
                .ok("gh api repos/example/deck", r#"{"default_branch":"main"}"#)
                .ok(
                    "gh api repos/example/deck/git/ref/heads/main",
                    r#"{"object":{"sha":"m1"}}"#,
                ),
        );
        let accounts = GhAccounts::new([("example".to_string(), "/deck-gh".into())]);
        let github = github(&fake).with_accounts(accounts);
        assert_eq!(github.default_branch(&repo()), Ok("main".into()));
        assert_eq!(github.branch_sha(&repo(), "main"), Ok("m1".into()));
        let dir = Some("/deck-gh".to_string());
        assert_eq!(*fake.dirs.lock().unwrap(), [dir.clone(), dir]);
    }

    /// スクリプトの代わりに、決めた終わりの値と出力を返す。
    struct Script(CommandOutput);

    impl CommandRunner for Script {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
            assert_eq!((program, args[0], args[1]), ("python3", "-I", "-c"));
            assert_eq!(
                args[3..],
                [
                    "--repo",
                    "example/deck",
                    "--base",
                    "main",
                    "--head",
                    "develop",
                    "--json"
                ]
            );
            Ok(self.0.clone())
        }
    }

    fn material(code: i32, stdout: &str) -> Result<ReleaseMaterial, SourceError> {
        let output = CommandOutput {
            code: Some(code),
            stdout: stdout.into(),
            stderr: "だめ".into(),
        };
        GitHubRelease::with_runners(Box::new(Script(output)), Box::new(FakeRunner::default()))
            .material(&repo(), "main", "develop")
    }

    #[test]
    fn counts_what_the_script_found_even_when_something_was_unread() {
        let out = r#"{"complete":false,"base_sha":"b","head_sha":"h","total_commits":4,"behind":0,
            "prs":[{"number":1,"todo":["見る"],"unsure":["実機"]},{"number":2,"todo":null,"unsure":[]},
                   {"number":3,"todo":[],"unsure":[]}],
            "unnumbered":[{"number":null,"todo":["見る"],"unsure":[]}],
            "checks":{"required":{"test":"success"},"others":{},"secret":{}},
            "unread":["PR #2"],"markdown":"M","pr_body":"P"}"#;
        assert_eq!(
            material(PARTIAL, out),
            Ok(ReleaseMaterial {
                base_sha: "b".into(),
                head_sha: "h".into(),
                commits: 4,
                prs: 3,
                to_check: 2,
                unsure: 1,
                unread: 1,
                checks: Some(BTreeMap::from([("test".into(), "success".into())])),
                markdown: "M".into(),
                pr_body: "P".into(),
            })
        );
    }

    #[test]
    fn a_script_that_failed_is_an_error() {
        assert!(material(3, "").is_err());
        // Python が落ちたときの終わりの値も 1。
        assert!(material(PARTIAL, "").is_err());
    }

    /// 組み込んだスクリプトが `-c` で動くこと（使い方の誤りの 2 で終わり、GitHub は読まない）。
    #[test]
    fn the_embedded_script_runs() {
        let output = SystemRunner::default()
            .run("python3", &["-I", "-c", SCRIPT, "--head", ""])
            .unwrap();
        assert_eq!(output.code, Some(2), "{}", output.stderr);
    }
}
