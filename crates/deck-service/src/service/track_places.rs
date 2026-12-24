//! Track の場所（`GET /v2/track-places`、#488 の1段目）：作業がどの端末のどの worktree とブランチに
//! あり、どの PR になっているか。形は [`deck_api::TrackPlacesList`]。
//!
//! - worktree：Track（とつないだ Issue）に紐づいたセッションの作業フォルダ。看板のカードの履歴と同じく、
//!   会話用と統括のセッションは除く。
//! - ブランチ：worktree で今 checkout しているものと、つないだ PR の head。
//! - PR：Track につないだもの。
//!
//! git は、Track や worktree の数だけ動かさない。設定にある手元の clone ごとに1回、worktree の一覧と
//! origin のブランチの一覧をまとめて読み、セッションの作業フォルダと突き合わせる（clone の数だけ、
//! 並べて動かす）。全体を [`LOOK_TIMEOUT`] で打ち切り、読めなかった clone のものは「読めない」として返す。
//! GitHub と、SSH の先の端末には聞かない。
//!
//! clone の `.git` はエージェントも書けるので、git は変更を読むとき（[`crate::worktree_diff`]）と同じ守りの
//! 設定で動かす。動かす場所は設定にある clone だけで、セッションの作業フォルダでは動かさない。一覧に
//! 載っているだけでは信じず、作業フォルダの `.git` がその clone を指すことも確かめる（[`git_root`]）。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deck_api::*;
use deck_store::StoredState;

use super::diff::session_repos;
use super::{Service, lock, tracks};
use crate::devices::Devices;
use crate::worktree_checkpoint::open_plain;
use crate::worktree_diff::{ReadError, prepare};

/// clone を読んでよい時間の合計（clone は並べて読む）。看板を開くたびに引くので、応答を1秒以内に収める。
const LOOK_TIMEOUT: Duration = Duration::from_millis(800);
/// worktree の `.git` のファイル（`gitdir: <パス>` の1行）を読む量の上限。
const MAX_POINTER_BYTES: u64 = 8 * 1024;

/// 手元の clone 1つから読んだもの。
#[derive(Debug)]
struct LocalClone {
    /// 共有の `.git` の実体のパス。
    common: PathBuf,
    /// origin のリポジトリ（小文字）。GitHub のものと分からなければ `None`。
    repo: Option<RepoRef>,
    worktrees: Vec<Checkout>,
    /// origin にあるブランチ（clone が最後に見たとき）。
    pushed: HashSet<String>,
}

/// clone の worktree 1つ。
#[derive(Debug, PartialEq, Eq)]
struct Checkout {
    path: PathBuf,
    branch: Option<String>,
    /// clone の本体（`git worktree add` で作ったものではない）。
    main: bool,
}

/// 場所を決めるのに使う、Track によらないもの。
struct Around<'a> {
    state: &'a StoredState,
    devices: &'a Devices,
    clones: &'a [LocalClone],
    /// 取得した PR。
    prs: HashMap<GitHubItem, &'a PrRef>,
}

impl Service {
    /// Track の場所。問い合わせに合う Track をまとめて引く。
    pub fn track_places(&self, query: &TrackPlacesQuery) -> Result<TrackPlacesList, ApiError> {
        let now = self.clock.now();
        // 保存を読む間だけロックを持ち、フォルダと git を見る間は持たない。
        let mut state = lock(&self.inner).store.state()?;
        let hidden = self.hidden_ids(&state);
        state.sessions.retain(|session| {
            !hidden.contains(&session.id)
                && !matches!(
                    session.role,
                    Some(SessionRole::Chat | SessionRole::Coordinator)
                )
        });
        if let Some(id) = &query.track {
            tracks::stored_track(&state, id)?;
        }
        let wanted: Vec<&Track> = state
            .tracks
            .iter()
            .filter(|track| query.track.as_ref().is_none_or(|id| id == &track.id))
            .filter(|track| query.project.as_ref().is_none_or(|p| p == &track.project))
            .collect();
        let roots = self.diff_places.get();
        let mut roots = roots.map_or_else(Vec::new, |places| places.roots.clone());
        // 画面から足した企画の clone（#419）。
        roots.extend(self.clone_dirs());
        let clones = if wanted.is_empty() {
            Vec::new()
        } else {
            look_clones(&roots, Instant::now() + LOOK_TIMEOUT)
        };
        let around = Around {
            state: &state,
            devices: &self.devices,
            clones: &clones,
            prs: fetched_prs(&state.works),
        };
        Ok(TrackPlacesList {
            generated_at: now,
            items: wanted
                .into_iter()
                .map(|track| around.places(track))
                .filter(|places| !places.worktrees.is_empty() || !places.prs.is_empty())
                .collect(),
        })
    }
}

impl Around<'_> {
    fn places(&self, track: &Track) -> TrackPlaces {
        let mut worktrees: Vec<TrackWorktree> = Vec::new();
        let mut branches: Vec<TrackBranch> = Vec::new();
        let ids = tracks::track_session_ids(track, &self.state.bindings);
        let mut sessions: Vec<&AgentSession> = self
            .state
            .sessions
            .iter()
            .filter(|session| ids.contains(&session.id))
            .collect();
        sessions.sort_by(|a, b| (b.started_at, &b.id).cmp(&(a.started_at, &a.id)));
        for session in sessions {
            let Some((worktree, push)) = self.worktree(session) else {
                continue;
            };
            // clone の本体は、ほかの作業でもブランチを切り替えて使うので、今のブランチがこの Track の
            // ものとは限らない。
            if let Some(name) = worktree.branch.as_ref().filter(|_| !worktree.main) {
                add_branch(&mut branches, worktree.repo.as_ref(), name, push);
            }
            match worktrees
                .iter_mut()
                .find(|known| known.host == worktree.host && known.path == worktree.path)
            {
                Some(known) => known.sessions.extend(worktree.sessions),
                None => worktrees.push(worktree),
            }
        }
        let prs = self.pull_requests(track);
        for pr in prs.iter().filter(|pr| !pr.from_fork) {
            if let Some(name) = &pr.branch {
                add_branch(&mut branches, Some(&pr.repo), name, self.pr_push(pr, name));
            }
        }
        TrackPlaces {
            track: track.id.clone(),
            project: track.project.clone(),
            title: track.title.clone(),
            worktrees,
            branches,
            prs,
        }
    }

    /// セッションの作業フォルダの worktree と、そのブランチが push してあるか。作業フォルダの分からない
    /// セッションは `None`。
    fn worktree(&self, session: &AgentSession) -> Option<(TrackWorktree, BranchPush)> {
        let cwd = session.cwd.as_deref().filter(|cwd| !cwd.is_empty())?;
        let mut out = TrackWorktree {
            host: session.host.clone(),
            host_name: self
                .devices
                .find(&session.host)
                .map(|device| device.name.clone()),
            path: cwd.to_owned(),
            state: WorktreeState::Remote,
            repo: self.bound_repo(&session.id),
            branch: None,
            main: false,
            sessions: vec![session.id.clone()],
        };
        if self.is_remote(&session.host) {
            return Some((out, BranchPush::Unknown));
        }
        let path = Path::new(cwd);
        let (state, found) = match fs::canonicalize(path) {
            Ok(real) => match self.containing(&real) {
                Some(found) => (WorktreeState::Present, Some(found)),
                None => (WorktreeState::Unread, None),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.gone(path),
            Err(_) => (WorktreeState::Unread, None),
        };
        out.state = state;
        let mut push = BranchPush::Unknown;
        if let Some((clone, checkout)) = found {
            out.path = checkout.path.to_string_lossy().into_owned();
            out.branch = checkout.branch.clone();
            out.main = checkout.main;
            if let Some(name) = &checkout.branch {
                push = clone.push_of(name);
            }
            // 紐づけた Issue のリポジトリを先にする（clone の設定は書き換えられるため）。origin と
            // 食い違えば、どちらに push したのか分からない。
            match (&out.repo, &clone.repo) {
                (None, origin) => out.repo = origin.clone(),
                (Some(bound), Some(origin)) if bound != origin => push = BranchPush::Unknown,
                _ => {}
            }
        }
        Some((out, push))
    }

    /// サービスの PC ではない端末か。SSH の先の端末と、設定から消えた端末を含む。
    fn is_remote(&self, host: &HostId) -> bool {
        let service = self.devices.service_host();
        let by_ssh = self
            .devices
            .find(host)
            .is_some_and(|device| device.remote.is_some());
        by_ssh || (!service.0.is_empty() && host != service)
    }

    /// `real`（実体のパス）のある worktree。設定にある clone のものでなければ `None`。
    fn containing(&self, real: &Path) -> Option<(&LocalClone, &Checkout)> {
        let (root, common) = git_root(real)?;
        self.checkouts()
            .find(|(clone, checkout)| clone.common == common && checkout.path == root)
    }

    /// もうないフォルダ `path` の worktree が、今どうなっているか。
    fn gone(&self, path: &Path) -> (WorktreeState, Option<(&LocalClone, &Checkout)>) {
        // git の記録は実体のパスなので、残っている一番近い親までをそろえてから比べる。
        let Some((parent, real)) = path.ancestors().skip(1).find_map(|parent| {
            let real = fs::canonicalize(parent).ok()?;
            let rest = path.strip_prefix(parent).ok()?;
            Some((real.clone(), real.join(rest)))
        }) else {
            return (WorktreeState::Removed, None);
        };
        match self.listed(&real) {
            // 中のフォルダだけが消え、worktree は残っている。
            Some((_, checkout)) if checkout.path.is_dir() => {
                match self.containing(&checkout.path) {
                    Some(found) => (WorktreeState::Present, Some(found)),
                    None => (WorktreeState::Unread, None),
                }
            }
            // フォルダだけを消した worktree は、`git worktree prune` まで一覧に残るので、ブランチが分かる。
            Some(found) => (WorktreeState::Removed, Some(found)),
            // 残っている worktree の中だが、その clone を読めなかった。
            None if git_root(&parent).is_some_and(|(root, common)| {
                root.join(".git").is_file() && self.clones.iter().all(|c| c.common != common)
            }) =>
            {
                (WorktreeState::Unread, None)
            }
            None => (WorktreeState::Removed, None),
        }
    }

    /// もうないフォルダ `path` を含んでいた、一覧に残っている worktree。入れ子なら内側のもの。clone の
    /// 本体は、中に置いた worktree が片付いただけかもしれないので選ばない（worktree の中に置いた worktree が
    /// 片付いたときは見分けられず、外側のものになる）。
    fn listed(&self, path: &Path) -> Option<(&LocalClone, &Checkout)> {
        self.checkouts()
            .filter(|(_, checkout)| !checkout.main && path.starts_with(&checkout.path))
            .max_by_key(|(_, checkout)| checkout.path.components().count())
    }

    fn checkouts(&self) -> impl Iterator<Item = (&LocalClone, &Checkout)> {
        self.clones
            .iter()
            .flat_map(|clone| clone.worktrees.iter().map(move |w| (clone, w)))
    }

    /// セッションを紐づけた Issue のリポジトリ。1つに決まらなければ `None`。
    fn bound_repo(&self, id: &SessionId) -> Option<RepoRef> {
        let repos: BTreeSet<RepoRef> = session_repos(self.state, id).iter().map(lower).collect();
        let mut repos = repos.into_iter();
        let first = repos.next()?;
        repos.next().is_none().then_some(first)
    }

    /// つないだ PR。開いているもの、番号の大きいものの順（カードに出す PR と同じ選び方）。
    fn pull_requests(&self, track: &Track) -> Vec<TrackPullRequest> {
        let mut prs: Vec<TrackPullRequest> = track
            .links
            .iter()
            .filter_map(|link| match &link.item {
                TrackItem::Pr(item) => Some(item),
                TrackItem::Issue(_) | TrackItem::Doc(_) => None,
            })
            .map(|item| {
                let known = self.prs.get(item);
                let origin = known.and_then(|pr| pr.origin.as_ref());
                TrackPullRequest {
                    repo: item.repo().clone(),
                    number: item.number(),
                    url: known.map_or_else(
                        || format!("{}/pull/{}", github_page(item.repo()), item.number().0),
                        |pr| pr.url.clone(),
                    ),
                    state: known.map(|pr| pr.state),
                    branch: origin.map(|origin| origin.head_branch.clone()),
                    from_fork: origin.is_some_and(|origin| origin.cross_repository),
                }
            })
            .collect();
        prs.sort_by_key(|pr| std::cmp::Reverse((is_open(pr.state), pr.number)));
        prs
    }

    /// PR の head のブランチが GitHub にあるか。開いている PR のブランチはある。閉じた PR のブランチは
    /// 消したかもしれないので、手元の clone が見ていなければ分からない。
    fn pr_push(&self, pr: &TrackPullRequest, name: &str) -> BranchPush {
        let seen = self
            .clones
            .iter()
            .filter(|clone| clone.repo.as_ref() == Some(&pr.repo))
            .any(|clone| clone.pushed.contains(name));
        if is_open(pr.state) || seen {
            BranchPush::Pushed
        } else {
            BranchPush::Unknown
        }
    }
}

impl LocalClone {
    fn push_of(&self, branch: &str) -> BranchPush {
        if self.pushed.contains(branch) {
            BranchPush::Pushed
        } else {
            BranchPush::NotPushed
        }
    }
}

fn is_open(state: Option<PrState>) -> bool {
    matches!(state, Some(PrState::Open | PrState::Draft))
}

/// ブランチを足す。もうあれば、push の見方の強い方にする。
fn add_branch(
    branches: &mut Vec<TrackBranch>,
    repo: Option<&RepoRef>,
    name: &str,
    push: BranchPush,
) {
    let index = branches
        .iter()
        .position(|known| known.repo.as_ref() == repo && known.name == name)
        .unwrap_or_else(|| {
            branches.push(TrackBranch {
                repo: repo.cloned(),
                name: name.to_owned(),
                push,
                url: None,
            });
            branches.len() - 1
        });
    let branch = &mut branches[index];
    branch.push = branch.push.max(push);
    branch.url = branch
        .repo
        .as_ref()
        .filter(|_| branch.push == BranchPush::Pushed)
        .map(|repo| branch_url(repo, name));
}

/// GitHub のリポジトリのページ。
fn github_page(repo: &RepoRef) -> String {
    format!(
        "https://github.com/{}/{}",
        percent_encode(&repo.owner),
        percent_encode(&repo.name)
    )
}

/// GitHub のブランチのページ。名前の `/` はパスの区切りのまま残す。
fn branch_url(repo: &RepoRef, name: &str) -> String {
    let name: Vec<String> = name.split('/').map(percent_encode).collect();
    format!("{}/tree/{}", github_page(repo), name.join("/"))
}

/// GitHub は owner とリポジトリの名前の大文字・小文字を区別しないので、[`GitHubItem`] と同じく小文字に
/// そろえて比べる。
fn lower(repo: &RepoRef) -> RepoRef {
    RepoRef {
        owner: repo.owner.to_lowercase(),
        name: repo.name.to_lowercase(),
    }
}

fn fetched_prs(works: &[WorkSummary]) -> HashMap<GitHubItem, &PrRef> {
    works
        .iter()
        .filter_map(|work| {
            let pr = work.pr.as_ref()?;
            let item = GitHubItem::new(work.work.repo.clone(), IssueNumber(pr.number));
            Some((item, pr))
        })
        .collect()
}

/// `roots`（worktree の置き場所と clone）のうち、git の clone を並べて読む。読めなかったものは記録に
/// 書いて飛ばす。
fn look_clones(roots: &[PathBuf], deadline: Instant) -> Vec<LocalClone> {
    let dirs: BTreeSet<PathBuf> = roots
        .iter()
        .filter(|root| root.join(".git").exists())
        .filter_map(|root| fs::canonicalize(root).ok())
        .collect();
    std::thread::scope(|scope| {
        let looks: Vec<_> = dirs
            .iter()
            .map(|dir| (dir, scope.spawn(move || look_clone(dir, deadline))))
            .collect();
        looks
            .into_iter()
            .filter_map(|(dir, look)| match look.join() {
                Ok(Ok(clone)) => Some(clone),
                Ok(Err(error)) => {
                    eprintln!(
                        "deck-service: {} の worktree の一覧を読めない: {}: {}",
                        dir.display(),
                        error.shown,
                        error.detail
                    );
                    None
                }
                Err(_) => {
                    eprintln!(
                        "deck-service: {} の worktree の一覧を読む処理が異常終了した",
                        dir.display()
                    );
                    None
                }
            })
            .collect()
    })
}

fn look_clone(dir: &Path, deadline: Instant) -> Result<LocalClone, ReadError> {
    let git = prepare(dir, deadline)?.git;
    let (_, common) = git_root(dir)
        .filter(|(root, _)| root == dir)
        .ok_or_else(|| ReadError::git("clone の .git をたどれない"))?;
    let mut worktrees = parse_worktrees(&git.text(&["worktree", "list", "--porcelain"])?);
    for checkout in &mut worktrees {
        if let Ok(real) = fs::canonicalize(&checkout.path) {
            checkout.path = real;
        }
    }
    let pushed = git
        .text(&[
            "for-each-ref",
            "--format=%(refname)",
            "refs/remotes/origin/",
        ])?
        .lines()
        .filter_map(|name| name.strip_prefix("refs/remotes/origin/"))
        .map(str::to_owned)
        .collect();
    // origin がないとき（1で終わる）も、読めないときも、リポジトリは分からないものとして続ける。
    let repo = git
        .text(&["config", "--get", "remote.origin.url"])
        .ok()
        .and_then(|url| github_repo(url.trim()));
    Ok(LocalClone {
        common,
        repo,
        worktrees,
        pushed,
    })
}

/// `dir`（実体のパス）のある worktree の一番上と、その共有の `.git`（どちらも実体のパス）。git と同じく、
/// 上へたどって最初に `.git` のあるフォルダを一番上とする。git は動かさず、ファイルだけを読む。
fn git_root(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let root = dir
        .ancestors()
        .find(|dir| fs::symlink_metadata(dir.join(".git")).is_ok())?;
    let dot_git = root.join(".git");
    let git_dir = if dot_git.is_dir() {
        fs::canonicalize(&dot_git).ok()?
    } else {
        let file = open_plain(&dot_git).ok()??;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut text = String::new();
        file.take(MAX_POINTER_BYTES)
            .read_to_string(&mut text)
            .ok()?;
        let target = text
            .trim_end_matches(['\n', '\r'])
            .strip_prefix("gitdir: ")?;
        fs::canonicalize(root.join(target)).ok()?
    };
    // `git worktree add` で作ったものは `<共有の .git>/worktrees/<名前>` を指す。
    let common = match git_dir.parent() {
        Some(parent) if parent.file_name() == Some(OsStr::new("worktrees")) => {
            parent.parent()?.to_path_buf()
        }
        _ => git_dir,
    };
    Some((root.to_path_buf(), common))
}

/// `git worktree list --porcelain` の出力。最初の1つが clone の本体。絶対パスでない行（書き換えられた
/// 記録など）は捨てる。
fn parse_worktrees(text: &str) -> Vec<Checkout> {
    let mut out: Vec<Checkout> = Vec::new();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            out.push(Checkout {
                path: PathBuf::from(path),
                branch: None,
                main: out.is_empty(),
            });
        } else if let Some(name) = line.strip_prefix("branch refs/heads/")
            && let Some(last) = out.last_mut()
        {
            last.branch = Some(name.to_owned());
        }
    }
    out.retain(|checkout| checkout.path.is_absolute());
    out
}

/// origin の URL（https・ssh・`git@github.com:owner/name`）が指す GitHub のリポジトリ（小文字）。
fn github_repo(url: &str) -> Option<RepoRef> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    // `利用者@` と `利用者:トークン@` を外す。
    let rest = rest.split_once('@').map_or(rest, |(_, rest)| rest);
    let (host, path) = rest.split_once([':', '/'])?;
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let path = path.trim_end_matches('/');
    let (owner, name) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return None;
    }
    Some(lower(&RepoRef {
        owner: owner.to_owned(),
        name: name.to_owned(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(owner: &str, name: &str) -> RepoRef {
        RepoRef {
            owner: owner.into(),
            name: name.into(),
        }
    }

    #[test]
    fn worktrees_are_read_from_the_porcelain_list() {
        let text = "worktree /c/r\nHEAD 1111\nbranch refs/heads/develop\n\n\
                    worktree /w/issue 1\nHEAD 2222\nbranch refs/heads/feature/a\n\n\
                    worktree /w/two\nHEAD 3333\ndetached\n\n\
                    worktree /w/gone\nHEAD 4444\nbranch refs/heads/b\nprunable gitdir file points to non-existent location\n\n\
                    worktree \nHEAD 5555\nbranch refs/heads/c\n\n";
        let found = parse_worktrees(text);
        let named = |path: &str, branch: Option<&str>| Checkout {
            path: path.into(),
            branch: branch.map(str::to_owned),
            main: path == "/c/r",
        };
        assert_eq!(
            found,
            [
                named("/c/r", Some("develop")),
                named("/w/issue 1", Some("feature/a")),
                named("/w/two", None),
                named("/w/gone", Some("b")),
            ]
        );
        assert!(parse_worktrees("").is_empty());
    }

    #[test]
    fn only_github_origins_name_a_repository() {
        for url in [
            "https://github.com/Owner/Deck.git",
            "https://github.com/owner/deck",
            "https://x-access-token:secret@github.com/owner/deck.git",
            "git@github.com:owner/deck.git",
            "ssh://git@github.com/owner/deck.git",
            "https://github.com/owner/deck/",
        ] {
            assert_eq!(github_repo(url), Some(repo("owner", "deck")), "{url}");
        }
        for url in [
            "",
            "/srv/git/deck.git",
            "https://example.com/github.com/owner/deck",
            "https://github.com.example.com/owner/deck",
            "https://github.com/owner",
            "https://github.com/a/b/c",
        ] {
            assert_eq!(github_repo(url), None, "{url}");
        }
    }

    #[test]
    fn a_branch_seen_twice_is_one_and_links_only_when_pushed() {
        let deck = repo("o", "r");
        let mut branches = Vec::new();
        add_branch(
            &mut branches,
            Some(&deck),
            "feature/a#1",
            BranchPush::NotPushed,
        );
        assert_eq!(branches[0].url, None);
        add_branch(
            &mut branches,
            Some(&deck),
            "feature/a#1",
            BranchPush::Pushed,
        );
        add_branch(
            &mut branches,
            Some(&deck),
            "feature/a#1",
            BranchPush::Unknown,
        );
        add_branch(&mut branches, None, "feature/a#1", BranchPush::Pushed);
        assert_eq!(branches.len(), 2);
        assert_eq!(branches[0].push, BranchPush::Pushed);
        assert_eq!(
            branches[0].url.as_deref(),
            Some("https://github.com/o/r/tree/feature/a%231")
        );
        assert_eq!(branches[1].url, None, "リポジトリが分からなければ指せない");
    }

    /// 時間内に答えない clone は待たずに飛ばす（その worktree は「読めない」になる）。
    #[test]
    fn clones_are_not_waited_for_past_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let made = std::process::Command::new("git")
            .args(["init", "-q", "-b", "develop"])
            .arg(dir.path())
            .status()
            .unwrap();
        assert!(made.success());
        // worktree の置き場所（git ではないフォルダ）は読まない。
        let place = tempfile::tempdir().unwrap();
        let roots = [place.path().to_path_buf(), dir.path().to_path_buf()];
        let soon = Instant::now() + Duration::from_secs(30);
        let clones = look_clones(&roots, soon);
        let [found] = clones.as_slice() else {
            panic!("clone は1つ");
        };
        let real = fs::canonicalize(dir.path()).unwrap();
        assert_eq!(found.common, real.join(".git"));
        assert_eq!(
            found.worktrees,
            [Checkout {
                path: real,
                branch: Some("develop".into()),
                main: true,
            }]
        );
        assert!(look_clones(&roots, Instant::now()).is_empty());
    }
}
