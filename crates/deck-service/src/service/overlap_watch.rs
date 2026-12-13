//! 並列の作業が merge でぶつかりそうなことを、作業の途中で見つける（#248）。
//!
//! 区画のロック（`lane_lock.rs`）は、同じ区画を触る作業を同時に1つにする。区画は Track に書く見込み
//! なので、区画の違う作業が同じファイルを変えることは防げない（共有の `mod.rs` や、別の区画の型を直すなど）。
//! そのぶつかりは、先の PR が入ったあとに、もう一方の PR が追いつけなくなって初めて分かっていた。
//!
//! ここでは [`EVERY_SECS`] 秒おきに、作業中と Preview の列の Track の、この PC の worktree を比べる。
//!
//! - 比べる作業：しまっていない、クラウドで動かさない Track に紐づいた、Deck が持つ作業用のセッションで、
//!   終わっていないもの（変更の画面が読める worktree だけ。別の端末のものは見ない）。
//! - 比べ方（`worktree_overlap.rs`）：worktree の今の状態（まだコミットしていない変更を含む）を、利用者の
//!   索引に触らずにコミットにし、同じリポジトリの2つの今の状態を `git merge-tree` で merge してみる。
//!   ぶつかるファイルのうち、両方の作業が起点から変えたものだけを数える（片方が起点を取り込んだことで
//!   入った、ほかの人の変更とのぶつかりは数えない）。同じファイルを変えていても、git がそのまま
//!   合わせられるものは知らせない（知らせが多すぎると読まれなくなるため）。
//! - 知らせ方：ぶつかる組を見つけたら、1つの dot（組の先の Track の企画の。いなければもう一方の企画の）に
//!   1回知らせ、どちらを先に終えるかを決めてもらう。[`REPORT_SECS`] 秒たってもぶつかったままなら、
//!   企画ごとの判断待ち（`overlap:<企画>:<時刻>`。知らせるだけ）で利用者に知らせる。dot のいない企画には
//!   すぐに知らせる。判断待ちを出し直すのは、まだ知らせていない組が加わったときだけ（利用者が閉じた
//!   判断待ちを、同じ組で開き直さない）。出し直すときは、前の判断待ちを失効させる。並べた組のどれかが
//!   解けたら、開いたままの判断待ちを残る組だけに書き直し、全部が解ければ失効させる。
//! - 読めなかった作業（git が失敗した、チェックポイントを戻している、作業フォルダが分からない、数の上限で
//!   比べなかった）の組は、ぶつかりがなくなったとは見なさず、覚えをそのまま残す。両方を読めて、
//!   ぶつからないと分かった組だけを忘れる。
//! - 覚え（見つけた組と、判断待ちに並べた組）は dot の記憶のフォルダの `overlap_watch.json` に残し、
//!   サービスを起こし直しても同じ組を知らせ直さない。
//! - 書くオブジェクト（今の状態のコミットと merge の結果）は、1回の見張りの間だけの使い捨ての場所に置き、
//!   元のリポジトリの `.git` には積まない。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::*;
use deck_store::{StoreError, StoredState};
use serde::{Deserialize, Serialize};

use super::diff::session_repos;
use super::dot_workers::WORKER_NOTICE;
use super::{Service, is_ended, lock, tracks};
use crate::coordinator::coordinator_id;
use crate::worktree_overlap::{self, Look, Scratch};

/// 比べる間隔（秒）。
pub(crate) const EVERY_SECS: i64 = 15 * 60;
/// dot に知らせてから、利用者に知らせるまで（秒）。
pub(crate) const REPORT_SECS: i64 = 60 * 60;
/// 1回に比べる作業の数の上限（組の数は、この2乗に比例する）。
const MAX_WORKERS: usize = 24;
/// 知らせに並べるファイルの数。
const MAX_FILES: usize = 5;
/// 判断待ちに並べる組の数。
const MAX_LINES: usize = 10;
/// 判断待ちの ID の頭。
pub(crate) const OVERLAP_PREFIX: &str = "overlap:";

/// 見張りの覚え。見張りだけが取る。
#[derive(Debug, Default)]
pub(crate) struct OverlapWatch {
    /// 覚えのファイル（`overlap_watch.json`）。空なら保存しない。
    path: Option<PathBuf>,
    file: WatchFile,
    last: Option<Timestamp>,
    /// この PC の git が古くて比べられないことを、記録に1回だけ書いた。
    warned: bool,
}

/// 覚えのファイルの中身。サービスを起こし直しても、同じ組を dot に知らせ直さず、利用者が閉じた
/// 判断待ちを開き直さないため、dot の記憶のフォルダの `overlap_watch.json` に残す（Deck の保存の形は
/// 変えない）。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WatchFile {
    version: u32,
    /// 見つけた組（[`Clash::key`]）。
    #[serde(default)]
    told: BTreeMap<String, Told>,
    /// 企画ごとの、利用者の判断待ちに出した組。
    #[serde(default)]
    reported: BTreeMap<ProjectId, BTreeSet<String>>,
}

/// 見つけた組。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    /// 最初に見つけた時刻（dot に知らせたなら、その時刻）。
    at: Timestamp,
    tracks: [TrackId; 2],
    projects: BTreeSet<ProjectId>,
    /// dot に知らせたか。
    #[serde(default)]
    dot: bool,
    /// 判断待ちに並べる行（最後に見たもの）。
    #[serde(default)]
    line: String,
}

impl OverlapWatch {
    /// `dir`（dot の記憶を置くフォルダ）の `overlap_watch.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("overlap_watch.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                WatchFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => WatchFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                WatchFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
            ..Self::default()
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let file = WatchFile {
            version: 1,
            ..self.file.clone()
        };
        let result = serde_json::to_string_pretty(&file)
            .map_err(io::Error::other)
            .and_then(|text| {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, text)?;
                fs::rename(&temp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }

    /// 前の見張りから [`EVERY_SECS`] 秒たったか。たっていれば、今を見張った時刻にする。
    fn due(&mut self, now: Timestamp) -> bool {
        if self.last.is_some_and(|at| at.secs_until(now) < EVERY_SECS) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// 比べる作業（1つの worktree）。
#[derive(Debug, Clone)]
struct Worker {
    project: ProjectId,
    track: TrackId,
    title: String,
    session: SessionId,
    dir: PathBuf,
    bases: Vec<String>,
}

/// 組の片方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Side {
    pub project: ProjectId,
    pub track: TrackId,
    pub title: String,
    pub session: SessionId,
}

/// merge でぶつかりそうな2つの Track。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Clash {
    /// 組の名前（Track の ID を並べたもの）。
    pub key: String,
    pub sides: [Side; 2],
    pub files: BTreeSet<String>,
}

impl Clash {
    fn projects(&self) -> BTreeSet<ProjectId> {
        self.sides.iter().map(|side| side.project.clone()).collect()
    }

    fn files_text(&self) -> String {
        let shown: Vec<&str> = self
            .files
            .iter()
            .take(MAX_FILES)
            .map(String::as_str)
            .collect();
        let rest = self.files.len().saturating_sub(MAX_FILES);
        let mut text = shown.join("、");
        if rest > 0 {
            text.push_str(&format!(" ほか {rest} ファイル"));
        }
        text
    }

    fn dot_text(&self) -> String {
        let [a, b] = &self.sides;
        format!(
            "{WORKER_NOTICE}Track「{}」（{}、作業セッション ID {}）と Track「{}」（{}、作業セッション ID {}）の作業は同じところを変えていて、このままでは片方が merge されたあと、もう片方の PR がぶつかります（{}）。先に終える方を決め、もう一方の作業セッションには、先の PR が入ってから起点を取り込んで直すよう send_to_session で伝えてください。担当を分け直せるなら、それでもかまいません。どちらを先にするか決められなければ、ask_user で利用者に聞いてください。",
            a.title,
            a.track.0,
            a.session.0,
            b.title,
            b.track.0,
            b.session.0,
            self.files_text()
        )
    }

    fn line(&self) -> String {
        let [a, b] = &self.sides;
        format!("「{}」と「{}」：{}", a.title, b.title, self.files_text())
    }
}

/// 比べた結果。
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub clashes: Vec<Clash>,
    /// 今の状態を読めなかった（か、比べなかった）作業の Track。
    pub unread: BTreeSet<TrackId>,
    /// merge を試せなかった組。
    pub untried: BTreeSet<String>,
}

/// 見張り1回で決めたこと。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// dot に送る知らせ（企画、文）。
    pub dot_notices: Vec<(ProjectId, String)>,
    /// 判断待ちを（出し直して）出す企画と、並べる組（組の名前、行）。まだ知らせていない組が加わった企画。
    pub open: BTreeMap<ProjectId, Vec<(String, String)>>,
    /// 開いたままの判断待ちを、残る組だけに書き直す企画（並べた組のどれかが解けた）。
    pub refresh: BTreeMap<ProjectId, Vec<(String, String)>>,
    /// 判断待ちに出した組が残る企画。ほかの企画のぶつかりの判断待ちは失効させる。
    pub listed: BTreeSet<ProjectId>,
    /// dot のいない企画（判断待ちの文を変える）。
    pub no_dot: BTreeSet<ProjectId>,
}

impl OverlapWatch {
    /// 見つけたぶつかりから、知らせることを決める。
    pub(crate) fn plan(
        &mut self,
        found: &Found,
        now: Timestamp,
        has_dot: &dyn Fn(&ProjectId) -> bool,
    ) -> Plan {
        let mut plan = Plan::default();
        let mut due: BTreeMap<ProjectId, Vec<(String, String)>> = BTreeMap::new();
        for clash in &found.clashes {
            let projects = clash.projects();
            let told = self
                .file
                .told
                .entry(clash.key.clone())
                .or_insert_with(|| Told {
                    at: now,
                    tracks: [clash.sides[0].track.clone(), clash.sides[1].track.clone()],
                    projects: projects.clone(),
                    dot: false,
                    line: String::new(),
                });
            told.projects = projects.clone();
            told.line = clash.line();
            // 知らせる dot は1つ（組の先の Track の企画の。いなければもう一方の企画の）。
            if !told.dot
                && let Some(dot) = clash
                    .sides
                    .iter()
                    .map(|side| &side.project)
                    .find(|project| has_dot(project))
            {
                told.dot = true;
                told.at = now;
                plan.dot_notices.push((dot.clone(), clash.dot_text()));
            }
            let waited = told.dot && told.at.secs_until(now) >= REPORT_SECS;
            // dot のいない企画には、すぐに知らせる。
            for project in projects
                .iter()
                .filter(|project| waited || !has_dot(project))
            {
                due.entry(project.clone())
                    .or_default()
                    .push((clash.key.clone(), clash.line()));
            }
        }
        // 読めずに分からない組は忘れない。
        let clashing: HashSet<&str> = found.clashes.iter().map(|c| c.key.as_str()).collect();
        self.file.told.retain(|key, told| {
            clashing.contains(key.as_str())
                || found.untried.contains(key)
                || told.tracks.iter().any(|t| found.unread.contains(t))
        });
        let kept: HashSet<String> = self.file.told.keys().cloned().collect();
        let mut shrank = BTreeSet::new();
        for (project, keys) in &mut self.file.reported {
            let before = keys.len();
            keys.retain(|key| kept.contains(key));
            if keys.len() < before {
                shrank.insert(project.clone());
            }
        }
        self.file.reported.retain(|_, keys| !keys.is_empty());
        let line_of = |key: &String| {
            let line = self
                .file
                .told
                .get(key)
                .map(|told| told.line.clone())
                .unwrap_or_default();
            (
                key.clone(),
                if line.is_empty() { key.clone() } else { line },
            )
        };
        // まだ知らせていない組が加わった企画だけ、判断待ちを出し直す（前に並べて、まだ残る組も並べる）。
        for (project, mut lines) in due {
            let reported = self.file.reported.get(&project);
            if lines
                .iter()
                .all(|(key, _)| reported.is_some_and(|keys| keys.contains(key)))
            {
                continue;
            }
            for key in reported.into_iter().flatten() {
                if !lines.iter().any(|(listed, _)| listed == key) {
                    lines.push(line_of(key));
                }
            }
            plan.open.insert(project, lines);
        }
        // 並べた組のどれかが解けた企画は、残る組だけに書き直す。
        for project in shrank {
            if plan.open.contains_key(&project) {
                continue;
            }
            if let Some(keys) = self.file.reported.get(&project) {
                plan.refresh
                    .insert(project, keys.iter().map(&line_of).collect());
            }
        }
        plan.listed = self
            .file
            .reported
            .keys()
            .chain(plan.open.keys())
            .cloned()
            .collect();
        plan.no_dot = plan
            .open
            .keys()
            .chain(plan.refresh.keys())
            .filter(|project| !has_dot(project))
            .cloned()
            .collect();
        self.save();
        plan
    }

    /// 判断待ちに並べた組を覚える（開いている判断待ちに並ぶ組と同じにする。空なら忘れ、次の回に出し直す）。
    fn mark_reported(&mut self, project: &ProjectId, keys: impl IntoIterator<Item = String>) {
        let keys: BTreeSet<String> = keys.into_iter().collect();
        if keys.is_empty() {
            self.file.reported.remove(project);
        } else {
            self.file.reported.insert(project.clone(), keys);
        }
        self.save();
    }
}

/// 比べる作業の Track の列。
fn watched(track: &Track) -> bool {
    track.archived_at.is_none() && matches!(track.column, Column::InProgress | Column::Preview)
}

/// 組の名前。
fn clash_key(a: &TrackId, b: &TrackId) -> String {
    let (a, b) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    format!("{}|{}", a.0, b.0)
}

/// 2つの今の状態を merge してみて、ぶつかるファイルを返す（試せなければ `None`）。
type TryMerge<'a> = dyn Fn(&Look, &Look) -> Option<BTreeSet<String>> + 'a;

/// 作業どうしを比べて、ぶつかる組を見つける。`look` と `merge` は `worktree_overlap` の `look` と
/// `conflicts`（試験では差し替える）。
fn find_clashes(
    workers: &[Worker],
    look: &dyn Fn(&Worker) -> Option<Look>,
    merge: &TryMerge<'_>,
) -> Found {
    let mut found = Found::default();
    let mut looks: Vec<(&Worker, Look)> = Vec::new();
    for worker in workers {
        match look(worker) {
            Some(seen) => looks.push((worker, seen)),
            None => {
                found.unread.insert(worker.track.clone());
            }
        }
    }
    let mut clashes: BTreeMap<String, Clash> = BTreeMap::new();
    for (i, (a, a_look)) in looks.iter().enumerate() {
        for (b, b_look) in &looks[i + 1..] {
            if a.track == b.track || a.dir == b.dir || a_look.common_dir != b_look.common_dir {
                continue;
            }
            let both: BTreeSet<&String> = a_look.changed.intersection(&b_look.changed).collect();
            if both.is_empty() {
                continue;
            }
            let key = clash_key(&a.track, &b.track);
            let Some(conflicting) = merge(a_look, b_look) else {
                found.untried.insert(key);
                continue;
            };
            let files: BTreeSet<String> = conflicting
                .into_iter()
                .filter(|file| both.contains(file))
                .collect();
            if files.is_empty() {
                continue;
            }
            let entry = clashes.entry(key.clone()).or_insert_with(|| {
                let side = |w: &Worker| Side {
                    project: w.project.clone(),
                    track: w.track.clone(),
                    title: w.title.clone(),
                    session: w.session.clone(),
                };
                let mut sides = [side(a), side(b)];
                sides.sort_by(|x, y| x.track.0.cmp(&y.track.0));
                Clash {
                    key,
                    sides,
                    files: BTreeSet::new(),
                }
            });
            entry.files.extend(files);
        }
    }
    found.clashes = clashes.into_values().collect();
    found
}

/// 判断待ちの ID から企画を読む（`overlap:<企画>:<時刻>`）。
fn parse_id(id: &AttentionId) -> Option<ProjectId> {
    let rest = id.0.strip_prefix(OVERLAP_PREFIX)?;
    let (project, _) = rest.rsplit_once(':')?;
    Some(ProjectId(project.to_owned()))
}

fn id_head(project: &ProjectId) -> String {
    format!("{OVERLAP_PREFIX}{}:", project.0)
}

/// 判断待ちの文。`dot` は、その企画に dot がいるか（いれば、dot に伝えればよいと添える）。
fn ask_text(lines: &[(String, String)], dot: bool) -> String {
    let mut first = "並列の作業が、merge でぶつかりそうです。先に終える方を決め、もう一方の作業は、先の PR が入ってから追いつかせてください。".to_owned();
    if dot {
        first.push_str("bot に伝えれば、bot が作業に伝えます。");
    }
    let mut out = vec![first];
    for (_, line) in lines.iter().take(MAX_LINES) {
        out.push(format!("- {line}"));
    }
    if lines.len() > MAX_LINES {
        out.push(format!("- ほか {} 組", lines.len() - MAX_LINES));
    }
    out.join("\n")
}

impl Service {
    /// 並列の作業のぶつかりを見張る。定期の処理から呼び、[`EVERY_SECS`] 秒より詰めない。
    pub fn watch_overlaps(&self) -> Result<(), StoreError> {
        if self.draining() || self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        let now = self.clock.now();
        if !lock(&self.overlap_watch).due(now) {
            return Ok(());
        }
        if !worktree_overlap::supported() {
            let mut watch = lock(&self.overlap_watch);
            if !watch.warned {
                watch.warned = true;
                eprintln!(
                    "deck-service: この PC の git は 2.40 より古いので、並列の作業のぶつかりを見張らない"
                );
            }
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let (workers, skipped) = self.overlap_workers(&state);
        let mut found = if workers.len() < 2 {
            Found::default()
        } else {
            match Scratch::new() {
                Ok(scratch) => {
                    let look = |worker: &Worker| match worktree_overlap::look(
                        &worker.dir,
                        &worker.bases,
                        &scratch,
                    ) {
                        Ok(seen) => Some(seen),
                        Err(error) => {
                            eprintln!(
                                "deck-service: ぶつかりの見張り: {} の今の状態を読めない: {error}",
                                worker.dir.display()
                            );
                            None
                        }
                    };
                    let merge = |a: &Look, b: &Look| {
                        worktree_overlap::conflicts(&scratch, &a.common_dir, &a.commit, &b.commit)
                            .map_err(|error| {
                                eprintln!(
                                    "deck-service: ぶつかりの見張り: merge を試せない: {error}"
                                );
                            })
                            .ok()
                    };
                    find_clashes(&workers, &look, &merge)
                }
                Err(error) => {
                    eprintln!("deck-service: ぶつかりの見張り: {error}");
                    Found {
                        unread: workers.iter().map(|w| w.track.clone()).collect(),
                        ..Found::default()
                    }
                }
            }
        };
        found.unread.extend(skipped);
        let dots: HashSet<_> = lock(&self.dots).keys().cloned().collect();
        let has_dot = |project: &ProjectId| dots.contains(&coordinator_id(project));
        let plan = lock(&self.overlap_watch).plan(&found, now, &has_dot);
        if !plan.dot_notices.is_empty() {
            let mut runtime = lock(&self.runtime);
            for (project, text) in &plan.dot_notices {
                eprintln!("deck-service: ぶつかりの見張り: {project} の dot にぶつかりを知らせる");
                self.queue_dot_result(runtime.as_mut(), &coordinator_id(project), text.clone());
            }
        }
        self.report_overlaps(&state, &plan, now);
        Ok(())
    }

    /// 比べる作業と、比べなかった作業の Track（チェックポイントを戻している、数の上限を超えた）。
    /// 変更を読む場所が設定されていなければ、ない。
    fn overlap_workers(&self, state: &StoredState) -> (Vec<Worker>, BTreeSet<TrackId>) {
        let mut skipped = BTreeSet::new();
        let Some(places) = self.diff_places.get() else {
            return (Vec::new(), skipped);
        };
        let mut workers = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let sessions: HashMap<&SessionId, &AgentSession> =
            state.sessions.iter().map(|s| (&s.id, s)).collect();
        for track in state.tracks.iter().filter(|t| watched(t)) {
            if self.cloud_thread(&track.id).is_some() {
                continue;
            }
            for id in tracks::track_session_ids(track, &state.bindings) {
                let Some(session) = sessions.get(id) else {
                    continue;
                };
                let working = session.role == Some(SessionRole::Work)
                    && matches!(session.ownership, Ownership::Owned(_))
                    && !is_ended(session.state);
                if !working {
                    continue;
                }
                if self.ensure_not_restoring(id).is_err() {
                    skipped.insert(track.id.clone());
                    continue;
                }
                let Ok((dir, _)) = self.work_dir(id, "ぶつかりを確かめられる") else {
                    // 読めない作業は、ぶつかりがなくなったとは見なさない。
                    skipped.insert(track.id.clone());
                    continue;
                };
                if !seen.insert(dir.clone()) {
                    continue;
                }
                workers.push(Worker {
                    project: track.project.clone(),
                    track: track.id.clone(),
                    title: track.title.clone(),
                    session: id.clone(),
                    dir,
                    bases: self.diff_bases_for(&session_repos(state, id), places),
                });
            }
        }
        if workers.len() > MAX_WORKERS {
            eprintln!(
                "deck-service: ぶつかりの見張り: 作業が {} あるので、先の {MAX_WORKERS} だけを比べる",
                workers.len()
            );
            skipped.extend(workers.drain(MAX_WORKERS..).map(|w| w.track));
        }
        (workers, skipped)
    }

    /// 長く続くぶつかりを企画ごとの判断待ちで知らせ、組が解けた判断待ちを書き直し、ぶつかりの
    /// なくなった企画の判断待ちを失効させる。
    fn report_overlaps(&self, state: &StoredState, plan: &Plan, now: Timestamp) {
        let mut open_now: BTreeMap<ProjectId, AttentionId> = BTreeMap::new();
        for open in state
            .open_attention
            .iter()
            .filter(|a| a.id.0.starts_with(OVERLAP_PREFIX))
        {
            let project = parse_id(&open.id);
            let keep = project.as_ref().is_some_and(|project| {
                plan.listed.contains(project) && !plan.open.contains_key(project)
            });
            if let Some(project) = project
                && (plan.open.contains_key(&project) || plan.refresh.contains_key(&project))
            {
                open_now.insert(project, open.id.clone());
            }
            if !keep {
                self.close_stall(&open.id, now);
            }
        }
        for (project, lines) in &plan.open {
            self.open_overlap(project, lines, open_now.get(project), plan, now);
        }
        // 利用者が閉じた判断待ちは、組が減っても出し直さない。
        for (project, lines) in &plan.refresh {
            let Some(old) = open_now.get(project) else {
                continue;
            };
            self.close_stall(old, now);
            self.open_overlap(project, lines, Some(old), plan, now);
        }
    }

    /// 企画のぶつかりの判断待ちを出す。`replaces` は失効させた前のもの。
    fn open_overlap(
        &self,
        project: &ProjectId,
        lines: &[(String, String)],
        replaces: Option<&AttentionId>,
        plan: &Plan,
        now: Timestamp,
    ) {
        let item = AttentionItem {
            id: AttentionId(format!("{}{:x}", id_head(project), now.unix_secs())),
            kind: AttentionKind::Blocked,
            status: AttentionStatus::Open,
            ask: ask_text(lines, !plan.no_dot.contains(project)),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: now,
            resolved_at: None,
            // 知らせるだけなので期限なしで待ち、ぶつかりがなくなれば Deck が失効させる。
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: replaces.cloned(),
            resolution: None,
            risk: None,
            by_policy: None,
            display: None,
        };
        let opened = {
            let mut inner = lock(&self.inner);
            self.record(&mut inner, now, DeckEvent::AttentionOpened(item))
        };
        match opened {
            Ok(()) => {
                eprintln!(
                    "deck-service: ぶつかりの見張り: {project} のぶつかりを {} 組知らせた",
                    lines.len()
                );
                lock(&self.overlap_watch)
                    .mark_reported(project, lines.iter().map(|(key, _)| key.clone()));
            }
            Err(error) => {
                eprintln!(
                    "deck-service: ぶつかりの判断待ちを開けない（次の回に開き直す）: {error}"
                );
                lock(&self.overlap_watch).mark_reported(project, []);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_796_117_400;

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(T + offset).unwrap()
    }

    fn p(name: &str) -> ProjectId {
        ProjectId(name.into())
    }

    fn worker(track: &str, dir: &str) -> Worker {
        Worker {
            project: p("p"),
            track: TrackId(track.into()),
            title: format!("題 {track}"),
            session: SessionId(format!("s-{track}")),
            dir: PathBuf::from(dir),
            bases: Vec::new(),
        }
    }

    fn looked(common: &str, commit: &str, files: &[&str]) -> Look {
        Look {
            common_dir: PathBuf::from(common),
            commit: commit.into(),
            changed: files.iter().map(|f| f.to_string()).collect(),
        }
    }

    fn side(project: &str, track: &str) -> Side {
        Side {
            project: p(project),
            track: TrackId(track.into()),
            title: track.into(),
            session: SessionId(format!("s-{track}")),
        }
    }

    fn clash(a: &str, b: &str, project: &str) -> Clash {
        Clash {
            key: clash_key(&TrackId(a.into()), &TrackId(b.into())),
            sides: [side(project, a), side(project, b)],
            files: BTreeSet::from(["x.rs".to_string()]),
        }
    }

    fn found(clashes: Vec<Clash>) -> Found {
        Found {
            clashes,
            ..Found::default()
        }
    }

    #[test]
    fn only_files_both_changed_and_git_cannot_merge_make_a_clash() {
        let workers = vec![
            worker("a", "/w/a"),
            worker("b", "/w/b"),
            worker("c", "/w/c"),
            worker("d", "/w/d"),
            // 同じ Track の2つ目の worktree とは比べない。
            worker("a", "/w/a2"),
            // 読めない作業。
            worker("e", "/w/e"),
        ];
        let look = |w: &Worker| {
            Some(match w.dir.to_str().unwrap() {
                "/w/a" => looked("/r", "1", &["x.rs", "y.rs", "base.rs"]),
                "/w/a2" => looked("/r", "5", &["x.rs"]),
                "/w/b" => looked("/r", "2", &["x.rs", "y.rs"]),
                // 別のリポジトリとは比べない。
                "/w/c" => looked("/other", "3", &["x.rs"]),
                "/w/e" => return None,
                // 重なるファイルがなければ merge を試さない。
                _ => looked("/r", "4", &["z.rs"]),
            })
        };
        let tried = std::cell::RefCell::new(Vec::new());
        let merge = |a: &Look, b: &Look| {
            tried
                .borrow_mut()
                .push(format!("{}-{}", a.commit, b.commit));
            // base.rs は片方しか変えていない（起点を取り込んだことで入ったぶつかり）。y.rs は git が合わせる。
            Some(BTreeSet::from(["x.rs".to_string(), "base.rs".to_string()]))
        };
        let found = find_clashes(&workers, &look, &merge);
        // a と b、a2 と b は同じ組（a|b）にまとめる。
        assert_eq!(found.clashes.len(), 1, "{found:?}");
        let clash = &found.clashes[0];
        assert_eq!(clash.key, "a|b");
        assert_eq!(clash.files, BTreeSet::from(["x.rs".to_string()]));
        assert_eq!(*tried.borrow(), vec!["1-2", "2-5"]);
        assert_eq!(found.unread, BTreeSet::from([TrackId("e".into())]));
        let text = clash.dot_text();
        assert!(
            text.contains("Track「題 a」（a、作業セッション ID s-a）"),
            "{text}"
        );
        assert!(text.contains("send_to_session"), "{text}");

        // merge を試せなかった組は、分からない組として返す。
        let found = find_clashes(&workers[..2], &look, &|_: &Look, _: &Look| None);
        assert!(found.clashes.is_empty());
        assert_eq!(found.untried, BTreeSet::from(["a|b".to_string()]));
    }

    #[test]
    fn a_clash_is_told_to_the_dot_once_and_reported_after_an_hour_without_reopening() {
        let mut watch = OverlapWatch::default();
        let one = found(vec![clash("a", "b", "p")]);
        let has_dot = |_: &ProjectId| true;

        let plan = watch.plan(&one, at(0), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
        assert!(plan.dot_notices[0].1.contains("x.rs"));
        assert!(plan.open.is_empty() && plan.listed.is_empty());

        let plan = watch.plan(&one, at(REPORT_SECS - 1), &has_dot);
        assert!(plan.dot_notices.is_empty() && plan.open.is_empty());

        let plan = watch.plan(&one, at(REPORT_SECS), &has_dot);
        assert!(plan.dot_notices.is_empty());
        assert_eq!(plan.open[&p("p")][0].1, "「a」と「b」：x.rs");
        assert!(plan.listed.contains(&p("p")) && plan.no_dot.is_empty());
        watch.mark_reported(&p("p"), ["a|b".to_string()]);

        // 利用者が閉じても、同じ組では開き直さない。新しい組が加われば、前の組も並べて出し直す。
        let plan = watch.plan(&one, at(REPORT_SECS + 900), &has_dot);
        assert!(plan.open.is_empty() && plan.refresh.is_empty());
        assert!(plan.listed.contains(&p("p")));
        let two = found(vec![clash("a", "b", "p"), clash("c", "d", "p")]);
        let plan = watch.plan(&two, at(REPORT_SECS + 1800), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
        assert!(plan.open.is_empty());
        let plan = watch.plan(&two, at(2 * REPORT_SECS + 1800), &has_dot);
        assert_eq!(plan.open[&p("p")].len(), 2);
        watch.mark_reported(&p("p"), ["a|b".to_string(), "c|d".to_string()]);

        // 片方が解ければ、残る組だけに書き直す。全部が解ければ、並べるものはない。
        let plan = watch.plan(
            &found(vec![clash("c", "d", "p")]),
            at(2 * REPORT_SECS + 2700),
            &has_dot,
        );
        assert!(plan.open.is_empty());
        assert_eq!(
            plan.refresh[&p("p")],
            vec![("c|d".to_string(), "「c」と「d」：x.rs".to_string())]
        );
        watch.mark_reported(&p("p"), ["c|d".to_string()]);
        let plan = watch.plan(&Found::default(), at(2 * REPORT_SECS + 3600), &has_dot);
        assert!(plan.listed.is_empty() && plan.refresh.is_empty());
    }

    #[test]
    fn a_pair_that_could_not_be_read_is_not_forgotten() {
        for has_dot in [true, false] {
            let mut watch = OverlapWatch::default();
            let dot = move |_: &ProjectId| has_dot;
            let plan = watch.plan(&found(vec![clash("a", "b", "p")]), at(0), &dot);
            if !has_dot {
                assert_eq!(plan.open.len(), 1);
                assert!(plan.no_dot.contains(&p("p")));
            }
            watch.mark_reported(&p("p"), ["a|b".to_string()]);

            // b が読めなかった回は、ぶつかりが残っているものとして扱う。
            let unread = Found {
                unread: BTreeSet::from([TrackId("b".into())]),
                ..Found::default()
            };
            let plan = watch.plan(&unread, at(900), &dot);
            assert!(plan.listed.contains(&p("p")) && plan.refresh.is_empty());
            let untried = Found {
                untried: BTreeSet::from(["a|b".to_string()]),
                ..Found::default()
            };
            let plan = watch.plan(&untried, at(1800), &dot);
            assert!(plan.listed.contains(&p("p")) && plan.refresh.is_empty());
            // 知らせ直さず、開き直さない。
            let plan = watch.plan(&found(vec![clash("a", "b", "p")]), at(REPORT_SECS), &dot);
            assert!(plan.dot_notices.is_empty() && plan.open.is_empty());

            // 両方を読めて、ぶつからなければ忘れる。また起きれば知らせ直す。
            let plan = watch.plan(&Found::default(), at(REPORT_SECS + 900), &dot);
            assert!(plan.listed.is_empty());
            let plan = watch.plan(
                &found(vec![clash("a", "b", "p")]),
                at(REPORT_SECS + 1800),
                &dot,
            );
            assert_eq!(plan.dot_notices.len() + plan.open.len(), 1);
        }
    }

    #[test]
    fn the_memory_is_kept_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let has_dot = |_: &ProjectId| true;
        let one = found(vec![clash("a", "b", "p")]);
        let mut watch = OverlapWatch::open(dir.path());
        assert_eq!(watch.plan(&one, at(0), &has_dot).dot_notices.len(), 1);
        watch.mark_reported(&p("p"), ["a|b".to_string()]);

        let mut again = OverlapWatch::open(dir.path());
        let plan = again.plan(&one, at(REPORT_SECS), &has_dot);
        assert!(plan.dot_notices.is_empty() && plan.open.is_empty());
        assert!(plan.listed.contains(&p("p")));
    }

    #[test]
    fn one_dot_is_told_and_a_project_without_a_dot_is_reported_at_once() {
        let mut watch = OverlapWatch::default();
        let mut mixed = clash("a", "b", "p");
        mixed.sides[1].project = p("q");
        let has_dot = |project: &ProjectId| project.0 == "p";
        let plan = watch.plan(&found(vec![mixed.clone()]), at(0), &has_dot);
        assert_eq!(plan.dot_notices.len(), 1);
        assert_eq!(plan.dot_notices[0].0, p("p"));
        assert_eq!(plan.open.keys().collect::<Vec<_>>(), vec![&p("q")]);
        assert!(plan.no_dot.contains(&p("q")));
        assert!(!ask_text(&plan.open[&p("q")], false).contains("bot"));

        // 両方の企画に dot がいても、知らせるのは1つだけ。
        let mut watch = OverlapWatch::default();
        let plan = watch.plan(&found(vec![mixed]), at(0), &|_: &ProjectId| true);
        assert_eq!(plan.dot_notices.len(), 1);
    }

    #[test]
    fn many_files_and_pairs_are_cut_short() {
        let mut big = clash("a", "b", "p");
        big.files = (0..8).map(|n| format!("f{n}.rs")).collect();
        assert_eq!(
            big.files_text(),
            "f0.rs、f1.rs、f2.rs、f3.rs、f4.rs ほか 3 ファイル"
        );
        let lines: Vec<(String, String)> = (0..12)
            .map(|n| (format!("k{n}"), format!("組 {n}")))
            .collect();
        let ask = ask_text(&lines, true);
        assert!(ask.ends_with("- ほか 2 組"));
    }

    #[test]
    fn an_attention_id_names_its_project() {
        let id = AttentionId(format!("{}{:x}", id_head(&p("deck")), 99));
        assert_eq!(parse_id(&id), Some(p("deck")));
        assert_eq!(parse_id(&AttentionId("stall:todo:deck:1".into())), None);
    }

    #[test]
    fn only_wip_and_preview_tracks_are_watched() {
        let mut track = Track {
            id: TrackId("t".into()),
            project: p("p"),
            title: "t".into(),
            column: Column::Todo,
            priority: None,
            tags: vec![],
            links: vec![],
            created_at: at(0),
            updated_at: at(0),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        assert!(!watched(&track));
        track.column = Column::InProgress;
        assert!(watched(&track));
        track.column = Column::Preview;
        assert!(watched(&track));
        track.archived_at = Some(at(0));
        assert!(!watched(&track));
    }
}
