//! 看板の Idea から始める相談のスレッド（#166）に使う値。ブラウザなしで試験できる。
//!
//! 相談のスレッドは、起点が Track のチャンネルで、起点の発言がないスレッド。画面の部品は
//! `view/idea_consult.rs`。

use deck_api::{ChannelRef, Column, ProjectId, StateSnapshot, ThreadListItem, Timestamp, TrackId};

use crate::cards;

/// 最初の投稿に入れる精査の本文の長さの上限（文字数）。相談の最初の発言には、投稿が合わせて 2000 文字まで
/// 添えられる（deck-service の `thread_chat.rs` の `QUOTE_CHARS`）ので、題と Issue への道を足しても収まる長さ。
const REVIEW_CHARS: usize = 1200;

/// Deck が Track の節目とクラウドの報告を書くスレッドの題の頭（deck-service の `tracks/progress.rs`）。
/// 起点は相談のスレッドと同じ形なので、題で見分ける。
const DECK_THREAD_PREFIXES: [&str; 2] = ["作業の節目：", "クラウドの作業："];

/// 相談のスレッドを作るときに送るもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consult {
    pub project: ProjectId,
    pub track: TrackId,
    /// Track の題。
    pub title: String,
    /// 最初の投稿。相談を送ると、Claude もこれを読む。
    pub body: String,
}

/// 今の看板から、`track` の相談のスレッドの題と最初の投稿を作る。看板に Track がなければ `None`。
pub fn consult(snapshot: &StateSnapshot, track: &TrackId) -> Option<Consult> {
    let card = snapshot.tracks.iter().find(|c| &c.track.id == track)?;
    let title = card.track.title.clone();
    let mut body = format!("Idea「{title}」の相談。");
    if let Some(issue) = &card.display.issue {
        body.push_str(&format!("\n\nIssue：#{} {}", issue.number.0, issue.url));
        let review = issue
            .work
            .as_ref()
            .and_then(|work| snapshot.works.iter().find(|w| &w.work == work))
            .and_then(|work| work.triage.as_ref()?.review.as_ref());
        if let Some(review) = review {
            let (label, _) = cards::recommend_chip(review.recommend);
            let by = review
                .by
                .as_ref()
                .map(|by| format!("（{by}）"))
                .unwrap_or_default();
            let (text, cut) = head(review.text_markdown.trim(), REVIEW_CHARS);
            body.push_str(&format!("\n\n{label}{by}\n{text}"));
            if cut {
                body.push_str(&format!("…\n（長いので先頭だけ。全文：{}）", review.url));
            }
        }
    }
    Some(Consult {
        project: card.track.project.clone(),
        track: track.clone(),
        title,
        body,
    })
}

/// 先頭の `max` 文字と、切ったか。
fn head(text: &str, max: usize) -> (&str, bool) {
    match text.char_indices().nth(max) {
        Some((at, _)) => (text[..at].trim_end(), true),
        None => (text, false),
    }
}

/// 企画のスレッドの一覧から、`track` の相談のスレッドを選ぶ。いちばん新しく作ったものにする。
/// Deck が節目を書くスレッドは、ほかにないときだけ使う（相談のあとに作業が進んで Idea に戻った Track でも、
/// 前の相談を開けるように）。
pub fn consult_thread<'a>(
    threads: &'a [ThreadListItem],
    track: &TrackId,
) -> Option<&'a ThreadListItem> {
    threads
        .iter()
        .filter(|t| {
            t.anchor.message.is_none()
                && matches!(&t.anchor.channel, ChannelRef::Track(id) if id == track)
        })
        .max_by_key(|t| {
            let by_deck = DECK_THREAD_PREFIXES.iter().any(|p| t.title.starts_with(p));
            (!by_deck, t.created_at, t.id.0.as_str())
        })
}

/// スレッドの画面に出す、Track のカードの今。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardNow {
    pub column: Column,
    /// Issue につながっているか。保留と見送りはつないだ Issue に書くので、なければ出さない。
    pub has_issue: bool,
    /// 続いている保留の期限。
    pub held_until: Option<Timestamp>,
}

/// `track` のカードの今。看板になければ（見送ったか、しまった）`None`。
pub fn card_now(snapshot: &StateSnapshot, track: &TrackId) -> Option<CardNow> {
    let card = snapshot.tracks.iter().find(|c| &c.track.id == track)?;
    let idea = card.track.column == Column::Idea;
    Some(CardNow {
        column: card.track.column,
        has_issue: card.display.issue.is_some(),
        // 採用して Idea を出たカードには、古い保留が残っていても出さない（看板のカードと同じ）。
        held_until: card
            .display
            .idea
            .as_ref()
            .filter(|_| idea)
            .and_then(|i| i.held_until),
    })
}

#[cfg(test)]
mod tests {
    use deck_api::{
        CardIdea, CardIssue, IdeaRecommendation, IdeaReview, IdeaTriage, IssueNumber, MessageRef,
        RepoRef, Rev, SessionId, ThreadAnchor, ThreadId, ThreadPostId, Track, TrackCard, WorkRef,
        WorkSummary,
    };

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn id(track: &str) -> TrackId {
        TrackId(track.into())
    }

    fn card(track: &str, column: Column) -> TrackCard {
        TrackCard::unobserved(Track {
            id: id(track),
            project: ProjectId("p".into()),
            title: format!("題{track}"),
            column,
            priority: None,
            tags: vec![],
            links: vec![],
            created_at: at(1),
            updated_at: at(1),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        })
    }

    fn issue(work: Option<WorkRef>) -> CardIssue {
        CardIssue {
            number: IssueNumber(12),
            work,
            url: "https://github.com/o/r/issues/12".into(),
        }
    }

    fn snapshot(tracks: Vec<TrackCard>, works: Vec<WorkSummary>) -> StateSnapshot {
        StateSnapshot {
            rev: Rev(1),
            generated_at: at(1),
            projects: vec![],
            works,
            sessions: vec![],
            bindings: vec![],
            attention: vec![],
            sources: vec![],
            agent_settings: vec![],
            tracks,
            dot_approvals: vec![],
            idea_issue_settings: vec![],
            merge_queue: vec![],
            pr_reviews: vec![],
            said: vec![],
            steps: vec![],
            limit_waits: vec![],
            idle_projects: vec![],
            codex: None,
        }
    }

    fn thread(name: &str, title: &str, created: i64, anchor: ThreadAnchor) -> ThreadListItem {
        ThreadListItem {
            id: ThreadId(name.into()),
            project: ProjectId("p".into()),
            title: title.into(),
            post_count: 1,
            created_at: at(created),
            last_post_at: at(created),
            latest_post_id: ThreadPostId("tp".into()),
            latest_media: None,
            anchor,
            session: None,
        }
    }

    fn on_track(track: &str) -> ThreadAnchor {
        ThreadAnchor {
            channel: ChannelRef::Track(id(track)),
            message: None,
        }
    }

    fn reviewed(text: &str) -> StateSnapshot {
        let work = WorkRef {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(12),
        };
        let mut idea = card("a", Column::Idea);
        idea.display.issue = Some(issue(Some(work.clone())));
        let summary = WorkSummary {
            work,
            title: "題a".into(),
            column: Column::Idea,
            priority: None,
            tags: vec![],
            pr: None,
            updated_at: None,
            outside_author: None,
            triage: Some(IdeaTriage {
                review: Some(IdeaReview {
                    recommend: IdeaRecommendation::Adopt,
                    text_markdown: text.into(),
                    by: Some("muse".into()),
                    at: at(1),
                    url: "https://github.com/o/r/issues/12#c".into(),
                    confidence: None,
                }),
                hold: None,
            }),
        };
        snapshot(vec![idea], vec![summary])
    }

    #[test]
    fn the_first_post_names_the_issue_and_the_review() {
        let made = consult(&reviewed("良い点：速い\n"), &id("a")).unwrap();
        assert_eq!(made.project, ProjectId("p".into()));
        assert_eq!(made.title, "題a");
        assert_eq!(
            made.body,
            "Idea「題a」の相談。\n\nIssue：#12 https://github.com/o/r/issues/12\n\n\
             精査：採用を勧める（muse）\n良い点：速い"
        );
    }

    #[test]
    fn a_long_review_is_cut_and_points_to_the_comment() {
        let made = consult(&reviewed(&"長".repeat(5_000)), &id("a")).unwrap();
        assert_eq!(made.body.matches('長').count(), REVIEW_CHARS + 1);
        assert!(
            made.body
                .ends_with("全文：https://github.com/o/r/issues/12#c）")
        );
        // Claude に添えるのは、投稿を合わせて 2000 文字まで。
        assert!(made.body.chars().count() < 2_000);
    }

    #[test]
    fn a_track_without_issue_or_review_still_starts_a_consult() {
        let mut plain = card("b", Column::Idea);
        plain.display.issue = Some(issue(None));
        let state = snapshot(vec![card("a", Column::Idea), plain], vec![]);
        assert_eq!(
            consult(&state, &id("a")).unwrap().body,
            "Idea「題a」の相談。"
        );
        assert!(consult(&state, &id("b")).unwrap().body.ends_with("/12"));
        assert_eq!(consult(&state, &id("z")), None);
    }

    #[test]
    fn the_newest_thread_of_the_track_without_an_origin_is_reopened() {
        let said = ThreadAnchor {
            message: Some(MessageRef {
                session: SessionId("s".into()),
                seq: 3,
            }),
            ..on_track("a")
        };
        let list = [
            thread("t1", "題a", 10, on_track("a")),
            thread("t2", "題a", 20, on_track("a")),
            thread("t3", "発言から", 30, said),
            thread("t4", "題b", 40, on_track("b")),
            thread(
                "t5",
                "企画",
                50,
                ThreadAnchor::project(ProjectId("p".into())),
            ),
        ];
        let found = |list: &[ThreadListItem], track: &str| {
            consult_thread(list, &id(track)).map(|t| t.id.0.clone())
        };
        assert_eq!(found(&list, "a").as_deref(), Some("t2"));
        assert_eq!(found(&list, "b").as_deref(), Some("t4"));
        assert_eq!(found(&list, "c"), None);
    }

    #[test]
    fn a_thread_of_milestones_is_used_only_when_there_is_no_other() {
        let list = [
            thread("t1", "題a", 10, on_track("a")),
            thread("t2", "作業の節目：題a", 20, on_track("a")),
            thread("t3", "クラウドの作業：題b", 30, on_track("b")),
        ];
        assert_eq!(consult_thread(&list, &id("a")).unwrap().id.0, "t1");
        assert_eq!(consult_thread(&list, &id("b")).unwrap().id.0, "t3");
    }

    #[test]
    fn the_card_shows_a_hold_only_while_it_is_an_idea() {
        let mut idea = card("a", Column::Idea);
        idea.display.issue = Some(issue(None));
        idea.display.idea = Some(CardIdea {
            recommend: None,
            held_until: Some(at(500)),
            confidence: None,
            vetted: false,
        });
        let mut todo = idea.clone();
        todo.track.id = id("b");
        todo.track.column = Column::Todo;
        let state = snapshot(vec![idea, todo], vec![]);
        let now = card_now(&state, &id("a")).unwrap();
        assert_eq!(
            now,
            CardNow {
                column: Column::Idea,
                has_issue: true,
                held_until: Some(at(500)),
            }
        );
        assert_eq!(card_now(&state, &id("b")).unwrap().held_until, None);
        // 見送ってしまった Track は、看板のカードから消える。
        assert_eq!(card_now(&state, &id("z")), None);
    }
}
