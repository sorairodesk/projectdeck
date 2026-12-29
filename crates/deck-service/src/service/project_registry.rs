//! 画面から企画を足す・外す（#419）。決まりとファイルの形は [`crate::project_registry`]、ここでは順番とロックを持つ。
//!
//! 足す順：GitHub で確かめる → 登録のロックを取り、重なりをもう一度見る → `projects.json` → DB の企画と承認の
//! 既定 → 共有の一覧 → 取り直しの印。ファイルが正で、書いたあとで落ちても、次の起動の最初の取得が残りを
//! そろえる。同じ中身をもう一度送っても、残りだけが進む。
//!
//! 外す順：動いている作業がないことを見る → `projects.json` → 共有の一覧と、外した企画の一覧 → 待っていた開始と
//! 承認待ち → DB の「使わない」。「使わない」を最後に書くので、途中で落ちたことが次の起動で分かる
//! （[`Service::settle_removed_projects`]）。
//!
//! 外した企画の Track と作業は DB に残るので、DB を見て動く処理は [`Service::unused_projects`] で飛ばす。飛ばすのは
//! 出口（bot への知らせ、GitHub の読み取り、会話への知らせ、利用者への判断待ち、作業の開始）で、読む状態からは除かない
//! （除くと、その Track を待つ別の企画の Track が始まり、知らせ済みの印も消える）。
//!
//! - ロックの順は「登録 → `runtime` → `inner`」。`runtime` や `inner` を持ったまま登録のロックを取らない。
//! - `gh` を呼ぶ間は、どのロックも持たない。
//! - ファイルは使うたびに読む。手で直せば、起動し直さなくても足せるようになる。
//! - 起動のときに読めなければ、画面から足した企画は、外したかどうかも分からない（1件だけ読めないときは、その企画だけ）。
//!   直るまで、使っていないものとして作業を始めず（[`Service::check_in_use`]）、直ったら次の取得の前に一覧へ戻す（[`Service::follow_fixed_file`]）。

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard, RwLock};

use deck_api::{
    AddProjectRequest, CheckProjectRequest, CheckedRepo, IdleProject, ProjectCheck, ProjectClone,
    RegisteredProject, RemoveProjectRequest, SuggestedProject, UnusedProject,
};
use deck_sources::{
    CommandRunner, GhAccounts, GitHubSource, ProjectCatalog, ProjectConfig, RepoLookup,
    look_up_repo,
};

use super::attention_stale::cloud_asker;
use super::cloud::is_cloud_ask;
use super::dot_workers::WORKER_NOTICE;
use super::dot_writes::{DotWrite, dot_requester, is_dot_write};
use super::project_clones::{CloneSettings, DeckClones};
use super::quoted::quoted;
use super::restart_record::reason::PROJECT_REMOVED;
use super::*;
use crate::GhIdentities;
use crate::coordinator::{coordinator_id, project_of_dot};
use crate::project_registry::{
    Around, Entry, PROJECTS_FILE, Place, Refusal, RefusalKind, Renamed, Saved, Unused, UnusedKind,
    clean_base, clean_name, missing_repo, parse_repo, place, read, review, same_repo, settle_base,
    suggest, suggest_name, write,
};

/// `projects.json` かその件を読めず、使っている企画か分からないときの断りの頭。
const UNKNOWN: &str = "projects.json を読めないので、画面から足した企画の作業はまだ始められない";

/// `message` は、ファイルを直せば始められる断りか。
pub(super) fn is_unknown_refusal(message: &str) -> bool {
    message.starts_with(UNKNOWN)
}

/// 足す前の確かめに使う、設定の値。
pub struct RepoRules {
    /// 確かめる `gh`。
    pub runner: Arc<dyn CommandRunner>,
    pub accounts: GhAccounts,
    pub identities: GhIdentities,
    pub exclude_names: Vec<String>,
    pub exclude_dirs: Vec<PathBuf>,
}

/// 読めないので、使っているか外したかが分からない範囲。
#[derive(Debug, Clone, Default, PartialEq)]
struct Doubt {
    /// 起動のときにファイル全体を読めなかった。
    file: bool,
    /// 読めない件の ID。ID も読めなければ空。
    entries: Vec<String>,
}

impl Doubt {
    fn of(unused: &[Unused]) -> Self {
        let broken = unused.iter().filter(|u| u.kind == UnusedKind::Broken);
        Self {
            file: false,
            entries: broken.map(|item| item.id.clone()).collect(),
        }
    }

    fn covers(&self, id: &ProjectId) -> bool {
        self.file || self.entries.iter().any(|e| e.eq_ignore_ascii_case(&id.0))
    }
}

/// 設定のファイルの企画と、画面から足した企画。
pub struct ProjectRegistry {
    path: PathBuf,
    config: Vec<ProjectConfig>,
    clones: DeckClones,
    rules: RepoRules,
    catalog: ProjectCatalog,
    /// 外した企画。同じ ID が設定のファイルにあれば入らない。ほかのロックを持ったまま、短く取ってよい。
    removed: RwLock<HashSet<ProjectId>>,
    /// `projects.json` にあるのに使っていない件。ほかのロックを持ったまま、短く取ってよい。
    unused: RwLock<Vec<Unused>>,
    /// ファイルか件を読めず、使っているか外したかが分からない企画。直って一覧に合わせるまで残す。ほかのロックを持った
    /// まま、短く取ってよい。
    doubt: RwLock<Doubt>,
    /// 登録のロック。`projects.json` を読んでから、一覧を入れ替え終わるまで持つ。
    adding: Mutex<()>,
}

impl ProjectRegistry {
    /// `config` は設定のファイルの企画。`data_dir` を作り、同じ保存先のほかの Deck がいないことを確かめてから呼ぶ
    /// （作りかけの clone の持ち主を、このフォルダで見分ける）。
    ///
    /// ファイルを読めなければ、設定のファイルの企画だけで始める。
    pub fn open(
        data_dir: &Path,
        config: Vec<ProjectConfig>,
        clones: CloneSettings,
        rules: RepoRules,
    ) -> Self {
        let clones = DeckClones::new(clones, data_dir, rules.accounts.clone());
        let path = data_dir.join(PROJECTS_FILE);
        let mut unreadable = false;
        let saved = read(&path).unwrap_or_else(|error| {
            eprintln!("deck-service: {error}（設定のファイルの企画だけで動く）");
            unreadable = true;
            Saved::default()
        });
        let unused = saved.resolve(&config).unused;
        for item in &unused {
            eprintln!(
                "deck-service: {PROJECTS_FILE} の企画「{}」を使わない: {}",
                item.id, item.reason
            );
        }
        clones.follow(&saved, &config);
        Self {
            catalog: ProjectCatalog::new(saved.catalog(&config)),
            removed: RwLock::new(saved.removed_ids(&config)),
            doubt: RwLock::new(Doubt {
                file: unreadable,
                ..Doubt::of(&unused)
            }),
            unused: RwLock::new(unused),
            path,
            config,
            clones,
            rules,
            adding: Mutex::default(),
        }
    }

    /// 使っている企画の ID。`projects.json` を読むだけで、何も作らない（`--check` でも呼ぶ）。読めなければ、設定のファイル
    /// の企画だけ。
    pub fn in_use(data_dir: &Path, config: Vec<ProjectConfig>) -> HashSet<ProjectId> {
        let saved = read(&data_dir.join(PROJECTS_FILE)).unwrap_or_else(|error| {
            eprintln!("deck-service: {error}");
            Saved::default()
        });
        let catalog = saved.catalog(&config);
        catalog.projects().iter().map(|p| p.id.clone()).collect()
    }

    /// GitHub を読み書きする部品に渡す、共有の一覧。
    pub fn catalog(&self) -> ProjectCatalog {
        self.catalog.clone()
    }

    /// 作業フォルダを用意する部品に渡す、Deck が用意した clone。
    pub fn clones(&self) -> DeckClones {
        self.clones.clone()
    }

    pub(super) fn clones_ref(&self) -> &DeckClones {
        &self.clones
    }

    /// 今の一覧（設定のファイルの企画と、画面から足して使っている企画）にあるか。
    fn is_in_use(&self, id: &ProjectId) -> bool {
        let snapshot = self.catalog.snapshot();
        snapshot.projects().iter().any(|project| project.id == *id)
    }

    /// 画面から足して、使っている企画か。
    pub(super) fn is_added(&self, id: &ProjectId) -> bool {
        self.is_in_use(id) && self.config.iter().all(|own| own.id != *id)
    }

    /// `repo` を持つ、使っている企画。
    pub(super) fn owner_of(&self, repo: &RepoRef) -> Option<ProjectId> {
        let snapshot = self.catalog.snapshot();
        let holds = |project: &&ProjectConfig| project.repos.iter().any(|own| same_repo(own, repo));
        let owner = snapshot.projects().iter().find(holds);
        owner.map(|project| project.id.clone())
    }

    /// 確かめる `gh` を呼ぶ。ロックを持って呼ばない。
    fn look_up(&self, repo: &RepoRef, base: Option<&str>) -> Result<RepoLookup, ApiError> {
        look_up_repo(self.rules.runner.as_ref(), &self.rules.accounts, repo, base).map_err(upstream)
    }

    fn has_clone(&self, repos: impl IntoIterator<Item = RepoRef>) -> bool {
        repos.into_iter().any(|repo| self.clones.has(&repo))
    }

    /// 画面から足した企画のうち、手元の clone がなく、作業を始められないもの（看板だけの企画）。
    fn board_only(&self) -> HashSet<ProjectId> {
        let snapshot = self.catalog.snapshot();
        let added = snapshot
            .projects()
            .iter()
            .filter(|project| self.config.iter().all(|own| own.id != project.id));
        added
            .filter(|project| !self.has_clone(project.repos.iter().cloned()))
            .map(|project| project.id.clone())
            .collect()
    }

    fn removed(&self) -> HashSet<ProjectId> {
        let removed = self.removed.read();
        removed.unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 企画 `id` が `projects.json` の使っていない件にあれば、そのわけ。
    fn why_unused(&self, id: &ProjectId) -> Option<String> {
        let unused = self.unused.read().unwrap_or_else(|e| e.into_inner());
        let found = unused.iter().find(|u| u.id.eq_ignore_ascii_case(&id.0));
        found.map(|item| item.reason.clone())
    }

    /// 企画 `id` を使っているのか外したのかが分からないか。ID も読めない件があれば、ほかの件にも設定のファイルにも
    /// ない企画は、その件かもしれない。
    fn is_unsure(&self, id: &ProjectId) -> bool {
        if self.is_in_use(id) {
            return false;
        }
        let doubt = self.doubt();
        let nameless = || doubt.entries.iter().any(String::is_empty);
        doubt.covers(id)
            || (nameless() && self.why_unused(id).is_none() && !self.removed().contains(id))
    }

    fn doubt(&self) -> Doubt {
        self.doubt.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set_doubt(&self, doubt: Doubt) {
        *self.doubt.write().unwrap_or_else(|e| e.into_inner()) = doubt;
    }

    /// 共有の一覧と、外した企画・使っていない件の一覧を、`saved` に合わせる。一覧が変われば `true`。
    ///
    /// 新しく読めなくなった件は [`Self::doubt`] に足す。直った件は、残りの始末をする [`Service::follow_fixed_file`] が外す。
    fn show(&self, saved: &Saved) -> bool {
        *self.removed.write().unwrap_or_else(|e| e.into_inner()) = saved.removed_ids(&self.config);
        let unused = saved.resolve(&self.config).unused;
        let mut doubt = self.doubt();
        let broken = Doubt::of(&unused).entries.into_iter();
        let new: Vec<String> = broken.filter(|id| !doubt.entries.contains(id)).collect();
        if !new.is_empty() {
            doubt.entries.extend(new);
            self.set_doubt(doubt);
        }
        *self.unused.write().unwrap_or_else(|e| e.into_inner()) = unused;
        let snapshot = saved.catalog(&self.config);
        self.clones.follow(saved, &self.config);
        let changed = *self.catalog.snapshot() != snapshot;
        if changed {
            self.catalog.replace(snapshot);
        }
        changed
    }

    fn save(&self, saved: &Saved) -> Result<(), ApiError> {
        if let Err(error) = write(&self.path, saved) {
            // 名前を変えたあとの同期の失敗でも返るので、中身が新しくなっていれば続ける。
            if read(&self.path).as_ref() != Ok(saved) {
                return Err(internal(error));
            }
            eprintln!("deck-service: {error}（中身は新しくなっているので続ける）");
        }
        Ok(())
    }

    fn view(&self, saved: Result<Saved, String>, read_only: Option<String>) -> ProjectRegistryView {
        let (saved, unreadable) = match saved {
            Ok(saved) => (saved, None),
            Err(error) => (Saved::default(), Some(error)),
        };
        let resolved = saved.resolve(&self.config);
        ProjectRegistryView {
            projects: resolved
                .active
                .iter()
                .chain(&resolved.removed)
                .map(|entry| RegisteredProject {
                    id: entry.id.clone(),
                    name: entry.name.trim().into(),
                    repos: entry.repos().collect(),
                    base: entry.base.clone(),
                    added_at: entry.added_at,
                    removed_at: entry.removed_at,
                    startable: entry.removed_at.is_none() && self.has_clone(entry.repos()),
                    clone: self.shown_clone(entry),
                })
                .collect(),
            config_projects: self.config.iter().map(|p| p.id.clone()).collect(),
            unused: resolved
                .unused
                .into_iter()
                .map(|item| UnusedProject {
                    clone_path: (item.kind == UnusedKind::ConfigWins)
                        .then(|| self.former_clone(&saved, &item.id))
                        .flatten(),
                    id: item.id,
                    reason: item.reason,
                    config_wins: item.kind == UnusedKind::ConfigWins,
                })
                .collect(),
            unreadable,
            read_only,
        }
    }

    /// 応答に出す、企画の clone の様子。
    fn shown_clone(&self, entry: &Entry) -> Option<ProjectClone> {
        let repo = entry.repos().next().filter(|_| entry.clone)?;
        (!self.clones.is_configured(&repo)).then(|| self.clones.shown(&repo))
    }

    /// 設定のファイルの企画が勝った件の、前に Deck が用意した clone。設定のファイルに場所があれば出さない。
    fn former_clone(&self, saved: &Saved, id: &str) -> Option<String> {
        let entry = saved.first(&ProjectId(id.into()))?;
        let repos = entry
            .repos()
            .filter(|repo| !self.clones.is_configured(repo));
        let mut made = repos.filter_map(|repo| self.clones.made(&repo));
        made.next().map(|path| path.display().to_string())
    }

    /// 足してある企画 `id` の clone の用意を始める。もう始めていれば、今の様子を返すだけ。`base` は、まだ決めて
    /// いない起点の枝。
    pub(super) fn prepare_clone(
        &self,
        id: &ProjectId,
        base: Option<&str>,
    ) -> Result<ProjectRegistryView, ApiError> {
        let asked = clean_base(base).map_err(invalid)?;
        // `gh` を呼ぶ間は、登録のロックを持たない。
        let settled = match asked {
            Some(asked) => {
                let entry = self.added(&read(&self.path).map_err(conflict)?, id)?;
                Some(if entry.base.as_ref() == Some(&asked) {
                    entry.base
                } else {
                    self.look_up_base(entry.repos(), asked)?
                })
            }
            None => None,
        };
        let _adding = lock(&self.adding);
        let mut saved = read(&self.path).map_err(conflict)?;
        let entry = self.added(&saved, id)?;
        let base = settled.unwrap_or_else(|| entry.base.clone());
        if let Some(now) = entry.base.as_ref().filter(|now| base.as_ref() != Some(now)) {
            return Err(conflict(format!(
                "企画「{id}」の起点の枝は {now} に決めてある。変えるには、外して足し直す"
            )));
        }
        let repos: Vec<RepoRef> = entry.repos().collect();
        self.check_can_clone(&repos)?;
        let first = !entry.clone;
        if first || entry.base != base {
            saved.want_clone(id, base);
            self.save(&saved)?;
            eprintln!("deck-service: 企画「{id}」の手元の clone を、Deck が用意する");
        }
        self.show(&saved);
        repos.iter().for_each(|repo| self.clones.prepare(repo));
        if first {
            self.reread_ready(id, &repos);
        }
        Ok(self.view(Ok(saved), None))
    }

    /// `saved` にある、画面から足して使っている企画。
    fn added(&self, saved: &Saved, id: &ProjectId) -> Result<Entry, ApiError> {
        saved.active(id, &self.config).cloned().ok_or_else(|| {
            invalid(format!(
                "画面から足して使っている企画に「{id}」はない（設定のファイルの企画は、repos に clone の場所を書く）"
            ))
        })
    }

    /// 起点の枝 `asked` が `repos` にあるかを確かめ、保存する値を返す。`gh` を呼ぶ。
    fn look_up_base(
        &self,
        repos: impl Iterator<Item = RepoRef>,
        asked: String,
    ) -> Result<Option<String>, ApiError> {
        let mut settled = None;
        for repo in repos {
            let found = match self.look_up(&repo, Some(&asked))? {
                RepoLookup::Found(facts) => settle_base(Some(asked.clone()), &facts)?,
                RepoLookup::Missing { login } => return Err(missing_repo(&login, &repo).into()),
            };
            settled = settled.or(found);
        }
        Ok(settled)
    }

    fn check_can_clone(&self, repos: &[RepoRef]) -> Result<(), ApiError> {
        let mut own = repos.iter().filter(|repo| !self.clones.is_configured(repo));
        match own.find_map(|repo| self.clones.refusal(repo)) {
            Some(why) => Err(invalid(why)),
            None => Ok(()),
        }
    }

    /// 前に用意した clone を使い始めたら、起きている bot にも読ませる。これから作るものは、できたときに読ませる。
    fn reread_ready(&self, id: &ProjectId, repos: &[RepoRef]) {
        if repos.iter().any(|repo| self.clones.has(repo)) {
            self.clones.reread(id);
        }
    }
}

type ProjectRegistryView = deck_api::ProjectRegistry;

/// 足してよいかを決めるのに読む、DB の値。
struct InDb {
    projects: Vec<ProjectSummary>,
    /// 足すリポジトリの Track が残っている企画。
    with_tracks: Vec<ProjectId>,
    /// GitHub で名前が変わっていれば、利用者が入れた前の名前と、その Track が残っている企画。
    renamed: Option<(RepoRef, Vec<ProjectId>)>,
}

impl InDb {
    fn around<'a>(&'a self, registry: &'a ProjectRegistry, saved: &'a Saved) -> Around<'a> {
        Around {
            config: &registry.config,
            saved,
            stored: &self.projects,
            with_tracks: &self.with_tracks,
            renamed: self
                .renamed
                .as_ref()
                .map(|(from, with_tracks)| Renamed { from, with_tracks }),
            accounts: &registry.rules.accounts,
            identities: &registry.rules.identities,
            exclude_names: &registry.rules.exclude_names,
            exclude_dirs: &registry.rules.exclude_dirs,
            default_claude: true,
            // 企画をまたぐ bot は、サービスがいつも持つ。
            shared_bot: true,
        }
    }
}

impl From<Refusal> for ApiError {
    fn from(refusal: Refusal) -> Self {
        match refusal.kind {
            RefusalKind::Conflict => conflict(refusal.message),
            RefusalKind::Invalid => invalid(refusal.message),
        }
    }
}

impl Service {
    /// 画面から企画を足せるようにする。渡さなければ、足すのも一覧も断る。
    pub fn enable_project_registry(&self, registry: ProjectRegistry) -> Result<(), String> {
        self.project_registry
            .set(registry)
            .map_err(|_| "企画の登録はもう設定してある".to_string())?;
        let state = lock(&self.inner).store.state();
        let projects = state.map_err(|error| error.to_string())?.projects;
        let idle = self.projects_not_in_use(&projects);
        if !idle.is_empty() {
            let ids: Vec<&str> = idle.iter().map(|idle| idle.project.0.as_str()).collect();
            eprintln!(
                "deck-service: 設定のファイルにも、画面から足して使っている企画にもないので、作業を始めない企画: {}（記録は\
                 残る。戻すには、同じ ID で設定のファイルに書くか、画面で足し直す）",
                ids.join("、")
            );
        }
        Ok(())
    }

    /// `projects` のうち、外していないのに今使っていない企画と、画面に出すわけ。`projects.json` を読めず、使っているか
    /// 分からない企画は入れない。
    pub(super) fn projects_not_in_use(&self, projects: &[ProjectSummary]) -> Vec<IdleProject> {
        let Some(registry) = self.project_registry.get() else {
            return Vec::new();
        };
        let removed = registry.removed();
        let ids = projects.iter().map(|project| &project.id);
        ids.filter(|id| !registry.is_in_use(id) && !removed.contains(*id))
            .filter(|id| !self.is_project_unknown(id))
            .map(|id| IdleProject {
                project: id.clone(),
                can_add_again: registry.why_unused(id).is_none(),
                reason: match registry.why_unused(id) {
                    Some(why) => format!("使っていない企画なので、作業は始めません。{why}。"),
                    None => format!(
                        "設定のファイルから消えています。作業は始めません。戻すには、同じ ID「{id}」で設定のファイルに書いて\
                         起動し直すか、同じリポジトリを画面で足し直します。"
                    ),
                },
            })
            .collect()
    }

    pub(super) fn registry(&self) -> Result<&ProjectRegistry, ApiError> {
        self.project_registry
            .get()
            .ok_or_else(|| conflict("この Deck では、画面から企画を足せない"))
    }

    /// 足した企画の一覧（`GET /v2/project-registry`）。`read_only` は、この相手に足せないわけ。
    pub fn project_registry(
        &self,
        read_only: Option<String>,
    ) -> Result<ProjectRegistryView, ApiError> {
        let registry = self.registry()?;
        Ok(registry.view(read(&registry.path), read_only))
    }

    /// 足す前に確かめる。何も書かない。
    pub fn check_new_project(
        &self,
        request: CheckProjectRequest,
    ) -> Result<ProjectCheck, ApiError> {
        let registry = self.registry()?;
        let repo = parse_repo(&request.repo).map_err(invalid)?;
        let base = clean_base(request.base.as_deref()).map_err(invalid)?;
        let saved = read(&registry.path).map_err(conflict)?;
        let facts = match registry.look_up(&repo, base.as_deref())? {
            RepoLookup::Found(facts) => facts,
            RepoLookup::Missing { login } => {
                return Ok(ProjectCheck {
                    refusals: vec![missing_repo(&login, &repo).message],
                    login,
                    found: None,
                    suggested: None,
                    base: None,
                    warnings: Vec::new(),
                });
            }
        };
        let in_db = self.projects_in_db(&repo, &facts.repo)?;
        let mut around = in_db.around(registry, &saved);
        let (suggested, taken) = match suggest(&facts.repo, &around) {
            Ok(found) => (Some(found), None),
            Err(refusal) => (None, Some(refusal)),
        };
        if let Some((id, _)) = &suggested {
            around.default_claude = self.on_default_claude(id)?;
        }
        let (refusals, mut warnings) = review(&facts, None, &around);
        warnings.extend(
            registry
                .clones
                .refusal(&facts.repo)
                .map(|why| format!("{why}。看板だけなら足せる")),
        );
        let (base, no_base) = match settle_base(base, &facts) {
            Ok(base) => (base, None),
            Err(refusal) => (None, Some(refusal)),
        };
        if let Some(base) = &base {
            warnings.push(format!(
                "起点の枝 {base} は既定の枝でないので、PR を merge しても Issue は自動で閉じない"
            ));
        }
        let suggested = suggested.map(|(id, resumes)| SuggestedProject {
            name: {
                let former = in_db.projects.iter().find(|p| resumes && p.id == id);
                suggest_name(former.map_or(&facts.repo.name, |p| &p.name), &id)
            },
            id,
            resumes,
        });
        Ok(ProjectCheck {
            suggested,
            base,
            refusals: taken
                .into_iter()
                .chain(refusals)
                .chain(no_base)
                .map(|refusal| refusal.message)
                .collect(),
            warnings,
            login: facts.login,
            found: Some(CheckedRepo {
                repo: facts.repo,
                private: facts.private,
                default_branch: facts.default_branch,
                size_kib: facts.size_kib,
            }),
        })
    }

    /// 企画を足す。応答は、足したあとの一覧。
    pub fn add_project(&self, request: AddProjectRequest) -> Result<ProjectRegistryView, ApiError> {
        let registry = self.registry()?;
        let name = clean_name(&request.name).map_err(invalid)?;
        let asked = parse_repo(&request.repo).map_err(invalid)?;
        let asked_base = clean_base(request.base.as_deref()).map_err(invalid)?;
        {
            // 同じ要求の再送なら、`gh` を呼ばずに残りだけを進める。
            let _adding = lock(&registry.adding);
            let saved = read(&registry.path).map_err(conflict)?;
            let in_db = self.projects_in_db(&asked, &asked)?;
            let around = in_db.around(registry, &saved);
            // 今と違う枝を選んだ要求は、それが既定の枝のことかもしれないので、下で確かめてから比べる。
            let same_base = |entry: &Entry| asked_base.is_none() || entry.base == asked_base;
            if place(&request.id, &name, &asked, &around) == Ok(Place::Already)
                && saved
                    .active(&request.id, &registry.config)
                    .is_some_and(same_base)
            {
                return self.finish_again(registry, saved, &request, asked_base);
            }
        }
        let facts = match registry.look_up(&asked, asked_base.as_deref())? {
            RepoLookup::Found(facts) => facts,
            RepoLookup::Missing { login } => return Err(missing_repo(&login, &asked).into()),
        };
        let base = settle_base(asked_base, &facts)?;
        // 確かめている間に、ほかの要求が足しているかもしれない。
        let _adding = lock(&registry.adding);
        let mut saved = read(&registry.path).map_err(conflict)?;
        let in_db = self.projects_in_db(&asked, &facts.repo)?;
        let around = in_db.around(registry, &saved);
        let repo = match place(&request.id, &name, &facts.repo, &around)? {
            Place::Already => return self.finish_again(registry, saved, &request, base),
            Place::New => facts.repo.clone(),
            Place::Resume(former) => former,
        };
        if request.clone {
            registry.check_can_clone(std::slice::from_ref(&repo))?;
        }
        let (refusals, _) = review(&facts, Some(&request.expected_login), &around);
        if let Some(refusal) = refusals.into_iter().next() {
            return Err(refusal.into());
        }
        // 前の企画の続きは、先に「使う」に戻す。ファイルを先に書くと、間で落ちたときに残った「使わない」が、
        // 利用者が自分で決めたものと見分けられない。
        if in_db.projects.iter().any(|p| p.id == request.id) {
            self.record_project_active(&request.id, true)?;
        }
        let now = self.clock.now();
        saved.put(&request.id, &name, &repo, request.clone, base, now);
        registry.save(&saved)?;
        eprintln!(
            "deck-service: 画面から企画「{}」（{}/{}）を足した",
            request.id, repo.owner, repo.name
        );
        self.finish_adding(registry, &saved)?;
        registry.clones.prepare(&repo);
        registry.reread_ready(&request.id, &[repo]);
        Ok(registry.view(Ok(saved), None))
    }

    /// 同じ企画がもう足してある。clone を用意するかと起点の枝 `base` も同じなら、残りだけを進める。登録のロックを
    /// 持って呼ぶ。
    fn finish_again(
        &self,
        registry: &ProjectRegistry,
        saved: Saved,
        request: &AddProjectRequest,
        base: Option<String>,
    ) -> Result<ProjectRegistryView, ApiError> {
        let entry = saved.active(&request.id, &registry.config);
        if let Some(entry) = entry.filter(|entry| entry.base != base) {
            let now = entry.base.as_deref().unwrap_or("GitHub の既定の枝");
            return Err(conflict(format!(
                "企画「{}」はもう足してあり、起点の枝が違う（今は {now}）。変えるには、外して足し直す",
                request.id
            )));
        }
        let entry = entry.filter(|entry| entry.clone == request.clone);
        let Some(repos) = entry.map(|entry| entry.repos().collect::<Vec<_>>()) else {
            return Err(conflict(format!(
                "企画「{}」はもう足してあり、手元の clone を用意するかだけが違う。あとから用意するときは、企画の clone を\
                 用意する口を使う",
                request.id
            )));
        };
        self.finish_adding(registry, &saved)?;
        for repo in &repos {
            registry.clones.prepare(repo);
        }
        Ok(registry.view(Ok(saved), None))
    }

    /// 企画を外す。応答は、外したあとの一覧。もう外してあれば、残りだけを進める。
    ///
    /// 企画・Track・書類・手元の clone は消さない。使っていない件（設定のファイルに負けた件など）も外せる。
    pub fn remove_project(
        &self,
        request: RemoveProjectRequest,
    ) -> Result<ProjectRegistryView, ApiError> {
        let registry = self.registry()?;
        let id = &request.id;
        let _adding = lock(&registry.adding);
        // 作業の開始も `runtime` を持って行うので、動いている作業を見てから外し終わるまでの間に始まらない。
        let mut runtime = lock(&self.runtime);
        let mut saved = read(&registry.path).map_err(conflict)?;
        // 外したことになるか、もう外してあるか。同じ ID が設定のファイルにあれば、その企画は動かし続ける。
        let was_removed = registry.removed().contains(id);
        let before = saved.clone();
        saved
            .remove(id, &registry.config, self.clock.now())
            .map_err(ApiError::from)?;
        let removes = saved.removed_ids(&registry.config).contains(id);
        if removes && !was_removed {
            self.check_no_running_work(runtime.as_mut(), id)?;
        }
        if saved != before {
            registry.save(&saved)?;
            eprintln!("deck-service: 企画「{id}」を外した");
        }
        registry.show(&saved);
        // 取っている途中の clone は、終わりまで取って残す（足し直したときに使う）。同じリポジトリを別の企画で足して
        // あれば、そちらの分はやめない。
        for repo in saved.first(id).into_iter().flat_map(|entry| entry.repos()) {
            registry.clones.cancel(&repo);
        }
        if removes {
            self.stop_removed_project(runtime.as_mut(), id, !was_removed)
                .map_err(|error| {
                    internal(format!(
                        "外したが、残りを片付けられない。もう一度外すと続きをする: {}",
                        error.message
                    ))
                })?;
        }
        Ok(registry.view(Ok(saved), None))
    }

    /// 外す途中で落ちて残った分を片付ける。`--standby` でない起動のとき、定期の処理より先に呼ぶ。
    pub fn settle_removed_projects(&self) {
        if let Some(registry) = self.project_registry.get() {
            self.settle_removed(&lock(&registry.adding));
        }
    }

    /// [`Self::settle_removed_projects`] の中身。`_adding` は登録のロック。待つ間に足し直された企画を止めないように、持って
    /// 呼ぶ。
    fn settle_removed(&self, _adding: &MutexGuard<'_, ()>) {
        let removed = self.removed_projects();
        if removed.is_empty() {
            return;
        }
        let mut runtime = lock(&self.runtime);
        for id in removed {
            if let Err(error) = self.stop_removed_project(runtime.as_mut(), &id, false) {
                eprintln!(
                    "deck-service: 外した企画「{id}」の残りを片付けられない: {}",
                    error.message
                );
            }
        }
    }

    /// 企画 `id` の作業が動いていれば、会話の名前を並べて断る。待機中の会話は数えない。
    fn check_no_running_work(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &ProjectId,
    ) -> Result<(), ApiError> {
        self.pump_locked(runtime);
        let state = lock(&self.inner).store.state()?;
        let running = self.running_sessions(&state);
        let names: Vec<String> = running
            .into_iter()
            .filter(|(_, projects)| projects.contains(id))
            .map(|(session, _)| match &session.name {
                Some(name) => format!("「{name}」"),
                None => format!("ID {}", session.id),
            })
            .collect();
        if names.is_empty() {
            return Ok(());
        }
        Err(conflict(format!(
            "作業の会話が動いているか、答えか順番を待っているので外せない。終わるのを待つか、止めてから外す: {}",
            names.join("、")
        )))
    }

    /// 外した企画の、待っていた開始・続き・承認待ちをやめ、DB の企画を「使わない」にする。外したばかり（`fresh`）で
    /// なく「使わない」なら、前に終えているか、外す前から「使わない」だったので、外したあとにできたものと見分けられない
    /// 続きと送信の承認待ちは残す。`runtime` のロックを持って呼ぶ。
    fn stop_removed_project(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &ProjectId,
        fresh: bool,
    ) -> Result<(), ApiError> {
        let state = lock(&self.inner).store.state()?;
        let Some(stored) = state.projects.iter().find(|p| &p.id == id) else {
            return Ok(());
        };
        let all = stored.active || fresh;
        self.drop_project_waits(runtime, &state, id);
        self.drop_dot_results(id);
        if all {
            for session in &state.sessions {
                let mut targets = state.bindings.iter().filter(|b| b.session == session.id);
                let own = targets.any(|b| project_of(&b.target, &state.tracks) == Some(id));
                if own && session.role == Some(SessionRole::Work) && !is_ended(session.state) {
                    self.drop_going_on(runtime, &session.id)?;
                }
            }
            let dot = lock(&self.dots)
                .get(&coordinator_id(id))
                .and_then(|dot| dot.session());
            if let Some(session) = dot {
                self.give_up_limit_stop(runtime, &session, true);
            }
        }
        self.withdraw_project_asks(runtime, &state, id, all)?;
        self.record_project_active(id, false)?;
        Ok(())
    }

    /// 外した企画の作業の会話 `id` に、Deck から続きを頼まない：枠が戻るのや更新が済むのを待つ続き、再起動で止まった
    /// 続き、まだ渡していない bot の発言。利用者の発言と、再開するかの判断待ちは残す。
    fn drop_going_on(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
    ) -> Result<(), StoreError> {
        self.give_up_limit_stop(runtime, id, true);
        let paused = self.drop_continuation(runtime, id);
        if lock(&self.dot_workers).drop_interrupted(id) || paused {
            self.record_restart_handling(id, RestartAction::Left, PROJECT_REMOVED);
        }
        self.drop_waiting_bot_messages(id).map(|_| ())
    }

    /// 企画 `id` の作業の開始の承認待ちと、`all` ならその企画の bot が開いた開始と送信の承認待ちも取り下げる。開始の
    /// 承認待ちを残すと、許可しても断られて閉じられない。ほかの bot には、取り下げたことを知らせる。
    fn withdraw_project_asks(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
        id: &ProjectId,
        all: bool,
    ) -> Result<(), ApiError> {
        let own = coordinator_id(id);
        let mut asks = Vec::new();
        let mut others = Vec::new();
        let mut inner = lock(&self.inner);
        for item in state.open_attention.iter().filter(|a| is_dot_write(&a.id)) {
            let Some(permission) = &item.permission else {
                continue;
            };
            let starts = match serde_json::from_str(&permission.input_preview) {
                Ok(DotWrite::StartSession { track, work, .. }) => {
                    let track = state.tracks.iter().find(|t| t.id == track);
                    let here = &work.project == id || track.is_some_and(|t| &t.project == id);
                    here.then_some((track, work.repo))
                }
                Ok(DotWrite::SendMessage { .. }) => None,
                _ => continue,
            };
            let asker = dot_requester(&mut inner, item)?;
            let by_own = asker.as_ref() == Some(&own);
            if starts.is_none() && !(all && by_own) {
                continue;
            }
            asks.push(item.id.clone());
            if let (Some((track, repo)), Some(dot), false) = (starts, asker, by_own) {
                let title = track.map_or_else(String::new, |t| quoted(&t.title));
                let text = format!(
                    "{WORKER_NOTICE}\n利用者が企画「{id}」を外したので、Track「{title}」の作業を始める承認待ちを取り下げました。\
                     この企画の作業は始められません。"
                );
                others.push((dot, repo, text));
            }
        }
        self.supersede_owned(&mut inner, |_| true, None, &asks)?;
        drop(inner);
        for (dot, repo, text) in others {
            self.queue_dot_result(runtime, &dot, vec![repo], text);
        }
        Ok(())
    }

    /// 外した企画。同じ ID が設定のファイルにあれば入らない。
    pub(crate) fn removed_projects(&self) -> HashSet<ProjectId> {
        let registry = self.project_registry.get();
        registry.map(ProjectRegistry::removed).unwrap_or_default()
    }

    /// 使っていない企画（外したものなど）の判断待ちなので、Deck からは答えも閉じもせず、利用者の答えを待つか。
    /// `inner` を持たずに呼ぶ。
    pub(super) fn waits_with_removed_project(&self, item: &AttentionItem) -> bool {
        self.concerns_removed(item).unwrap_or_else(|error| {
            eprintln!(
                "deck-service: 判断待ち {} の企画を読めないので、Deck からは答えない: {error}",
                item.id
            );
            true
        })
    }

    /// `item` が今使っていない企画のものか：その企画の bot が聞いたか、書き込み・作業・会話・Track のどれかがその
    /// 企画のもの。
    fn concerns_removed(&self, item: &AttentionItem) -> Result<bool, StoreError> {
        if self.project_registry.get().is_none() {
            return Ok(false);
        }
        let mut inner = lock(&self.inner);
        let asker = match is_dot_write(&item.id) {
            true => dot_requester(&mut inner, item)?,
            false => dot_questions::asker(&item.id),
        };
        let state = inner.store.state()?;
        let write = item.permission.as_ref().filter(|_| is_dot_write(&item.id));
        let write = write.and_then(|p| serde_json::from_str::<DotWrite>(&p.input_preview).ok());
        let asker = asker.as_ref().and_then(project_of_dot);
        let mut projects: Vec<&ProjectId> = Vec::from_iter(&asker);
        projects.extend(item.work.as_ref().map(|work| &work.project));
        projects.extend(write.as_ref().and_then(DotWrite::project));
        if is_cloud_ask(&item.id) {
            let asker = cloud_asker(&item.id);
            let track = state.tracks.iter().find(|t| Some(&t.id) == asker.as_ref());
            projects.extend(track.map(|track| &track.project));
        }
        let to = match &write {
            Some(DotWrite::SendMessage { session, .. }) => Some(session),
            _ => item.session.as_ref(),
        };
        let bound = state.bindings.iter().filter(|b| Some(&b.session) == to);
        projects.extend(bound.filter_map(|b| project_of(&b.target, &state.tracks)));
        Ok(projects.into_iter().any(|id| !self.is_project_in_use(id)))
    }

    /// 企画 `id` を外してあるか。ほかのロックを持ったまま呼んでよい。
    pub(crate) fn is_project_removed(&self, id: &ProjectId) -> bool {
        self.project_registry.get().is_some_and(|registry| {
            let removed = registry.removed.read();
            removed.unwrap_or_else(|e| e.into_inner()).contains(id)
        })
    }

    /// 企画 `id` を今使っているか。DB には、外した企画、設定のファイルに負けた企画、設定のファイルから消した企画も残る。
    /// 起動のときに `projects.json` を読めなければ、直して一覧に合わせるまで、画面から足した企画も使っていないと答える
    /// （外したものと見分けられないため）。
    /// ほかのロックを持ったまま呼んでよい。
    pub(crate) fn is_project_in_use(&self, id: &ProjectId) -> bool {
        let registry = self.project_registry.get();
        registry.is_none_or(|registry| registry.is_in_use(id))
    }

    /// `projects.json` か、その中の企画 `id` の件を読めず、使っているのか外したのかが、まだ分からないか。
    pub(crate) fn is_project_unknown(&self, id: &ProjectId) -> bool {
        let registry = self.project_registry.get();
        registry.is_some_and(|r| r.is_unsure(id))
    }

    /// 企画 `id` を、外していないのに使っていないか。設定のファイルから消した企画、ほかの企画に替わった企画、
    /// [`Self::is_project_unknown`] の企画。戻れば続きから動くので、bot への知らせは待たせておく。
    pub(crate) fn is_project_idle(&self, id: &ProjectId) -> bool {
        let registry = self.project_registry.get();
        registry.is_some_and(|r| !r.is_in_use(id)) && !self.is_project_removed(id)
    }

    /// 読めなかった `projects.json` か、その中の件が直っていれば、一覧に合わせ、外す途中だった分と clone の用意を進める。
    /// 企画と作業の取得の前に、ほかのロックを持たずに呼ぶ。
    pub(super) fn follow_fixed_file(&self) {
        let Some(registry) = self.project_registry.get() else {
            return;
        };
        if registry.doubt() == Doubt::default() {
            return;
        }
        let adding = lock(&registry.adding);
        // ファイルがなくなったのを、直ったと数えない（読むと空の一覧になる）。
        if !registry.path.exists() {
            return;
        }
        let Ok(saved) = read(&registry.path) else {
            return;
        };
        let was = registry.doubt();
        let left = Doubt::of(&saved.resolve(&registry.config).unused);
        if left == was {
            return;
        }
        let before = registry.catalog.snapshot();
        registry.show(&saved);
        registry.set_doubt(left);
        // 前の取得から間がなくても、次の見回りで Issue を取り直す。
        self.works_changed.store(true, Ordering::SeqCst);
        eprintln!(
            "deck-service: {PROJECTS_FILE} の読めなかった所が変わったので、足した企画の一覧を合わせ直した"
        );
        for entry in saved.resolve(&registry.config).active {
            // 前から使っている企画には触らない。
            if !was.covers(&entry.id) && before.projects().iter().any(|p| p.id == entry.id) {
                continue;
            }
            let repos: Vec<RepoRef> = entry.repos().collect();
            repos.iter().for_each(|repo| registry.clones.prepare(repo));
            registry.reread_ready(&entry.id, &repos);
        }
        self.settle_removed(&adding);
    }

    /// `state` にある企画のうち、今使っていないもの。DB を見て動く定期の処理は、これを飛ばす。外した企画だけを見るのは、
    /// 待ちの取り下げや知らせ済みの印のように、あとで戻せないことをする所（[`Self::removed_projects`]）。
    pub(crate) fn unused_projects(&self, state: &StoredState) -> HashSet<ProjectId> {
        let Some(registry) = self.project_registry.get() else {
            return HashSet::new();
        };
        let projects = state.projects.iter().map(|project| &project.id);
        let projects = projects.chain(state.tracks.iter().map(|track| &track.project));
        let projects = projects.chain(state.works.iter().map(|work| &work.work.project));
        let snapshot = registry.catalog.snapshot();
        let used: HashSet<&ProjectId> = snapshot.projects().iter().map(|p| &p.id).collect();
        let unused = projects.filter(|id| !used.contains(id));
        unused.cloned().chain(registry.removed()).collect()
    }

    /// `targets` のどれかが、今使っていない企画のものなら、作業の開始を断る。`projects.json` を読めないだけなら、直るまで
    /// 順番待ちに残る断りにする（[`is_unknown_refusal`]）。外した企画は、先に [`Self::check_not_removed`] が断る。
    pub(super) fn check_in_use(
        &self,
        targets: &[BindingTarget],
        tracks: &[Track],
    ) -> Result<(), ApiError> {
        let mut projects = targets.iter().filter_map(|t| project_of(t, tracks));
        let Some(id) = projects.find(|id| !self.is_project_in_use(id)) else {
            return Ok(());
        };
        Err(conflict(match self.is_project_unknown(id) {
            true => {
                format!(
                    "{UNKNOWN}。ファイルを直すと、起動し直さなくても、画面の更新か次の見回りのあとに始められる（企画「{id}」）"
                )
            }
            false => match self.project_registry.get().and_then(|r| r.why_unused(id)) {
                Some(why) => format!("企画「{id}」は使っていないので、作業を始められない。{why}"),
                None => format!(
                    "企画「{id}」は設定のファイルにないので、始められない。戻すには、同じ ID で設定に書くか、画面で足し直す"
                ),
            },
        }))
    }

    /// `targets` のどれかが外した企画のものなら、新しい会話を断る。
    pub(super) fn check_not_removed(
        &self,
        targets: &[BindingTarget],
        tracks: &[Track],
    ) -> Result<(), ApiError> {
        let mut projects = targets.iter().filter_map(|t| project_of(t, tracks));
        match projects.find(|id| self.is_project_removed(id)) {
            Some(id) => Err(conflict(format!(
                "企画「{id}」は外してあるので、新しく始められない。続けるには、同じ ID とリポジトリで足し直す"
            ))),
            None => Ok(()),
        }
    }

    /// `saved` の企画を DB と共有の一覧に入れる。もう入っていれば何もしない。登録のロックを持って呼ぶ。
    ///
    /// 作業の取得は企画の取得のあとに行うので、DB を先にする（企画のない作業が来ないように）。
    fn finish_adding(&self, registry: &ProjectRegistry, saved: &Saved) -> Result<(), ApiError> {
        let snapshot = saved.catalog(&registry.config);
        let added = &snapshot.projects()[registry.config.len()..];
        self.record_added(added).map_err(|error| {
            internal(format!(
                "登録は済んでいるが、まだ画面に出せない。同じ内容でもう一度送ると続きをする: {error}"
            ))
        })?;
        if registry.show(saved) {
            // 定期の処理が、前の取得から間を置いて取り直す。
            self.works_changed.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    /// 足した企画と承認の既定を、定期の取得と同じ形で DB に書く。
    fn record_added(&self, added: &[ProjectConfig]) -> Result<(), String> {
        let summaries = GitHubSource::new(added.to_vec())
            .fetch_projects()
            .map_err(|error| error.to_string())?;
        let mut inner = lock(&self.inner);
        let state = inner.store.state().map_err(|error| error.to_string())?;
        self.record_projects(&mut inner, &state, self.clock.now(), summaries.items)
            .map_err(|error| error.to_string())
    }

    /// `asked` は利用者が入れた名前、`now` は GitHub が返した今の名前。
    fn projects_in_db(&self, asked: &RepoRef, now: &RepoRef) -> Result<InDb, ApiError> {
        let state = lock(&self.inner).store.state()?;
        let renamed =
            (!same_repo(asked, now)).then(|| (asked.clone(), projects_with_tracks(&state, asked)));
        Ok(InDb {
            with_tracks: projects_with_tracks(&state, now),
            renamed,
            projects: state.projects,
        })
    }

    /// 企画 `id` の Claude が、サービスの PC の既定のログインで動くか。
    fn on_default_claude(&self, id: &ProjectId) -> Result<bool, ApiError> {
        let selected = self.claude_accounts()?.selected;
        Ok(!selected
            .iter()
            .any(|choice| choice.project == *id && choice.account.is_some()))
    }

    /// `state` の Track の企画のうち、作業を始めないもの：今使っていない企画（外した企画を含む）と、看板だけの企画
    /// （画面から足して、手元の clone がないもの）。
    pub(super) fn unstartable_projects(&self, state: &StoredState) -> HashSet<ProjectId> {
        let Some(registry) = self.project_registry.get() else {
            return HashSet::new();
        };
        let mut projects = registry.board_only();
        projects.extend(self.unused_projects(state));
        projects
    }
}

/// `repo` の作業か Track が残っている企画。
fn projects_with_tracks(state: &StoredState, repo: &RepoRef) -> Vec<ProjectId> {
    let works = state.works.iter().map(|work| &work.work);
    let works = works.filter(|work| same_repo(&work.repo, repo));
    // 利用者が手でつないだだけの、ほかの企画の Track は数えない。
    let tracks = state.tracks.iter().filter(|track| {
        track.links.iter().any(|link| {
            link.origin == LinkOrigin::Auto
                && link
                    .item
                    .github()
                    .is_some_and(|item| same_repo(item.repo(), repo))
        })
    });
    let mut projects: Vec<ProjectId> = works
        .map(|work| &work.project)
        .chain(tracks.map(|track| &track.project))
        .cloned()
        .collect();
    projects.sort();
    projects.dedup();
    projects
}

#[cfg(test)]
pub(super) mod tests {
    use deck_sources::SystemRunner;

    use super::*;

    /// 企画 `id` を外してある Deck にする。設定のファイルには企画がない。
    pub(in crate::service) fn remove(service: &Service, id: &str) {
        let dir = tempfile::tempdir().unwrap();
        let entry = serde_json::json!({"projects": [{
            "id": id, "name": id, "repos": [{"owner": "o", "name": "r"}],
            "added_at": "2026-12-22T07:00:00Z", "removed_at": "2026-12-23T07:00:00Z",
        }]});
        std::fs::write(dir.path().join(PROJECTS_FILE), entry.to_string()).unwrap();
        let rules = RepoRules {
            runner: Arc::new(SystemRunner::reads()),
            accounts: GhAccounts::default(),
            identities: GhIdentities::default(),
            exclude_names: Vec::new(),
            exclude_dirs: Vec::new(),
        };
        let clones = CloneSettings {
            repos: Default::default(),
            worktree_root: dir.path().join("worktrees"),
            exclusions: deck_sources::Exclusions::for_home(dir.path()),
        };
        let registry = ProjectRegistry::open(dir.path(), Vec::new(), clones, rules);
        service.enable_project_registry(registry).unwrap();
        assert!(service.is_project_removed(&ProjectId(id.into())));
    }
}
