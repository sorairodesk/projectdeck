//! 閉じた Issue と、merge か close した PR の Track を Done に移す。
//!
//! 作業の取得のたびに、前の取得から変わった項目だけを見る。
//!
//! - きっかけは、Issue が閉じた（作業の列が Done になった）ことと、PR が merge か close されたこと。
//!   閉じた Issue の作業は、Project の Status によらず Done になる（deck-sources）。
//! - きっかけのあった Track は、つないだ Issue がみな Done で、開いた PR が残っていなければ Done にする。
//!   Refs の PR を merge しても、Issue が開いていれば動かさない。
//! - 変わったときだけ動かすので、閉じた Issue のカードを手で Done から出しても戻さない。Issue を開き
//!   直しても列は変えない。しまった Track は動かさない。
//! - GitHub Projects へは、ほかの列の変更と同じ outbox で Done を書く。Project でもう Done の項目には
//!   書かない（GitHub Projects の自動化で Done になった項目と重ねない）。

use std::collections::{HashMap, HashSet};

use deck_api::{Column, GitHubItem, PrState, Track, TrackId, TrackItem, WorkSummary};
use deck_store::{BoardMove, StoreError, StoredState};

use super::super::{Inner, Service};
use super::{github_items, issue_of, pr_of};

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

/// 終わった Track を Done にして `tracks`（今回の取得で記録する Track）に入れ、その Track の id を返す。
/// `state` は取得の前の保存、`works` は今回の取得。
pub(in crate::service) fn finish_tracks(
    state: &StoredState,
    works: &[WorkSummary],
    tracks: &mut Vec<Track>,
    now: deck_api::Timestamp,
) -> Vec<TrackId> {
    let finished = finished_items(state, works);
    if finished.is_empty() {
        return Vec::new();
    }
    let known = Known::new(state, works);
    let mut done = Vec::new();
    // この取得で変える Track は、その変更の上で Done にする。
    for track in tracks.iter_mut() {
        finish(track, &finished, &known, now, &mut done);
    }
    let changed: HashSet<TrackId> = tracks.iter().map(|t| t.id.clone()).collect();
    for stored in state.tracks.iter().filter(|t| !changed.contains(&t.id)) {
        let mut track = stored.clone();
        if finish(&mut track, &finished, &known, now, &mut done) {
            tracks.push(track);
        }
    }
    done
}

/// きっかけがあって終わっていれば Done にする。変えたら true。
fn finish(
    track: &mut Track,
    finished: &HashSet<GitHubItem>,
    known: &Known,
    now: deck_api::Timestamp,
    done: &mut Vec<TrackId>,
) -> bool {
    let touched = github_items(track)
        .iter()
        .any(|item| finished.contains(item));
    if track.column == Column::Done
        || track.archived_at.is_some()
        || !touched
        || !known.finished(track)
    {
        return false;
    }
    track.column = Column::Done;
    track.updated_at = now;
    done.push(track.id.clone());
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
        let done = finish_tracks(&before, now, &mut tracks, at(100));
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
        assert_eq!(done.len(), 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].column, Column::Done);
        assert_eq!(tracks[0].links.len(), 2);
    }
}
