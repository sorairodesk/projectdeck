//! 閉じた Issue と、merge か close した PR の Track を Done に移す。
//!
//! 作業の取得のたびに（既定で30分ごと）、2つの道で調べる。
//!
//! - **きっかけ**：前の取得から変わった項目。Issue が閉じた（作業の列が Done になった）ことと、PR が
//!   merge か close されたこと。閉じた Issue の作業は、Project の Status によらず Done になる
//!   （deck-sources）。きっかけのあった Track は、つないだ Issue がみな Done で、開いた PR が残って
//!   いなければ Done にする。Refs の PR を merge しても、Issue が開いていれば動かさない。残った Track は、
//!   続きがあるかを bot に聞く（`track_leftover.rs`、#808）。
//! - **見直し**（#379）：きっかけを取りこぼした Track を拾う。PR の merge と Issue のクローズが別の回に
//!   なったときや、サービスが止まっている間に merge されたとき。Todo・作業中・Preview の Track で、
//!   つないだ Issue がみな Done、開いた PR がなく、つないだ PR が1つ以上 merge 済みなら Done にする。
//! - 手で Done から出した Track には印のタグ [`KEEP_OPEN_TAG`] が付き（`tracks.rs`・`board_sync.rs`）、
//!   見直しでは戻さない。印を外せば、また見直しの対象になる。Done に入ると印は外れる。Issue を開き
//!   直しても列は変えない。しまった Track は動かさない。
//! - 見直しの証拠にするのは、自動でつないだ（Issue の作業の）PR の merge だけ。参考に手でつないだ PR
//!   では動かさない。
//! - 限界：GitHub Projects の自動化（Item reopened など）が Done から出したのも、手の移動として印が付く。
//!   その Track も、新しいきっかけ（Issue のクローズか PR の merge）があれば Done になり、印も外れる。
//!   印を付ける前（この見直しを入れる前）に手で Done から出した Track は区別できないので、最初の見直しで
//!   Done に戻ることがある。見直しで動かした Track はログに id と題名を出す。
//! - GitHub Projects へは、ほかの列の変更と同じ outbox で Done を書く。Project でもう Done の項目には
//!   書かない（GitHub Projects の自動化で Done になった項目と重ねない）。

use std::collections::{HashMap, HashSet};

use deck_api::{Column, GitHubItem, LinkOrigin, PrState, Track, TrackId, TrackItem, WorkSummary};
use deck_store::{BoardMove, StoreError, StoredState};

use super::super::{Inner, Service, lane_lock};
use super::{github_items, issue_of, pr_of};

/// 手で Done から出した Track に付ける印。見直しで Done に戻さない。
pub(in crate::service) const KEEP_OPEN_TAG: &str = "done:manual";

/// 列を変えた Track の印を直す。Done から出したら付け、Done に入れたら外す。
/// 手で列を変える書き込み（API・dot・GitHub Projects からの取り込み）から呼ぶ。
pub(in crate::service) fn mark_manual_move(before: Column, track: &mut Track) {
    if before == Column::Done && track.column != Column::Done {
        if !kept_open(track) {
            track.tags.push(deck_api::Tag(KEEP_OPEN_TAG.to_owned()));
        }
    } else if before != Column::Done && track.column == Column::Done {
        track.tags.retain(|tag| tag.0 != KEEP_OPEN_TAG);
    }
    lane_lock::mark_left_outside(before, track);
}

/// 手で Done から出した印があるか。
pub(in crate::service) fn kept_open(track: &Track) -> bool {
    track.tags.iter().any(|tag| tag.0 == KEEP_OPEN_TAG)
}

/// 今回の取得で、Issue が閉じたか、PR が merge か close された項目。
fn finished_items(state: &StoredState, works: &[WorkSummary]) -> HashSet<GitHubItem> {
    let before: HashMap<_, _> = state.works.iter().map(|w| (&w.work, w)).collect();
    let mut items = HashSet::new();
    for work in works {
        let old = before.get(&work.work);
        if work.column == Column::Done && old.is_none_or(|old| old.column != Column::Done) {
            items.insert(issue_of(work));
        }
        let Some(pr) = work.pr.as_ref().filter(|pr| ended(pr.state)) else {
            continue;
        };
        let seen = old
            .and_then(|old| old.pr.as_ref())
            .is_some_and(|old| old.number == pr.number && ended(old.state));
        if !seen {
            items.extend(pr_of(work));
        }
    }
    items
}

fn ended(state: PrState) -> bool {
    matches!(state, PrState::Merged | PrState::Closed)
}

/// 取得した作業から見た、Issue の列と PR の状態。今回の取得になければ保存の値を使う。
struct Known {
    issues: HashMap<GitHubItem, Column>,
    prs: HashMap<GitHubItem, PrState>,
}

impl Known {
    fn new(state: &StoredState, works: &[WorkSummary]) -> Self {
        let mut known = Known {
            issues: HashMap::new(),
            prs: HashMap::new(),
        };
        for work in state.works.iter().chain(works) {
            known.issues.insert(issue_of(work), work.column);
            if let (Some(item), Some(pr)) = (pr_of(work), &work.pr) {
                known.prs.insert(item, pr.state);
            }
        }
        known
    }

    /// 見直しで Done にしてよい証拠がある。つないだ Issue の作業の PR（自動でつないだ PR）が1つ以上
    /// merge 済みで、つないだ PR の状態がみな分かっている。参考に手でつないだだけの PR では動かさず、
    /// 状態の分からない PR が残っていれば動かさない。
    fn merged(&self, track: &Track) -> bool {
        let mut merged = false;
        for link in &track.links {
            let TrackItem::Pr(item) = &link.item else {
                continue;
            };
            match self.prs.get(item) {
                None => return false,
                Some(PrState::Merged) if link.origin == LinkOrigin::Auto => merged = true,
                Some(_) => {}
            }
        }
        merged
    }

    /// つないだ Issue がみな Done で、開いた PR がない。分からない Issue があれば終わっていない。
    fn finished(&self, track: &Track) -> bool {
        track.links.iter().all(|link| match &link.item {
            TrackItem::Issue(item) => self.issues.get(item) == Some(&Column::Done),
            TrackItem::Pr(item) => {
                !matches!(self.prs.get(item), Some(PrState::Open | PrState::Draft))
            }
            TrackItem::Doc(_) => true,
        })
    }
}

/// [`finish_tracks`] で Done にした Track。
#[derive(Debug, Default, PartialEq, Eq)]
pub(in crate::service) struct Finished {
    /// Done にした Track の id。
    pub done: Vec<TrackId>,
    /// そのうち、きっかけがなく見直しで Done にした Track の id と題名。
    pub swept: Vec<(TrackId, String)>,
}

/// 終わった Track を Done にして `tracks`（今回の取得で記録する Track）に入れる。
/// `state` は取得の前の保存、`works` は今回の取得。
pub(in crate::service) fn finish_tracks(
    state: &StoredState,
    works: &[WorkSummary],
    tracks: &mut Vec<Track>,
    now: deck_api::Timestamp,
) -> Finished {
    let finished = finished_items(state, works);
    let known = Known::new(state, works);
    let mut result = Finished::default();
    // この取得で変える Track は、その変更の上で Done にする。
    for track in tracks.iter_mut() {
        finish(track, &finished, &known, now, &mut result);
    }
    let changed: HashSet<TrackId> = tracks.iter().map(|t| t.id.clone()).collect();
    for stored in state.tracks.iter().filter(|t| !changed.contains(&t.id)) {
        let mut track = stored.clone();
        if finish(&mut track, &finished, &known, now, &mut result) {
            tracks.push(track);
        }
    }
    result
}

/// Done にする理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// 今回の取得で、つないだ項目が閉じたか merge・close された。
    Changed,
    /// きっかけはないが、見直しで終わっていると分かった。
    Sweep,
}

fn why_done(track: &Track, finished: &HashSet<GitHubItem>, known: &Known) -> Option<Why> {
    if track.column == Column::Done || track.archived_at.is_some() || !known.finished(track) {
        return None;
    }
    let touched = github_items(track)
        .iter()
        .any(|item| finished.contains(item));
    if touched {
        return Some(Why::Changed);
    }
    let reviewed = matches!(
        track.column,
        Column::Todo | Column::InProgress | Column::Preview
    );
    (reviewed && !kept_open(track) && known.merged(track)).then_some(Why::Sweep)
}

/// 終わっていれば Done にする。変えたら true。
fn finish(
    track: &mut Track,
    finished: &HashSet<GitHubItem>,
    known: &Known,
    now: deck_api::Timestamp,
    result: &mut Finished,
) -> bool {
    let Some(why) = why_done(track, finished, known) else {
        return false;
    };
    let before = track.column;
    track.column = Column::Done;
    mark_manual_move(before, track);
    track.updated_at = now;
    result.done.push(track.id.clone());
    if why == Why::Sweep {
        result.swept.push((track.id.clone(), track.title.clone()));
    }
    true
}

impl Service {
    /// [`finish_tracks`] で Done にした Track の、GitHub Projects へ書く列。Project でもう Done の項目と、
    /// Project を設定していない企画の Track は書かない。
    pub(in crate::service) fn done_moves(
        &self,
        inner: &Inner,
        tracks: &[Track],
        done: &[TrackId],
    ) -> Result<Vec<BoardMove>, StoreError> {
        if done.is_empty() {
            return Ok(Vec::new());
        }
        let already: HashSet<_> = inner
            .store
            .board_items()?
            .into_iter()
            .filter(|row| row.status == Some(Column::Done))
            .map(|row| (row.board, row.item))
            .collect();
        let mut moves = Vec::new();
        for track in tracks.iter().filter(|t| done.contains(&t.id)) {
            let Some(board) = self.boards.get(&track.project) else {
                continue;
            };
            for item in github_items(track) {
                if !already.contains(&(board.clone(), item.clone())) {
                    moves.push(BoardMove {
                        board: board.clone(),
                        item,
                        column: Column::Done,
                        label: None,
                    });
                }
            }
        }
        Ok(moves)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{
        IssueNumber, LinkOrigin, PrRef, ProjectId, RepoRef, Timestamp, TrackLink, WorkRef,
    };

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn item(number: u32) -> GitHubItem {
        GitHubItem::new(repo(), IssueNumber(number))
    }

    fn work(issue: u32, column: Column, pr: Option<(u32, PrState)>) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: format!("#{issue}"),
            column,
            priority: None,
            tags: vec![],
            pr: pr.map(|(number, state)| PrRef {
                number,
                url: format!("https://github.com/o/r/pull/{number}"),
                state,
                head_sha: None,
                ci: None,
                ci_note: None,
                origin: None,
            }),
            updated_at: None,
        }
    }

    fn track(id: &str, column: Column, links: &[TrackItem]) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            column,
            priority: None,
            tags: vec![],
            links: links
                .iter()
                .map(|item| TrackLink {
                    item: item.clone(),
                    origin: LinkOrigin::Auto,
                })
                .collect(),
            created_at: at(1),
            updated_at: at(1),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    fn issue(number: u32) -> TrackItem {
        TrackItem::Issue(item(number))
    }

    fn pr(number: u32) -> TrackItem {
        TrackItem::Pr(item(number))
    }

    fn state(works: Vec<WorkSummary>, tracks: Vec<Track>) -> StoredState {
        StoredState {
            works,
            tracks,
            ..StoredState::default()
        }
    }

    /// `before` の保存に `now` を取得したときに、Done にした Track。
    fn run(before: StoredState, now: &[WorkSummary]) -> (Vec<TrackId>, Vec<Track>) {
        let mut tracks = Vec::new();
        let done = finish_tracks(&before, now, &mut tracks, at(100)).done;
        (done, tracks)
    }

    #[test]
    fn a_closed_issue_moves_its_track_to_done_once() {
        let before = state(
            vec![work(1, Column::InProgress, None)],
            vec![track("t", Column::InProgress, &[issue(1)])],
        );
        let (done, tracks) = run(before, &[work(1, Column::Done, None)]);
        assert_eq!(done, [TrackId("t".into())]);
        assert_eq!(tracks[0].column, Column::Done);
        assert_eq!(tracks[0].updated_at, at(100));

        // 閉じたままの Issue のカードを手で出したら、次の取得で戻さない。
        let before = state(
            vec![work(1, Column::Done, None)],
            vec![track("t", Column::Todo, &[issue(1)])],
        );
        let (done, tracks) = run(before, &[work(1, Column::Done, None)]);
        assert!(done.is_empty() && tracks.is_empty());
    }

    #[test]
    fn a_merged_pr_moves_the_track_only_when_its_issues_are_closed() {
        let merged = |issue_column| work(1, issue_column, Some((5, PrState::Merged)));
        let before = || {
            state(
                vec![work(1, Column::InProgress, Some((5, PrState::Open)))],
                vec![track("t", Column::Preview, &[issue(1), pr(5)])],
            )
        };
        // Refs の PR：Issue が開いたまま。
        assert!(run(before(), &[merged(Column::InProgress)]).0.is_empty());
        // Closes の PR：Issue も閉じた。
        assert_eq!(run(before(), &[merged(Column::Done)]).0.len(), 1);

        // Issue をつながない PR だけの Track。
        let before = state(
            vec![work(1, Column::InProgress, Some((5, PrState::Open)))],
            vec![track("p", Column::Preview, &[pr(5)])],
        );
        assert_eq!(run(before, &[merged(Column::InProgress)]).0.len(), 1);
    }

    #[test]
    fn an_open_pr_or_an_open_issue_keeps_the_track() {
        let before = state(
            vec![
                work(1, Column::InProgress, Some((5, PrState::Open))),
                work(2, Column::InProgress, None),
            ],
            vec![
                track("pr", Column::InProgress, &[issue(1), pr(5)]),
                track("two", Column::InProgress, &[issue(1), issue(2)]),
            ],
        );
        let now = [
            work(1, Column::Done, Some((5, PrState::Open))),
            work(2, Column::InProgress, None),
        ];
        assert!(run(before, &now).0.is_empty());
    }

    #[test]
    fn an_archived_track_and_an_unknown_issue_stay() {
        let mut archived = track("a", Column::Todo, &[issue(1)]);
        archived.archived_at = Some(at(50));
        let before = state(
            vec![work(1, Column::Todo, None)],
            vec![archived, track("u", Column::Todo, &[issue(1), issue(9)])],
        );
        assert!(run(before, &[work(1, Column::Done, None)]).0.is_empty());
    }

    #[test]
    fn a_track_changed_by_this_fetch_is_updated_in_place() {
        let before = state(
            vec![work(1, Column::InProgress, None)],
            vec![track("t", Column::InProgress, &[issue(1)])],
        );
        // tracks_from_works がこの取得で PR の link を足した Track。
        let mut tracks = vec![track("t", Column::InProgress, &[issue(1), pr(5)])];
        let now = [work(1, Column::Done, Some((5, PrState::Merged)))];
        let done = finish_tracks(&before, &now, &mut tracks, at(100));
        assert_eq!(done.done.len(), 1);
        assert!(done.swept.is_empty());
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].column, Column::Done);
        assert_eq!(tracks[0].links.len(), 2);
    }

    /// PR の merge も Issue のクローズも前の回に取りこぼした（保存の時点でもうそろっている）Track。
    fn missed(column: Column, tags: &[&str]) -> StoredState {
        let mut stuck = track("t", column, &[issue(1), pr(5)]);
        stuck.tags = tags.iter().map(|t| deck_api::Tag((*t).into())).collect();
        state(
            vec![work(1, Column::Done, Some((5, PrState::Merged)))],
            vec![stuck],
        )
    }

    #[test]
    fn the_sweep_moves_a_finished_track_that_missed_its_change() {
        for column in [Column::Todo, Column::InProgress, Column::Preview] {
            let before = missed(column, &["lane:web"]);
            let mut tracks = Vec::new();
            let now = [work(1, Column::Done, Some((5, PrState::Merged)))];
            let result = finish_tracks(&before, &now, &mut tracks, at(100));
            assert_eq!(result.done, [TrackId("t".into())], "{column:?}");
            assert_eq!(result.swept, [(TrackId("t".into()), "t".to_owned())]);
            assert_eq!(tracks[0].column, Column::Done);
            assert_eq!(tracks[0].tags, [deck_api::Tag("lane:web".into())]);
        }
        // 作業が今回の取得に出なくても、保存の値で見直す（止まっている間に merge された）。
        let (done, _) = run(missed(Column::InProgress, &[]), &[]);
        assert_eq!(done.len(), 1);
    }

    #[test]
    fn the_sweep_keeps_a_track_moved_out_of_done_by_hand() {
        let (done, tracks) = run(missed(Column::InProgress, &[KEEP_OPEN_TAG]), &[]);
        assert!(done.is_empty() && tracks.is_empty());
        // Idea の Track と、しまった Track も見直さない。
        assert!(run(missed(Column::Idea, &[]), &[]).0.is_empty());
        let mut archived = missed(Column::Preview, &[]);
        archived.tracks[0].archived_at = Some(at(50));
        assert!(run(archived, &[]).0.is_empty());
    }

    #[test]
    fn the_sweep_needs_a_merged_pr_and_no_open_one() {
        // close しただけの PR では動かさない。
        let closed = state(
            vec![work(1, Column::Done, Some((5, PrState::Closed)))],
            vec![track("t", Column::Preview, &[issue(1), pr(5)])],
        );
        assert!(run(closed, &[]).0.is_empty());
        // ほかに開いた PR が残っている。
        let open = state(
            vec![
                work(1, Column::Done, Some((5, PrState::Merged))),
                work(2, Column::Done, Some((6, PrState::Open))),
            ],
            vec![track(
                "t",
                Column::Preview,
                &[issue(1), pr(5), issue(2), pr(6)],
            )],
        );
        assert!(run(open, &[]).0.is_empty());
        // PR をつながない Track（Issue を閉じただけ）も動かさない。
        let no_pr = state(
            vec![work(1, Column::Done, None)],
            vec![track("t", Column::InProgress, &[issue(1)])],
        );
        assert!(run(no_pr, &[]).0.is_empty());
    }

    #[test]
    fn a_move_out_of_done_marks_the_track_and_a_move_into_done_clears_it() {
        let mut moved = track("t", Column::InProgress, &[issue(1)]);
        mark_manual_move(Column::Done, &mut moved);
        assert_eq!(moved.tags, [deck_api::Tag(KEEP_OPEN_TAG.into())]);
        // 2度目は重ねない。
        mark_manual_move(Column::Done, &mut moved);
        assert_eq!(moved.tags.len(), 1);
        // Done でない列どうしの移動では変えない。
        mark_manual_move(Column::Todo, &mut moved);
        assert_eq!(moved.tags.len(), 1);
        moved.column = Column::Done;
        mark_manual_move(Column::InProgress, &mut moved);
        assert!(moved.tags.is_empty());

        // きっかけで Done にしたときも外す。
        let mut kept = track("k", Column::Todo, &[issue(1)]);
        kept.tags = vec![deck_api::Tag(KEEP_OPEN_TAG.into())];
        let before = state(vec![work(1, Column::Todo, None)], vec![kept]);
        let (done, tracks) = run(before, &[work(1, Column::Done, None)]);
        assert_eq!(done.len(), 1);
        assert!(tracks[0].tags.is_empty());
    }

    #[test]
    fn the_sweep_ignores_a_pr_linked_by_hand_and_an_unknown_pr() {
        let mut reference = track("t", Column::Todo, &[issue(1), pr(5)]);
        reference.links[1].origin = LinkOrigin::Manual;
        let before = state(
            vec![work(1, Column::Done, Some((5, PrState::Merged)))],
            vec![reference],
        );
        assert!(run(before, &[]).0.is_empty());
        // どの作業にも出ていない PR が残っている。
        let unknown = state(
            vec![work(1, Column::Done, Some((5, PrState::Merged)))],
            vec![track("t", Column::Preview, &[issue(1), pr(5), pr(9)])],
        );
        assert!(run(unknown, &[]).0.is_empty());
    }
}
