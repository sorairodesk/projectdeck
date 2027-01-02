//! Track ごとの時間の使い方（#254 の①）。
//!
//! 期間の中で、Track がどの列（着手待ち・作業中・Preview）に何秒いたかと、その Track に判断待ちが
//! 開いていた時間を数える。判断待ちは「止まり」（種類が `blocked`）とそれ以外（許可・決めること・質問・
//! レビューの頼み）に分け、同じ時間に2件開いていても重ねて数えない。
//!
//! - 列の移り変わりは保存の Track の版の並び（[`deck_store::DeckStore::track_columns`]）から読む。
//! - 判断待ちは保存から読むだけ（開いているものと、利用者が答えた閉じたもの）。Deck が設定で聞かずに
//!   答えたものは、人が待っていないので数えない。計測の結果を採るかの問い（#205）は、答えなくても作業が
//!   進むので、開いた数にだけ入れて、待った時間には入れない。
//! - 判断待ちと Track の対応は、判断待ちのセッションが紐づいている Track、なければ判断待ちの作業
//!   （Issue）をつないだ Track。どちらでもない判断待ちは Track に入れない。しまった Track の判断待ちは
//!   今の Track の一覧にないので入らない（列の時間は入る）。
//!
//! この数字は仕組み（判断の流れ・委任の範囲・確認の待ち）を見直すためのもので、人の評価には使わない。
//! 読む口（API）と週の振り返りへの組み込みは次の段で足す。

use super::*;
use std::collections::BTreeMap;

use deck_store::TrackColumnAt;

/// Track 1つの、期間の中の時間の使い方。時間はすべて秒。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrackTimeUse {
    pub track: TrackId,
    pub project: ProjectId,
    /// 着手待ち（Todo の列）にいた時間。
    pub todo_secs: i64,
    /// 作業中（In Progress の列）にいた時間。
    pub in_progress_secs: i64,
    /// Preview（利用者のレビュー・動作確認の待ち）の列にいた時間。
    pub preview_secs: i64,
    /// 止まり（種類が `blocked` の判断待ち）が開いていた時間。
    pub blocked_secs: i64,
    /// それ以外の判断待ちが開いていた時間。
    pub waiting_secs: i64,
    /// 期間の中に開いた判断待ちの数（止まりも入れる）。
    pub attention_opened: u32,
}

impl TrackTimeUse {
    fn new(track: TrackId, project: ProjectId) -> Self {
        Self {
            track,
            project,
            todo_secs: 0,
            in_progress_secs: 0,
            preview_secs: 0,
            blocked_secs: 0,
            waiting_secs: 0,
            attention_opened: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.todo_secs == 0
            && self.in_progress_secs == 0
            && self.preview_secs == 0
            && self.blocked_secs == 0
            && self.waiting_secs == 0
            && self.attention_opened == 0
    }

    /// 列にいた時間の合計（並べる順に使う）。
    fn column_secs(&self) -> i64 {
        self.todo_secs + self.in_progress_secs + self.preview_secs
    }
}

impl Service {
    /// 期間 `[since, until)` の Track ごとの時間の使い方。`project` を渡すとその企画の Track だけ。
    // 読む口（API）は次の段で足す。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn track_time_use(
        &self,
        since: Timestamp,
        until: Timestamp,
        project: Option<&ProjectId>,
    ) -> Result<Vec<TrackTimeUse>, ApiError> {
        let (state, columns, closed) = {
            let inner = lock(&self.inner);
            let state = inner.store.state()?;
            let columns = inner.store.track_columns(since, until)?;
            let closed = inner
                .store
                .closed_attention_by_policy(false, super::attention_stats::STATS_CLOSED_LIMIT)?;
            (state, columns, closed)
        };
        let owners = attention_tracks(&state);
        let attention: Vec<(TrackId, &AttentionItem)> = state
            .open_attention
            .iter()
            .chain(&closed)
            .filter_map(|item| owners(item).map(|track| (track, item)))
            .collect();
        let mut rows = time_use(&columns, &attention, since, until);
        if let Some(project) = project {
            rows.retain(|row| &row.project == project);
        }
        Ok(rows)
    }
}

/// 判断待ちから、それが属する Track を引く関数を作る。判断の控え（`decision_packs.rs`）も使う。
pub(super) fn attention_tracks(
    state: &StoredState,
) -> impl Fn(&AttentionItem) -> Option<TrackId> + '_ {
    let mut by_session: HashMap<&SessionId, &TrackId> = HashMap::new();
    let mut by_issue: HashMap<GitHubItem, &TrackId> = HashMap::new();
    for track in &state.tracks {
        for session in tracks::track_session_ids(track, &state.bindings) {
            by_session.entry(session).or_insert(&track.id);
        }
        for link in &track.links {
            if let TrackItem::Issue(item) = &link.item {
                by_issue.entry(item.clone()).or_insert(&track.id);
            }
        }
    }
    move |item: &AttentionItem| {
        item.session
            .as_ref()
            .and_then(|s| by_session.get(s))
            .or_else(|| {
                item.work
                    .as_ref()
                    .and_then(|work| by_issue.get(&GitHubItem::new(work.repo.clone(), work.issue)))
            })
            .map(|track| (*track).clone())
    }
}

/// 列の移り変わりと判断待ちから、Track ごとの時間の使い方を数える。列にいた時間の長い順。
fn time_use(
    columns: &[TrackColumnAt],
    attention: &[(TrackId, &AttentionItem)],
    since: Timestamp,
    until: Timestamp,
) -> Vec<TrackTimeUse> {
    let (since, until) = (since.unix_secs(), until.unix_secs());
    // 版は古い順に来る。Track ごとに、次の版まで（なければ期間の終わりまで）その列にいたとする。
    let mut by_track: BTreeMap<&TrackId, Vec<&TrackColumnAt>> = BTreeMap::new();
    for row in columns {
        by_track.entry(&row.track).or_default().push(row);
    }
    let mut rows: BTreeMap<TrackId, TrackTimeUse> = BTreeMap::new();
    for (track, versions) in &by_track {
        let last = versions[versions.len() - 1];
        let mut entry = TrackTimeUse::new((*track).clone(), last.project.clone());
        for (i, version) in versions.iter().enumerate() {
            let start = version.at.unix_secs().max(since);
            let end = versions
                .get(i + 1)
                .map_or(until, |next| next.at.unix_secs())
                .min(until);
            let secs = (end - start).max(0);
            if version.archived {
                continue;
            }
            match version.column {
                Column::Todo => entry.todo_secs += secs,
                Column::InProgress => entry.in_progress_secs += secs,
                Column::Preview => entry.preview_secs += secs,
                Column::Idea | Column::Done => {}
            }
        }
        rows.insert((*track).clone(), entry);
    }

    // 判断待ちは、止まりとそれ以外に分けて、開いていた区間を重ねずに足す。列の版がない Track
    // （期間のあとに作った Track）の判断待ちは入れない。
    let mut spans: BTreeMap<(TrackId, bool), Vec<(i64, i64)>> = BTreeMap::new();
    for (track, item) in attention {
        let Some(entry) = rows.get_mut(track) else {
            continue;
        };
        let opened = item.created_at.unix_secs();
        let closed = item.resolved_at.map_or(until, |at| at.unix_secs());
        let (start, end) = (opened.max(since), closed.min(until));
        // 保留の確認（#841）の間は、作業は待っていない。
        if deck_api::is_held_permission(&item.id) {
            continue;
        }
        if (since..until).contains(&opened) {
            entry.attention_opened += 1;
        }
        if start < end && !measurement::is_measurement_ask(&item.id) {
            let blocked = item.kind == AttentionKind::Blocked;
            spans
                .entry((track.clone(), blocked))
                .or_default()
                .push((start, end));
        }
    }
    for ((track, blocked), list) in spans {
        let Some(entry) = rows.get_mut(&track) else {
            continue;
        };
        let secs = union_secs(list);
        if blocked {
            entry.blocked_secs += secs;
        } else {
            entry.waiting_secs += secs;
        }
    }

    let mut rows: Vec<TrackTimeUse> = rows.into_values().filter(|row| !row.is_empty()).collect();
    rows.sort_by(|a, b| {
        b.column_secs()
            .cmp(&a.column_secs())
            .then_with(|| a.track.cmp(&b.track))
    });
    rows
}

/// 区間（始め、終わり）を重ねずに足した長さ。
fn union_secs(mut spans: Vec<(i64, i64)>) -> i64 {
    spans.sort_unstable();
    let mut total = 0;
    let mut current: Option<(i64, i64)> = None;
    for (start, end) in spans {
        match current {
            Some((s, e)) if start <= e => current = Some((s, e.max(end))),
            Some((s, e)) => {
                total += e - s;
                current = Some((start, end));
            }
            None => current = Some((start, end)),
        }
    }
    total + current.map_or(0, |(s, e)| e - s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_800_000_000 + secs).unwrap()
    }

    fn version(secs: i64, track: &str, column: Column) -> TrackColumnAt {
        TrackColumnAt {
            at: at(secs),
            track: TrackId(track.into()),
            project: ProjectId("p".into()),
            column,
            archived: false,
        }
    }

    fn ask(kind: AttentionKind, opened: i64, closed: Option<i64>) -> AttentionItem {
        AttentionItem {
            id: AttentionId(format!("a{opened}")),
            kind,
            status: if closed.is_some() {
                AttentionStatus::Answered
            } else {
                AttentionStatus::Open
            },
            ask: "どうしますか".into(),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: at(opened),
            resolved_at: closed.map(at),
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    #[test]
    fn columns_are_counted_until_the_next_version_or_the_end() {
        let columns = vec![
            version(0, "a", Column::Todo),
            version(100, "a", Column::InProgress),
            version(400, "a", Column::Preview),
            version(450, "a", Column::Preview),
            version(600, "a", Column::Done),
            version(0, "b", Column::InProgress),
        ];
        let rows = time_use(&columns, &[], at(0), at(1000));
        assert_eq!(rows.len(), 2);
        // b は1000秒ずっと作業中なので先に並ぶ。
        assert_eq!(rows[0].track, TrackId("b".into()));
        assert_eq!(rows[0].in_progress_secs, 1000);
        let a = &rows[1];
        assert_eq!(
            (a.todo_secs, a.in_progress_secs, a.preview_secs),
            (100, 300, 200)
        );
    }

    #[test]
    fn archived_versions_and_done_are_not_counted() {
        let mut gone = version(50, "a", Column::InProgress);
        gone.archived = true;
        let columns = vec![version(0, "a", Column::InProgress), gone];
        let rows = time_use(&columns, &[], at(0), at(100));
        assert_eq!(rows[0].in_progress_secs, 50);
        let rows = time_use(&[version(0, "d", Column::Done)], &[], at(0), at(100));
        assert!(rows.is_empty());
    }

    #[test]
    fn overlapping_asks_are_not_counted_twice_and_blocked_is_apart() {
        let track = TrackId("a".into());
        let first = ask(AttentionKind::Decision, 100, Some(300));
        let second = ask(AttentionKind::Permission, 200, Some(400));
        let before = ask(AttentionKind::Question, -50, Some(50));
        let stuck = ask(AttentionKind::Blocked, 900, None);
        let attention = vec![
            (track.clone(), &first),
            (track.clone(), &second),
            (track.clone(), &before),
            (track.clone(), &stuck),
        ];
        let columns = vec![version(0, "a", Column::InProgress)];
        let rows = time_use(&columns, &attention, at(0), at(1000));
        let a = &rows[0];
        // 100〜400 と 0〜50 で 350 秒。期間の前に開いたものは数に入れない。
        assert_eq!(a.waiting_secs, 350);
        assert_eq!(a.blocked_secs, 100);
        assert_eq!(a.attention_opened, 3);
    }

    /// 保留の確認（#841）の間は、作業がほかの手順を進めている。
    #[test]
    fn a_held_permission_is_not_time_spent_waiting() {
        let track = TrackId("a".into());
        let mut held = ask(AttentionKind::Permission, 100, None);
        held.id = AttentionId("held-permission:permission:s:1".into());
        let columns = vec![version(0, "a", Column::InProgress)];
        let rows = time_use(&columns, &[(track, &held)], at(0), at(1000));
        assert_eq!((rows[0].waiting_secs, rows[0].attention_opened), (0, 0));
    }

    /// 計測の結果を採るかの問いは、答えなくても作業が進むので、待った時間に入れない（#971）。
    #[test]
    fn a_measurement_ask_is_not_time_spent_waiting() {
        let track = TrackId("a".into());
        let mut measured = ask(AttentionKind::Decision, 100, None);
        measured.id = AttentionId("measurement:track:0a:a".into());
        let other = ask(AttentionKind::Decision, 200, Some(300));
        let attention = vec![(track.clone(), &measured), (track, &other)];
        let columns = vec![version(0, "a", Column::InProgress)];
        let rows = time_use(&columns, &attention, at(0), at(1000));
        assert_eq!((rows[0].waiting_secs, rows[0].attention_opened), (100, 2));
    }

    #[test]
    fn the_service_reads_versions_and_asks_from_the_store() {
        let home = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let repo = RepoRef {
            owner: "o".into(),
            name: "r".into(),
        };
        let track = |column: Column| Track {
            id: TrackId("t".into()),
            project: ProjectId("p".into()),
            title: "t".into(),
            column,
            priority: None,
            tags: vec![],
            links: vec![TrackLink {
                item: TrackItem::Issue(GitHubItem::new(repo.clone(), IssueNumber(7))),
                origin: LinkOrigin::Manual,
            }],
            created_at: at(0),
            updated_at: at(0),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        let mut question = ask(AttentionKind::Decision, 150, None);
        question.work = Some(WorkRef {
            project: ProjectId("p".into()),
            repo: repo.clone(),
            issue: IssueNumber(7),
        });
        {
            let mut inner = lock(&service.inner);
            let store = &mut inner.store;
            store
                .commit(at(0), vec![DeckEvent::TrackUpdated(track(Column::Todo))])
                .unwrap();
            store
                .commit(
                    at(100),
                    vec![DeckEvent::TrackUpdated(track(Column::InProgress))],
                )
                .unwrap();
            store
                .commit(at(150), vec![DeckEvent::AttentionOpened(question)])
                .unwrap();
        }
        let rows = service.track_time_use(at(50), at(250), None).unwrap();
        assert_eq!(rows.len(), 1);
        let t = &rows[0];
        assert_eq!((t.todo_secs, t.in_progress_secs), (50, 150));
        assert_eq!((t.waiting_secs, t.attention_opened), (100, 1));
        let other = ProjectId("other".into());
        assert!(
            service
                .track_time_use(at(50), at(250), Some(&other))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn union_of_spans() {
        assert_eq!(union_secs(vec![]), 0);
        assert_eq!(union_secs(vec![(5, 10), (0, 3), (2, 6), (20, 21)]), 11);
    }
}
