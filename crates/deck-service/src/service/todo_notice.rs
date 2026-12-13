//! 作業の始まっていない Todo の Track を、企画の dot に知らせる（#376）。
//!
//! Track が Todo に入っても、だれかが話しかけるまで dot は起きない。定期の処理でこの知らせを
//! ためた知らせ（`push_dot_result`）と同じ道で送り、止まっている dot は起こす。
//!
//! - 対象：しまっていない Todo の Track で、自動で始める設定（`auto_start`）も前の Track（`after`）も
//!   なく、終わっていない作業のセッションがなく、クラウドで作業する印もないもの。自動で始める Track と
//!   順番を待つ Track は、Deck が始める（`track_order.rs`）。Idea のまま、ラベルだけ付いた Issue は
//!   対象にしない。
//! - dot が承認なしで始められるものだけを知らせる。Issue をつないでいて（採用した Track の Issue は
//!   承認なしに始められる。`adopted_work`）、企画の作業の開始の承認が「自動」か、「使っていいよ」が ON のとき。承認が要るなら知らせない
//!   （起こすたびに判断待ちを開かない）。
//! - 前の知らせがまだ dot に届かずにたまっていれば、新しい知らせを積まない。
//! - 同じ Track は、知らせてから [`REMIND_SECS`] 秒たつまで知らせ直さない。Todo から出た Track の印は
//!   消すので、また Todo に入れば知らせる。知らせた印は `todo_notices.json` に残し、版の切り替えでは
//!   知らせ直さない。
//! - 1つの dot に送るのは [`EVERY_SECS`] 秒に1通までで、1通に載せる Track は [`MAX_TRACKS`] 件まで。
//!   残りは次の回に送る。
//! - dot の作業セッションのうち、動いているもの（ターンの途中か起こす順番待ち）が [`BUSY_LIMIT`] 件
//!   以上あれば、その回は知らせない（始められないので、空回りさせない）。
//! - ドレインの間は知らせない（切り替えたあとの版が知らせる）。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::{
    Column, CoordinatorId, ProjectId, SessionRole, SessionState, Timestamp, Track, TrackId,
    TrackItem, WorkRef,
};
use deck_store::{StoreError, StoredState};
use serde::{Deserialize, Serialize};

use super::dot_writes::{adopted_work, starts_without_approval};
use super::{Service, is_ended, lock, tracks};
use crate::coordinator::coordinator_id;

/// 同じ Track を知らせ直すまでの秒数（6時間）。
pub(crate) const REMIND_SECS: i64 = 6 * 60 * 60;
/// 1つの dot に知らせを送る間隔の下限（10分）。
pub(crate) const EVERY_SECS: i64 = 10 * 60;
/// 1通に載せる Track の数の上限。
pub(crate) const MAX_TRACKS: usize = 5;
/// dot の作業セッションのうち、動いているものがこの数以上なら知らせない（ビルドを伴う作業は2〜3まで）。
pub(crate) const BUSY_LIMIT: usize = 3;

/// 知らせの頭。dot の指示（`deck-agent` の `dot.rs`）と同じ言葉にする。
pub(crate) const TODO_NOTICE: &str = "［Deck からの Todo の知らせ］";

#[derive(Debug, Default, Serialize, Deserialize)]
struct NoticesFile {
    version: u32,
    /// 知らせた Track と、その時刻。
    #[serde(default)]
    tracks: BTreeMap<TrackId, Timestamp>,
    /// dot ごとの、最後に知らせを送った時刻。
    #[serde(default)]
    sent: BTreeMap<CoordinatorId, Timestamp>,
}

/// 知らせた印。ほかのロックを持ったまま取ってよい（中でほかのロックを取らない）。
#[derive(Debug, Default)]
pub(crate) struct TodoNotices {
    path: Option<PathBuf>,
    file: NoticesFile,
}

impl TodoNotices {
    /// `dir`（dot の記憶を置くフォルダ）の `todo_notices.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("todo_notices.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                NoticesFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => NoticesFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                NoticesFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
        }
    }

    /// 知らせた Track と、その時刻。
    pub(super) fn noticed(&self) -> &BTreeMap<TrackId, Timestamp> {
        &self.file.tracks
    }

    /// 知らせた印を消す。次の回に、間隔を待たずにまた知らせる（止まりの見張りの知らせ直し）。
    pub(super) fn forget(&mut self, ids: &[TrackId]) {
        let before = self.file.tracks.len();
        for id in ids {
            self.file.tracks.remove(id);
        }
        if self.file.tracks.len() != before {
            self.save();
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let result = serde_json::to_string_pretty(&NoticesFile {
            version: 1,
            tracks: self.file.tracks.clone(),
            sent: self.file.sent.clone(),
        })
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
}

/// Track から見た、Deck の外の条件。
struct Outside<'a> {
    /// クラウドで作業する印のある Track。
    cloud: &'a dyn Fn(&TrackId) -> bool,
}

/// 企画ごとの、知らせる Track（優先度の高い順、同じなら古い順）。
fn waiting_tracks<'s>(
    state: &'s StoredState,
    outside: &Outside<'_>,
) -> BTreeMap<&'s ProjectId, Vec<&'s Track>> {
    let mut by_project: BTreeMap<&ProjectId, Vec<&Track>> = BTreeMap::new();
    for track in state.tracks.iter().filter(|t| waiting(t, state, outside)) {
        by_project.entry(&track.project).or_default().push(track);
    }
    for list in by_project.values_mut() {
        // 優先度のない Track は後ろ。
        list.sort_by_key(|t| (t.priority.is_none(), t.priority, t.created_at, t.id.clone()));
    }
    by_project
}

/// 作業の始まっていない Todo の Track で、dot が承認なしに始められる Issue をつないでいるものか。
fn waiting(track: &Track, state: &StoredState, outside: &Outside<'_>) -> bool {
    if track.column != Column::Todo
        || track.archived_at.is_some()
        || track.auto_start.is_some()
        || !track.after.is_empty()
        || (outside.cloud)(&track.id)
    {
        return false;
    }
    if adopted_issues(track, state).is_empty() {
        return false;
    }
    let sessions = tracks::track_session_ids(track, &state.bindings);
    !state.sessions.iter().any(|s| {
        sessions.contains(&s.id) && s.role == Some(SessionRole::Work) && !is_ended(s.state)
    })
}

/// Track の Issue のうち、採用しているもの（[`adopted_work`]）の番号。同じ Issue を Idea の Track にも
/// つないでいれば載せない。
fn adopted_issues(track: &Track, state: &StoredState) -> Vec<u32> {
    track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => {
                let work = WorkRef {
                    project: track.project.clone(),
                    repo: item.repo().clone(),
                    issue: item.number(),
                };
                adopted_work(state, &work).then_some(item.number().0)
            }
            TrackItem::Pr(_) | TrackItem::Doc(_) => None,
        })
        .collect()
}

/// 送る知らせの本文。Track ごとに、採用している Issue の番号を添える（ほかの Issue で始めると、また
/// 承認待ちになるため）。
fn notice_text(tracks: &[(&Track, Vec<u32>)], more: usize) -> String {
    let mut lines = vec![format!(
        "{TODO_NOTICE}作業の始まっていない Todo の Track が {} 件あります。",
        tracks.len() + more
    )];
    for (track, numbers) in tracks {
        let issues: Vec<String> = numbers.iter().map(|n| format!("#{n}")).collect();
        let issues = if issues.is_empty() {
            String::new()
        } else {
            format!("（{}）", issues.join("・"))
        };
        lines.push(format!("- 「{}」{issues} Track {}", track.title, track.id));
    }
    if more > 0 {
        lines.push(format!("- ほか {more} 件は、次の知らせで送ります。"));
    }
    lines.push(
        "指示の「Todo の Track を始める」のとおり、区画を決めて順に始めてください。".to_owned(),
    );
    lines.join("\n")
}

impl Service {
    /// 作業の始まっていない Todo の Track を、企画の dot に知らせる。定期の処理から呼ぶ。
    pub fn notify_todo_tracks(&self) -> Result<(), StoreError> {
        if self.draining() {
            return Ok(());
        }
        let mut runtime = lock(&self.runtime);
        let state = lock(&self.inner).store.state()?;
        let now = self.clock.now();
        let waiting = self.waiting_todo(&state);
        let busy = self.busy_workers(&state);
        let go_ahead = self.devices.go_ahead();
        let dots: HashSet<CoordinatorId> = lock(&self.dots).keys().cloned().collect();
        // 前の知らせがまだたまっている dot（`todo_notices` を持つ前に読む）。
        let pending: HashSet<&CoordinatorId> = dots
            .iter()
            .filter(|dot| self.has_pending_result(dot, TODO_NOTICE))
            .collect();
        let mut sent = Vec::new();
        {
            let mut notices = lock(&self.todo_notices);
            let before = (notices.file.tracks.len(), notices.file.sent.len());
            // Todo から出た Track の印は消す（また Todo に入れば知らせる）。知らせる条件から一時的に
            // 外れただけ（Issue を付け替えている間や、作業が始まってすぐ止まった間）の Track は、印を残して
            // 6時間の間隔を守る。
            let in_todo: HashSet<&TrackId> = state
                .tracks
                .iter()
                .filter(|t| t.column == Column::Todo && t.archived_at.is_none())
                .map(|t| &t.id)
                .collect();
            notices.file.tracks.retain(|id, _| in_todo.contains(id));
            let mut changed = before != (notices.file.tracks.len(), notices.file.sent.len());
            for (project, list) in &waiting {
                let dot = coordinator_id(project);
                if !dots.contains(&dot)
                    || busy.get(&dot).copied().unwrap_or(0) >= BUSY_LIMIT
                    || !(go_ahead || starts_without_approval(&state, project))
                    || pending.contains(&dot)
                {
                    continue;
                }
                let recent = notices
                    .file
                    .sent
                    .get(&dot)
                    .is_some_and(|at| (0..EVERY_SECS).contains(&at.secs_until(now)));
                if recent {
                    continue;
                }
                let due: Vec<&Track> = list
                    .iter()
                    .copied()
                    .filter(|t| {
                        notices
                            .file
                            .tracks
                            .get(&t.id)
                            .is_none_or(|at| !(0..REMIND_SECS).contains(&at.secs_until(now)))
                    })
                    .collect();
                if due.is_empty() {
                    continue;
                }
                let (now_tracks, rest) = due.split_at(due.len().min(MAX_TRACKS));
                for track in now_tracks {
                    notices.file.tracks.insert(track.id.clone(), now);
                }
                notices.file.sent.insert(dot.clone(), now);
                changed = true;
                let listed: Vec<(&Track, Vec<u32>)> = now_tracks
                    .iter()
                    .map(|t| (*t, adopted_issues(t, &state)))
                    .collect();
                sent.push((dot, notice_text(&listed, rest.len())));
            }
            if changed {
                notices.save();
            }
        }
        for (dot, text) in sent {
            self.queue_dot_result(runtime.as_mut(), &dot, text);
        }
        Ok(())
    }

    /// 企画ごとの、作業の始まっていない Todo の Track（知らせる順）。
    pub(super) fn waiting_todo<'s>(
        &self,
        state: &'s StoredState,
    ) -> BTreeMap<&'s ProjectId, Vec<&'s Track>> {
        let cloud = |id: &TrackId| self.cloud_thread(id).is_some();
        let outside = Outside { cloud: &cloud };
        waiting_tracks(state, &outside)
    }

    /// dot ごとの、動いている（ターンの途中か起こす順番待ちの）作業セッションの数。
    pub(super) fn busy_workers(&self, state: &StoredState) -> BTreeMap<CoordinatorId, usize> {
        let workers = lock(&self.dot_workers);
        let mut busy = BTreeMap::new();
        for session in state.sessions.iter().filter(|s| {
            s.role == Some(SessionRole::Work)
                && matches!(s.state, SessionState::Working | SessionState::Queued)
        }) {
            if let Some(dot) = workers.dot_of(&session.id) {
                *busy.entry(dot).or_insert(0) += 1;
            }
        }
        busy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{GitHubItem, IssueNumber, LinkOrigin, Priority, RepoRef, TrackItem, TrackLink};

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn track(id: &str, column: Column, priority: Option<Priority>, created: i64) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            column,
            priority,
            tags: vec![],
            links: vec![TrackLink {
                item: TrackItem::Issue(GitHubItem::new(
                    RepoRef {
                        owner: "o".into(),
                        name: "r".into(),
                    },
                    IssueNumber(created as u32),
                )),
                origin: LinkOrigin::Auto,
            }],
            created_at: at(created),
            updated_at: at(created),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    fn work(issue: u32, label: &str) -> deck_api::WorkSummary {
        deck_api::WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                issue: IssueNumber(issue),
            },
            title: format!("#{issue}"),
            column: Column::Todo,
            priority: None,
            tags: vec![deck_api::Tag(label.into())],
            pr: None,
            updated_at: None,
        }
    }

    #[test]
    fn only_todo_tracks_without_automatic_starts_are_listed_by_priority() {
        let mut archived = track("archived", Column::Todo, None, 1);
        archived.archived_at = Some(at(5));
        let mut ordered = track("ordered", Column::Todo, None, 2);
        ordered.after = vec![TrackId("x".into())];
        // Issue をつないでいない Track は、始める作業がない。
        let mut unlinked = track("unlinked", Column::Todo, None, 9);
        unlinked.links.clear();
        let state = StoredState {
            tracks: vec![
                track("idea", Column::Idea, None, 3),
                track("old", Column::Todo, None, 4),
                track("p2", Column::Todo, Some(Priority::P2), 6),
                track("p1", Column::Todo, Some(Priority::P1), 7),
                track("wip", Column::InProgress, None, 8),
                archived,
                ordered,
                unlinked,
                track("unlabelled", Column::Todo, None, 11),
                // 取り込む前の Issue（#12）は始められないので知らせない。
                track("unimported", Column::Todo, None, 12),
                track("cloud", Column::Todo, None, 10),
            ],
            // 拾う条件は Track の列で、GitHub のラベルは見ない。
            works: [1, 2, 3, 4, 6, 7, 8, 10]
                .into_iter()
                .map(|issue| work(issue, "採用"))
                .chain([work(11, "Idea")])
                .collect(),
            ..StoredState::default()
        };
        let cloud = |id: &TrackId| id.0 == "cloud";
        let outside = Outside { cloud: &cloud };
        let waiting = waiting_tracks(&state, &outside);
        let ids: Vec<&str> = waiting[&ProjectId("p".into())]
            .iter()
            .map(|t| t.id.0.as_str())
            .collect();
        assert_eq!(ids, ["p1", "p2", "old", "unlabelled"]);
    }

    #[test]
    fn the_notice_names_each_track_and_the_rest() {
        let mut a = track("a", Column::Todo, None, 12);
        // Idea の Track にもつないだ Issue（#13）は知らせに載せない（そこから始めると承認待ちになる）。
        let mut extra = a.links[0].clone();
        if let TrackItem::Issue(item) = &mut extra.item {
            *item = GitHubItem::new(item.repo().clone(), IssueNumber(13));
        }
        a.links.push(extra.clone());
        let mut idea = track("idea", Column::Idea, None, 14);
        idea.links = vec![extra];
        let state = StoredState {
            tracks: vec![a.clone(), idea],
            works: vec![work(12, "Idea"), work(13, "採用")],
            ..StoredState::default()
        };
        let issues = adopted_issues(&a, &state);
        assert_eq!(issues, [12]);
        let text = notice_text(&[(&a, issues)], 2);
        assert!(text.starts_with(TODO_NOTICE), "{text}");
        assert!(text.contains("3 件"), "{text}");
        assert!(text.contains("「a」（#12） Track a"), "{text}");
        assert!(text.contains("ほか 2 件"), "{text}");
    }

    #[test]
    fn notices_are_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut notices = TodoNotices::open(dir.path());
        notices.file.tracks.insert(TrackId("t".into()), at(10));
        notices
            .file
            .sent
            .insert(CoordinatorId("dot-p".into()), at(10));
        notices.save();
        let read = TodoNotices::open(dir.path());
        assert_eq!(read.file.tracks[&TrackId("t".into())], at(10));
        assert_eq!(read.file.sent.len(), 1);
    }
}
