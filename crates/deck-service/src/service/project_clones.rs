//! 画面から足した企画の、手元の clone（#419）。作るのは [`crate::clones`]、ここでは企画と結び付ける。
//!
//! - Deck が clone を用意するのは、`projects.json` の件に `clone` の印があり、設定のファイルの `repos` に場所が
//!   ないリポジトリだけ。用意できたかは、いつもフォルダを見て決める。
//! - 作業フォルダを用意する部品（[`Workspaces`]）には、呼ぶたびに今の clone を足して渡す（[`DeckClones::workspaces`]）。
//!   外した企画の clone も入れる（作業フォルダのポートの帯が、もうある作業と重ならないように）。始めるのを断るのは
//!   別の所（[`Service::check_not_removed`]）。
//! - clone はサービスの PC にしかないので、その企画の作業はサービスの PC に置く（[`Service::place_work`]）。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use deck_api::{CloneProjectRequest, ProjectClone, ProjectCloneState};
use deck_sources::{Exclusions, GhAccounts, ProjectConfig};

use super::sessions::StartRefusal;
use super::*;
use crate::clones::{CloneState, CloneTarget, Clones, aim_prs, targets};
use crate::coordinator::coordinator_id;
use crate::project_registry::{Saved, same_repo};
use crate::workspace::Workspaces;
use crate::{WorkHint, WorkdirError};

/// 用意している途中の断りの頭。待てば始められるので、順番待ちはやめない（`start_gate.rs`）。
const PREPARING: &str = "手元の clone を用意している途中なので、まだ作業を始められない";

/// `message` は、clone ができれば始められる断りか。
pub(super) fn is_preparing_refusal(message: &str) -> bool {
    message.starts_with(PREPARING)
}

/// clone の置き場所を決める、設定の値。
pub struct CloneSettings {
    /// `owner/name` ごとの、サービスの PC の手元の clone（設定の `repos`）。ここにあるリポジトリは、Deck が用意しない。
    pub repos: BTreeMap<String, PathBuf>,
    pub worktree_root: PathBuf,
    /// bot に読ませない範囲。
    pub exclusions: Exclusions,
}

/// Deck が clone を持つリポジトリ。
#[derive(Default)]
struct Held {
    /// 使っている企画の分。用意し、新しくする。
    used: Vec<CloneTarget>,
    /// 前に用意したものがあれば、作業フォルダの部品にだけ渡す分（外した企画と、設定のファイルの企画）。
    kept: Vec<RepoRef>,
    /// 使っている企画の、既定の枝と違う起点の枝。
    bases: Vec<(RepoRef, String)>,
}

struct Inner {
    settings: CloneSettings,
    clones: Arc<Clones>,
    held: RwLock<Held>,
    /// clone ができたので、読むフォルダを渡し直す bot の企画。
    reread: Mutex<BTreeSet<ProjectId>>,
}

/// 今の企画の clone。複製は同じものを指す。ロックは短く取るだけなので、ほかのロックを持ったまま呼んでよい。
#[derive(Clone)]
pub struct DeckClones(Arc<Inner>);

impl DeckClones {
    pub(super) fn new(settings: CloneSettings, data_dir: &Path, accounts: GhAccounts) -> Self {
        Self(Arc::new(Inner {
            clones: Clones::new(settings.worktree_root.clone(), data_dir, accounts),
            settings,
            held: RwLock::default(),
            reread: Mutex::default(),
        }))
    }

    /// 今の企画に合わせる。
    pub(super) fn follow(&self, saved: &Saved, config: &[ProjectConfig]) {
        let used = targets(saved, config, &self.0.settings.repos);
        let resolved = saved.resolve(config);
        let removed = resolved.removed.iter().flat_map(|entry| entry.repos());
        let configured = config.iter().flat_map(|project| project.repos.clone());
        let kept = removed.chain(configured);
        let kept = kept.filter(|repo| self.configured(repo).is_none());
        let kept = kept.collect();
        let active = resolved.active.iter();
        let bases = active.flat_map(|entry| entry.bases()).collect();
        *self.0.held.write().unwrap_or_else(|e| e.into_inner()) = Held { used, kept, bases };
    }

    /// 設定のファイルにある、`repo` の clone の場所。
    fn configured(&self, repo: &RepoRef) -> Option<&PathBuf> {
        let name = format!("{}/{}", repo.owner, repo.name);
        let mut repos = self.0.settings.repos.iter();
        let found = repos.find(|(key, _)| key.eq_ignore_ascii_case(&name));
        found.map(|(_, path)| path)
    }

    pub(super) fn is_configured(&self, repo: &RepoRef) -> bool {
        self.configured(repo).is_some()
    }

    fn used(&self) -> Vec<CloneTarget> {
        let held = self.0.held.read().unwrap_or_else(|e| e.into_inner());
        held.used.clone()
    }

    /// 使っている企画のために Deck が clone を持つ `repo` なら、その様子。
    fn state(&self, repo: &RepoRef) -> Option<CloneState> {
        let used = self.used();
        let own = used.iter().any(|target| same_repo(&target.repo, repo));
        own.then(|| self.0.clones.state(repo))
    }

    /// サービスの PC の clone で、`repo` の作業を始められるか。
    pub(super) fn has(&self, repo: &RepoRef) -> bool {
        self.configured(repo).is_some() || self.state(repo) == Some(CloneState::Ready)
    }

    /// `repo` の名前では clone を用意できないわけ。
    pub(super) fn refusal(&self, repo: &RepoRef) -> Option<String> {
        self.0.clones.path(repo).err()
    }

    /// `repo` の clone の場所。まだなければ `None`。
    pub(super) fn made(&self, repo: &RepoRef) -> Option<PathBuf> {
        let path = self.0.clones.path(repo).ok()?;
        path.is_dir().then_some(path)
    }

    /// 使っている企画の、既定の枝と違う起点の枝。
    pub(super) fn base_of(&self, repo: &RepoRef) -> Option<String> {
        let held = self.0.held.read().unwrap_or_else(|e| e.into_inner());
        let mut bases = held.bases.iter();
        let found = bases.find(|(own, _)| same_repo(own, repo));
        found.map(|(_, base)| base.clone())
    }

    /// 作業フォルダを用意する。画面から足した企画で起点の枝を選んであれば、PR の向き先もその枝にする。
    pub fn resolve(
        &self,
        base: &Workspaces,
        role: SessionRole,
        target: &BindingTarget,
        hint: WorkHint<'_>,
    ) -> Result<PathBuf, WorkdirError> {
        let folder = self.workspaces(base).resolve(role, target, hint)?;
        if role == SessionRole::Work
            && let BindingTarget::Work(work) = target
            && let Some(base) = self.base_of(&work.repo)
        {
            aim_prs(&folder, &base);
        }
        Ok(folder)
    }

    /// `base` に、今ある Deck の clone と起点の枝を足したもの。
    pub fn workspaces(&self, base: &Workspaces) -> Workspaces {
        let mut found = base.clone();
        let (repos, bases): (Vec<RepoRef>, _) = {
            let held = self.0.held.read().unwrap_or_else(|e| e.into_inner());
            let used = held.used.iter().map(|target| target.repo.clone());
            let repos = used.chain(held.kept.iter().cloned()).collect();
            (repos, held.bases.clone())
        };
        // 設定のファイルの merge 先は、設定のファイルの企画のリポジトリにしか書けないので、重ならない。
        let bases = bases.into_iter();
        let bases = bases.map(|(repo, base)| (format!("{}/{}", repo.owner, repo.name), base));
        found.bases.extend(bases);
        for repo in repos {
            if let Some(path) = self.made(&repo) {
                let name = format!("{}/{}", repo.owner, repo.name);
                found.repos.entry(name).or_insert(path);
            }
        }
        found
    }

    /// 使っている企画の、用意できた clone。
    fn ready(&self) -> impl Iterator<Item = (RepoRef, PathBuf)> + '_ {
        let used = self.used().into_iter();
        used.filter_map(|target| Some((target.repo.clone(), self.made(&target.repo)?)))
    }

    /// 応答に出す、`repo` の clone の様子。
    pub(super) fn shown(&self, repo: &RepoRef) -> ProjectClone {
        let (state, reason) = match self.0.clones.state(repo) {
            CloneState::Missing => (ProjectCloneState::Missing, None),
            CloneState::Queued => (ProjectCloneState::Queued, None),
            CloneState::Cloning => (ProjectCloneState::Cloning, None),
            CloneState::Ready => (ProjectCloneState::Ready, None),
            CloneState::Failed(why) => (ProjectCloneState::Failed, Some(why)),
        };
        let numbers = self.0.clones.foreign_worktrees(repo).into_iter();
        ProjectClone {
            state,
            reason,
            path: self.made(repo).map(|path| path.display().to_string()),
            stuck_issues: numbers.map(IssueNumber).collect(),
        }
    }

    /// `repo` の clone の用意を始めるか、失敗したものをやり直す。Deck が用意しないものなら何もしない。
    pub(super) fn prepare(&self, repo: &RepoRef) {
        let used = self.used().into_iter();
        for target in used.filter(|target| same_repo(&target.repo, repo)) {
            self.0.clones.request(target);
        }
    }

    /// 企画を外した。`repo` を使う企画がもうなければ、まだ取り始めていない用意をやめる。
    pub(super) fn cancel(&self, repo: &RepoRef) {
        if self.state(repo).is_none() {
            self.0.clones.cancel_queued(repo);
        }
    }

    /// 企画 `id` の bot に、次に送るときから今の clone を読ませる。
    pub(super) fn reread(&self, id: &ProjectId) {
        lock(&self.0.reread).insert(id.clone());
    }

    /// 設定のファイルの企画の `repo` で、設定に場所はなく、Deck の clone だけがサービスの PC にあるか（画面から足した企画を
    /// 設定のファイルへ移して、`repos` を書き忘れた形）。
    fn left_from_added(&self, repo: &RepoRef) -> bool {
        let held = self.0.held.read().unwrap_or_else(|e| e.into_inner());
        let kept = held.kept.iter().any(|own| same_repo(own, repo));
        drop(held);
        kept && self.made(repo).is_some()
    }
}

impl Service {
    fn deck_clones(&self) -> Option<&DeckClones> {
        let registry = self.project_registry.get()?;
        Some(registry.clones_ref())
    }

    /// clone の用意を始める。`--standby` でない起動のときに1回だけ呼ぶ（前の版がまだ作っているかもしれないため）。
    pub fn begin_clones(&self) {
        if let Some(clones) = self.deck_clones() {
            clones.0.clones.begin(clones.used());
        }
    }

    /// 用意できた clone を、`origin` の今の中身に進める。動いている間になくなったものは、用意し直す。`git` を待つので、
    /// 定期の処理とは別に呼ぶ。
    pub fn refresh_clones(&self) {
        let Some(clones) = self.deck_clones() else {
            return;
        };
        let (used, clones) = (clones.used(), &clones.0.clones);
        for target in &used {
            if clones.state(&target.repo) == CloneState::Missing {
                clones.request(target.clone());
            }
        }
        clones.refresh(&used);
    }

    /// 足してある企画の clone の用意を始めるか、失敗したものをやり直す。用意してあれば何もしない。応答は、企画の一覧。
    pub fn prepare_project_clone(
        &self,
        request: CloneProjectRequest,
    ) -> Result<deck_api::ProjectRegistry, ApiError> {
        self.registry()?
            .prepare_clone(&request.id, request.base.as_deref())
    }

    /// 作業 `target` の手元の clone が、[`DeckClones::left_from_added`] のものか。端末を選んでいなければ、空きを見ずに
    /// サービスの PC で始める。
    pub(super) fn uses_left_clone(&self, target: &BindingTarget) -> bool {
        let BindingTarget::Work(work) = target else {
            return false;
        };
        self.deck_clones()
            .is_some_and(|clones| clones.left_from_added(&work.repo))
    }

    /// 作業 `target` をサービスの PC で行うか。Deck が用意する clone はサービスの PC にしかなく、画面で選んだ起点の枝も
    /// ほかの端末には渡していない。
    pub(super) fn stays_on_service(&self, target: &BindingTarget) -> bool {
        let BindingTarget::Work(work) = target else {
            return false;
        };
        self.deck_clones()
            .is_some_and(|c| c.state(&work.repo).is_some() || c.base_of(&work.repo).is_some())
    }

    /// `repo` の clone を、いま用意しているか、これから用意するか。失敗したものは含まない。
    pub(super) fn clone_comes(&self, repo: &RepoRef) -> bool {
        let state = self.deck_clones().and_then(|clones| clones.state(repo));
        matches!(
            state,
            Some(CloneState::Missing | CloneState::Queued | CloneState::Cloning)
        )
    }

    /// 画面から足した企画の作業なら、サービスの PC に clone があるかを見る。どの端末で動かすかを決める前に呼ぶ（別の端末に
    /// だけある clone は、ないものとして扱うため）。
    /// clone を用意できなかったわけが待っても直らないものなら、断りに種類を付ける。
    pub(super) fn check_clone_ready(&self, target: &BindingTarget) -> Result<(), StartRefusal> {
        let BindingTarget::Work(work) = target else {
            return Ok(());
        };
        match self.deck_clones().and_then(|c| c.state(&work.repo)) {
            None => Ok(self.check_has_clone(target)?),
            Some(CloneState::Ready) => Ok(()),
            Some(CloneState::Failed(why)) => Err(StartRefusal {
                error: conflict(format!(
                    "企画「{}」の手元の clone を用意できなかったので、作業を始められない。直してから、もう一度用意する: {why}",
                    work.project
                )),
                failure: self
                    .deck_clones()
                    .and_then(|c| c.0.clones.failure(&work.repo)),
            }),
            Some(CloneState::Missing | CloneState::Queued | CloneState::Cloning) => {
                Err(conflict(format!(
                    "{PREPARING}。できたら始められる（企画「{}」）",
                    work.project
                ))
                .into())
            }
        }
    }

    /// 画面から足して clone を用意していない企画の作業を断る。設定のファイルの企画は、作業フォルダを用意する部品が断る。
    pub(super) fn check_has_clone(&self, target: &BindingTarget) -> Result<(), ApiError> {
        let (BindingTarget::Work(work), Some(registry)) = (target, self.project_registry.get())
        else {
            return Ok(());
        };
        match registry.is_added(&work.project) && !registry.clones_ref().has(&work.repo) {
            true => Err(conflict(format!(
                "企画「{}」は手元の clone を用意していないので、作業を始められない（看板・Idea・会話だけを使える）。始めるには、clone を用意する",
                work.project
            ))),
            false => Ok(()),
        }
    }

    /// bot に読ませる、画面から足した企画の clone。企画の bot には、その企画の分だけ。
    pub(crate) fn clones_for_bot(&self, project: Option<&ProjectId>) -> Vec<PathBuf> {
        let Some(registry) = self.project_registry.get() else {
            return Vec::new();
        };
        let clones = registry.clones_ref();
        let own = |repo: &RepoRef| project.is_none() || registry.owner_of(repo).as_ref() == project;
        let shown = |path: &PathBuf| !clones.0.settings.exclusions.excludes(path);
        let ready = clones.ready().filter(|(repo, _)| own(repo));
        ready.map(|(_, path)| path).filter(shown).collect()
    }

    /// 使っている企画の、Deck が用意した clone の場所。
    pub(super) fn clone_dirs(&self) -> Vec<PathBuf> {
        let clones = self.deck_clones().into_iter();
        clones
            .flat_map(DeckClones::ready)
            .map(|(_, path)| path)
            .collect()
    }

    /// 前から起きていた企画の bot のプロセスを1回止め、次に送るときに、できた clone も読むフォルダとして渡し直す。
    /// 会話は終わらない。返事や引き継ぎの途中なら、次の回にする。`runtime` のロックを持って呼ぶ。
    pub(crate) fn reread_clones(&self, runtime: &mut dyn AgentRuntime) {
        let (Some(clones), Some(registry)) = (self.deck_clones(), self.project_registry.get())
        else {
            return;
        };
        for repo in clones.0.clones.take_made() {
            registry
                .owner_of(&repo)
                .iter()
                .for_each(|id| clones.reread(id));
        }
        let waiting = lock(&clones.0.reread).clone();
        for project in waiting {
            let bot = {
                let dots = lock(&self.dots);
                let entry = dots.get(&coordinator_id(&project));
                entry.and_then(|dot| Some((dot.session()?, dot.ready_for_queue())))
            };
            let done = match bot {
                Some((session, ready)) if runtime.live_sessions().contains(&session) => {
                    ready && runtime.park(&session)
                }
                _ => true,
            };
            if done {
                lock(&clones.0.reread).remove(&project);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use deck_sources::SystemRunner;
    use serde_json::json;

    use super::super::checkpoints::tests::service;
    use super::super::sessions::StartOptions;
    use super::*;
    use crate::devices::placement::AskedBy;
    use crate::project_registry::PROJECTS_FILE;
    use crate::{GhIdentities, ProjectRegistry, RepoRules, WorkdirFailure};

    /// 画面から足して clone を用意する企画 `p`（`o/r`）と、その #1 の Todo の Track がある Deck。
    struct Deck {
        service: Service,
        home: tempfile::TempDir,
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn work() -> BindingTarget {
        BindingTarget::Work(WorkRef {
            project: ProjectId("p".into()),
            repo: repo(),
            issue: IssueNumber(1),
        })
    }

    fn deck() -> Deck {
        let home = tempfile::tempdir().unwrap();
        let service = service(home.path());
        let entry = json!({"projects": [{
            "id": "p", "name": "P", "clone": true, "repos": [{"owner": "o", "name": "r"}],
            "added_at": "2026-12-22T07:00:00Z",
        }]});
        fs::write(home.path().join(PROJECTS_FILE), entry.to_string()).unwrap();
        let rules = RepoRules {
            runner: Arc::new(SystemRunner::reads()),
            accounts: GhAccounts::default(),
            identities: GhIdentities::default(),
            exclude_names: Vec::new(),
            exclude_dirs: Vec::new(),
        };
        let settings = CloneSettings {
            repos: Default::default(),
            worktree_root: home.path().join("worktrees"),
            exclusions: Exclusions::for_home(home.path()),
        };
        let registry = ProjectRegistry::open(home.path(), Vec::new(), settings, rules);
        service.enable_project_registry(registry).unwrap();

        let work_summary = serde_json::from_value(json!({
            "work": {"project": "p", "repo": {"owner": "o", "name": "r"}, "issue": 1},
            "title": "最初の Issue", "column": "todo",
        }));
        let track = serde_json::from_value(json!({
            "id": "t1", "project": "p", "title": "最初の Track", "column": "todo",
            "tags": [], "links": [],
            "created_at": "2026-12-22T07:00:00Z", "updated_at": "2026-12-22T07:00:00Z",
        }));
        let mut inner = lock(&service.inner);
        for event in [
            DeckEvent::WorkUpdated(work_summary.unwrap()),
            DeckEvent::TrackUpdated(track.unwrap()),
        ] {
            let now = service.clock.now();
            service.record(&mut inner, now, event).unwrap();
        }
        drop(inner);
        Deck { service, home }
    }

    impl Deck {
        fn clones(&self) -> &Arc<Clones> {
            &self.service.deck_clones().unwrap().0.clones
        }

        /// `begin_clones` を呼んでいないので、順番待ちのまま進まず、`git` も `gh` も呼ばない。
        fn prepare(&self) {
            self.service.deck_clones().unwrap().prepare(&repo());
        }

        fn made(&self) {
            let place = self.clones().path(&repo()).unwrap();
            fs::create_dir_all(place).unwrap();
        }

        /// bot が Track の #1 の作業を始めようとする。
        fn bot_start(&self) -> Result<(), ApiError> {
            let track = BindingTarget::Track(TrackId("t1".into()));
            let options = StartOptions {
                asked: AskedBy::Bot(None),
                bot_origin: None,
                person: false,
                ahead: &[],
                continues: false,
            };
            let mut runtime = lock(&self.service.runtime);
            let started = self.service.start_new_on(
                runtime.as_mut(),
                SessionRole::Work,
                vec![work(), track],
                None,
                Chosen::default(),
                options,
            );
            started.map(drop)
        }

        /// Track の失敗の回数。1回も数えていなければ 0。
        fn counted(&self) -> u64 {
            let path = self.home.path().join("track-attempts.json");
            let Ok(text) = fs::read_to_string(path) else {
                return 0;
            };
            let file: serde_json::Value = serde_json::from_str(&text).unwrap();
            file["tracks"]["t1"]["count"].as_u64().unwrap()
        }

        fn refused_kind(&self) -> Option<WorkdirFailure> {
            let refusal = self.service.check_clone_ready(&work());
            refusal.expect_err("断られる").failure
        }
    }

    fn missing_base() -> WorkdirError {
        WorkdirError::new("枝 next がない", WorkdirFailure::MissingBase)
    }

    #[test]
    fn a_missing_base_is_counted_once_for_one_start() {
        let deck = deck();
        deck.clones().fail_for_test(&repo(), missing_base());
        assert_eq!(deck.refused_kind(), Some(WorkdirFailure::MissingBase));
        assert_eq!(deck.counted(), 0, "確かめるだけでは数えない");
        let refusal = deck.bot_start().unwrap_err();
        assert!(refusal.message.contains("枝 next がない"), "{refusal:?}");
        assert_eq!(deck.counted(), 1);
    }

    #[test]
    fn a_clone_on_its_way_or_failed_without_a_kind_is_not_counted() {
        type Arrange = fn(&Deck);
        let cases: [(&str, Arrange); 4] = [
            ("未作成", |_| {}),
            ("順番待ち", Deck::prepare),
            ("用意中", |deck| deck.clones().cloning_for_test(&repo())),
            ("ディスクの空き不足", |deck| {
                let why = WorkdirError::from("ディスクの空きが足りない");
                deck.clones().fail_for_test(&repo(), why);
            }),
        ];
        for (name, arrange) in cases {
            let deck = deck();
            arrange(&deck);
            assert_eq!(deck.refused_kind(), None, "{name}");
            deck.bot_start().unwrap_err();
            assert_eq!(deck.counted(), 0, "{name}");
        }
    }

    #[test]
    fn preparing_again_forgets_the_kind_and_a_ready_clone_passes() {
        let deck = deck();
        deck.clones().fail_for_test(&repo(), missing_base());
        deck.prepare();
        assert_eq!(deck.clones().state(&repo()), CloneState::Queued);
        assert_eq!(deck.clones().failure(&repo()), None);
        assert_eq!(deck.refused_kind(), None);
        deck.made();
        assert_eq!(deck.clones().state(&repo()), CloneState::Ready);
        assert!(deck.service.check_clone_ready(&work()).is_ok());
    }
}
