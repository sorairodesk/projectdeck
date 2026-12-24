//! 画面から企画を足す（#419）。決まりとファイルの形は [`crate::project_registry`]、ここでは順番とロックを持つ。
//!
//! 足す順：GitHub で確かめる → 登録のロックを取り、重なりをもう一度見る → `projects.json` → DB の企画と承認の
//! 既定 → 共有の一覧 → 取り直しの印。ファイルが正で、書いたあとで落ちても、次の起動の最初の取得が残りを
//! そろえる。同じ中身をもう一度送っても、残りだけが進む。
//!
//! - ロックの順は「登録 → `inner`」。`inner` を持ったまま登録のロックを取らない。
//! - `gh` を呼ぶ間は、どのロックも持たない。
//! - ファイルは使うたびに読む。手で直せば、起動し直さなくても足せるようになる。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use deck_api::{
    AddProjectRequest, CheckProjectRequest, CheckedRepo, ProjectCheck, RegisteredProject,
    SuggestedProject, UnusedProject,
};
use deck_sources::{
    CommandRunner, GhAccounts, GitHubSource, ProjectCatalog, ProjectConfig, RepoLookup,
    look_up_repo,
};

use super::*;
use crate::GhIdentities;
use crate::project_registry::{
    Around, PROJECTS_FILE, Place, Refusal, RefusalKind, Renamed, Saved, UnusedKind, clean_name,
    missing_repo, parse_repo, place, read, review, same_repo, suggest, suggest_name, write,
};

/// 足す前の確かめに使う、設定の値。
pub struct RepoRules {
    /// 確かめる `gh`。
    pub runner: Arc<dyn CommandRunner>,
    pub accounts: GhAccounts,
    pub identities: GhIdentities,
    pub exclude_names: Vec<String>,
    pub exclude_dirs: Vec<PathBuf>,
}

/// 設定のファイルの企画と、画面から足した企画。
pub struct ProjectRegistry {
    path: PathBuf,
    config: Vec<ProjectConfig>,
    /// サービスの PC の手元の clone が設定にあるリポジトリ（[`clone_key`]）。
    cloned: BTreeSet<String>,
    rules: RepoRules,
    catalog: ProjectCatalog,
    /// 登録のロック。`projects.json` を読んでから、一覧を入れ替え終わるまで持つ。
    adding: Mutex<()>,
}

impl ProjectRegistry {
    /// `config` は設定のファイルの企画、`cloned` は手元の clone が設定にあるリポジトリ（`owner/name`）。
    ///
    /// ファイルを読めなければ、設定のファイルの企画だけで始める。
    pub fn open(
        data_dir: &Path,
        config: Vec<ProjectConfig>,
        cloned: impl IntoIterator<Item = String>,
        rules: RepoRules,
    ) -> Self {
        let path = data_dir.join(PROJECTS_FILE);
        let saved = read(&path).unwrap_or_else(|error| {
            eprintln!("deck-service: {error}（設定のファイルの企画だけで動く）");
            Saved::default()
        });
        for item in saved.resolve(&config).unused {
            eprintln!(
                "deck-service: {PROJECTS_FILE} の企画「{}」を使わない: {}",
                item.id, item.reason
            );
        }
        Self {
            catalog: ProjectCatalog::new(saved.catalog(&config)),
            path,
            config,
            cloned: cloned
                .into_iter()
                .map(|key| key.to_ascii_lowercase())
                .collect(),
            rules,
            adding: Mutex::default(),
        }
    }

    /// GitHub を読み書きする部品に渡す、共有の一覧。
    pub fn catalog(&self) -> ProjectCatalog {
        self.catalog.clone()
    }

    /// 確かめる `gh` を呼ぶ。ロックを持って呼ばない。
    fn look_up(&self, repo: &RepoRef) -> Result<RepoLookup, ApiError> {
        look_up_repo(self.rules.runner.as_ref(), &self.rules.accounts, repo).map_err(|error| {
            // アカウントのフォルダの道のりは、画面に出さない。
            let dir = self.rules.accounts.config_dir(&repo.owner);
            upstream(match dir.and_then(Path::to_str) {
                Some(dir) => error.map_message(|text| text.replace(dir, "（gh の設定のフォルダ）")),
                None => error,
            })
        })
    }

    fn has_clone(&self, repos: impl IntoIterator<Item = RepoRef>) -> bool {
        repos
            .into_iter()
            .any(|repo| self.cloned.contains(&clone_key(&repo)))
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
                    added_at: entry.added_at,
                    removed_at: entry.removed_at,
                    startable: entry.removed_at.is_none() && self.has_clone(entry.repos()),
                })
                .collect(),
            config_projects: self.config.iter().map(|p| p.id.clone()).collect(),
            unused: resolved
                .unused
                .into_iter()
                .map(|item| UnusedProject {
                    id: item.id,
                    reason: item.reason,
                    config_wins: item.kind == UnusedKind::ConfigWins,
                })
                .collect(),
            unreadable,
            read_only,
        }
    }
}

/// 作業フォルダを用意するとき（`workspace.rs`）と同じく、大文字と小文字を区別しない。
fn clone_key(repo: &RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase()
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
            .map_err(|_| "企画の登録はもう設定してある".to_string())
    }

    fn registry(&self) -> Result<&ProjectRegistry, ApiError> {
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
        let saved = read(&registry.path).map_err(conflict)?;
        let facts = match registry.look_up(&repo)? {
            RepoLookup::Found(facts) => facts,
            RepoLookup::Missing { login } => {
                return Ok(ProjectCheck {
                    refusals: vec![missing_repo(&login, &repo).message],
                    login,
                    found: None,
                    suggested: None,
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
        let (refusals, warnings) = review(&facts, None, &around);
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
            refusals: taken
                .into_iter()
                .chain(refusals)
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
        {
            // 同じ要求の再送なら、`gh` を呼ばずに残りだけを進める。
            let _adding = lock(&registry.adding);
            let saved = read(&registry.path).map_err(conflict)?;
            let in_db = self.projects_in_db(&asked, &asked)?;
            let around = in_db.around(registry, &saved);
            if place(&request.id, &name, &asked, &around) == Ok(Place::Already) {
                return self.finish_adding(registry, saved);
            }
        }
        let facts = match registry.look_up(&asked)? {
            RepoLookup::Found(facts) => facts,
            RepoLookup::Missing { login } => return Err(missing_repo(&login, &asked).into()),
        };
        // 確かめている間に、ほかの要求が足しているかもしれない。
        let _adding = lock(&registry.adding);
        let mut saved = read(&registry.path).map_err(conflict)?;
        let in_db = self.projects_in_db(&asked, &facts.repo)?;
        let around = in_db.around(registry, &saved);
        let repo = match place(&request.id, &name, &facts.repo, &around)? {
            Place::Already => return self.finish_adding(registry, saved),
            Place::New => facts.repo.clone(),
            Place::Resume(former) => former,
        };
        let (refusals, _) = review(&facts, Some(&request.expected_login), &around);
        if let Some(refusal) = refusals.into_iter().next() {
            return Err(refusal.into());
        }
        // 前の企画の続きは、先に「使う」に戻す。ファイルを先に書くと、間で落ちたときに残った「使わない」が、
        // 利用者が自分で決めたものと見分けられない。
        if in_db.projects.iter().any(|p| p.id == request.id) {
            self.set_project_active(&request.id, true)?;
        }
        saved.put(&request.id, &name, &repo, self.clock.now());
        if let Err(error) = write(&registry.path, &saved) {
            // 名前を変えたあとの同期の失敗でも返るので、中身が新しくなっていれば続ける。
            if read(&registry.path).as_ref() != Ok(&saved) {
                return Err(internal(error));
            }
            eprintln!("deck-service: {error}（中身は新しくなっているので続ける）");
        }
        eprintln!(
            "deck-service: 画面から企画「{}」（{}/{}）を足した",
            request.id, repo.owner, repo.name
        );
        self.finish_adding(registry, saved)
    }

    /// 企画を外す。外した企画の知らせと取得を止める仕組み（#419 の 1-B2）が入るまでは断る。
    pub fn remove_project(&self) -> Result<ProjectRegistryView, ApiError> {
        Err(conflict("企画を外すのは、まだ使えない"))
    }

    /// `saved` の企画を DB と共有の一覧に入れる。もう入っていれば何もしない。登録のロックを持って呼ぶ。
    ///
    /// 作業の取得は企画の取得のあとに行うので、DB を先にする（企画のない作業が来ないように）。
    fn finish_adding(
        &self,
        registry: &ProjectRegistry,
        saved: Saved,
    ) -> Result<ProjectRegistryView, ApiError> {
        let snapshot = saved.catalog(&registry.config);
        let added = &snapshot.projects()[registry.config.len()..];
        self.record_added(added).map_err(|error| {
            internal(format!(
                "登録は済んでいるが、まだ画面に出せない。同じ内容でもう一度送ると続きをする: {error}"
            ))
        })?;
        if *registry.catalog.snapshot() != snapshot {
            registry.catalog.replace(snapshot);
            // 定期の処理が、前の取得から間を置いて取り直す。
            self.works_changed.store(true, Ordering::SeqCst);
        }
        Ok(registry.view(Ok(saved), None))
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

    /// 看板だけの企画（画面から足して、手元の clone がないもの）。
    pub(super) fn board_only_projects(&self) -> HashSet<ProjectId> {
        self.project_registry
            .get()
            .map(ProjectRegistry::board_only)
            .unwrap_or_default()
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
