//! テスト用の取得元。deck-service などの担当が、本物の `gh`・`claude` なしでテストするために使う。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use deck_api::{
    AgentSession, Column, Freshness, GitHubItem, PrRef, ProjectSummary, RepoRef, Timestamp,
    WorkDetail, WorkRef, WorkSummary,
};

use crate::{
    AgentSource, BoardReader, BoardWriter, Fetched, GitHubBoard, IdeaMaterial, IdeaMaterialSource,
    ProjectItem, SourceError, WorkSource,
};

/// 決めた企画と作業を返す [`WorkSource`]。`fail_with` を入れると失敗を返す。
#[derive(Debug, Clone, Default)]
pub struct FakeWorkSource {
    pub projects: Vec<ProjectSummary>,
    pub works: Vec<WorkSummary>,
    /// [`WorkSource::fetch_work_detail`] が `summary.work` の一致するものを返す。
    pub details: Vec<WorkDetail>,
    pub fetched_at: Option<Timestamp>,
    pub fail_with: Option<SourceError>,
    /// [`WorkSource::fetch_works`] だけを失敗にする（`gh` が応答しないときの形。企画は設定から作れる）。
    pub fail_works: Option<SourceError>,
    /// [`WorkSource::fetch_works`] が `works` と一緒に返す、一部だけ取れなかった失敗
    /// （[`Fetched::problem`]）。
    pub works_problem: Option<SourceError>,
    /// [`WorkSource::fetch_pr`] で読んだ PR（呼ばれた順）。PR は `prs`、なければ `works` の同じ repo と
    /// 番号の PR を返す。
    pub pr_reads: Arc<Mutex<Vec<(RepoRef, u32)>>>,
    /// どの作業にも付いていない PR（fork から出た PR など）。[`WorkSource::fetch_pr`] だけが返す。
    pub prs: Vec<(RepoRef, PrRef)>,
}

impl FakeWorkSource {
    fn result<T: Clone>(&self, items: &[T]) -> Result<Fetched<T>, SourceError> {
        if let Some(error) = &self.fail_with {
            return Err(error.clone());
        }
        Ok(Fetched {
            at: self
                .fetched_at
                .unwrap_or_else(|| Timestamp::from_unix_secs(0).expect("0 は範囲内")),
            items: items.to_vec(),
            problem: None,
        })
    }
}

impl WorkSource for FakeWorkSource {
    fn fetch_projects(&self) -> Result<Fetched<ProjectSummary>, SourceError> {
        self.result(&self.projects)
    }

    fn fetch_works(&self) -> Result<Fetched<WorkSummary>, SourceError> {
        if let Some(error) = &self.fail_works {
            return Err(error.clone());
        }
        let mut fetched = self.result(&self.works)?;
        fetched.problem = self.works_problem.clone();
        Ok(fetched)
    }

    fn fetch_work_detail(&self, work: &WorkRef) -> Result<WorkDetail, SourceError> {
        if let Some(error) = &self.fail_with {
            return Err(error.clone());
        }
        self.details
            .iter()
            .find(|detail| detail.summary.work == *work)
            .cloned()
            .ok_or_else(|| SourceError::Failed(format!("作業の詳細がない: #{}", work.issue.0)))
    }

    fn fetch_pr(&self, repo: &RepoRef, number: u32) -> Result<PrRef, SourceError> {
        self.pr_reads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((repo.clone(), number));
        if let Some(error) = &self.fail_with {
            return Err(error.clone());
        }
        self.prs
            .iter()
            .find(|(owner, pr)| owner == repo && pr.number == number)
            .map(|(_, pr)| pr.clone())
            .or_else(|| {
                self.works
                    .iter()
                    .filter(|work| work.work.repo == *repo)
                    .find_map(|work| work.pr.clone().filter(|pr| pr.number == number))
            })
            .ok_or_else(|| SourceError::Failed(format!("PR がない: #{number}")))
    }
}

/// 決めた材料を返す [`IdeaMaterialSource`]。読んだ番号を覚える。
#[derive(Debug, Clone, Default)]
pub struct FakeIdeaMaterials(pub Arc<Mutex<FakeIdeaMaterialsState>>);

#[derive(Debug, Default)]
pub struct FakeIdeaMaterialsState {
    /// Issue の番号ごとの材料。
    pub materials: HashMap<u32, IdeaMaterial>,
    /// `materials` にない番号に返す材料（見本のサーバー用）。`None` なら読めなかったことにする。
    pub otherwise: Option<IdeaMaterial>,
    pub fail_with: Option<SourceError>,
    pub calls: Vec<Vec<u32>>,
}

impl IdeaMaterialSource for FakeIdeaMaterials {
    fn idea_materials(
        &self,
        _repo: &RepoRef,
        numbers: &[u32],
    ) -> Result<HashMap<u32, IdeaMaterial>, SourceError> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.calls.push(numbers.to_vec());
        if let Some(error) = &state.fail_with {
            return Err(error.clone());
        }
        Ok(numbers
            .iter()
            .filter_map(|n| {
                let found = state.materials.get(n).or(state.otherwise.as_ref())?;
                Some((*n, found.clone()))
            })
            .collect())
    }
}

/// 決めた実行を返す [`crate::BranchCi`]。
#[derive(Debug, Clone, Default)]
pub struct FakeBranchCi(pub Arc<Mutex<FakeBranchCiState>>);

#[derive(Debug, Default)]
pub struct FakeBranchCiState {
    pub runs: Vec<crate::BranchRun>,
    /// 実行の ID ごとの job。なければ、job を読むのは失敗にする。
    pub jobs: HashMap<u64, crate::RunJobs>,
    pub fail_with: Option<SourceError>,
    /// [`crate::BranchCi::runs`] で読んだリポジトリとブランチ（呼ばれた順）。
    pub reads: Vec<(RepoRef, String)>,
}

impl crate::BranchCi for FakeBranchCi {
    fn runs(&self, repo: &RepoRef, branch: &str) -> Result<Vec<crate::BranchRun>, SourceError> {
        let mut state = self.0.lock().unwrap();
        state.reads.push((repo.clone(), branch.to_owned()));
        match &state.fail_with {
            Some(error) => Err(error.clone()),
            None => Ok(state.runs.clone()),
        }
    }

    fn jobs(
        &self,
        _repo: &RepoRef,
        run: u64,
        _attempt: u32,
    ) -> Result<crate::RunJobs, SourceError> {
        let state = self.0.lock().unwrap();
        let jobs = state.jobs.get(&run).cloned();
        jobs.ok_or_else(|| SourceError::Failed(format!("実行 {run} の job を読めない")))
    }
}

/// 1つのリポジトリをまねる [`crate::ReleaseGitHub`]。既定のブランチは `main`。
#[derive(Debug, Clone, Default)]
pub struct FakeRelease(pub Arc<Mutex<FakeReleaseState>>);

#[derive(Debug, Default)]
pub struct FakeReleaseState {
    /// ブランチの名前ごとの、今のコミット。
    pub heads: HashMap<String, String>,
    /// 集める材料。`None` なら集められなかったことにする。
    pub material: Option<crate::ReleaseMaterial>,
    /// 決めると、PR を作るのだけを失敗にする。
    pub fail_open: Option<SourceError>,
    /// 集めた材料の、入れる先と入れるもの（呼ばれた順）。
    pub collected: Vec<(String, String)>,
    /// PR を作ろうとした回数（失敗も数える）。
    pub tries: u32,
    /// 決めると、PR はできたのに返事を受け取れなかったことにする。
    pub lose_reply: bool,
    /// 作った PR（番号は 1 から）。
    pub drafts: Vec<crate::ReleaseDraft>,
}

fn fake_release_pr(repo: &RepoRef, number: usize) -> crate::ReleasePr {
    crate::ReleasePr {
        number: u32::try_from(number).unwrap_or(u32::MAX),
        url: format!(
            "https://github.com/{}/{}/pull/{number}",
            repo.owner, repo.name
        ),
    }
}

impl FakeRelease {
    pub fn state(&self) -> std::sync::MutexGuard<'_, FakeReleaseState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl crate::ReleaseGitHub for FakeRelease {
    fn default_branch(&self, _repo: &RepoRef) -> Result<String, SourceError> {
        Ok("main".into())
    }

    fn branch_sha(&self, _repo: &RepoRef, branch: &str) -> Result<String, SourceError> {
        self.state()
            .heads
            .get(branch)
            .cloned()
            .ok_or_else(|| SourceError::Failed(format!("{branch} を読めない")))
    }

    fn material(
        &self,
        _repo: &RepoRef,
        base: &str,
        head: &str,
    ) -> Result<crate::ReleaseMaterial, SourceError> {
        let mut state = self.state();
        state.collected.push((base.into(), head.into()));
        state
            .material
            .clone()
            .ok_or_else(|| SourceError::Failed("材料を集められない".into()))
    }

    fn open_draft(
        &self,
        repo: &RepoRef,
        draft: &crate::ReleaseDraft,
    ) -> Result<crate::ReleasePr, SourceError> {
        let mut state = self.state();
        state.tries += 1;
        if let Some(error) = &state.fail_open {
            return Err(error.clone());
        }
        state.drafts.push(draft.clone());
        if state.lose_reply {
            return Err(SourceError::Failed("時間切れ".into()));
        }
        Ok(fake_release_pr(repo, state.drafts.len()))
    }

    fn find_draft(
        &self,
        repo: &RepoRef,
        base: &str,
        head_sha: &str,
    ) -> Result<Option<crate::ReleasePr>, SourceError> {
        let state = self.state();
        let mut drafts = state.drafts.iter();
        let at = drafts.position(|d| d.head_sha == head_sha && d.base == base);
        Ok(at.map(|at| fake_release_pr(repo, at + 1)))
    }
}

/// 決めたセッションを返す [`AgentSource`]。`freshness` は呼ばれた `now` で判定し直すので、
/// 準拠テスト（[`crate::conformance::check_agent_source`]）を通る。
#[derive(Debug, Default)]
pub struct FakeAgentSource {
    pub sessions: Vec<AgentSession>,
    pub fail_with: Option<SourceError>,
    /// 呼ばれた `now` の記録。
    pub calls: Mutex<Vec<Timestamp>>,
}

impl AgentSource for FakeAgentSource {
    fn fetch_sessions(&self, now: Timestamp) -> Result<Fetched<AgentSession>, SourceError> {
        self.calls.lock().unwrap().push(now);
        if let Some(error) = &self.fail_with {
            return Err(error.clone());
        }
        let items = self
            .sessions
            .iter()
            .cloned()
            .map(|mut session| {
                let observed_at = session.observed.as_ref().map(|o| o.at);
                session.freshness = Freshness::classify(observed_at, now);
                session
            })
            .collect();
        Ok(Fetched {
            at: now,
            items,
            problem: None,
        })
    }
}

/// [`FakeBoard`] の中身。テストはロックして読み書きする。
#[derive(Debug, Default)]
pub struct FakeBoardState {
    pub items: Vec<(GitHubBoard, ProjectItem)>,
    /// 成功した書き込み。
    pub writes: Vec<(GitHubBoard, GitHubItem, Column)>,
    /// Issue に付いているラベル。
    pub labels: Vec<(GitHubItem, String)>,
    /// 成功したラベルの書き込み（付けたら `true`）。今の状態と同じで書かなかったものは入らない。
    pub label_writes: Vec<(GitHubItem, String, bool)>,
    /// 書き込みの時刻にする unix 秒。
    pub now: i64,
    pub fail_writes: Option<SourceError>,
    /// ラベルの書き込みだけを失敗にする。
    pub fail_labels: Option<SourceError>,
    /// PR の項目。[`BoardWriter::set_label`] は PR に触らない。
    pub pull_requests: Vec<GitHubItem>,
    pub fail_quota: Option<SourceError>,
    pub fail_fetch: Option<SourceError>,
    /// [`BoardReader::fetch_items`] を呼んだ回数。
    pub fetches: u32,
    /// 次の [`BoardReader::poll_changes`] が返す値。返したら `false` に戻る。
    pub changed: bool,
    /// 最後の [`BoardReader::poll_changes`] に渡した head。
    pub heads: Vec<(RepoRef, String)>,
}

impl FakeBoardState {
    /// 項目の Status を置く（GitHub の画面で変えた場合など）。
    pub fn put(&mut self, board: &GitHubBoard, item: &GitHubItem, status: Option<Column>, at: i64) {
        let value = ProjectItem {
            item: item.clone(),
            project_item_id: format!("PVTI_{}_{item}", board.number),
            status,
            updated_at: Timestamp::from_unix_secs(at).expect("時刻は範囲内"),
        };
        match self
            .items
            .iter_mut()
            .find(|(b, existing)| b == board && existing.item == *item)
        {
            Some((_, existing)) => *existing = value,
            None => self.items.push((board.clone(), value)),
        }
    }
}

/// メモリ上の GitHub Projects。[`BoardWriter`] と [`BoardReader`] を差し替える。
#[derive(Debug, Default)]
pub struct FakeBoard {
    pub state: Mutex<FakeBoardState>,
}

impl BoardWriter for FakeBoard {
    fn set_column(
        &self,
        board: &GitHubBoard,
        item: &GitHubItem,
        column: Column,
    ) -> Result<ProjectItem, SourceError> {
        let mut state = self.state.lock().unwrap();
        if let Some(error) = &state.fail_writes {
            return Err(error.clone());
        }
        let now = state.now;
        state.put(board, item, Some(column), now);
        state.writes.push((board.clone(), item.clone(), column));
        Ok(state
            .items
            .iter()
            .find(|(b, existing)| b == board && existing.item == *item)
            .map(|(_, item)| item.clone())
            .expect("直前に置いた"))
    }

    fn set_label(&self, item: &GitHubItem, label: &str, present: bool) -> Result<(), SourceError> {
        let mut state = self.state.lock().unwrap();
        if let Some(error) = state.fail_writes.as_ref().or(state.fail_labels.as_ref()) {
            return Err(error.clone());
        }
        if state.pull_requests.contains(item) {
            return Ok(());
        }
        let has = state
            .labels
            .iter()
            .any(|(i, name)| i == item && name == label);
        if has == present {
            return Ok(());
        }
        if present {
            state.labels.push((item.clone(), label.to_owned()));
        } else {
            state
                .labels
                .retain(|(i, name)| !(i == item && name == label));
        }
        state
            .label_writes
            .push((item.clone(), label.to_owned(), present));
        Ok(())
    }
}

impl BoardReader for FakeBoard {
    fn check_quota(&self) -> Result<(), SourceError> {
        match &self.state.lock().unwrap().fail_quota {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    fn fetch_items(&self, board: &GitHubBoard) -> Result<Vec<ProjectItem>, SourceError> {
        let mut state = self.state.lock().unwrap();
        state.fetches += 1;
        if let Some(error) = &state.fail_fetch {
            return Err(error.clone());
        }
        Ok(state
            .items
            .iter()
            .filter(|(b, _)| b == board)
            .map(|(_, item)| item.clone())
            .collect())
    }

    fn poll_changes(&self, heads: &[(RepoRef, String)]) -> Result<bool, SourceError> {
        let mut state = self.state.lock().unwrap();
        state.heads = heads.to_vec();
        Ok(std::mem::take(&mut state.changed))
    }
}

/// [`FakeMergeQueueGitHub`] の PR 1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeQueuePr {
    pub title: String,
    pub state: deck_api::PrState,
    pub base: String,
    pub head_sha: String,
    pub labels: Vec<String>,
    /// 前に付いていて、今は外れたラベル。
    pub labeled_before: Vec<String>,
    /// 本文。空なら「題 の本文」を返す。
    pub body: String,
    /// head のブランチが fork にある。
    pub from_fork: bool,
    /// head のブランチ。空なら `feature/pr-<番号>` を返す。
    pub head_branch: String,
    /// GitHub の自動マージが有効。
    pub auto_merge: bool,
    /// merge 先に対する様子。
    pub branch_state: crate::BranchState,
    /// head のチェックの様子。
    pub checks: crate::ChecksSummary,
    /// 作者。空なら `sorairodesk`。
    pub author: String,
}

impl Default for FakeQueuePr {
    fn default() -> Self {
        Self {
            title: String::new(),
            state: deck_api::PrState::Open,
            base: "develop".into(),
            head_sha: String::new(),
            labels: vec![],
            labeled_before: vec![],
            body: String::new(),
            from_fork: false,
            head_branch: String::new(),
            auto_merge: false,
            branch_state: crate::BranchState::Unknown,
            checks: crate::ChecksSummary::default(),
            author: String::new(),
        }
    }
}

impl FakeQueueRepo {
    /// [`Self::fail_reads`] に入れたものなら、失敗を返す。
    fn readable(&self, what: &str) -> Result<(), SourceError> {
        match self.fail_reads.contains(what) {
            true => Err(SourceError::Failed("GitHub が 502 を返した".into())),
            false => Ok(()),
        }
    }
}

fn fake_body(pr: &FakeQueuePr) -> String {
    if pr.body.is_empty() {
        format!("{} の本文", pr.title)
    } else {
        pr.body.clone()
    }
}

/// [`FakeMergeQueueGitHub`] の中身。テストが直接いじる。
#[derive(Debug, Clone, Default)]
pub struct FakeQueueRepo {
    pub prs: std::collections::HashMap<u32, FakeQueuePr>,
    /// 先にあるコミット（`(祖先, 子孫)`）。同じ sha はいつも含む。
    pub descendants: std::collections::HashSet<(String, String)>,
    /// `Some` なら、含むかの判定だけがこの失敗を返す。
    pub fail_contains: Option<SourceError>,
    /// `Some` なら、自動マージの付け外し（`set_auto_merge`）だけがこの失敗を返す。
    pub fail_auto_merge: Option<SourceError>,
    /// `Some` なら、この名前のラベルの付け外しだけを断る（反映されない）。
    pub fail_label: Option<String>,
    /// Ready にできない PR。
    pub fail_ready: std::collections::HashSet<u32>,
    /// `true` なら、次に Ready にするとき、効いたのに失敗と返す。
    pub ready_then_fail: bool,
    /// `Some` なら、次に Ready にするのと同時に、この head が push される。
    pub push_on_ready: Option<String>,
    /// `Some((書き込みの行の頭, PR, head))` なら、その書き込みが届く直前に、この head が push される。
    pub push_on_write: Option<(String, u32, String)>,
    /// PR の差分。ない PR は `+change`。`Some(None)` は GitHub が大きすぎて出さない差分。
    pub diffs: std::collections::HashMap<u32, Option<String>>,
    /// PR を1つずつ読んだ回数（開いている PR の一覧は数えない）。
    pub pr_reads: u32,
    /// fork も入れた一覧（`all_open_prs`）を読んだ回数。
    pub all_open_reads: u32,
    /// 含むかを聞いた回数。
    pub contains_calls: u32,
    /// 呼ばれた書き込み（`ready #7`、`label #7 queue`、`unlabel #7 queue`、`update #7 abc` の形）。
    pub writes: Vec<String>,
    /// `Some` なら、追いつかせ（`update_branch`）だけがこの失敗を返す。
    pub fail_update: Option<SourceError>,
    /// `Some` なら、`mark_ready` は送信（書き込みの記録）のあとでこの失敗を返す（結果不明の再現）。
    pub ready_error: Option<SourceError>,
    pub fail_with: Option<SourceError>,
    /// 決めた書き込みだけを失敗させる。
    pub fail_writes: Vec<FakeWriteFailure>,
    /// PR のコミット（追いつかせの照合用）。
    pub commits: std::collections::HashMap<u32, Vec<crate::PrCommit>>,
    /// トークンの持ち主。空なら読めない。
    pub viewer: String,
    /// 自動マージの有効化に付いてきた、期待する head。
    pub expected_heads: Vec<String>,
    /// Issue の本文。ない Issue は空。
    pub issue_bodies: std::collections::HashMap<u32, String>,
    /// 読むと失敗するもの。Issue の本文は `#12`、ファイルの一覧は空文字、ファイルの中身は道のり。
    pub fail_reads: std::collections::HashSet<String>,
    /// head のファイル（道のりと中身）。どの sha でも同じものを返す。
    pub files: std::collections::BTreeMap<String, String>,
}

/// 書き込みの失敗。[`FakeQueueRepo::writes`] の行が `write` で始まるものに当たる。
#[derive(Debug, Clone)]
pub struct FakeWriteFailure {
    pub write: String,
    pub error: SourceError,
    /// 失敗を返しても、GitHub の側では反映されている（時間切れのまね）。
    pub applied: bool,
}

/// 書き込みを記録し、失敗を決めてあれば（反映するか, 失敗）を返す。
fn fake_write(repo: &mut FakeQueueRepo, write: String) -> (bool, Result<(), SourceError>) {
    let failure = repo
        .fail_writes
        .iter()
        .find(|f| write.starts_with(&f.write))
        .cloned();
    if let Some((_, number, head)) = repo
        .push_on_write
        .take_if(|(on, ..)| write.starts_with(&*on))
        && let Some(pr) = repo.prs.get_mut(&number)
    {
        pr.head_sha = head;
    }
    repo.writes.push(write);
    match failure {
        Some(f) => (f.applied, Err(f.error)),
        None => (true, Ok(())),
    }
}

/// 1つのリポジトリをまねる [`crate::MergeQueueGitHub`]。
#[derive(Debug, Default)]
pub struct FakeMergeQueueGitHub {
    pub repo: Mutex<FakeQueueRepo>,
}

impl FakeMergeQueueGitHub {
    fn with<T>(
        &self,
        run: impl FnOnce(&mut FakeQueueRepo) -> Result<T, SourceError>,
    ) -> Result<T, SourceError> {
        let mut repo = self.repo.lock().expect("偽のリポジトリのロック");
        if let Some(error) = &repo.fail_with {
            return Err(error.clone());
        }
        run(&mut repo)
    }
}

fn fake_pr(repo: &mut FakeQueueRepo, number: u32) -> Result<&mut FakeQueuePr, SourceError> {
    repo.prs
        .get_mut(&number)
        .ok_or_else(|| SourceError::Failed(format!("PR #{number} がない")))
}

fn fake_label(repo: &FakeQueueRepo, label: &str) -> Result<(), SourceError> {
    match repo.fail_label.as_deref() == Some(label) {
        true => Err(SourceError::Refused("ラベルを変えられない".into())),
        false => Ok(()),
    }
}

fn fake_queue_pr(repo: &mut FakeQueueRepo, number: u32) -> Result<crate::QueuePr, SourceError> {
    let pr = fake_pr(repo, number)?;
    Ok(crate::QueuePr {
        number,
        title: pr.title.clone(),
        url: format!("https://github.com/example/project-deck/pull/{number}"),
        state: pr.state,
        base: pr.base.clone(),
        head_sha: pr.head_sha.clone(),
        labels: pr.labels.clone(),
        merge_sha: (pr.state == deck_api::PrState::Merged).then(|| format!("m{number}")),
        body: fake_body(pr),
        from_fork: pr.from_fork,
        head_branch: if pr.head_branch.is_empty() {
            format!("feature/pr-{number}")
        } else {
            pr.head_branch.clone()
        },
        author: if pr.author.is_empty() {
            "sorairodesk".into()
        } else {
            pr.author.clone()
        },
        auto_merge: pr.auto_merge,
    })
}

impl crate::MergeQueueGitHub for FakeMergeQueueGitHub {
    fn pr(&self, _: &RepoRef, number: u32) -> Result<crate::QueuePr, SourceError> {
        self.with(|repo| {
            repo.pr_reads += 1;
            fake_queue_pr(repo, number)
        })
    }

    fn open_prs(&self, _: &RepoRef, base: &str) -> Result<Vec<crate::QueuePr>, SourceError> {
        self.with(|repo| {
            let mut numbers: Vec<u32> = repo
                .prs
                .iter()
                .filter(|(_, pr)| {
                    pr.base == base
                        && matches!(pr.state, deck_api::PrState::Open | deck_api::PrState::Draft)
                })
                .map(|(number, _)| *number)
                .collect();
            numbers.sort_unstable();
            numbers
                .into_iter()
                .map(|number| fake_queue_pr(repo, number))
                .collect()
        })
    }

    fn all_open_prs(&self, _: &RepoRef) -> Result<Vec<crate::QueuePr>, SourceError> {
        let mut repo = self.repo.lock().expect("偽のリポジトリのロック");
        repo.all_open_reads += 1;
        if let Some(error) = &repo.fail_with {
            return Err(error.clone());
        }
        let open = |pr: &FakeQueuePr| {
            matches!(pr.state, deck_api::PrState::Open | deck_api::PrState::Draft)
        };
        let mut numbers: Vec<u32> = repo
            .prs
            .iter()
            .filter(|(_, pr)| open(pr))
            .map(|(number, _)| *number)
            .collect();
        numbers.sort_unstable_by(|a, b| b.cmp(a));
        numbers.truncate(crate::OPEN_PRS_MAX);
        numbers
            .into_iter()
            .map(|number| fake_queue_pr(&mut repo, number))
            .collect()
    }

    fn review_material(
        &self,
        _: &RepoRef,
        number: u32,
        _: &str,
    ) -> Result<crate::ReviewMaterial, SourceError> {
        self.with(|repo| {
            let pr = fake_pr(repo, number)?;
            let body = fake_body(pr);
            let from_fork = pr.from_fork;
            Ok(crate::ReviewMaterial {
                body,
                from_fork,
                diff: repo
                    .diffs
                    .get(&number)
                    .cloned()
                    .unwrap_or_else(|| Some("+change".into())),
            })
        })
    }

    fn mark_ready(&self, _: &RepoRef, number: u32) -> Result<(), SourceError> {
        self.with(|repo| {
            repo.writes.push(format!("ready #{number}"));
            if repo.fail_ready.contains(&number) {
                return Err(SourceError::Failed("Ready にできない".into()));
            }
            // 断られた分は、反映されない。
            if let Some(error @ SourceError::Refused(_)) = &repo.ready_error {
                return Err(error.clone());
            }
            let pr = fake_pr(repo, number)?;
            if pr.state == deck_api::PrState::Draft {
                pr.state = deck_api::PrState::Open;
            }
            if let Some(head) = repo.push_on_ready.take() {
                fake_pr(repo, number)?.head_sha = head;
            }
            if let Some(error) = &repo.ready_error {
                return Err(error.clone());
            }
            match std::mem::take(&mut repo.ready_then_fail) {
                true => Err(SourceError::Failed("時間切れ".into())),
                false => Ok(()),
            }
        })
    }

    fn contains(&self, _: &RepoRef, ancestor: &str, descendant: &str) -> Result<bool, SourceError> {
        self.with(|repo| {
            repo.contains_calls += 1;
            if let Some(error) = &repo.fail_contains {
                return Err(error.clone());
            }
            Ok(ancestor == descendant
                || repo
                    .descendants
                    .contains(&(ancestor.to_owned(), descendant.to_owned())))
        })
    }

    fn add_label(&self, _: &RepoRef, number: u32, label: &str) -> Result<(), SourceError> {
        self.with(|repo| {
            let (applied, result) = fake_write(repo, format!("label #{number} {label}"));
            fake_label(repo, label)?;
            let pr = fake_pr(repo, number)?;
            if applied && !pr.labels.iter().any(|l| l == label) {
                pr.labels.push(label.to_owned());
            }
            result
        })
    }

    fn remove_label(&self, _: &RepoRef, number: u32, label: &str) -> Result<(), SourceError> {
        self.with(|repo| {
            let (applied, result) = fake_write(repo, format!("unlabel #{number} {label}"));
            fake_label(repo, label)?;
            let pr = fake_pr(repo, number)?;
            if applied {
                pr.labels.retain(|l| l != label);
                pr.labeled_before.push(label.to_string());
            }
            result
        })
    }

    fn ever_labeled(&self, _: &RepoRef, number: u32, label: &str) -> Result<bool, SourceError> {
        self.with(|repo| {
            let pr = fake_pr(repo, number)?;
            Ok(
                pr.labels.iter().any(|l| l == label)
                    || pr.labeled_before.iter().any(|l| l == label),
            )
        })
    }

    fn file_paths(&self, _: &RepoRef, _: &str) -> Result<Vec<String>, SourceError> {
        self.with(|repo| {
            repo.readable("")?;
            Ok(repo.files.keys().cloned().collect())
        })
    }

    fn file_text(&self, _: &RepoRef, path: &str, _: &str) -> Result<Option<String>, SourceError> {
        self.with(|repo| {
            repo.readable(path)?;
            Ok(repo.files.get(path).cloned())
        })
    }

    fn issue_body(&self, _: &RepoRef, number: u32) -> Result<String, SourceError> {
        self.with(|repo| {
            repo.readable(&format!("#{number}"))?;
            Ok(repo.issue_bodies.get(&number).cloned().unwrap_or_default())
        })
    }

    fn set_auto_merge(
        &self,
        _: &RepoRef,
        number: u32,
        to: crate::AutoMerge<'_>,
    ) -> Result<(), SourceError> {
        self.with(|repo| {
            let (on, word) = match to {
                crate::AutoMerge::On { expected_head } => {
                    repo.expected_heads.push(expected_head.to_owned());
                    (true, "on")
                }
                crate::AutoMerge::Off => (false, "off"),
            };
            let (applied, result) = fake_write(repo, format!("auto-merge #{number} {word}"));
            if let Some(error) = &repo.fail_auto_merge {
                return Err(error.clone());
            }
            let pr = fake_pr(repo, number)?;
            if applied {
                pr.auto_merge = on;
            }
            result
        })
    }

    fn pr_commits(&self, _: &RepoRef, number: u32) -> Result<Vec<crate::PrCommit>, SourceError> {
        self.with(|repo| Ok(repo.commits.get(&number).cloned().unwrap_or_default()))
    }

    fn viewer(&self, _: &RepoRef) -> Result<String, SourceError> {
        self.with(|repo| match repo.viewer.is_empty() {
            true => Err(SourceError::Failed("持ち主を読めない".into())),
            false => Ok(repo.viewer.clone()),
        })
    }

    fn branch(&self, _: &RepoRef, number: u32) -> Result<crate::PrBranch, SourceError> {
        self.with(|repo| {
            repo.pr_reads += 1;
            let pr = fake_pr(repo, number)?;
            Ok(crate::PrBranch {
                state: pr.branch_state,
                head_sha: pr.head_sha.clone(),
            })
        })
    }

    fn checks(&self, _: &RepoRef, sha: &str) -> Result<crate::ChecksSummary, SourceError> {
        self.with(|repo| {
            Ok(repo
                .prs
                .values()
                .find(|pr| pr.head_sha == sha)
                .map(|pr| pr.checks)
                .unwrap_or_default())
        })
    }

    fn update_branch(
        &self,
        _: &RepoRef,
        number: u32,
        expected_head_sha: &str,
    ) -> Result<(), SourceError> {
        self.with(|repo| {
            fake_write(repo, format!("update #{number} {expected_head_sha}")).1?;
            if let Some(error) = &repo.fail_update {
                return Err(error.clone());
            }
            let pr = fake_pr(repo, number)?;
            if pr.head_sha != expected_head_sha {
                return Err(SourceError::Failed("head が動いた".into()));
            }
            // GitHub と同じく、merge 先を取り込んだ新しい head になり、チェックが走り直す。
            pr.head_sha = format!("{expected_head_sha}+");
            pr.branch_state = crate::BranchState::Blocked;
            pr.checks = crate::ChecksSummary {
                running: true,
                failed: false,
            };
            Ok(())
        })
    }
}

/// 決めた応答を返す [`crate::SlackApi`]。応答は `method k=v k=v`（引数を渡した順）の行ごとに決める。
/// 決めていない行は失敗にする。
#[derive(Debug, Default)]
pub struct FakeSlack {
    responses: std::collections::HashMap<String, crate::SlackResponse>,
    calls: Mutex<Vec<String>>,
}

impl FakeSlack {
    /// 権限（scope）の分からない応答を決める。
    pub fn respond(self, line: &str, body: serde_json::Value) -> Self {
        self.respond_inner(line, body, None)
    }

    /// トークンの権限つきの応答を決める。
    pub fn respond_with_scopes(self, line: &str, body: serde_json::Value, scopes: &[&str]) -> Self {
        let scopes = scopes.iter().map(|scope| scope.to_string()).collect();
        self.respond_inner(line, body, Some(scopes))
    }

    fn respond_inner(
        mut self,
        line: &str,
        body: serde_json::Value,
        scopes: Option<Vec<String>>,
    ) -> Self {
        self.responses
            .insert(line.to_string(), crate::SlackResponse { body, scopes });
        self
    }

    /// 呼ばれた行（古い順）。
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("偽の Slack のロック").clone()
    }
}

impl crate::SlackApi for FakeSlack {
    fn call(
        &self,
        method: &str,
        params: &[(&str, String)],
    ) -> Result<crate::SlackResponse, SourceError> {
        let mut line = method.to_string();
        for (key, value) in params {
            line.push_str(&format!(" {key}={value}"));
        }
        self.calls
            .lock()
            .expect("偽の Slack のロック")
            .push(line.clone());
        let response = self.responses.get(&line).cloned().ok_or_else(|| {
            SourceError::Failed(format!("応答を決めていない Slack の呼び出し: {line}"))
        })?;
        if response.body["ok"] != serde_json::Value::Bool(true) {
            let error = response.body["error"].as_str().unwrap_or("unknown");
            return Err(SourceError::Failed(format!(
                "Slack がエラーを返した（{error}）"
            )));
        }
        Ok(response)
    }
}
