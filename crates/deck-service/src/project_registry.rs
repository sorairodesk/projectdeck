//! 画面から足した企画（#419）。`<data_dir>/projects.json` の形と読み書き、設定ファイルの企画との合わせ方、
//! 足してよいかの決まりを持つ。GitHub も DB も触らず、要るものは呼ぶ側（`service/project_registry.rs`）が渡す。
//!
//! - 設定のファイル（`config.json`）は書き換えない。同じ ID か同じリポジトリがあれば、設定のファイルが勝つ。
//! - 1件ずつ読む。読めない件と知らない欄（新しい版が書いたもの）は、使わずに残し、書き戻すときも消さない。
//! - ファイル全体が読めなければ失敗にする。呼ぶ側は設定のファイルの企画だけで動き、書き込みを断る
//!   （空で上書きして、足した企画を消さないため）。
//! - 外した企画は `removed_at` を書いて残す。同じ ID で足すと、前の記録の続きになる。
//! - 前の版はこのファイルを読まないので、版を戻しても壊れない。

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use deck_api::{Column, ProjectId, ProjectSummary, RepoRef, Timestamp, is_plain_id};
use deck_sources::{CatalogSnapshot, GhAccounts, ProjectConfig, RepoFacts};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::GhIdentities;
use crate::config::valid_branch;

/// ファイルの名前（データのフォルダの中）。
pub(crate) const PROJECTS_FILE: &str = "projects.json";

const MAX_NAME_CHARS: usize = 80;
/// 画面で決める ID の長さ。設定のファイルの ID（128文字まで）より狭い。
const MAX_NEW_ID_LEN: usize = 63;
/// GitHub の owner とリポジトリの名前の長さ。
const MAX_OWNER_LEN: usize = 39;
const MAX_REPO_LEN: usize = 100;

/// 足した企画のリポジトリ1つ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedRepo {
    owner: String,
    name: String,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// 足した企画1つ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub(crate) id: ProjectId,
    pub(crate) name: String,
    repos: Vec<SavedRepo>,
    pub(crate) added_at: Timestamp,
    /// 外した時刻。使っていれば `null`。
    #[serde(default)]
    pub(crate) removed_at: Option<Timestamp>,
    /// 作業を始められるよう、Deck が手元の clone を用意する。できたかは、フォルダを見て決める（`clones.rs`）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) clone: bool,
    /// 作業を始める起点の枝。`None` は、GitHub の既定の枝に従う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) base: Option<String>,
    /// 新しい版の欄は残す。
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Entry {
    pub(crate) fn repos(&self) -> impl Iterator<Item = RepoRef> + '_ {
        self.repos.iter().map(|repo| RepoRef {
            owner: repo.owner.clone(),
            name: repo.name.clone(),
        })
    }

    /// リポジトリごとの、既定の枝と違う起点の枝。
    pub(crate) fn bases(&self) -> impl Iterator<Item = (RepoRef, String)> + '_ {
        let base = self.base.iter();
        base.flat_map(|base| self.repos().map(|repo| (repo, base.clone())))
    }

    fn has_repo(&self, repo: &RepoRef) -> bool {
        self.repos().any(|own| same_repo(&own, repo))
    }

    /// 使えない理由。手で直したファイルも、画面と同じ形に限る。ID だけは、設定のファイルから続けた企画が
    /// あるので、設定のファイルの決まりで見る。
    fn fault(&self) -> Option<String> {
        if !is_plain_id(&self.id.0) {
            return Some("ID に使えない文字がある".into());
        }
        if let Err(why) = clean_name(&self.name) {
            return Some(why);
        }
        if self.repos.is_empty() {
            return Some("リポジトリがない".into());
        }
        if self.base.as_deref().is_some_and(|base| !valid_branch(base)) {
            return Some(BAD_BASE.into());
        }
        self.repos().find_map(|repo| check_repo_form(&repo).err())
    }

    fn config(&self) -> ProjectConfig {
        ProjectConfig {
            id: self.id.clone(),
            name: self.name.trim().to_string(),
            // 画面は使わない（企画の層は、API で切り替える Active で分ける）。
            column: Column::InProgress,
            priority: None,
            tags: Vec::new(),
            repos: self.repos().collect(),
            board: None,
        }
    }
}

/// 1件。読めないものは元の JSON のまま持つ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Item {
    Known(Box<Entry>),
    Unknown(Value),
}

/// ファイルの中身。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Saved {
    #[serde(default)]
    projects: Vec<Item>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// 読む。ファイルがなければ空。
pub(crate) fn read(path: &Path) -> Result<Saved, String> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|error| {
            format!(
                "{PROJECTS_FILE} を読めない（手で直すまで、企画を足す・外すは使えない）: {error}"
            )
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
        Err(error) => Err(format!("{PROJECTS_FILE} を読めない: {error}")),
    }
}

/// 書く。途中で落ちても前の中身が残るよう、一時ファイルに書いてから名前を変える。持ち主だけが読める。
pub(crate) fn write(path: &Path, saved: &Saved) -> Result<(), String> {
    let text = serde_json::to_string_pretty(saved).map_err(|error| error.to_string())?;
    let temp = path.with_extension("json.tmp");
    let put = || {
        // 前に残った書きかけは、権限が違うかもしれないので作り直す。
        let _ = fs::remove_file(&temp);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        fs::File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()
    };
    put().map_err(|error: std::io::Error| format!("{PROJECTS_FILE} に書けない: {error}"))
}

/// 使わない件の理由の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnusedKind {
    /// 読めないか、形が合わない。
    Broken,
    /// 同じ ID か同じリポジトリの件が、前にある。
    Repeated,
    /// 設定のファイルの企画が勝った。
    ConfigWins,
}

/// 使わずに残している件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unused {
    /// 読めなければ空。
    pub(crate) id: String,
    pub(crate) kind: UnusedKind,
    pub(crate) reason: String,
}

/// 設定のファイルの企画と合わせた結果。
#[derive(Debug, Default)]
pub(crate) struct Resolved<'a> {
    pub(crate) active: Vec<&'a Entry>,
    /// 外した企画。同じ ID が設定のファイルにあれば、外した企画と数えない。
    pub(crate) removed: Vec<&'a Entry>,
    pub(crate) unused: Vec<Unused>,
}

impl Saved {
    /// 使う件・外した件・使わない件に分ける。
    pub(crate) fn resolve(&self, config: &[ProjectConfig]) -> Resolved<'_> {
        let mut out = Resolved::default();
        let mut seen: Vec<&ProjectId> = Vec::new();
        for item in &self.projects {
            let mut unused = |id: &str, kind, reason: String| {
                out.unused.push(Unused {
                    id: id.into(),
                    kind,
                    reason,
                });
            };
            let entry = match item {
                Item::Known(entry) => entry,
                Item::Unknown(value) => {
                    let id = value["id"].as_str().unwrap_or_default();
                    let why = serde_json::from_value::<Entry>(value.clone())
                        .err()
                        .map_or_else(String::new, |error| error.to_string());
                    unused(id, UnusedKind::Broken, format!("読めない: {why}"));
                    continue;
                }
            };
            let id = &entry.id.0;
            if let Some(why) = entry.fault() {
                unused(id, UnusedKind::Broken, why);
                continue;
            }
            if seen.iter().any(|seen| same_id(seen, &entry.id)) {
                unused(id, UnusedKind::Repeated, "同じ ID の件が前にある".into());
                continue;
            }
            seen.push(&entry.id);
            if let Some(winner) = config.iter().find(|p| same_id(&p.id, &entry.id)) {
                let mut reason = format!("設定のファイルに同じ ID の企画「{}」がある", winner.id);
                if entry.removed_at.is_some() {
                    reason.push_str(
                        "（外したあとに設定のファイルへ書いた企画は、企画の設定で「使う」に戻す）",
                    );
                }
                unused(id, UnusedKind::ConfigWins, reason);
                continue;
            }
            if entry.removed_at.is_some() {
                out.removed.push(entry);
                continue;
            }
            if let Some(winner) = config
                .iter()
                .find(|p| p.repos.iter().any(|r| entry.has_repo(r)))
            {
                let reason = format!(
                    "設定のファイルの企画「{}」に同じリポジトリがある。前の記録を続けるには、設定のファイルの \
                     ID を「{id}」にそろえる",
                    winner.id
                );
                unused(id, UnusedKind::ConfigWins, reason);
                continue;
            }
            if let Some(first) = out
                .active
                .iter()
                .find(|other| other.repos().any(|r| entry.has_repo(&r)))
            {
                let reason = format!("前にある企画「{}」と同じリポジトリを持つ", first.id);
                unused(id, UnusedKind::Repeated, reason);
                continue;
            }
            out.active.push(entry);
        }
        out
    }

    /// 外した企画。
    pub(crate) fn removed_ids(&self, config: &[ProjectConfig]) -> HashSet<ProjectId> {
        let removed = self.resolve(config).removed;
        removed.into_iter().map(|entry| entry.id.clone()).collect()
    }

    /// 設定のファイルの企画に、使う件を足した一覧。
    pub(crate) fn catalog(&self, config: &[ProjectConfig]) -> CatalogSnapshot {
        let active = self.resolve(config).active;
        let added = active.iter().map(|entry| entry.config());
        let projects = config.iter().cloned().chain(added).collect();
        CatalogSnapshot::new(projects, active.iter().flat_map(|entry| entry.bases()))
    }

    /// 企画を足す。同じ ID の外した件があれば、それを新しい名前で使う件に戻し、リポジトリは `repo` だけにする。
    /// 先に [`place`] で確かめ、続きなら [`Place::Resume`] のリポジトリを渡す。`clone` は手元の clone を用意するか、`base` は
    /// 既定の枝と違う起点の枝。
    pub(crate) fn put(
        &mut self,
        id: &ProjectId,
        name: &str,
        repo: &RepoRef,
        clone: bool,
        base: Option<String>,
        now: Timestamp,
    ) {
        let mut own = SavedRepo {
            owner: repo.owner.clone(),
            name: repo.name.clone(),
            extra: Map::new(),
        };
        let Some(entry) = self.entry_mut(id) else {
            self.projects.push(Item::Known(Box::new(Entry {
                id: id.clone(),
                name: name.into(),
                repos: vec![own],
                added_at: now,
                removed_at: None,
                clone,
                base,
                extra: Map::new(),
            })));
            return;
        };
        entry.name = name.into();
        entry.clone = clone;
        entry.base = base;
        entry.removed_at = None;
        let former = entry.repos.iter_mut().find(|former| {
            former.owner.eq_ignore_ascii_case(&repo.owner)
                && former.name.eq_ignore_ascii_case(&repo.name)
        });
        if let Some(former) = former {
            own.extra = std::mem::take(&mut former.extra);
        }
        entry.repos = vec![own];
    }

    /// 使っている企画 `id`。
    pub(crate) fn active(&self, id: &ProjectId, config: &[ProjectConfig]) -> Option<&Entry> {
        let active = self.resolve(config).active;
        active.into_iter().find(|entry| entry.id == *id)
    }

    /// 使っている企画 `id` の手元の clone を、これから用意する。`base` は起点の枝。
    pub(crate) fn want_clone(&mut self, id: &ProjectId, base: Option<String>) {
        if let Some(entry) = self.entry_mut(id) {
            entry.clone = true;
            entry.base = base;
        }
    }

    /// 企画を外す。もう外してあれば、前の時刻のまま。使わずに残している件も、読めれば外せる。
    pub(crate) fn remove(
        &mut self,
        id: &ProjectId,
        config: &[ProjectConfig],
        now: Timestamp,
    ) -> Result<(), Refusal> {
        if let Some(entry) = self.entry_mut(id) {
            entry.removed_at.get_or_insert(now);
            return Ok(());
        }
        let mut unused = self.resolve(config).unused.into_iter();
        Err(if config.iter().any(|p| same_id(&p.id, id)) {
            Refusal::conflict(format!(
                "企画「{id}」は設定のファイルにあるので、画面からは外せない。ファイルから消して Deck を起動し直す"
            ))
        } else if unused.any(|item| item.id == id.0) {
            Refusal::conflict(format!(
                "企画「{id}」は {PROJECTS_FILE} で使えない件になっている。ファイルを直してから外す"
            ))
        } else {
            Refusal::invalid(format!("画面から足した企画に「{id}」はない"))
        })
    }

    /// `id` の、形の合う最初の件（大文字と小文字は区別しない）。[`Saved::resolve`] は、同じ ID ではこれだけを見る。
    pub(crate) fn first(&self, id: &ProjectId) -> Option<&Entry> {
        self.projects.iter().find_map(|item| match item {
            Item::Known(entry) if same_id(&entry.id, id) && entry.fault().is_none() => {
                Some(&**entry)
            }
            _ => None,
        })
    }

    /// `id` の、形の合う最初の件。
    fn entry_mut(&mut self, id: &ProjectId) -> Option<&mut Entry> {
        self.projects.iter_mut().find_map(|item| match item {
            Item::Known(entry) if entry.id == *id && entry.fault().is_none() => Some(&mut **entry),
            _ => None,
        })
    }
}

/// 書類と会話のフォルダの名前になるので、大文字と小文字を区別しない共有でも重ならないようにする。
fn same_id(a: &ProjectId, b: &ProjectId) -> bool {
    a.0.eq_ignore_ascii_case(&b.0)
}

pub(crate) fn same_repo(a: &RepoRef, b: &RepoRef) -> bool {
    a.owner.eq_ignore_ascii_case(&b.owner) && a.name.eq_ignore_ascii_case(&b.name)
}

/// 前後の空白を除いた企画の名前。
pub(crate) fn clean_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(format!(
            "名前は1〜{MAX_NAME_CHARS}文字で、改行などを入れずに書く"
        ));
    }
    Ok(name.to_string())
}

const BAD_BASE: &str =
    "起点の枝の名前は、英数字と - _ . / だけで、先頭を - と / 以外、終わりを . と / 以外にして書く";

/// 利用者が入れた起点の枝。空なら既定の枝。
pub(crate) fn clean_base(base: Option<&str>) -> Result<Option<String>, String> {
    let base = base.map(str::trim).filter(|base| !base.is_empty());
    match base {
        Some(base) if !valid_branch(base) => Err(BAD_BASE.into()),
        base => Ok(base.map(String::from)),
    }
}

/// `facts` を読むときに聞いた起点の枝 `base` のうち、保存するもの。既定の枝なら保存せず、既定に従う。
pub(crate) fn settle_base(
    base: Option<String>,
    facts: &RepoFacts,
) -> Result<Option<String>, Refusal> {
    let Some(base) = base.filter(|base| facts.default_branch.as_ref() != Some(base)) else {
        return Ok(None);
    };
    match facts.has_base {
        true => Ok(Some(base)),
        false => Err(Refusal::invalid(format!(
            "{}/{} に、枝 {base} がない",
            facts.repo.owner, facts.repo.name
        ))),
    }
}

/// `owner/name` か GitHub の URL を読む。
pub(crate) fn parse_repo(text: &str) -> Result<RepoRef, String> {
    let text = text.trim();
    let path = ["https://github.com/", "http://github.com/", "github.com/"]
        .iter()
        .find_map(|head| text.strip_prefix(head))
        .unwrap_or(text);
    let path = path.strip_suffix('/').unwrap_or(path);
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path
        .split_once('/')
        .ok_or("リポジトリは owner/name か GitHub の URL で書く")?;
    let repo = RepoRef {
        owner: owner.into(),
        name: name.into(),
    };
    check_repo_form(&repo)?;
    Ok(repo)
}

/// リポジトリの名前が GitHub の名前の形か。`gh` の引数と URL に入れるので、おかしな文字を断る。
fn check_repo_form(repo: &RepoRef) -> Result<(), String> {
    let fits = |text: &str, max: usize, marks: &[u8]| {
        (1..=max).contains(&text.len())
            && !text.starts_with('-')
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || marks.contains(&b))
    };
    // `_` は、会社が管理するアカウント（`name_company`）の login に入る。
    if fits(&repo.owner, MAX_OWNER_LEN, b"-_")
        && fits(&repo.name, MAX_REPO_LEN, b"-_.")
        && !matches!(repo.name.as_str(), "." | "..")
    {
        return Ok(());
    }
    Err(format!(
        "リポジトリ「{}/{}」は GitHub の名前の形でない",
        repo.owner, repo.name
    ))
}

/// 断る理由の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefusalKind {
    /// 今ある企画か、確かめたときの様子と食い違う。
    Conflict,
    /// そのままでは足せない。
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) kind: RefusalKind,
    pub(crate) message: String,
    /// この ID なら、前の記録の続きとして足せる。
    pub(crate) former: Option<ProjectId>,
}

impl Refusal {
    fn conflict(message: impl Into<String>) -> Self {
        Self {
            kind: RefusalKind::Conflict,
            message: message.into(),
            former: None,
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: RefusalKind::Invalid,
            message: message.into(),
            former: None,
        }
    }
}

/// GitHub で名前が変わったリポジトリの、利用者が入れた前の名前。
#[derive(Clone, Copy)]
pub(crate) struct Renamed<'a> {
    pub(crate) from: &'a RepoRef,
    /// 前の名前の Track が残っている企画。
    pub(crate) with_tracks: &'a [ProjectId],
}

/// 足してよいかを決めるのに見る、今の Deck の様子。
#[derive(Clone, Copy)]
pub(crate) struct Around<'a> {
    pub(crate) config: &'a [ProjectConfig],
    pub(crate) saved: &'a Saved,
    /// DB にある企画（外したものと、設定のファイルから消したものも残る）。
    pub(crate) stored: &'a [ProjectSummary],
    /// 足すリポジトリの Track が残っている企画。
    pub(crate) with_tracks: &'a [ProjectId],
    pub(crate) renamed: Option<Renamed<'a>>,
    pub(crate) accounts: &'a GhAccounts,
    pub(crate) identities: &'a GhIdentities,
    pub(crate) exclude_names: &'a [String],
    pub(crate) exclude_dirs: &'a [PathBuf],
    /// 足す企画の Claude が既定のアカウントで動くか。
    pub(crate) default_claude: bool,
    /// 企画をまたぐ bot がいるか。
    pub(crate) shared_bot: bool,
}

/// 足すとどうなるか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Place {
    New,
    /// 外した企画か、設定のファイルから消した企画の続き。持つのは前の記録の書き方のリポジトリで、大文字と
    /// 小文字もこのまま書く（保存した作業と作業フォルダは、書き方の違うものにつながらない）。
    Resume(RepoRef),
    /// 同じ中身の企画がもうある（同じ要求の再送）。
    Already,
}

/// `id` と `name` で `repo` を足せるか。`repo` は GitHub が返した書き方。
///
/// 1つのリポジトリは1つの企画だけが持つ。作業フォルダが `<owner>/<リポジトリ>/issue-<番号>` で決まり、
/// 2つの企画が同じフォルダを使ってしまうため。GitHub は前の名前でも今のリポジトリを返すので、名前が変わって
/// いれば、前の名前の側でも同じことを見る。
pub(crate) fn place(
    id: &ProjectId,
    name: &str,
    repo: &RepoRef,
    around: &Around,
) -> Result<Place, Refusal> {
    let Some(Renamed { from, with_tracks }) = around.renamed else {
        return place_as(id, name, repo, around);
    };
    // 両方の名前に Track が残っていれば、両方を持つ企画だけが続きになる。
    let both = shared_tracks(with_tracks, around.with_tracks);
    let split = !with_tracks.is_empty() && !around.with_tracks.is_empty();
    let side = |tracks| Around {
        with_tracks: if split { &both } else { tracks },
        renamed: None,
        ..*around
    };
    let (then, today) = (side(with_tracks), side(around.with_tracks));
    let before = place_as(id, name, from, &then);
    let now = place_as(id, name, repo, &today);
    if before == Ok(Place::Already) {
        return before;
    }
    let resolved = around.saved.resolve(around.config);
    let moved = |refusal: Refusal| Refusal {
        message: format!(
            "{}（GitHub では {}/{} に名前が変わっている）",
            refusal.message, repo.owner, repo.name
        ),
        ..refusal
    };
    check_unheld(from, around, &resolved).map_err(moved)?;
    if now == Ok(Place::Already) {
        return now;
    }
    check_unheld(repo, around, &resolved)?;
    if split && both.is_empty() {
        return Err(moved(Refusal::conflict(format!(
            "{}/{} の Track が、前の名前と今の名前で、別々の企画「{}」「{}」に残っている。続けるには、設定の\
             ファイルにどちらかの ID で、使うリポジトリを全部書く",
            from.owner, from.name, with_tracks[0], around.with_tracks[0]
        ))));
    }
    check_tracks(id, from, &then, &resolved).map_err(moved)?;
    // 前の名前で残っている記録の続きは、前の名前のまま使わないと、もうある Track とつながらない。
    match (&now, &before) {
        (Err(_) | Ok(Place::New), Ok(Place::Resume(_))) => {
            check_tracks(id, repo, &today, &resolved)?;
            before
        }
        _ => now,
    }
}

fn shared_tracks(a: &[ProjectId], b: &[ProjectId]) -> Vec<ProjectId> {
    a.iter().filter(|id| b.contains(id)).cloned().collect()
}

/// 名前が変わったことを考えずに、`repo` の名前だけで見る。
fn place_as(id: &ProjectId, name: &str, repo: &RepoRef, around: &Around) -> Result<Place, Refusal> {
    let name = clean_name(name).map_err(Refusal::invalid)?;
    check_repo_form(repo).map_err(Refusal::invalid)?;
    if !is_plain_id(&id.0) {
        return Err(new_id_refusal());
    }
    if let Some(own) = around.config.iter().find(|p| same_id(&p.id, id)) {
        return Err(Refusal::conflict(format!(
            "ID「{}」は設定のファイルの企画が使っている",
            own.id
        )));
    }
    let resolved = around.saved.resolve(around.config);
    if let Some(own) = resolved.active.iter().find(|p| same_id(&p.id, id)) {
        if own.id == *id && own.has_repo(repo) && own.name.trim() == name {
            return Ok(Place::Already);
        }
        return Err(Refusal::conflict(format!(
            "ID「{}」は、名前かリポジトリの違う企画が使っている",
            own.id
        )));
    }
    check_unheld(repo, around, &resolved)?;
    check_tracks(id, repo, around, &resolved)?;
    if let Some(former) = resume(id, repo, around, &resolved)? {
        return Ok(Place::Resume(former));
    }
    if !is_new_id(&id.0) {
        return Err(new_id_refusal());
    }
    Ok(Place::New)
}

/// 使っている企画が `repo` を持っていれば断る。
fn check_unheld(repo: &RepoRef, around: &Around, resolved: &Resolved) -> Result<(), Refusal> {
    let shown = format!("{}/{}", repo.owner, repo.name);
    let holds = |repos: &[RepoRef]| repos.iter().any(|own| same_repo(own, repo));
    if let Some(own) = around.config.iter().find(|p| holds(&p.repos)) {
        return Err(Refusal::conflict(format!(
            "{shown} は設定のファイルの企画「{}」にある",
            own.id
        )));
    }
    if let Some(own) = resolved.active.iter().find(|p| p.has_repo(repo)) {
        return Err(Refusal::conflict(format!(
            "{shown} は企画「{}」にある",
            own.id
        )));
    }
    Ok(())
}

/// `repo` の Track が `id` でない企画に残っていれば断る。Track は前の ID に残るので、別の ID で足すと、もうある
/// Issue の Track が新しい企画に出ない。
fn check_tracks(
    id: &ProjectId,
    repo: &RepoRef,
    around: &Around,
    resolved: &Resolved,
) -> Result<(), Refusal> {
    if around.with_tracks.is_empty() || around.with_tracks.contains(id) {
        return Ok(());
    }
    let shown = format!("{}/{}", repo.owner, repo.name);
    Err(former_id_refusal(&shown, repo, around, resolved))
}

/// 前にあった企画 `id` の続きなら、前の記録の書き方の `repo`。前の記録がなければ `None`。
///
/// 企画のリポジトリは、外したあとに設定のファイルで変わっていることがあるので、DB を先に、なければ外した件を見る。
fn resume(
    id: &ProjectId,
    repo: &RepoRef,
    around: &Around,
    resolved: &Resolved,
) -> Result<Option<RepoRef>, Refusal> {
    // 読めない件を残したまま同じ ID を足すと、直したときに2つになる。
    if let Some(broken) = resolved
        .unused
        .iter()
        .find(|item| item.kind == UnusedKind::Broken && item.id.eq_ignore_ascii_case(&id.0))
    {
        return Err(Refusal::conflict(format!(
            "{PROJECTS_FILE} に、同じ ID の使えない件がある（{}）",
            broken.reason
        )));
    }
    let removed = resolved.removed.iter().find(|p| same_id(&p.id, id));
    // 大文字と小文字だけが違う ID が2つ残っていれば、丸ごと同じほうを見る。
    let stored = around.stored.iter().find(|p| p.id == *id);
    let stored = stored.or_else(|| around.stored.iter().find(|p| same_id(&p.id, id)));
    let in_stored = stored.and_then(|p| p.repos.iter().find(|own| same_repo(own, repo)).cloned());
    // 使わずに残している件（リポジトリが重なる件）の ID で足すと、その件の陰に隠れて一覧に出ない。
    if let Some(first) = around.saved.first(id)
        && removed.is_none()
    {
        let way = if in_stored.is_some() || first.has_repo(repo) {
            "先にその企画を外す"
        } else {
            "別の ID にする"
        };
        return Err(Refusal::conflict(format!(
            "{PROJECTS_FILE} に、使っていない同じ ID「{}」の件がある。{way}",
            first.id
        )));
    }
    let Some(former) = removed.map(|p| &p.id).or(stored.map(|p| &p.id)) else {
        return Ok(None);
    };
    let own = in_stored.or_else(|| removed?.repos().find(|own| same_repo(own, repo)));
    let Some(own) = own else {
        return Err(Refusal::conflict(format!(
            "ID「{former}」は、別のリポジトリの企画の記録に残っている。混ざらないよう、別の ID にする（前の\
             企画に {}/{} を加えて続けるなら、設定のファイルに ID「{former}」で、使うリポジトリを全部書く）",
            repo.owner, repo.name
        )));
    };
    if id != former {
        return Err(Refusal::conflict(format!(
            "前の記録の続きにするには、ID を「{former}」と、大文字と小文字もそろえて書く"
        )));
    }
    Ok(Some(own))
}

/// このリポジトリの Track が別の ID の企画に残っているときの断り方。その ID で足せるなら、そう案内する。
fn former_id_refusal(shown: &str, repo: &RepoRef, around: &Around, resolved: &Resolved) -> Refusal {
    let in_use = |id: &ProjectId| {
        around.config.iter().any(|p| same_id(&p.id, id))
            || resolved.active.iter().any(|p| same_id(&p.id, id))
    };
    let continues =
        |id: &ProjectId| !in_use(id) && matches!(resume(id, repo, around, resolved), Ok(Some(_)));
    if let Some(former) = around.with_tracks.iter().find(|id| continues(id)) {
        return Refusal {
            former: Some(former.clone()),
            ..Refusal::conflict(format!(
                "{shown} の Track が企画「{former}」に残っている。ID を「{former}」にすると続きになる（名前は\
                 変えられる）"
            ))
        };
    }
    let former = &around.with_tracks[0];
    Refusal::conflict(format!(
        "{shown} の Track が企画「{former}」に残っている。続けるには、設定のファイルに ID「{former}」で、使う\
         リポジトリを全部書く"
    ))
}

/// `repo` を足すときの、おすすめの ID と、前の記録の続きになるか。どの ID でも足せなければ、そのわけ。
pub(crate) fn suggest(repo: &RepoRef, around: &Around) -> Result<(ProjectId, bool), Refusal> {
    let own = slug(&repo.name);
    let with_owner = slug(&format!("{}-{}", repo.owner, repo.name));
    let head = &own.0[..own.0.len().min(MAX_NEW_ID_LEN - 2)];
    let numbered = (2..=9).map(|n| slug(&format!("{head}-{n}")));
    // 前にあった企画は、Track がなくても、前の ID で続ける（書類と会話が残っている）。
    let from = around.renamed.map(|renamed| renamed.from);
    let is_it = |own: &RepoRef| same_repo(own, repo) || from.is_some_and(|r| same_repo(own, r));
    let resolved = around.saved.resolve(around.config);
    // ほかの企画が持っていれば、どの ID でも足せない。
    if let Some(from) = from {
        check_unheld(from, around, &resolved)?;
    }
    check_unheld(repo, around, &resolved)?;
    let removed = resolved
        .removed
        .iter()
        .filter(|p| p.repos().any(|r| is_it(&r)));
    let stored = around.stored.iter().filter(|p| p.repos.iter().any(is_it));
    let former = removed.map(|p| &p.id).chain(stored.map(|p| &p.id)).cloned();
    // 名前は ID のあとで決めるので、いつも通る値で見る。
    let fits = |id: &ProjectId| place(id, "-", repo, around);
    for id in former {
        if let Ok(Place::Resume(_)) = fits(&id) {
            return Ok((id, true));
        }
    }
    let mut last = None;
    for id in [own.clone(), with_owner].into_iter().chain(numbered) {
        match fits(&id) {
            Ok(place) => return Ok((id, matches!(place, Place::Resume(_)))),
            Err(refusal) => {
                if let Some(former) = &refusal.former
                    && matches!(fits(former), Ok(Place::Resume(_)))
                {
                    return Ok((former.clone(), true));
                }
                // 先の ID の話でなく、リポジトリのわけが残るように、最後のわけを返す。
                last = Some(refusal);
            }
        };
    }
    Err(last.expect("候補は1つ以上ある"))
}

/// 企画 `id` の名前に使える形にした `name`。
pub(crate) fn suggest_name(name: &str, id: &ProjectId) -> String {
    let plain = name.chars().filter(|c| !c.is_control());
    let short: String = plain.take(MAX_NAME_CHARS).collect();
    clean_name(&short).unwrap_or_else(|_| id.0.chars().take(MAX_NAME_CHARS).collect())
}

/// 新しい ID に使える形にした名前。使える文字がなければ `project`。
fn slug(name: &str) -> ProjectId {
    let mut id = String::new();
    for c in name.chars() {
        match c.to_ascii_lowercase() {
            c if c.is_ascii_alphanumeric() => id.push(c),
            _ if id.is_empty() || id.ends_with('-') => {}
            _ => id.push('-'),
        }
    }
    id.truncate(MAX_NEW_ID_LEN);
    let id = id.trim_end_matches('-');
    ProjectId(if id.is_empty() { "project" } else { id }.into())
}

/// 画面で新しく決める ID の形。
fn is_new_id(id: &str) -> bool {
    (1..=MAX_NEW_ID_LEN).contains(&id.len())
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn new_id_refusal() -> Refusal {
    Refusal::invalid(format!(
        "ID は英小文字・数字・- だけで、先頭を - 以外にして書く（{MAX_NEW_ID_LEN}文字まで）"
    ))
}

/// リポジトリが見つからなかったときの文。
pub(crate) fn missing_repo(login: &str, repo: &RepoRef) -> Refusal {
    Refusal::invalid(format!(
        "{}/{} を名義 {login} で読めない。名前が違うか、{login} に読む権限がない（別の名義で読むなら、サービスの \
         PC で gh auth login をやり直す）",
        repo.owner, repo.name
    ))
}

/// リポジトリの様子から、断る理由と注意を並べる。`expected_login` は、利用者が確かめたときに見た名義。
pub(crate) fn review(
    facts: &RepoFacts,
    expected_login: Option<&str>,
    around: &Around,
) -> (Vec<Refusal>, Vec<String>) {
    let RepoRef { owner, name } = &facts.repo;
    let login = &facts.login;
    let mut refusals = Vec::new();
    if let Some(expected) = expected_login.filter(|expected| !expected.eq_ignore_ascii_case(login))
    {
        refusals.push(Refusal::conflict(format!(
            "確かめたときの名義は {expected} で、今は {login}。もう一度確かめる"
        )));
    }
    if let Some((_, fixed)) = around.identities.entries().find(|(known, fixed)| {
        known.eq_ignore_ascii_case(owner) && !fixed.eq_ignore_ascii_case(login)
    }) {
        refusals.push(Refusal::invalid(format!(
            "{owner} に書く名義は {fixed} と決めてあるが、今の gh の名義は {login}"
        )));
    }
    if !facts.issues_enabled {
        refusals.push(Refusal::invalid(format!(
            "{owner}/{name} は Issue を使わない設定なので、作業を読めない"
        )));
    }
    let limit = RepoFacts::LIST_LIMIT;
    if facts.issues >= limit || facts.pull_requests >= limit {
        refusals.push(Refusal::invalid(format!(
            "{owner}/{name} は Issue が {} 件、PR が {} 件ある。Deck が読めるのは、どちらも {limit} 件未満",
            facts.issues, facts.pull_requests
        )));
    }
    if is_excluded(&facts.repo, around) {
        refusals.push(Refusal::invalid(format!(
            "{owner}/{name} は、設定のファイルで出さないと決めた名前（exclude_names・exclude_dirs）に当たる"
        )));
    }

    let mut warnings = Vec::new();
    if !facts.can_push {
        warnings.push(format!(
            "名義 {login} は書き込めない。看板は使えるが、作業の PR は出せない"
        ));
    }
    if facts.archived {
        warnings
            .push("しまってある（archived）リポジトリなので、Issue も PR も変えられない".into());
    }
    if facts.empty {
        warnings.push("空のリポジトリなので、最初のコミットを入れるまで作業を始められない".into());
    }
    if facts.private && around.default_claude {
        warnings.push(
            "非公開のリポジトリだが、Claude は既定のアカウントで動く。窓口（Claude Duet など）から会話の中身を\
             読める"
                .into(),
        );
    }
    if around.shared_bot && changes_shared_account(owner, around) {
        warnings.push(format!(
            "{owner} の gh のアカウントがほかの企画と違うので、企画をまたぐ bot の gh が、サービスの環境の\
             ログインに変わる"
        ));
    }
    if !facts.starts_by_itself.is_empty() {
        let numbers: Vec<String> = facts
            .starts_by_itself
            .iter()
            .map(|number| format!("#{number}"))
            .collect();
        warnings.push(format!(
            "refactor と lane: のラベルが付いた開いた Issue（{}）は、Todo にすると自動で始まる",
            numbers.join("、")
        ));
    }
    (refusals, warnings)
}

/// 見せないと決めた名前に当たるか。`exclude_names` は、外のセッションを remote の URL で見分けるとき
/// （deck-sources の `PathPolicy`）と同じく、区切りの記号を除いて、名前の途中でも当てる。`exclude_dirs` は
/// フォルダの名前なので、owner かリポジトリの名前と丸ごと同じときだけ当てる。
fn is_excluded(repo: &RepoRef, around: &Around) -> bool {
    let plain = |text: &str| text.to_ascii_lowercase().replace(['-', '_'], "");
    let shown = plain(&format!("{}/{}", repo.owner, repo.name));
    let mut names = around.exclude_names.iter().map(|name| plain(name));
    let mut dirs = around
        .exclude_dirs
        .iter()
        .filter_map(|dir| dir.file_name()?.to_str());
    names.any(|name| !name.is_empty() && shown.contains(&name))
        || dirs.any(|dir| {
            dir.eq_ignore_ascii_case(&repo.owner) || dir.eq_ignore_ascii_case(&repo.name)
        })
}

/// `owner` を足すと、企画をまたぐ bot に渡す `gh` のアカウントが変わるか（`coordinator.rs` の決め方）。
fn changes_shared_account(owner: &str, around: &Around) -> bool {
    let resolved = around.saved.resolve(around.config);
    let added: Vec<RepoRef> = resolved.active.iter().flat_map(|p| p.repos()).collect();
    let owners = || {
        around
            .config
            .iter()
            .flat_map(|project| {
                let repos = project.repos.iter().map(|repo| repo.owner.as_str());
                repos.chain(project.board.iter().map(|board| board.owner.as_str()))
            })
            .chain(added.iter().map(|repo| repo.owner.as_str()))
    };
    let before = around.accounts.common_dir(owners());
    before.is_some() && before != around.accounts.common_dir(owners().chain([owner]))
}

#[cfg(test)]
mod tests;
