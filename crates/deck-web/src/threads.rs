//! スレッドの画面に出す値の計算。下書きの状態、共有で渡すもの、容量の表記、チャンネルの表示、
//! 発言から作ったスレッドの引き方、結論を bot に渡す文。ブラウザなしで試験できる。

use std::collections::HashMap;

use deck_api::{
    BindingTarget, ChannelRef, ChatLine, DraftState, MessageRef, PostDraft, ProjectId, ReportMedia,
    SessionId, ThreadId, ThreadListItem, ThreadPost, TrackCard, WorkBinding,
};

use crate::composer::{self, InsertAt, InsertShape};
use crate::draft_store;

/// 発言から作ったスレッド1つ。発言の下の「スレッド N件」に出す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginThread {
    pub id: ThreadId,
    pub title: String,
}

/// 起点の発言（セッションと `seq`）から、そこから作ったスレッドを引く表。
///
/// 企画のスレッドの一覧から1回作り、発言ごとに引く（発言ごとに読みに行かない）。並びは一覧と同じ。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginThreads(HashMap<MessageRef, Vec<OriginThread>>);

impl OriginThreads {
    /// 起点の発言がないスレッド（報告だけの投稿など）は入れない。
    pub fn new(threads: &[ThreadListItem]) -> Self {
        let mut by_origin: HashMap<MessageRef, Vec<OriginThread>> = HashMap::new();
        for thread in threads {
            if let Some(message) = &thread.anchor.message {
                by_origin
                    .entry(message.clone())
                    .or_default()
                    .push(OriginThread {
                        id: thread.id.clone(),
                        title: thread.title.clone(),
                    });
            }
        }
        Self(by_origin)
    }

    /// `message` の発言から作ったスレッド。なければ空。
    pub fn of(&self, message: &MessageRef) -> &[OriginThread] {
        self.0.get(message).map_or(&[], Vec::as_slice)
    }

    /// 表に入っているスレッドの数。
    pub fn count(&self) -> usize {
        self.0.values().map(Vec::len).sum()
    }
}

/// 投稿を一覧に出すか。起点の発言から始めたスレッドの、中身のない最初の投稿は出さない。
pub fn has_content(post: &ThreadPost) -> bool {
    !post.body.trim().is_empty() || post.media.is_some() || post.draft.is_some()
}

/// Track のチャンネルのスレッドに付ける名前。企画のチャンネルには付けない。
pub fn channel_label(channel: &ChannelRef, tracks: &[TrackCard]) -> Option<String> {
    let ChannelRef::Track(id) = channel else {
        return None;
    };
    let title = tracks
        .iter()
        .find(|card| &card.track.id == id)
        .map_or(id.0.as_str(), |card| card.track.title.as_str());
    Some(format!("Track「{title}」"))
}

/// 会話の画面の発言からスレッドを始めるときの、企画とチャンネル。紐づけのないセッションは `None`。
/// Track に紐づいていれば Track のチャンネル、作業か企画だけなら企画のチャンネルにする。
pub fn session_channel(
    bindings: &[WorkBinding],
    tracks: &[TrackCard],
    session: &SessionId,
) -> Option<(ProjectId, ChannelRef)> {
    let targets = || {
        bindings
            .iter()
            .filter(|binding| &binding.session == session)
            .map(|binding| &binding.target)
    };
    let track = targets().find_map(|target| {
        let BindingTarget::Track(id) = target else {
            return None;
        };
        let card = tracks.iter().find(|card| &card.track.id == id)?;
        Some((card.track.project.clone(), ChannelRef::Track(id.clone())))
    });
    track.or_else(|| {
        targets().find_map(|target| {
            let project = match target {
                BindingTarget::Project(id) => id,
                BindingTarget::Work(work) => &work.project,
                BindingTarget::Track(_) => return None,
            };
            Some((project.clone(), ChannelRef::Project(project.clone())))
        })
    })
}

/// bot に渡す文に入れる、Claude の返事の文字数の上限。超えたら先頭だけを入れて、切ったと書く。
pub const HANDOFF_CHARS: usize = 2_000;

/// スレッドの会話の、Claude の最後の返事。ツールだけの発言は飛ばす。
pub fn last_reply(lines: &[ChatLine]) -> Option<&str> {
    lines
        .iter()
        .rev()
        .find(|line| !line.from_user && !line.text.trim().is_empty())
        .map(|line| line.text.as_str())
}

/// スレッドの結論を bot に渡せない理由。渡せるなら `None`。
///
/// `has_bot` は企画に bot がいるか（まだ分からなければ `None`）、`waiting` は Claude の最後の返事が
/// まだそろっていないか（返事の途中か、発言を取り直している）、`reply` は [`last_reply`]。途中の文は
/// 結論ではないので、そろうまで渡さない。
pub fn handoff_blocked(
    has_bot: Option<bool>,
    waiting: bool,
    reply: Option<&str>,
) -> Option<&'static str> {
    if waiting {
        return Some("Claude の最後の返事を待っています。届くと渡せます。");
    }
    if reply.is_none() {
        return Some("まだ Claude の返事がありません。");
    }
    match has_bot {
        None => Some("企画の bot を確かめています…"),
        Some(false) => Some("この企画の bot はまだいません。bot と話し始めると渡せます。"),
        Some(true) => None,
    }
}

/// スレッドの結論として bot の入力欄に入れる文。題、Track のスレッドなら Track の名前（[`channel_label`]）、
/// スレッドの場所（`href`）、Claude の最後の返事の引用を並べる。返事が空白だけなら `None`。
///
/// 場所は画面の中の道（`#/threads/…`）だけにする。サービスの名前まで入れると、bot が Issue などへ写した
/// ときに外へ出る。
/// 返事は引用（`> `）にして、利用者が自分で書いた文と分ける。
pub fn handoff_text(title: &str, track: Option<&str>, href: &str, reply: &str) -> Option<String> {
    // 欄の文は改行を `\n` にそろえてあるので、こちらもそろえる（同じ文かどうかを比べられるように）。
    let reply = composer::lf_newlines(reply, 0).text;
    let reply = reply.trim();
    if reply.is_empty() {
        return None;
    }
    let (reply, cut) = match reply.char_indices().nth(HANDOFF_CHARS) {
        Some((end, _)) => (reply[..end].trim_end(), true),
        None => (reply, false),
    };
    // 題に改行があっても、1行に収める。
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut text = format!("スレッド「{title}」の結論です。\n");
    if let Some(track) = track {
        text.push_str(track);
        text.push_str(" のスレッド\n");
    }
    text.push_str(&format!("場所：{href}\n"));
    for line in reply.lines() {
        text.push_str("\n> ");
        text.push_str(line);
    }
    if cut {
        text.push_str(&format!(
            "\n\n（返事が長いので、先頭の {HANDOFF_CHARS} 文字だけを入れました。続きはスレッドにあります。）"
        ));
    }
    Some(text)
}

/// 結論の文を bot の入力欄の書きかけに足した結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handoff {
    /// 書きかけの後ろに足した、欄の文。
    Added(String),
    /// 同じ文がもう入っている（続けて押したとき）。足さない。
    Already,
    /// 足すと、残せる下書きの大きさ（[`draft_store::MAX_BYTES`]）を超える。足さない。
    TooLong,
}

/// 結論の文 `piece` を、bot の入力欄の書きかけ `current` の後ろに足す。書きかけは消さない。
pub fn put_handoff(current: &str, piece: &str) -> Handoff {
    let current = composer::lf_newlines(current, 0).text;
    // 前に渡した長い返事の頭と同じだけのとき（引用がまだ続くとき）は、入っているとみなさない。
    let already = current.match_indices(piece).any(|(at, _)| {
        let rest = &current[at + piece.len()..];
        rest.is_empty() || (rest.starts_with('\n') && !rest.starts_with("\n>"))
    });
    if already {
        return Handoff::Already;
    }
    let text = composer::insert(&current, None, InsertAt::End, InsertShape::Block, piece).text;
    if text.len() > draft_store::MAX_BYTES {
        Handoff::TooLong
    } else {
        Handoff::Added(text)
    }
}

/// 下書きの欄の状態。保存した下書き（サービスの値）と、欄に書いてある文を比べて決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftStatus {
    /// 下書きがなく、欄も空。
    Empty,
    /// 保存した下書きと欄の文が同じ。
    Saved,
    /// 欄の文が、保存した下書きと違う（下書きがなければ、書き始めている）。
    Unsaved,
    /// 確認済み。欄は読むだけで、編集に戻すまで直せない。
    Confirmed,
}

/// 下書きの欄で押せるもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DraftForm {
    pub status: DraftStatus,
    pub can_save: bool,
    /// 保存していない文では確認できない。保存した文のときだけ。
    pub can_confirm: bool,
    /// 確認済みから編集に戻せる。
    pub can_reopen: bool,
}

/// `server` は保存してある下書き、`local` は欄に書いてある文。
pub fn draft_form(server: Option<&PostDraft>, local: &str) -> DraftForm {
    let (status, can_save, can_confirm, can_reopen) = match server {
        None if local.trim().is_empty() => (DraftStatus::Empty, false, false, false),
        None => (DraftStatus::Unsaved, true, false, false),
        Some(draft) if draft.state == DraftState::Confirmed => {
            (DraftStatus::Confirmed, false, false, true)
        }
        Some(draft) if draft.text == local => (DraftStatus::Saved, false, true, false),
        Some(_) => (DraftStatus::Unsaved, !local.trim().is_empty(), false, false),
    };
    DraftForm {
        status,
        can_save,
        can_confirm,
        can_reopen,
    }
}

/// 共有で渡すファイル。取ってから `File` にする。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareFile {
    pub name: String,
    pub content_type: String,
    pub size_bytes: u32,
}

/// 共有で渡すもの。確認済みの下書きの文と、あれば動画か画像のファイル。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharePlan {
    pub text: String,
    pub file: Option<ShareFile>,
}

/// 確認済みの下書きがあるときだけ、共有で渡すものを返す。
pub fn share_plan(post: &ThreadPost) -> Option<SharePlan> {
    let draft = post.draft.as_ref()?;
    if draft.state != DraftState::Confirmed {
        return None;
    }
    Some(SharePlan {
        text: draft.text.clone(),
        file: post.media.as_ref().map(|media| share_file(post, media)),
    })
}

fn share_file(post: &ThreadPost, media: &ReportMedia) -> ShareFile {
    let extension = match media.content_type.as_str() {
        "video/mp4" => "mp4",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        _ => "bin",
    };
    ShareFile {
        name: format!("{}.{extension}", post.id),
        content_type: media.content_type.clone(),
        size_bytes: media.size_bytes,
    }
}

/// 容量の表記。1 MB は 10 の 6 乗バイト（iOS の表示に合わせる）。
pub fn format_size(bytes: u32) -> String {
    const KB: f64 = 1_000.0;
    const MB: f64 = 1_000_000.0;
    let size = f64::from(bytes);
    if size >= MB {
        format!("{:.1} MB", size / MB)
    } else if size >= KB {
        format!("{:.0} KB", size / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{ThreadPostId, Timestamp};

    use super::*;

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_000).unwrap()
    }

    fn draft(text: &str, state: DraftState) -> PostDraft {
        PostDraft {
            text: text.into(),
            state,
            updated_at: at(),
        }
    }

    fn post(draft: Option<PostDraft>, media: Option<ReportMedia>) -> ThreadPost {
        ThreadPost {
            id: ThreadPostId("tp1-ab".into()),
            thread: ThreadId("th1-ab".into()),
            pos: 0,
            body: String::new(),
            author: None,
            media,
            posted_at: at(),
            draft,
        }
    }

    fn video(size_bytes: u32) -> ReportMedia {
        ReportMedia {
            kind: deck_api::ReportMediaKind::Video,
            content_type: "video/mp4".into(),
            size_bytes,
            width: 1280,
            height: 720,
        }
    }

    fn listed(id: &str, message: Option<(&str, u32)>) -> ThreadListItem {
        let project = ProjectId("demo".into());
        ThreadListItem {
            id: ThreadId(id.into()),
            project: project.clone(),
            title: format!("{id} の題"),
            post_count: 1,
            created_at: at(),
            last_post_at: at(),
            latest_post_id: ThreadPostId("tp1-ab".into()),
            latest_media: None,
            anchor: deck_api::ThreadAnchor {
                channel: ChannelRef::Project(project),
                message: message.map(|(session, seq)| MessageRef {
                    session: SessionId(session.into()),
                    seq,
                }),
            },
            session: None,
        }
    }

    #[test]
    fn a_message_finds_only_the_threads_started_from_it() {
        let origin = |session: &str, seq| MessageRef {
            session: SessionId(session.into()),
            seq,
        };
        let table = OriginThreads::new(&[
            listed("th3", Some(("s1", 4))),
            listed("th2", None),
            listed("th1", Some(("s1", 4))),
            listed("th0", Some(("s2", 7))),
        ]);
        let ids = |message: &MessageRef| -> Vec<String> {
            table.of(message).iter().map(|t| t.id.0.clone()).collect()
        };

        // 同じ発言から作ったものは、一覧の並びのまま全部出る。
        assert_eq!(ids(&origin("s1", 4)), ["th3", "th1"]);
        assert_eq!(table.of(&origin("s1", 4))[0].title, "th3 の題");
        // `seq` が同じでも、別のセッションの発言には出ない。
        assert!(ids(&origin("s2", 4)).is_empty());
        assert!(ids(&origin("s1", 7)).is_empty());
        assert_eq!(ids(&origin("s2", 7)), ["th0"]);
        assert_eq!(table.count(), 3);
    }

    fn line(from_user: bool, text: &str) -> ChatLine {
        ChatLine {
            seq: 0,
            from_user,
            at: at(),
            text: text.into(),
            tools: Vec::new(),
            attachments: Vec::new(),
        }
    }

    #[test]
    fn the_conclusion_is_the_last_reply_with_text() {
        assert_eq!(last_reply(&[]), None);
        assert_eq!(last_reply(&[line(true, "相談"), line(false, " ")]), None);
        let lines = [
            line(false, "前の返事"),
            line(true, "もう一度"),
            line(false, "最後の返事"),
            line(false, ""),
            line(true, "ありがとう"),
        ];
        assert_eq!(last_reply(&lines), Some("最後の返事"));
    }

    #[test]
    fn handing_off_needs_a_finished_reply_and_a_bot() {
        assert_eq!(handoff_blocked(Some(true), false, Some("返事")), None);
        let reason = |has_bot, waiting, reply| handoff_blocked(has_bot, waiting, reply).unwrap();
        assert!(reason(Some(true), false, None).contains("返事がありません"));
        assert!(reason(Some(true), true, Some("途中")).contains("待っています"));
        assert!(reason(Some(false), false, Some("返事")).contains("まだいません"));
        assert!(reason(None, false, Some("返事")).contains("確かめています"));
    }

    #[test]
    fn the_handoff_names_the_thread_and_quotes_the_reply() {
        let text = handoff_text(
            "認証の\n方式",
            None,
            "#/threads/th1",
            "\nA にする。\n\n理由は速さ。\n",
        );
        assert_eq!(
            text.as_deref(),
            Some(
                "スレッド「認証の 方式」の結論です。\n場所：#/threads/th1\n\n\
                 > A にする。\n> \n> 理由は速さ。"
            )
        );
        // Track のスレッドなら、Track の題も入れる。
        let track = handoff_text("題", Some("Track「一つめ」"), "#/threads/th1", "A").unwrap();
        assert!(track.contains("\nTrack「一つめ」 のスレッド\n"));
        // 返事がなければ作らない。
        assert_eq!(handoff_text("題", None, "#/threads/th1", " \n "), None);
    }

    #[test]
    fn a_long_reply_is_cut_and_says_so() {
        let fits = "あ".repeat(HANDOFF_CHARS);
        let text = handoff_text("題", None, "#/threads/th1", &fits).unwrap();
        assert!(text.ends_with(&format!("> {fits}")));

        let long = format!("{fits}い");
        let text = handoff_text("題", None, "#/threads/th1", &long).unwrap();
        assert!(text.contains(&format!("> {fits}\n\n（返事が長いので")));
        assert!(!text.contains("あい"));
    }

    #[test]
    fn the_handoff_keeps_the_draft_and_is_added_once() {
        let piece = handoff_text("題", None, "#/threads/th1", "A にする。").unwrap();
        let Handoff::Added(alone) = put_handoff("", &piece) else {
            panic!("空の欄に足せない");
        };
        assert_eq!(alone, format!("{piece}\n\n"));

        let Handoff::Added(both) = put_handoff("書きかけ\r\nの文", &piece) else {
            panic!("書きかけの後ろに足せない");
        };
        assert_eq!(both, format!("書きかけ\nの文\n\n{piece}\n\n"));
        // 続けて押しても、同じ文は2つ並ばない。
        assert_eq!(put_handoff(&both, &piece), Handoff::Already);
        // 別の返事なら、後ろに足す。
        let other = handoff_text("題", None, "#/threads/th1", "B にする。").unwrap();
        assert!(
            matches!(put_handoff(&both, &other), Handoff::Added(text) if text.starts_with(&both))
        );
        // 前の返事の頭と同じだけの短い返事は、別の文として足す。
        let head = handoff_text("題", None, "#/threads/th1", "A に").unwrap();
        assert!(matches!(put_handoff(&both, &head), Handoff::Added(_)));
        let long = handoff_text("題", None, "#/threads/th1", "A にする。\n\n理由は速さ。").unwrap();
        assert!(matches!(put_handoff(&long, &piece), Handoff::Added(_)));
        // 改行の書き方が違う返事でも、2つ並ばない。
        let odd = handoff_text("題", None, "#/threads/th1", "一\r二\r\n三").unwrap();
        assert!(odd.ends_with("> 一\n> 二\n> 三"));
        let Handoff::Added(once) = put_handoff("", &odd) else {
            panic!("空の欄に足せない");
        };
        assert_eq!(put_handoff(&once, &odd), Handoff::Already);
        // 残せる大きさを超えるときは、書きかけを削らずに断る。
        let full = "x".repeat(draft_store::MAX_BYTES);
        assert_eq!(put_handoff(&full, &piece), Handoff::TooLong);
    }

    #[test]
    fn empty_and_unsaved_text_cannot_be_confirmed() {
        let none = draft_form(None, "");
        assert_eq!(none.status, DraftStatus::Empty);
        assert!(!none.can_save && !none.can_confirm);

        let started = draft_form(None, "書き始め");
        assert_eq!(started.status, DraftStatus::Unsaved);
        assert!(started.can_save && !started.can_confirm);

        let saved = draft("保存した文", DraftState::Draft);
        let edited = draft_form(Some(&saved), "保存した文を直した");
        assert_eq!(edited.status, DraftStatus::Unsaved);
        assert!(edited.can_save && !edited.can_confirm);

        // 全部消した欄は、保存も確認もできない（サービスは空の文を断る）。
        let cleared = draft_form(Some(&saved), "  ");
        assert!(!cleared.can_save && !cleared.can_confirm);
    }

    #[test]
    fn saved_text_can_be_confirmed_and_confirmed_can_reopen() {
        let saved = draft("保存した文", DraftState::Draft);
        let form = draft_form(Some(&saved), "保存した文");
        assert_eq!(form.status, DraftStatus::Saved);
        assert!(!form.can_save && form.can_confirm && !form.can_reopen);

        let confirmed = draft("保存した文", DraftState::Confirmed);
        let form = draft_form(Some(&confirmed), "保存した文");
        assert_eq!(form.status, DraftStatus::Confirmed);
        assert!(!form.can_save && !form.can_confirm && form.can_reopen);
    }

    #[test]
    fn share_plan_needs_a_confirmed_draft() {
        let video = Some(video(12_345_678));
        let confirmed = post(Some(draft("報告文", DraftState::Confirmed)), video.clone());
        let plan = share_plan(&confirmed).unwrap();
        assert_eq!(plan.text, "報告文");
        assert_eq!(
            plan.file,
            Some(ShareFile {
                name: "tp1-ab.mp4".into(),
                content_type: "video/mp4".into(),
                size_bytes: 12_345_678,
            })
        );

        assert_eq!(
            share_plan(&post(
                Some(draft("報告文", DraftState::Draft)),
                video.clone()
            )),
            None
        );
        assert_eq!(share_plan(&post(None, video)), None);

        // 文字だけの投稿は、ファイルなしで共有する。
        let text_only = post(Some(draft("報告文", DraftState::Confirmed)), None);
        assert_eq!(share_plan(&text_only).unwrap().file, None);
    }

    #[test]
    fn empty_first_post_is_hidden_but_a_draft_keeps_it() {
        assert!(!has_content(&post(None, None)));
        assert!(has_content(&post(None, Some(video(1)))));
        assert!(has_content(&post(
            Some(draft("報告文", DraftState::Draft)),
            None
        )));
    }

    #[test]
    fn a_session_starts_threads_in_the_channel_it_is_bound_to() {
        let session = SessionId("s1".into());
        let project = ProjectId("demo".into());
        let track = deck_api::TrackId("tr1".into());
        let bind = |session: &SessionId, target| WorkBinding {
            target,
            session: session.clone(),
        };
        let work = deck_api::WorkRef {
            project: project.clone(),
            repo: deck_api::RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: deck_api::IssueNumber(1),
        };
        let channel = Some((project.clone(), ChannelRef::Project(project.clone())));

        assert_eq!(session_channel(&[], &[], &session), None);
        let others = [bind(
            &SessionId("s2".into()),
            BindingTarget::Project(project.clone()),
        )];
        assert_eq!(session_channel(&others, &[], &session), None);

        let to_work = [bind(&session, BindingTarget::Work(work))];
        assert_eq!(session_channel(&to_work, &[], &session), channel);

        // 一覧にない Track は企画が分からないので使わない。
        let to_track = [bind(&session, BindingTarget::Track(track.clone()))];
        assert_eq!(session_channel(&to_track, &[], &session), None);

        let cards = [TrackCard::unobserved(deck_api::Track {
            id: track.clone(),
            project: project.clone(),
            title: "一つめ".into(),
            column: deck_api::Column::Todo,
            priority: None,
            tags: Vec::new(),
            links: Vec::new(),
            created_at: at(),
            updated_at: at(),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        })];
        // 作業と Track の両方に紐づいていれば、Track のチャンネルにする。
        let both = [to_work[0].clone(), to_track[0].clone()];
        assert_eq!(
            session_channel(&both, &cards, &session),
            Some((project.clone(), ChannelRef::Track(track)))
        );
    }

    #[test]
    fn sizes_use_decimal_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1_500), "2 KB");
        assert_eq!(format_size(850_000), "850 KB");
        assert_eq!(format_size(12_345_678), "12.3 MB");
        assert_eq!(format_size(200 * 1024 * 1024), "209.7 MB");
    }
}
