//! main へ入れる前の材料を集め、main への Draft の PR を作るかを判断待ちで聞く（#252、
//! [`deck_api::release_paths`]）。
//!
//! - **集める：** 利用者が画面で頼んだとき（[`Service::start_release`]）と、bot が道具で頼んだとき
//!   （[`Service::dot_collect_release`]）だけ。裏のスレッドで集め、同じリポジトリでは
//!   同時に1つだけ。対象はマージキューを設定したリポジトリで、キューの merge 先（develop）を、GitHub の既定の
//!   ブランチ（main）へ入れる。
//! - **聞く：** 集めたら判断待ちを1つ開く。期限も推す答えもない。エージェントも判断待ちを読むので、PR の題と
//!   本文は入れず、数だけを書く。全部は画面が別に読む（[`Service::release_material`]）。前の材料の判断待ちが
//!   開いていれば、失効させて替える。
//! - **bot が頼めること：** 集めて聞くことだけ。答えと、PR を作ることはできない。利用者がまだ答えていない材料を
//!   失効させず、前の材料のあとに新しく入ったものがなければ断る。bot の停止中は、判断待ちも開かない（#773）。
//! - **PR を作る：** 「作る」と答えたものを、見回り（[`Service::release_tick`]）が作る。答えを受けた所では作らない。
//!   そこは `runtime` のロックを持っていて、GitHub を待つあいだ会話が全部止まるため。答えは保存先に残るので、
//!   途中で Deck が落ちても、次の見回りが続きをする。
//! - **PR の中身：** 材料を集めたコミットを指す新しい枝から出す。あとから develop に入ったものは混ざらないので、
//!   見て決めたものと、PR に入るものが同じになる。入れる先（main）が動いていたら作らない（材料の差が
//!   変わっているため）。
//! - **しないこと：** merge・Ready・自動マージ。main へ入れるのは、利用者が GitHub で行う。
//! - **置き場：** `<data_dir>/release-candidates.json`。

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use deck_api::{
    ApiError, AttentionAnswer, AttentionId, AttentionItem, AttentionKind, AttentionStatus,
    CoordinatorId, DeckEvent, ProjectId, ReleaseCandidate, ReleaseCheck, ReleaseCounts,
    ReleaseList, ReleaseMaterialText, ReleasePrLink, ReleaseRepo, ReleaseRun, ReleaseState,
    RepoRef, StartReleaseRequest, TimeoutDefault, Timestamp,
};
use deck_sources::{ReleaseDraft, ReleaseGitHub, ReleaseMaterial, SourceError};
use deck_store::StoreError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::attention_timeout::superseded;
use super::cloud::invisible;
use super::dot_writes::{arguments, parse_repo};
use super::{Service, bot_control, conflict, internal, invalid, lock, new_id, not_found};
use crate::mcp::scopes;

/// 保存するファイルの名前（データのフォルダの中）。
const RELEASE_FILE: &str = "release-candidates.json";
const FILE_VERSION: u32 = 1;
/// 判断待ちの ID の頭。
const PREFIX: &str = "release:";
/// 残しておく材料の数。超えたら、済んだものを古い方から消す。
const KEPT: usize = 10;
/// PR を作れるまで試す回数と、次に試すまでの長さ（秒。試した回数を掛ける）。GitHub が断ったときは試し直さない。
const MAX_TRIES: u32 = 6;
const RETRY_SECS: i64 = 30;

/// main への PR を作るかの判断待ちか。
pub(crate) fn is_release_ask(id: &AttentionId) -> bool {
    id.0.starts_with(PREFIX)
}

/// 選択肢。並びは [`Reply::of`] と合わせる。
fn options(base: &str) -> Vec<String> {
    vec![
        format!("{base} への PR を作る（Draft）"),
        "作らない".to_owned(),
    ]
}

/// 文章の答えは断る。作るかどうかを読み取れないため。
pub(super) fn check_release_answer(
    item: &AttentionItem,
    answer: &AttentionAnswer,
) -> Result<(), ApiError> {
    if is_release_ask(&item.id) && matches!(answer, AttentionAnswer::Text(_)) {
        return Err(invalid("PR を作るか作らないかを、選択肢で答える"));
    }
    Ok(())
}

/// 集めるのを頼んだのはだれか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asker {
    User,
    Bot,
}

/// bot の道具の引数。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CollectArgs {
    #[serde(default)]
    project: Option<ProjectId>,
    /// `owner/name`。
    #[serde(default)]
    repo: Option<String>,
}

const MAKING: &str = "前の材料の PR を作っている。終わるのを待つ";
const STILL_OPEN: &str =
    "前の材料に、利用者がまだ答えていない。答えを待つ（新しく集め直すかは、利用者が画面で決める）";

/// bot の道具の説明。
pub(crate) fn collect_release_tool() -> Value {
    json!({
        "name": "collect_release_material",
        "annotations": scopes::hints(false, false),
        "description": "main へ入れる前の材料（main にまだない変更の一覧と、残っている確認）を集めるよう Deck に頼む。Deck が裏で集め、できたら「main への Draft の PR を作るか」を利用者の判断待ちに1つ出す。答えるのは利用者だけで、merge もしない。利用者に頼まれたときだけ使う（go_ahead が true の間も同じ）。使えるのは、マージキューを設定したリポジトリ。前の材料に利用者がまだ答えていないとき、もう集めているとき、前の材料のあとに新しく入ったものがないときは断る。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": { "type": "string", "description": "企画の ID。企画の bot は省ける（受け持ちの企画だけ）" },
                "repo": { "type": "string", "description": "owner/name。企画のリポジトリが1つなら省ける" },
            },
        },
    })
}

/// 判断待ちの答え。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reply {
    Open,
    Make,
    No,
    /// 判断待ちがない（開く前に Deck が落ちた）。
    Missing,
}

impl Reply {
    fn of(item: &AttentionItem) -> Self {
        match (&item.status, &item.answer) {
            (AttentionStatus::Open, _) => Self::Open,
            (AttentionStatus::Answered, Some(AttentionAnswer::Choice(choice)))
                if choice.indexes == [0] =>
            {
                Self::Make
            }
            _ => Self::No,
        }
    }
}

/// PR を作るところの結末。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Created(ReleasePrLink),
    Declined,
    Failed(String),
}

/// 集めた材料1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    id: AttentionId,
    project: ProjectId,
    repo: RepoRef,
    base: String,
    base_sha: String,
    head: String,
    head_sha: String,
    made_at: Timestamp,
    counts: ReleaseCounts,
    markdown: String,
    /// PR の本文に入れる材料。結末が決まったら空にする。
    #[serde(default)]
    pr_body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<Outcome>,
    /// PR を作ろうとして失敗した回数・最後の理由・次に試す時刻。
    #[serde(default)]
    tries: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry_at: Option<Timestamp>,
}

impl Record {
    fn shown(&self, reply: Reply) -> ReleaseCandidate {
        let (state, pr, error) = match &self.outcome {
            Some(Outcome::Created(pr)) => (ReleaseState::Created, Some(pr.clone()), None),
            Some(Outcome::Declined) => (ReleaseState::Declined, None, None),
            Some(Outcome::Failed(why)) => (ReleaseState::Failed, None, Some(why.clone())),
            None => match reply {
                Reply::Open => (ReleaseState::Waiting, None, None),
                Reply::Make => (ReleaseState::Creating, None, self.error.clone()),
                Reply::No => (ReleaseState::Declined, None, None),
                Reply::Missing => (ReleaseState::Failed, None, Some(NO_ASK.into())),
            },
        };
        ReleaseCandidate {
            id: self.id.clone(),
            base: self.base.clone(),
            base_sha: self.base_sha.clone(),
            head_sha: self.head_sha.clone(),
            made_at: self.made_at,
            counts: self.counts.clone(),
            state,
            pr,
            error,
        }
    }
}

const ANSWERED: &str =
    "集めている間に、前の材料で「作る」と答えた。PR を2つ作らないよう、新しい判断待ちは出さない";
const NO_ASK: &str = "判断待ちを出せなかった。もう一度、材料から集める";

/// ファイルの形。項目を足すだけなら、前の版が読めるよう版は上げない。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    /// 集めた順。
    #[serde(default)]
    records: Vec<Record>,
}

/// 材料を読み、main への PR を作る相手と、残した材料。
pub struct ReleaseDesk {
    github: Arc<dyn ReleaseGitHub>,
    /// 持ったまま `inner` を取ってよい（逆はしない）。
    kept: Mutex<Releases>,
}

impl ReleaseDesk {
    /// `data_dir` に残した材料を読む。
    pub fn open(github: Arc<dyn ReleaseGitHub>, data_dir: &Path) -> Self {
        Self {
            github,
            kept: Mutex::new(Releases::open(data_dir.join(RELEASE_FILE))),
        }
    }
}

struct Releases {
    path: PathBuf,
    kept: File,
    /// 読めなかった理由。あれば書き込みを断る（空で上書きすると、残した材料が消えるため）。
    broken: Option<String>,
    /// リポジトリごとの、いちばん新しい1回。
    runs: HashMap<String, ReleaseRun>,
}

fn run_key(repo: &RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase()
}

/// GitHub の owner とリポジトリの名前は、大文字小文字を区別しない。
fn same_repo(a: &RepoRef, b: &RepoRef) -> bool {
    run_key(a) == run_key(b)
}

impl Releases {
    fn open(path: PathBuf) -> Self {
        let read = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<File>(&text) {
                Ok(file) if file.version <= FILE_VERSION => Ok(file),
                Ok(file) => Err(format!("知らない版 {} のファイル", file.version)),
                Err(error) => Err(error.to_string()),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(File::default()),
            Err(error) => Err(error.to_string()),
        };
        let (kept, broken) = match read {
            Ok(file) => (file, None),
            Err(reason) => {
                eprintln!(
                    "deck-service: main へ入れる前の材料（{}）を読めない: {reason}",
                    path.display()
                );
                (File::default(), Some(reason))
            }
        };
        Self {
            path,
            kept,
            broken,
            runs: HashMap::new(),
        }
    }

    fn writable(&self) -> Result<(), ApiError> {
        match &self.broken {
            Some(reason) => Err(internal(format!(
                "main へ入れる前の材料のファイルを読めない: {reason}"
            ))),
            None => Ok(()),
        }
    }

    /// 一時ファイルに書いてから置き換える。書けたら覚えも替える。
    fn save(&mut self, mut next: File) -> Result<(), ApiError> {
        self.writable()?;
        next.version = FILE_VERSION;
        let mut excess = next.records.len().saturating_sub(KEPT);
        next.records.retain(|record| {
            let drop = excess > 0 && record.outcome.is_some();
            excess -= usize::from(drop);
            !drop
        });
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_string(&next)?)?;
            std::fs::rename(&tmp, &self.path)
        };
        write().map_err(|error| internal(format!("main へ入れる前の材料を残せない: {error}")))?;
        self.kept = next;
        Ok(())
    }

    /// `id` の材料を `change` で直して残す。
    fn update(&mut self, id: &AttentionId, change: impl FnOnce(&mut Record)) {
        let mut next = self.kept.clone();
        let Some(record) = next.records.iter_mut().find(|r| &r.id == id) else {
            return;
        };
        change(record);
        // 残せなければ、次の見回りが同じことをもう一度する（PR は2つ作らない）。
        if let Err(error) = self.save(next) {
            eprintln!("deck-service: {}", error.message);
        }
    }

    fn settle(&mut self, id: &AttentionId, outcome: Outcome) {
        self.update(id, |record| {
            record.outcome = Some(outcome);
            record.pr_body = String::new();
            record.error = None;
            record.retry_at = None;
        });
    }
}

/// 見えない文字（文字の向きを変えるものなど）を除いた、複数行の文。
fn visible(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !invisible(*c))
        .collect()
}

fn cannot_ask(error: StoreError) -> ApiError {
    internal(format!("判断待ちを出せない: {error}"))
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// 検査の結果の呼び方（スクリプトの `CHECK_WORDS` の短い形）。
fn check_word(result: &str) -> &str {
    match result {
        "success" => "成功",
        "failure" => "失敗",
        "running" => "まだ終わっていない",
        "missing" => "見つからない",
        "skipped" => "飛ばした",
        "cancelled" => "打ち切り",
        "timed_out" => "時間切れ",
        _ => "そのほか",
    }
}

/// 問いの文。PR の題と本文は入れない（モジュールの説明）。
fn ask_text(record: &Record) -> String {
    let Record {
        repo, base, head, ..
    } = record;
    let c = &record.counts;
    let checks = match c.checks.as_slice() {
        [] => "読めなかった".to_owned(),
        checks => checks
            .iter()
            .map(|check| format!("{} は{}", check.name, check_word(&check.result)))
            .collect::<Vec<_>>()
            .join("、"),
    };
    let mut lines = vec![
        format!(
            "{}/{} の {head}（{}）を {base} に入れる PR を、Draft で作りますか。",
            repo.owner,
            repo.name,
            short(&record.head_sha)
        ),
        format!(
            "{base} にまだないものは、PR {} 件・コミット {} 件。必須の検査：{checks}。",
            c.prs, c.commits
        ),
        format!(
            "本文に「確かめていない」「main の前に」などと書いた PR が {} 件、要るかどうかを読み取れないものが {} 件。",
            c.to_check, c.unsure
        ),
    ];
    if c.unread > 0 {
        lines.push(format!(
            "読めなかったものが {} 件あり、この材料は欠けている。",
            c.unread
        ));
    }
    lines.push(format!(
        "作るのは Draft までで、{base} への merge はあなたが GitHub で行う。材料の全部は、企画の看板の「main に入れる」で見る。"
    ));
    lines.join("\n")
}

fn draft_of(record: &Record) -> ReleaseDraft {
    let Record {
        base,
        head,
        head_sha,
        ..
    } = record;
    ReleaseDraft {
        base: base.clone(),
        head_sha: head_sha.clone(),
        title: format!(
            "{head} の {} を {base} に入れる（PR {} 件）",
            short(head_sha),
            record.counts.prs
        ),
        body: format!(
            "Deck の判断待ちで「作る」と答えて作った Draft です。下の材料を確かめてから、{base} への merge は GitHub で行います。\n\n\
             この枝は、材料を集めた {head} の {head_sha} を指しています。そのあと {head} に入ったものは含みません。\n\n{}",
            record.pr_body
        ),
    }
}

fn counts_of(material: &ReleaseMaterial) -> ReleaseCounts {
    let checks = material.checks.iter().flatten();
    ReleaseCounts {
        commits: material.commits,
        prs: material.prs,
        to_check: material.to_check,
        unsure: material.unsure,
        unread: material.unread,
        checks: checks
            .map(|(name, result)| ReleaseCheck {
                name: name.clone(),
                result: result.clone(),
            })
            .collect(),
    }
}

/// 1回の終わりを必ず残す。スレッドが途中で落ちても「集めている」のまま残さない（残すと、起動し直すまで
/// 次を始められない）。
struct Running<'a> {
    service: &'a Service,
    desk: &'a ReleaseDesk,
    key: &'a str,
    error: Option<String>,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let error = self
            .error
            .take()
            .or_else(|| std::thread::panicking().then(|| "集める途中で処理が落ちた".to_string()));
        let now = self.service.clock.now();
        if let Some(run) = lock(&self.desk.kept).runs.get_mut(self.key) {
            run.finished_at = Some(now);
            run.error = error;
        }
    }
}

impl Service {
    /// main へ入れる前の材料を使えるようにする。1回だけ呼べる。
    pub fn enable_releases(&self, desk: ReleaseDesk) -> Result<(), String> {
        self.release_desk
            .set(desk)
            .map_err(|_| "main へ入れる前の材料はもう設定してある".to_string())
    }

    /// bot に [`collect_release_tool`] を出すか。
    pub(crate) fn releases_enabled(&self) -> bool {
        self.release_desk.get().is_some()
            && self.merge_queue.get().is_some_and(|q| !q.repos.is_empty())
    }

    /// dot の MCP の `collect_release_material`。
    pub(crate) fn dot_collect_release(
        self: &Arc<Self>,
        coordinator: &CoordinatorId,
        input: &Value,
    ) -> Result<Value, ApiError> {
        let args: CollectArgs = arguments(input)?;
        let project = match (self.coordinator_scope(coordinator)?, args.project) {
            (Some(own), Some(asked)) if own != asked => {
                return Err(invalid("受け持ちの企画の材料だけを集められる"));
            }
            (Some(own), _) => own,
            (None, Some(asked)) => asked,
            (None, None) => return Err(invalid("project で企画を選ぶ")),
        };
        let repo = args.repo.as_deref().map(parse_repo).transpose()?;
        if !self.bot_running() {
            return Err(bot_control::fenced());
        }
        let request = StartReleaseRequest { project, repo };
        let (repo, head) = self.start_release_for(&request, Asker::Bot)?;
        Ok(json!({
            "status": "collecting",
            "project": request.project,
            "repo": format!("{}/{}", repo.owner, repo.name),
            "head": head,
            "message": "材料を裏で集め始めた（数十秒かかる）。できたら、main への Draft の PR を作るかの判断待ちが1つ出る。答えるのは利用者だけで、答えはこの会話には届かないので、待たずにターンを終えてよい。集められなかったときは判断待ちが出ない。理由は、企画の看板を開き直すと「main に入れる」の帯に出るので、そう利用者に伝えておく。",
        }))
    }

    /// bot の頼みを断るか。利用者がまだ答えていないか、PR を作っている途中の材料があるか、前の材料のあとに `head` が進んでいなければ断る。
    fn refuse_bot_release(
        &self,
        desk: &ReleaseDesk,
        repo: &RepoRef,
        head: &str,
    ) -> Result<(), ApiError> {
        let last = {
            let releases = lock(&desk.kept);
            let records = &releases.kept.records;
            let mut last = None;
            for record in records.iter().filter(|r| same_repo(&r.repo, repo)) {
                if record.outcome.is_none() {
                    match self.release_reply(&record.id)? {
                        Reply::Open => return Err(conflict(STILL_OPEN)),
                        Reply::Make => return Err(conflict(MAKING)),
                        Reply::No | Reply::Missing => {}
                    }
                }
                last = Some(record.head_sha.clone());
            }
            last
        };
        // GitHub を待つので、ロックは持たない。
        if let Some(last) = last
            && desk
                .github
                .branch_sha(repo, head)
                .map_err(super::upstream)?
                == last
        {
            return Err(conflict(format!(
                "前の材料のあと、{head} に新しく入ったものはない。集め直すかは、利用者が画面で決める"
            )));
        }
        Ok(())
    }

    /// 企画の、マージキューを設定したリポジトリと、その merge 先。同じリポジトリの設定が並ぶときは、
    /// キューに入れるときと同じく先のものを使う。
    fn release_repos(&self, project: &ProjectId) -> Vec<(RepoRef, String)> {
        let mut found: Vec<(RepoRef, String)> = Vec::new();
        for config in self.merge_queue.get().iter().flat_map(|q| &q.repos) {
            if &config.project == project && !found.iter().any(|(r, _)| same_repo(r, &config.repo))
            {
                found.push((config.repo.clone(), config.base.clone()));
            }
        }
        found
    }

    /// 企画の材料の一覧（`GET /v2/release-candidates`）。
    pub fn releases(&self, project: &ProjectId) -> Result<ReleaseList, ApiError> {
        self.require_project(project)?;
        let Some(desk) = self.release_desk.get() else {
            return Ok(ReleaseList {
                project: project.clone(),
                repos: Vec::new(),
            });
        };
        let releases = lock(&desk.kept);
        let repos = self
            .release_repos(project)
            .into_iter()
            .map(|(repo, head)| {
                let mut newest = releases.kept.records.iter().rev();
                let latest = newest
                    .find(|r| &r.project == project && same_repo(&r.repo, &repo))
                    .map(|r| Ok::<_, ApiError>(r.shown(self.release_reply(&r.id)?)))
                    .transpose()?;
                Ok(ReleaseRepo {
                    run: releases.runs.get(&run_key(&repo)).cloned(),
                    latest,
                    head,
                    repo,
                })
            })
            .collect::<Result<_, ApiError>>()?;
        Ok(ReleaseList {
            project: project.clone(),
            repos,
        })
    }

    /// 材料の全部（`GET /v2/release-candidates/material`）。
    pub fn release_material(&self, id: &AttentionId) -> Result<ReleaseMaterialText, ApiError> {
        let found = self.release_desk.get().and_then(|desk| {
            let releases = lock(&desk.kept);
            let mut records = releases.kept.records.iter();
            let record = records.find(|record| &record.id == id)?;
            Some(record.markdown.clone())
        });
        Ok(ReleaseMaterialText {
            id: id.clone(),
            markdown: found.ok_or_else(|| not_found("この材料"))?,
        })
    }

    /// 材料を裏で集め始める（`POST /v2/release-candidates`）。
    pub fn start_release(
        self: &Arc<Self>,
        request: &StartReleaseRequest,
    ) -> Result<ReleaseList, ApiError> {
        self.start_release_for(request, Asker::User)?;
        self.releases(&request.project)
    }

    /// 材料を裏で集め始める。返すのは、集めるリポジトリと、入れるブランチ。
    fn start_release_for(
        self: &Arc<Self>,
        request: &StartReleaseRequest,
        asker: Asker,
    ) -> Result<(RepoRef, String), ApiError> {
        let project = &request.project;
        self.require_project(project)?;
        let Some(desk) = self.release_desk.get() else {
            return Err(conflict(
                "この Deck では main へ入れる前の材料を集められない",
            ));
        };
        self.refuse_while_draining()?;
        let mut repos = self.release_repos(project);
        if let Some(wanted) = &request.repo {
            repos.retain(|(repo, _)| same_repo(repo, wanted));
        }
        let (repo, head) = match <[_; 1]>::try_from(repos) {
            Ok([one]) => one,
            Err(repos) if repos.is_empty() => {
                return Err(invalid(
                    "マージキュー（config.json の merge_queue）を設定したリポジトリだけで使える",
                ));
            }
            Err(_) => return Err(invalid("リポジトリが複数あるので、repo で選ぶ")),
        };
        if asker == Asker::Bot {
            self.refuse_bot_release(desk, &repo, &head)?;
            // GitHub を待つ間に、版の切り替えが始まることがある。
            self.refuse_while_draining()?;
        }
        let key = run_key(&repo);
        let waiting = {
            let mut releases = lock(&desk.kept);
            releases.writable()?;
            if releases.runs.get(&key).is_some_and(ReleaseRun::running) {
                return Err(conflict("材料はもう集めている。終わるのを待つ"));
            }
            let mut waiting = Vec::new();
            for record in &releases.kept.records {
                if record.outcome.is_none() && same_repo(&record.repo, &repo) {
                    match self.release_reply(&record.id)? {
                        Reply::Make => return Err(conflict(MAKING)),
                        // 確かめている間に、利用者が画面で集めたとき。
                        Reply::Open if asker == Asker::Bot => return Err(conflict(STILL_OPEN)),
                        Reply::Open | Reply::No | Reply::Missing => {}
                    }
                    waiting.push(record.id.clone());
                }
            }
            let run = ReleaseRun {
                started_at: self.clock.now(),
                finished_at: None,
                error: None,
            };
            releases.runs.insert(key.clone(), run);
            waiting
        };
        let started = (repo.clone(), head.clone());
        let (service, project) = (self.clone(), project.clone());
        std::thread::spawn(move || {
            let Some(desk) = service.release_desk.get() else {
                return;
            };
            let mut running = Running {
                service: &service,
                desk,
                key: &key,
                error: None,
            };
            running.error = service
                .collect_release(desk, project, (repo, head), &waiting, asker)
                .err()
                .map(|error| error.message);
        });
        Ok(started)
    }

    /// 材料を集めて残し、判断待ちを開く。`waiting` は、集め始めたときに答えを待っていた材料。
    fn collect_release(
        &self,
        desk: &ReleaseDesk,
        project: ProjectId,
        (repo, head): (RepoRef, String),
        waiting: &[AttentionId],
        asker: Asker,
    ) -> Result<(), ApiError> {
        let github = &desk.github;
        let base = github.default_branch(&repo).map_err(super::upstream)?;
        if base == head {
            return Err(invalid(format!(
                "マージキューの merge 先が既定のブランチ（{base}）なので、入れるものがない"
            )));
        }
        let material = github
            .material(&repo, &base, &head)
            .map_err(super::upstream)?;
        if material.commits == 0 {
            return Err(invalid(format!("{base} にまだない変更はない")));
        }
        let now = self.clock.now();
        let random = RandomState::new().hash_one(&material.head_sha);
        let record = Record {
            id: AttentionId(new_id(PREFIX, now, random)),
            project,
            repo,
            base,
            head,
            made_at: now,
            counts: counts_of(&material),
            markdown: visible(&material.markdown),
            // スクリプトが、見えない文字を除いてから効かない形にしている。ここで何か除くと、効く形に戻りうる。
            pr_body: material.pr_body,
            base_sha: material.base_sha,
            head_sha: material.head_sha,
            outcome: None,
            tries: 0,
            error: None,
            retry_at: None,
        };
        self.ask_release(desk, record, waiting, asker)
    }

    /// 材料を残してから、判断待ちを開く。開けなければ材料も消す。2つのロックは、いつも材料、本体の順に取る。
    fn ask_release(
        &self,
        desk: &ReleaseDesk,
        record: Record,
        waiting: &[AttentionId],
        asker: Asker,
    ) -> Result<(), ApiError> {
        let now = record.made_at;
        let mut releases = lock(&desk.kept);
        let before = releases.kept.clone();
        let mut next = before.clone();
        next.records.push(record.clone());
        releases.save(next)?;
        let opened = (|| {
            let mut inner = lock(&self.inner);
            // 停止も `inner` の内側でフェンスを閉じるので、停止が先なら開かない。
            if asker == Asker::Bot && !self.bot_running() {
                return Err(bot_control::fenced());
            }
            let mut events = Vec::new();
            let mut replaces = None;
            // 集めている間に見回りが PR を作り終えていることもあるので、結末の決まったものも見る。
            let old = before.records.iter().filter(|r| waiting.contains(&r.id));
            for Record { id, outcome, .. } in old {
                let item = match inner.store.attention(id) {
                    Ok(item) => item,
                    Err(StoreError::NotFound) => continue,
                    Err(error) => return Err(cannot_ask(error)),
                };
                match Reply::of(&item) {
                    Reply::Open => {
                        events.push(superseded(id, now));
                        replaces = Some(id.clone());
                    }
                    // 作れなかったのなら、新しい方で聞き直してよい。
                    Reply::Make if matches!(outcome, Some(Outcome::Failed(_))) => {}
                    Reply::Make => return Err(conflict(ANSWERED)),
                    Reply::No | Reply::Missing => {}
                }
            }
            events.push(DeckEvent::AttentionOpened(AttentionItem {
                id: record.id.clone(),
                kind: AttentionKind::Decision,
                status: AttentionStatus::Open,
                ask: ask_text(&record),
                options: options(&record.base),
                multi_select: false,
                // main へ入れるかは利用者だけが決めるので、Deck は推さず、期限なしで待つ。
                recommended: None,
                work: None,
                session: None,
                permission: None,
                answer: None,
                created_at: now,
                resolved_at: None,
                deadline: None,
                on_timeout: TimeoutDefault::Hold,
                premise: None,
                replaces,
                resolution: None,
                risk: None,
                high_impact: None,
                touches_main: None,
                by_policy: None,
                reversal: None,
                display: None,
                suggestion: None,
            }));
            self.record_all(&mut inner, now, events).map_err(cannot_ask)
        })();
        if opened.is_err()
            && let Err(error) = releases.save(before)
        {
            eprintln!("deck-service: {}", error.message);
        }
        opened
    }

    /// 判断待ちの今の答え。
    fn release_reply(&self, id: &AttentionId) -> Result<Reply, ApiError> {
        match lock(&self.inner).store.attention(id) {
            Ok(item) => Ok(Reply::of(&item)),
            Err(StoreError::NotFound) => Ok(Reply::Missing),
            Err(error) => Err(internal(error)),
        }
    }

    /// 答えの付いた材料を片付ける：「作る」なら PR を作り、ほかは閉じる。deck-service が10秒ほどごとに呼ぶ。
    pub fn release_tick(&self) {
        let Some(desk) = self.release_desk.get() else {
            return;
        };
        // 版を切り替える前のドレインの間は、外へ書かない。次の版が続きをする。
        if self.draining() {
            return;
        }
        let now = self.clock.now();
        let pending: Vec<Record> = {
            let releases = lock(&desk.kept);
            let records = releases.kept.records.iter();
            records.filter(|r| r.outcome.is_none()).cloned().collect()
        };
        for record in pending {
            let id = &record.id;
            match self.release_reply(id) {
                Ok(Reply::Open) => {}
                Ok(Reply::Make) => {
                    if record.retry_at.is_none_or(|at| at <= now) {
                        self.open_release_pr(desk, &record, now);
                    }
                }
                Ok(Reply::No) => lock(&desk.kept).settle(id, Outcome::Declined),
                Ok(Reply::Missing) => {
                    lock(&desk.kept).settle(id, Outcome::Failed(NO_ASK.into()));
                }
                Err(error) => eprintln!(
                    "deck-service: main への PR の判断待ちを読めない: {}",
                    error.message
                ),
            }
        }
    }

    fn open_release_pr(&self, desk: &ReleaseDesk, record: &Record, now: Timestamp) {
        let (github, repo) = (&desk.github, &record.repo);
        let find = || github.find_draft(repo, &record.base, &record.head_sha);
        let made = || {
            // 前に作れていたら、そのあと main が動いていても、それが答え。
            if let Some(pr) = find()? {
                return Ok(pr);
            }
            if github.branch_sha(repo, &record.base)? != record.base_sha {
                return Err(SourceError::Refused(format!(
                    "材料を集めたあとに {} が動いた。もう一度、材料から集める",
                    record.base
                )));
            }
            github.open_draft(repo, &draft_of(record))
        };
        let last = record.tries + 1 >= MAX_TRIES;
        let opened = made().or_else(|error| match last.then(find) {
            // もう試さないので、作れたのに返事だけ受け取れなかったのでないかを見ておく。
            Some(Ok(Some(pr))) => Ok(pr),
            _ => Err(error),
        });
        let mut releases = lock(&desk.kept);
        match opened {
            Ok(pr) => releases.settle(
                &record.id,
                Outcome::Created(ReleasePrLink {
                    number: pr.number,
                    url: pr.url,
                }),
            ),
            Err(SourceError::Refused(why)) => releases.settle(&record.id, Outcome::Failed(why)),
            Err(error) if last => {
                releases.settle(&record.id, Outcome::Failed(error.to_string()));
            }
            Err(error) => releases.update(&record.id, |record| {
                record.tries += 1;
                record.error = Some(error.to_string());
                let wait = RETRY_SECS * i64::from(record.tries);
                record.retry_at = Timestamp::from_unix_secs(now.unix_secs() + wait);
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(n: i64, outcome: Option<Outcome>) -> Record {
        Record {
            id: AttentionId(format!("{PREFIX}{n}")),
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            base: "main".into(),
            base_sha: "b".into(),
            head: "develop".into(),
            head_sha: "h".into(),
            made_at: Timestamp::from_unix_secs(n).unwrap(),
            counts: ReleaseCounts::default(),
            markdown: "M".into(),
            pr_body: "P".into(),
            outcome,
            tries: 0,
            error: None,
            retry_at: None,
        }
    }

    #[test]
    fn the_records_survive_a_restart_and_old_finished_ones_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RELEASE_FILE);
        let mut releases = Releases::open(path.clone());
        // 1件目はまだ答えがないので、古くても残す。
        let records: Vec<Record> = (0..KEPT as i64 + 3)
            .map(|n| record(n, (n > 0).then_some(Outcome::Declined)))
            .collect();
        releases
            .save(File {
                version: 0,
                records,
            })
            .unwrap();
        let again = Releases::open(path);
        let kept: Vec<&str> = again.kept.records.iter().map(|r| &*r.id.0).collect();
        assert_eq!(kept.len(), KEPT);
        assert_eq!(kept[..2], ["release:0", "release:4"]);
        assert_eq!(again.kept.records, releases.kept.records);
    }

    #[test]
    fn an_unreadable_file_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RELEASE_FILE);
        for text in ["壊れた", r#"{"version":99}"#] {
            std::fs::write(&path, text).unwrap();
            let mut releases = Releases::open(path.clone());
            assert!(releases.save(File::default()).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn a_missing_part_is_told() {
        let mut record = record(1, None);
        record.counts.unread = 2;
        let text = ask_text(&record);
        assert!(text.contains("必須の検査：読めなかった"), "{text}");
        assert!(text.contains("2 件あり、この材料は欠けている"), "{text}");
    }
}
