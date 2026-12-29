//! 作業用のセッションの worktree の変更（`GET /v2/sessions/{session}/diff`）。読み方は
//! [`crate::worktree_diff`]。ここは、どのセッションのどのフォルダなら読んでよいかと、起点の候補を決める。

use crate::codex_copy::is_inside_copies;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use deck_api::*;

use super::dot_writes::same_repo;
use super::{Service, api_error, lock};
use crate::worktree_diff::{self, Limits};

/// 起点の候補のうち、設定によらず試すもの（作業の PR の起点がなければ、この順）。どれを使うかは、
/// あるもののうち分かれ目が `HEAD` に一番近いもの（[`worktree_diff::read`]）。
const FALLBACK_BASES: [&str; 4] = [
    "origin/develop",
    "origin/HEAD",
    "origin/main",
    "origin/master",
];

/// 変更を読んでよい場所と、リポジトリごとの起点（[`Service::enable_session_diff`]）。
#[derive(Debug, Clone, Default)]
pub struct DiffPlaces {
    /// 作業用の worktree を置く場所（設定の `worktree_root`）と、紐づけたリポジトリの手元の clone
    /// （設定の `repos`）。セッションの作業フォルダは、このどれかの中でなければ読まない。
    pub roots: Vec<PathBuf>,
    /// `owner/name`（大文字と小文字は区別しない）ごとの、作業の PR が merge される先のブランチ
    /// （マージキューの `base`）。
    pub bases: BTreeMap<String, String>,
}

/// Codex の写しは、作業フォルダとして受けない（#90）。写しを読むのは、取り込みの部品だけ。
pub(super) fn refuse_copies(dir: &Path) -> Result<(), ApiError> {
    let real = std::fs::canonicalize(dir);
    let inside = is_inside_copies(dir) || real.is_ok_and(|real| is_inside_copies(&real));
    match inside {
        true => Err(api_error(
            ApiErrorKind::Forbidden,
            "Codex の写しのフォルダは、作業フォルダに使えない",
        )),
        false => Ok(()),
    }
}

impl Service {
    /// 変更を読めるようにする。1回だけ呼べる。呼ばなければ、変更は読まない（どこを読んでよいか
    /// 分からないため）。
    pub fn enable_session_diff(&self, places: DiffPlaces) -> Result<(), String> {
        self.diff_places
            .set(places)
            .map_err(|_| "変更を読む場所はもう設定してある".to_string())
    }

    /// 変更を読む枠。HTTP の層が、読み始める前に空くまで待って取る。
    pub(crate) fn diff_read_slots(&self) -> std::sync::Arc<tokio::sync::Semaphore> {
        self.diff_reads.clone()
    }

    /// Deck が持つ作業用のセッションの worktree の一番上（実体のパス）と、読んでよい場所。変更（diff）と
    /// チェックポイントが使う。`what` は断るときの文に入れる、できること（「変更を見られる」など）。
    pub(super) fn work_dir(
        &self,
        id: &SessionId,
        what: &str,
    ) -> Result<(PathBuf, &DiffPlaces), ApiError> {
        let session = self.owned_session(id)?;
        if session.role != Some(SessionRole::Work) {
            return Err(api_error(
                ApiErrorKind::Forbidden,
                format!(
                    "{what}のは作業用のセッションだけ（会話用・統括のセッションには worktree がない）"
                ),
            ));
        }
        let remote = self
            .devices
            .find(&session.host)
            .is_some_and(|device| device.remote.is_some());
        if remote {
            return Err(api_error(
                ApiErrorKind::Forbidden,
                format!(
                    "別の端末（{}）で動く作業は、まだ{what}ようになっていない",
                    session.host.0
                ),
            ));
        }
        let Some(cwd) = session.cwd.as_deref().filter(|cwd| !cwd.is_empty()) else {
            return Err(api_error(
                ApiErrorKind::NotFound,
                "このセッションの作業フォルダが分からない",
            ));
        };
        let dir = Path::new(cwd);
        if !dir.is_absolute() || !dir.is_dir() {
            return Err(api_error(
                ApiErrorKind::NotFound,
                "このセッションの作業フォルダがない（片付けたあとかもしれない）",
            ));
        }
        let Some(places) = self.diff_places.get() else {
            return Err(api_error(
                ApiErrorKind::Forbidden,
                "変更を読む場所を設定していない（config.json の worktree_root）",
            ));
        };
        let Some(dir) = within(dir, &places.roots) else {
            return Err(api_error(
                ApiErrorKind::Forbidden,
                "このセッションの作業フォルダは、Deck の worktree の置き場所の外にある",
            ));
        };
        refuse_copies(&dir)?;
        Ok((dir, places))
    }

    /// Deck が持つ作業用のセッションの worktree の変更。サービスの PC の worktree だけを読む。
    pub fn session_diff(&self, id: &SessionId) -> Result<SessionDiff, ApiError> {
        let (dir, places) = self.work_dir(id, "変更を見られる")?;
        let bases = self.diff_bases(id, places);
        let found = worktree_diff::read(&dir, &bases, Limits::default()).map_err(|error| {
            eprintln!(
                "deck-service: セッション {} の変更を読めない: {}: {}",
                id.0, error.shown, error.detail
            );
            api_error(ApiErrorKind::Upstream, error.shown)
        })?;
        let mut files = found.files;
        // 鍵らしい文字列は、画面に返す前に伏せる（#228）。値は journal にも出さない。
        let hidden = crate::redact::redact_diff(&mut files);
        if !hidden.is_empty() {
            eprintln!(
                "deck-service: セッション {} の変更に秘密の形の文字列があったので伏せた（{hidden}）",
                id.0
            );
        }
        Ok(SessionDiff {
            generated_at: self.clock.now(),
            session: id.clone(),
            base: found.base,
            merge_base: found.merge_base,
            branch: found.branch,
            files,
            omitted_files: found.omitted_files,
            truncated: found.truncated,
        })
    }

    /// 起点の候補。セッションが紐づく Issue のリポジトリの、作業の PR が merge される先（マージキューの
    /// `base` と設定の起点）を先に置く。
    pub(super) fn diff_bases(&self, id: &SessionId, places: &DiffPlaces) -> Vec<String> {
        let repos = lock(&self.inner)
            .store
            .state()
            .map(|state| session_repos(&state, id))
            .unwrap_or_default();
        self.diff_bases_for(&repos, places)
    }

    /// [`Service::diff_bases`] の、セッションの作業のリポジトリ（[`session_repos`]）を渡すもの。
    pub(super) fn diff_bases_for(&self, repos: &[RepoRef], places: &DiffPlaces) -> Vec<String> {
        let mut bases = Vec::new();
        let mut push = |base: String| {
            if !bases.contains(&base) {
                bases.push(base);
            }
        };
        if let Some(queue) = self.merge_queue.get() {
            for repo in repos {
                for config in queue.repos.iter().filter(|c| same_repo(&c.repo, repo)) {
                    push(format!("origin/{}", config.base));
                }
            }
        }
        for repo in repos {
            let name = format!("{}/{}", repo.owner, repo.name);
            for (_, base) in places
                .bases
                .iter()
                .filter(|(key, _)| key.eq_ignore_ascii_case(&name))
            {
                push(format!("origin/{base}"));
            }
        }
        // 画面から足した企画で選んだ、起点の枝。
        if let Some(registry) = self.project_registry.get() {
            for base in repos
                .iter()
                .filter_map(|repo| registry.clones_ref().base_of(repo))
            {
                push(format!("origin/{base}"));
            }
        }
        for base in FALLBACK_BASES {
            push(base.to_string());
        }
        bases
    }
}

/// セッションが紐づく Issue のリポジトリ。
pub(super) fn session_repos(state: &deck_store::StoredState, id: &SessionId) -> Vec<RepoRef> {
    state
        .bindings
        .iter()
        .filter(|binding| &binding.session == id)
        .filter_map(|binding| match &binding.target {
            BindingTarget::Work(work) => Some(work.repo.clone()),
            _ => None,
        })
        .collect()
}

/// `dir` の実体のパスが、`roots` のどれか（の実体）の中にあれば、その実体のパス。
fn within(dir: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let dir = std::fs::canonicalize(dir).ok()?;
    roots
        .iter()
        .filter_map(|root| std::fs::canonicalize(root).ok())
        .any(|root| dir.starts_with(&root))
        .then_some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_under_the_roots_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("worktrees");
        let inside = root.join("o/r/issue-1");
        let outside = dir.path().join("elsewhere");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let roots = [root.clone()];
        assert!(within(&inside, &roots).is_some());
        assert!(within(&outside, &roots).is_none());
        // `..` で外へ出ても、実体のパスで比べる。
        assert!(within(&inside.join("../../../../elsewhere"), &roots).is_none());
        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(within(&link, &roots).is_none());
        }
    }
}
