//! 区画の外を触り始めた Track を見つける（#248 の続き）。
//!
//! 区画のロック（`lane_lock.rs`）は、作業を始めるときに確定した区画（[`Track::lanes`]）だけで行う。
//! 作業の途中で区画の外のファイルを変え始めても、ロックは知らないので、同じファイルをほかの Track が
//! 同時に変えられる。ぶつかりの見張り（`overlap_watch.rs`）は2つの作業が実際にぶつかってから気づくが、
//! ここではその前に、区画の申告と実際の変更のずれを見つける。
//!
//! - 見る作業：作業中の列の、しまっていない、クラウドで動かさない、区画を確定した Track に紐づいた、
//!   Deck が持つ作業用のセッションで終わっていないもの（この PC の worktree だけ）。[`EVERY_SECS`] 秒おき。
//! - 変えたファイル：起点との分かれ目から今の状態まで（まだコミットしていない変更を含む。
//!   `worktree_overlap::look`、変更の画面と同じ起点）。
//! - 区画：その worktree の `docs/lanes.md` を読んで直す（`lane_drift/table.rs`。作業の中で表を
//!   直していれば、直した表で見る）。表のない worktree は見ない。区画を持たなくてよい変更のファイル
//!   （宣言の行を足すファイルと、表そのもの）は数えない。
//! - 知らせ方：Track の区画にない区画のファイルと、表にないファイルがあれば、企画の dot に1回知らせる
//!   （区画を足すか、Track を分けるか）。同じ Track では、まだ知らせていない区画やファイルが増えたとき
//!   だけ知らせ直す。ロックは自動で広げない（決めるのは dot と利用者）。dot のいない企画には知らせず、
//!   覚えもしない（dot ができたら知らせる）。
//! - 覚え（Track ごとの知らせた区画とファイル）は dot の記憶のフォルダの `lane_drift.json` に残し、
//!   サービスを起こし直しても知らせ直さない。見なくなった Track（作業中でなくなった、しまった）は忘れる。
//!   読めなかった作業の覚えは残す。

mod table;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::*;
use deck_store::{StoreError, StoredState};
use serde::{Deserialize, Serialize};

use super::diff::session_repos;
use super::dot_workers::WORKER_NOTICE;
use super::quoted::quoted;
use super::{Service, is_ended, lock, tracks};
use crate::coordinator::coordinator_id;
use crate::worktree_overlap::{self, Scratch};
pub(crate) use table::{Lane, LaneTable, exempt};

/// 見る間隔（秒）。
pub(crate) const EVERY_SECS: i64 = 15 * 60;
/// 1回に見る作業の数の上限。
const MAX_WORKERS: usize = 24;
/// 知らせに並べるファイルの数（区画ごと）。
const MAX_FILES: usize = 3;
/// 表の道のり。
const TABLE: &str = "docs/lanes.md";

/// 見張りの覚え。
#[derive(Debug, Default)]
pub(crate) struct LaneDrift {
    /// 覚えのファイル（`lane_drift.json`）。空なら保存しない。
    path: Option<PathBuf>,
    file: DriftFile,
    last: Option<Timestamp>,
}

/// 覚えのファイルの中身。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DriftFile {
    version: u32,
    /// Track ごとの、dot に知らせた区画（`lane:<名前>`）と表にないファイル（`file:<道のり>`）。
    #[serde(default)]
    told: BTreeMap<TrackId, BTreeSet<String>>,
}

/// 1つの作業で見つけたずれ。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Drift {
    /// Track の区画にない区画と、そのファイル。
    pub outside: BTreeMap<String, BTreeSet<String>>,
    /// 区画の表にないファイル。
    pub unlisted: BTreeSet<String>,
}

impl Drift {
    fn is_empty(&self) -> bool {
        self.outside.is_empty() && self.unlisted.is_empty()
    }

    /// 覚えに残す名前。
    fn keys(&self) -> BTreeSet<String> {
        self.outside
            .keys()
            .map(|lane| format!("lane:{lane}"))
            .chain(self.unlisted.iter().map(|file| format!("file:{file}")))
            .collect()
    }
}

/// 変えたファイルを区画に直し、Track の区画 `lanes` の外のものを集める。
pub(crate) fn drift(table: &LaneTable, lanes: &[String], changed: &BTreeSet<String>) -> Drift {
    let mut found = Drift::default();
    for file in changed.iter().filter(|f| !exempt(f)) {
        match table.lane_of(file) {
            Lane::Named(lane) if lanes.contains(&lane) => {}
            Lane::Named(lane) => {
                found.outside.entry(lane).or_default().insert(file.clone());
            }
            Lane::Unlisted => {
                found.unlisted.insert(file.clone());
            }
        }
    }
    found
}

fn files_text(files: &BTreeSet<String>) -> String {
    let mut text = files
        .iter()
        .take(MAX_FILES)
        .cloned()
        .collect::<Vec<_>>()
        .join("、");
    if files.len() > MAX_FILES {
        text.push_str(&format!(" ほか {} ファイル", files.len() - MAX_FILES));
    }
    text
}

/// dot への知らせの文。
pub(crate) fn dot_text(track: &Track, session: &SessionId, found: &Drift) -> String {
    let mut lines = Vec::new();
    for (lane, files) in &found.outside {
        lines.push(format!("- 区画 {lane}：{}", files_text(files)));
    }
    if !found.unlisted.is_empty() {
        lines.push(format!(
            "- 区画の表（{TABLE}）にないファイル：{}",
            files_text(&found.unlisted)
        ));
    }
    let mut text = format!(
        "{WORKER_NOTICE}Track「{}」（{}、作業セッション ID {}）は区画 {} で作業していますが、区画の外のファイルを変えています。\n{}\n\
         区画のロックは自動では広げないので、このままではほかの Track が同じファイルを同時に変えられます。次のどれかを決めてください：\
         区画を足す（作業の区切りで start_track_session の lanes に足して続ける。その区画を持つ Track が作業中なら、空くまで待ちになる）、\
         区画の外の変更を別の Track に分ける（create_track で区画を書く）、要らない変更なら send_to_session で作業セッションに戻すよう伝える。\
         決められなければ ask_user で利用者に聞いてください。",
        quoted(&track.title),
        track.id.0,
        session.0,
        track.lanes.join("・"),
        lines.join("\n")
    );
    if !found.unlisted.is_empty() {
        text.push_str(&format!(
            "表にないファイルは、作業セッションに {TABLE} の表に足すよう伝えてください（CI でも落ちます）。"
        ));
    }
    text
}

impl LaneDrift {
    /// `dir`（dot の記憶を置くフォルダ）の `lane_drift.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("lane_drift.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                DriftFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => DriftFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                DriftFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
            last: None,
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let file = DriftFile {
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

    /// 見つけたずれのうち、知らせるもの（まだ知らせていない区画やファイルがあるもの）。
    /// `seen` は読めた Track と見つけたずれ、`kept` は読めなかった Track。見なくなった Track は忘れる。
    fn plan(&mut self, seen: &BTreeMap<TrackId, Drift>, kept: &BTreeSet<TrackId>) -> Vec<TrackId> {
        let before = self.file.told.clone();
        self.file
            .told
            .retain(|track, _| seen.contains_key(track) || kept.contains(track));
        let mut tell = Vec::new();
        for (track, found) in seen {
            let keys = found.keys();
            let told = self.file.told.get(track);
            if keys.iter().any(|k| told.is_none_or(|t| !t.contains(k))) {
                tell.push(track.clone());
            }
        }
        if self.file.told != before {
            self.save();
        }
        tell
    }

    /// 知らせた。
    fn told(&mut self, track: &TrackId, found: &Drift) {
        self.file
            .told
            .entry(track.clone())
            .or_default()
            .extend(found.keys());
        self.save();
    }
}

/// 見る作業（1つの worktree）。
#[derive(Debug, Clone)]
struct Worker {
    track: Track,
    session: SessionId,
    dir: PathBuf,
    bases: Vec<String>,
}

/// 見る Track。
fn watched(track: &Track) -> bool {
    track.archived_at.is_none() && track.column == Column::InProgress && !track.lanes.is_empty()
}

impl Service {
    /// 区画の外を触り始めた Track を見つけて dot に知らせる。定期の処理から呼び、[`EVERY_SECS`] 秒より
    /// 詰めない。
    pub fn watch_lane_drift(&self) -> Result<(), StoreError> {
        // bot 一時停止（#773）：停止中は、統括 bot の新規の起動・指示・判断・書き込みを始めない。
        if !self.bot_running() {
            return Ok(());
        }
        if self.draining() || self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        let now = self.clock.now();
        if !lock(&self.lane_drift).due(now) {
            return Ok(());
        }
        if !worktree_overlap::supported() {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let (workers, mut kept) = self.drift_workers(&state);
        let mut seen: BTreeMap<TrackId, Drift> = BTreeMap::new();
        let mut sessions: HashMap<TrackId, (Track, SessionId)> = HashMap::new();
        if !workers.is_empty() {
            match Scratch::new() {
                Ok(scratch) => {
                    for worker in workers {
                        let id = worker.track.id.clone();
                        let table = match fs::read_to_string(worker.dir.join(TABLE)) {
                            Ok(text) => LaneTable::parse(&text),
                            // 表のないリポジトリは見ない（覚えも残さない）。
                            Err(_) => continue,
                        };
                        if table.is_empty() {
                            continue;
                        }
                        match worktree_overlap::look(&worker.dir, &worker.bases, &scratch) {
                            Ok(look) => {
                                let found = drift(&table, &worker.track.lanes, &look.changed);
                                let entry = seen.entry(id.clone()).or_default();
                                for (lane, files) in found.outside {
                                    entry.outside.entry(lane).or_default().extend(files);
                                }
                                entry.unlisted.extend(found.unlisted);
                                sessions.insert(id, (worker.track, worker.session));
                            }
                            Err(error) => {
                                eprintln!(
                                    "deck-service: 区画の見張り: {} の今の状態を読めない: {error}",
                                    worker.dir.display()
                                );
                                kept.insert(id);
                            }
                        }
                    }
                }
                Err(error) => {
                    eprintln!("deck-service: 区画の見張り: {error}");
                    kept.extend(workers.into_iter().map(|w| w.track.id));
                }
            }
        }
        // ずれのない Track は、覚えを消す（区画を足したあと、また外に出たら知らせ直す）。
        seen.retain(|_, found| !found.is_empty());
        let kept: BTreeSet<TrackId> = kept.into_iter().filter(|t| !seen.contains_key(t)).collect();
        let tell = lock(&self.lane_drift).plan(&seen, &kept);
        if tell.is_empty() {
            return Ok(());
        }
        let dots: HashSet<_> = lock(&self.dots).keys().cloned().collect();
        let mut runtime = lock(&self.runtime);
        for id in tell {
            let (Some(found), Some((track, session))) = (seen.get(&id), sessions.get(&id)) else {
                continue;
            };
            let dot = coordinator_id(&track.project);
            if !dots.contains(&dot) {
                continue;
            }
            eprintln!(
                "deck-service: 区画の見張り: Track {} が区画の外を変えているので {} の dot に知らせる",
                track.id.0, track.project.0
            );
            let repos = super::bot_send::track_repos(track);
            self.queue_dot_result(
                runtime.as_mut(),
                &dot,
                repos,
                dot_text(track, session, found),
            );
            lock(&self.lane_drift).told(&id, found);
        }
        Ok(())
    }

    /// 見る作業と、読めなかった作業の Track。変更を読む場所が設定されていなければ、ない。
    fn drift_workers(&self, state: &StoredState) -> (Vec<Worker>, BTreeSet<TrackId>) {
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
                let Ok((dir, _)) = self.work_dir(id, "区画の外の変更を確かめられる")
                else {
                    skipped.insert(track.id.clone());
                    continue;
                };
                if !seen.insert(dir.clone()) {
                    continue;
                }
                workers.push(Worker {
                    track: track.clone(),
                    session: id.clone(),
                    dir,
                    bases: self.diff_bases_for(&session_repos(state, id), places),
                });
            }
        }
        if workers.len() > MAX_WORKERS {
            skipped.extend(workers.drain(MAX_WORKERS..).map(|w| w.track.id));
        }
        (workers, skipped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::quoted::TRICKY;

    fn table() -> LaneTable {
        LaneTable::parse(
            "| 区画 | 範囲 |\n|---|---|\n| `api` | `crates/deck-api/**` |\n| `docs` | `docs/**` |\n\n\
             | 区画 | 責任 | 範囲（`crates/deck-service/` から） |\n|---|---|---|\n\
             | `tracks` | t | `src/service/tracks.rs` |\n| `attention` | a | `src/service/attention.rs` |\n",
        )
    }

    fn files(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|f| f.to_string()).collect()
    }

    fn track(lanes: &[&str]) -> Track {
        let mut track: Track = serde_json::from_value(serde_json::json!({
            "id": "t1", "project": "p", "title": "題", "column": "in_progress",
            "created_at": "2026-12-14T00:00:00Z", "updated_at": "2026-12-14T00:00:00Z",
        }))
        .unwrap();
        track.lanes = lanes.iter().map(|l| l.to_string()).collect();
        track
    }

    #[test]
    fn files_outside_the_lanes_and_unlisted_files_are_found() {
        let changed = files(&[
            "crates/deck-service/src/service/tracks.rs",
            "crates/deck-service/tests/api/tracks.rs",
            "crates/deck-service/src/service/attention.rs",
            "crates/deck-api/src/track.rs",
            "deploy/run.sh",
            "docs/lanes.md",
            "crates/deck-service/src/service.rs",
        ]);
        let found = drift(&table(), &["tracks".into()], &changed);
        assert_eq!(
            found.outside.keys().cloned().collect::<Vec<_>>(),
            ["api", "attention"]
        );
        assert_eq!(found.unlisted, files(&["deploy/run.sh"]));
        assert_eq!(
            found.keys(),
            files(&["lane:api", "lane:attention", "file:deploy/run.sh"])
        );
        // 区画の中だけなら、ずれはない。
        let inside = drift(
            &table(),
            &["tracks".into()],
            &files(&["crates/deck-service/src/service/tracks.rs", "docs/lanes.md"]),
        );
        assert!(inside.is_empty());
    }

    #[test]
    fn the_dot_is_told_once_and_again_only_for_something_new() {
        let mut memory = LaneDrift::default();
        let t = TrackId("t1".into());
        let one = drift(
            &table(),
            &["tracks".into()],
            &files(&["crates/deck-api/src/track.rs"]),
        );
        let seen = BTreeMap::from([(t.clone(), one.clone())]);
        assert_eq!(
            memory.plan(&seen, &BTreeSet::new()),
            std::slice::from_ref(&t)
        );
        memory.told(&t, &one);
        assert!(memory.plan(&seen, &BTreeSet::new()).is_empty());
        // 同じ区画のファイルが増えただけなら知らせ直さない。新しい区画が増えたら知らせる。
        let more = drift(
            &table(),
            &["tracks".into()],
            &files(&["crates/deck-api/src/x.rs", "crates/deck-api/src/track.rs"]),
        );
        assert!(
            memory
                .plan(&BTreeMap::from([(t.clone(), more)]), &BTreeSet::new())
                .is_empty()
        );
        let wider = drift(
            &table(),
            &["tracks".into()],
            &files(&["crates/deck-api/src/x.rs", "docs/a.md"]),
        );
        assert_eq!(
            memory.plan(&BTreeMap::from([(t.clone(), wider)]), &BTreeSet::new()),
            std::slice::from_ref(&t)
        );
        // 読めなかった Track は覚えたまま、見なくなった Track は忘れる。
        memory.plan(&BTreeMap::new(), &BTreeSet::from([t.clone()]));
        assert!(memory.file.told.contains_key(&t));
        memory.plan(&BTreeMap::new(), &BTreeSet::new());
        assert!(memory.file.told.is_empty());
    }

    #[test]
    fn the_notice_names_lanes_files_and_choices() {
        let found = drift(
            &table(),
            &["tracks".into()],
            &files(&[
                "crates/deck-api/src/a.rs",
                "crates/deck-api/src/b.rs",
                "crates/deck-api/src/c.rs",
                "crates/deck-api/src/d.rs",
                "deploy/run.sh",
            ]),
        );
        let (tricky, shown) = TRICKY;
        let mut named = track(&["tracks"]);
        named.title = tricky.into();
        let text = dot_text(&named, &SessionId("s1".into()), &found);
        assert!(text.contains(&format!("Track「{shown}」（t1、")), "{text}");
        assert!(text.starts_with(WORKER_NOTICE), "{text}");
        assert!(text.contains("区画 tracks で作業"), "{text}");
        assert!(
            text.contains("- 区画 api：crates/deck-api/src/a.rs、"),
            "{text}"
        );
        assert!(text.contains("ほか 1 ファイル"), "{text}");
        assert!(text.contains("deploy/run.sh"), "{text}");
        assert!(text.contains("start_track_session"), "{text}");
        assert!(text.contains("表に足す"), "{text}");
    }
}
