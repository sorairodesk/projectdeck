//! 判断待ちを読むための手がかり：どの企画のものか、どのスレッドに画像や動画があるか。
//!
//! 通知（ntfy）から判断待ちを1件だけ開いたときに、問いの文だけでなく、同じセッションや
//! 同じ Track のスレッドに投稿された画像も見て答えられるようにする。ブラウザなしで試験できる。

use crate::sort::SmallSort;
use std::cmp::Reverse;

use deck_api::{
    AttentionItem, BindingTarget, ChannelRef, GitHubItem, ProjectId, SessionId, StateSnapshot,
    ThreadId, ThreadListItem, Track, TrackId, WorkBinding,
};

/// 手がかりを探すのに使う、状態の一部（紐づけと Track）。
pub struct Links<'a> {
    pub bindings: &'a [WorkBinding],
    pub tracks: Vec<&'a Track>,
}

impl<'a> Links<'a> {
    pub fn of(snapshot: &'a StateSnapshot) -> Self {
        Self {
            bindings: &snapshot.bindings,
            tracks: snapshot.tracks.iter().map(|card| &card.track).collect(),
        }
    }
}

/// 判断待ちに添えるスレッドの数の上限。
pub const MAX_RELATED_THREADS: usize = 3;

/// 判断待ちの企画。作業を持たなければ、セッションの紐づけから探す。
pub fn project_of(links: &Links, item: &AttentionItem) -> Option<ProjectId> {
    if let Some(work) = &item.work {
        return Some(work.project.clone());
    }
    let session = item.session.as_ref()?;
    links
        .bindings
        .iter()
        .filter(|binding| &binding.session == session)
        .find_map(|binding| match &binding.target {
            BindingTarget::Project(project) => Some(project.clone()),
            BindingTarget::Work(work) => Some(work.project.clone()),
            BindingTarget::Track(id) => links
                .tracks
                .iter()
                .find(|track| &track.id == id)
                .map(|track| track.project.clone()),
        })
}

/// 判断待ちの元になった会話。判断待ちの画面から、続きを読んで書ける場所へ行く。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conversation {
    /// セッションの画面（読めて、Deck が持つセッションなら続きを送れる）。
    Session(SessionId),
    /// 企画の bot の画面。統括の bot のセッションと、セッションを持たない bot の頼みはここで続ける。
    Bot(ProjectId),
    /// つながる会話がない。
    None,
}

/// 判断待ちの元の会話。`coordinator` は、判断待ちのセッションが統括の bot のものか
/// （統括の bot との会話はセッションの画面では送れず、bot の画面で行う）。
pub fn conversation_of(links: &Links, item: &AttentionItem, coordinator: bool) -> Conversation {
    match (&item.session, project_of(links, item)) {
        (Some(_), Some(project)) if coordinator => Conversation::Bot(project),
        (Some(session), _) => Conversation::Session(session.clone()),
        (None, Some(project)) => Conversation::Bot(project),
        (None, None) => Conversation::None,
    }
}

/// 判断待ちの作業かセッションが入っている Track。
fn tracks_of(links: &Links, item: &AttentionItem) -> Vec<TrackId> {
    let work = item
        .work
        .as_ref()
        .map(|work| GitHubItem::new(work.repo.clone(), work.issue));
    let mut tracks: Vec<TrackId> = links
        .tracks
        .iter()
        .filter(|track| {
            work.as_ref().is_some_and(|work| {
                track
                    .links
                    .iter()
                    .any(|link| link.item.github() == Some(work))
            })
        })
        .map(|track| track.id.clone())
        .collect();
    if let Some(session) = &item.session {
        for binding in links.bindings {
            if &binding.session == session
                && let BindingTarget::Track(track) = &binding.target
                && !tracks.contains(track)
            {
                tracks.push(track.clone());
            }
        }
    }
    tracks
}

/// 判断待ちに関係するスレッド（同じセッションの発言から立てたもの、同じ Track のもの）のうち、
/// 画像か動画の投稿があるもの。新しい順に [`MAX_RELATED_THREADS`] 件まで。
pub fn related_threads(
    links: &Links,
    item: &AttentionItem,
    threads: &[ThreadListItem],
) -> Vec<ThreadId> {
    let tracks = tracks_of(links, item);
    let mut related: Vec<&ThreadListItem> = threads
        .iter()
        .filter(|thread| thread.latest_media.is_some() || thread.post_count > 1)
        .filter(|thread| {
            let from_session = item.session.as_ref().is_some_and(|session| {
                thread
                    .anchor
                    .message
                    .as_ref()
                    .is_some_and(|message| &message.session == session)
            });
            let from_track = matches!(
                &thread.anchor.channel,
                ChannelRef::Track(track) if tracks.contains(track)
            );
            from_session || from_track
        })
        .collect();
    related.small_sort_by_key(|thread| Reverse(thread.last_post_at));
    related
        .into_iter()
        .take(MAX_RELATED_THREADS)
        .map(|thread| thread.id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AttentionId, AttentionKind, AttentionStatus, Column, IssueNumber, LinkOrigin, MessageRef,
        RepoRef, ReportMedia, ReportMediaKind, SessionId, ThreadAnchor, ThreadPostId, Timestamp,
        TrackItem, TrackLink, WorkRef,
    };

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn item(session: Option<&str>, work: Option<WorkRef>) -> AttentionItem {
        AttentionItem {
            id: AttentionId("a".into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "どちらにしますか".into(),
            options: vec![],
            multi_select: false,
            recommended: None,
            work,
            session: session.map(|s| SessionId(s.into())),
            permission: None,
            answer: None,
            created_at: at(1),
            resolved_at: None,
            deadline: None,
            on_timeout: deck_api::TimeoutDefault::Hold,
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

    fn thread(id: &str, channel: ChannelRef, session: Option<&str>, last: i64) -> ThreadListItem {
        ThreadListItem {
            id: ThreadId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            post_count: 1,
            created_at: at(1),
            last_post_at: at(last),
            latest_post_id: ThreadPostId(format!("{id}-1")),
            latest_media: Some(ReportMedia {
                kind: ReportMediaKind::Image,
                content_type: "image/png".into(),
                size_bytes: 1,
                width: 10,
                height: 10,
            }),
            anchor: ThreadAnchor {
                channel,
                message: session.map(|s| MessageRef {
                    session: SessionId(s.into()),
                    seq: 1,
                }),
            },
            session: None,
        }
    }

    #[test]
    fn the_conversation_is_the_session_or_the_bot() {
        let bindings = vec![WorkBinding {
            target: BindingTarget::Project(ProjectId("p".into())),
            session: SessionId("s1".into()),
        }];
        let links = Links {
            bindings: &bindings,
            tracks: vec![],
        };
        assert_eq!(
            conversation_of(&links, &item(Some("s1"), None), false),
            Conversation::Session(SessionId("s1".into()))
        );
        // 統括の bot のセッションは、bot の画面で続ける。
        assert_eq!(
            conversation_of(&links, &item(Some("s1"), None), true),
            Conversation::Bot(ProjectId("p".into()))
        );
        // 企画が分からない bot のセッションは、セッションの画面へ（そこで bot の画面へ案内する）。
        assert_eq!(
            conversation_of(&links, &item(Some("s9"), None), true),
            Conversation::Session(SessionId("s9".into()))
        );
        // セッションを持たない頼みは、作業の企画の bot の画面へ。
        let work = WorkRef {
            project: ProjectId("q".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(1),
        };
        assert_eq!(
            conversation_of(&links, &item(None, Some(work)), false),
            Conversation::Bot(ProjectId("q".into()))
        );
        assert_eq!(
            conversation_of(&links, &item(None, None), false),
            Conversation::None
        );
    }

    #[test]
    fn finds_threads_from_the_same_session_newest_first() {
        let bindings = vec![WorkBinding {
            target: BindingTarget::Project(ProjectId("p".into())),
            session: SessionId("s1".into()),
        }];
        let links = Links {
            bindings: &bindings,
            tracks: vec![],
        };
        let asked = item(Some("s1"), None);
        assert_eq!(project_of(&links, &asked), Some(ProjectId("p".into())));
        let project = || ChannelRef::Project(ProjectId("p".into()));
        let mut text_only = thread("text", project(), Some("s1"), 9);
        text_only.latest_media = None;
        let threads = vec![
            thread("old", project(), Some("s1"), 2),
            thread("other", project(), Some("s2"), 8),
            thread("new", project(), Some("s1"), 5),
            text_only,
            thread("loose", project(), None, 7),
        ];
        assert_eq!(
            related_threads(&links, &asked, &threads),
            vec![ThreadId("new".into()), ThreadId("old".into())]
        );
        assert!(related_threads(&links, &item(None, None), &threads).is_empty());
    }

    #[test]
    fn finds_threads_of_the_track_that_holds_the_work() {
        let work = WorkRef {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "O".into(),
                name: "r".into(),
            },
            issue: IssueNumber(7),
        };
        let track = Track {
            id: TrackId("t1".into()),
            project: ProjectId("p".into()),
            title: "t".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            links: vec![TrackLink {
                item: TrackItem::Issue(GitHubItem::new(
                    RepoRef {
                        owner: "o".into(),
                        name: "r".into(),
                    },
                    IssueNumber(7),
                )),
                origin: LinkOrigin::Auto,
            }],
            created_at: at(1),
            updated_at: at(1),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        let links = Links {
            bindings: &[],
            tracks: vec![&track],
        };
        let asked = item(None, Some(work));
        assert_eq!(project_of(&links, &asked), Some(ProjectId("p".into())));
        let threads = vec![
            thread("track", ChannelRef::Track(TrackId("t1".into())), None, 3),
            thread(
                "elsewhere",
                ChannelRef::Track(TrackId("t2".into())),
                None,
                4,
            ),
        ];
        assert_eq!(
            related_threads(&links, &asked, &threads),
            vec![ThreadId("track".into())]
        );
    }
}
