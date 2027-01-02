//! 手元の状態。スナップショットに出来事を当てて、サービスと同じ内容に保つ。
//!
//! ブラウザにも通信にも依存しないので、native の試験で確かめる。

use std::borrow::Cow;

use deck_api::{
    ApprovalMode, AttentionItem, AttentionStatus, Column, ContentBlock, DeckEvent, EventEnvelope,
    GitHubItem, IdleProject, ProjectId, ProjectSummary, Rev, STEP_TOOLS, SaidKind, SourceStatus,
    StateSnapshot, Timestamp, Track, TrackCard,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;

/// 出来事を当てた結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// 手元の状態が進んだ。
    Changed,
    /// すでに反映した版以前の出来事。何もしない。
    Stale,
    /// 続きを受けられない（`Gap`）。全体を取り直す。
    Resync,
}

/// この出来事で、看板のカードの計算した欄（状態、新しさ、判断待ち、PR、並び）が変わりうるか。
/// 計算した欄は出来事で届かないので、当てたあとに全体を取り直す。
pub fn changes_cards(event: &DeckEvent) -> bool {
    matches!(
        event,
        DeckEvent::TrackUpdated(_)
            | DeckEvent::WorkUpdated(_)
            | DeckEvent::SessionUpdated(_)
            | DeckEvent::BindingAdded(_)
            | DeckEvent::BindingRemoved(_)
            | DeckEvent::SourceUpdated(_)
            | DeckEvent::AttentionOpened(_)
            | DeckEvent::AttentionResolved(_)
    )
}

/// この出来事で、人に向けた最新の発言（[`StateSnapshot::said`]、未読の印）が変わりうるか。サービスが
/// 計算する欄なので、当てたあとに全体を取り直す。数えうる発言（節目の知らせと bot の本文だけの発言）の
/// ときだけにし、ツールの呼び出しや結果のたびには取り直さない。
pub fn changes_said(event: &DeckEvent) -> bool {
    matches!(
        event,
        DeckEvent::MessageAppended(message)
            if matches!(message.said_kind(), SaidKind::Notice | SaidKind::Text)
    )
}

/// 結果を待つ手順の道具の呼び出し（#1226）。手順の一覧（[`StateSnapshot::steps`]）はサービスが計算する欄で、
/// 呼び出しの結果が届いたときに変わる。結果にはツールの名前がないので、呼び出しの ID を覚えておいて見分ける。
#[derive(Debug, Default)]
pub struct StepCalls(Vec<String>);

/// 覚えておく呼び出しの数。結果が届かないまま止まったものが増え続けないようにする。
const MAX_STEP_CALLS: usize = 100;

impl StepCalls {
    /// 届いた出来事で、手順の一覧が変わりうるか。変わりうるなら、当てたあとに全体を取り直す。
    pub fn changes_steps(&mut self, event: &DeckEvent) -> bool {
        let DeckEvent::MessageAppended(message) = event else {
            return false;
        };
        let mut changes = false;
        for block in &message.blocks {
            match block {
                ContentBlock::ToolUse(tool)
                    if message.parent_tool_use_id.is_none()
                        && STEP_TOOLS.contains(&tool.name.as_str()) =>
                {
                    if self.0.len() == MAX_STEP_CALLS {
                        self.0.remove(0);
                    }
                    self.0.push(tool.tool_use_id.clone());
                }
                ContentBlock::ToolResult(result) => {
                    if let Some(at) = self.0.iter().position(|id| *id == result.tool_use_id) {
                        self.0.remove(at);
                        changes = true;
                    }
                }
                _ => {}
            }
        }
        changes
    }
}

/// 同じ識別のものがあれば置き換え、なければ末尾に足す。
fn upsert<T>(items: &mut Vec<T>, item: T, same: impl Fn(&T, &T) -> bool) {
    match items.iter_mut().find(|existing| same(existing, &item)) {
        Some(existing) => *existing = item,
        None => items.push(item),
    }
}

/// 企画を置き換える。操作の応答を、ストリームの出来事を待たずに画面へ出すためにも使う。
pub fn put_project(snapshot: &mut StateSnapshot, project: ProjectSummary) {
    upsert(&mut snapshot.projects, project, |a, b| a.id == b.id);
}

/// 設定のファイルから消したなどで使っていない企画（#2220）なら、そのわけ。
pub fn idle<'a>(snapshot: &'a StateSnapshot, id: &ProjectId) -> Option<&'a IdleProject> {
    let mut idle = snapshot.idle_projects.iter();
    idle.find(|p| p.project == *id)
}

/// 企画の一覧で Active の側に並べるか。
pub fn is_active(snapshot: &StateSnapshot, project: &ProjectSummary) -> bool {
    project.active && idle(snapshot, &project.id).is_none()
}

/// 取得元の状態を置き換える。最終取得の時刻だけが変わったときは出来事が来ないので、
/// 更新の操作の応答も当てる。
pub fn put_source(snapshot: &mut StateSnapshot, status: SourceStatus) {
    upsert(&mut snapshot.sources, status, |a, b| a.source == b.source);
}

/// Track を置き換え、つないでいる（いた）Issue の作業の列もそろえる。作業の列はつないだ Track の列
/// （なければ Idea）で、Track だけが動いたときに `WorkUpdated` は流れない（deck-service の
/// `service/work_column.rs`、#775）。
///
/// Done の作業は変えない。閉じた Issue は Track がどの列でも Done で、開いた Issue が Done の Track に
/// いるだけなのかは手元では見分けられない。Track の出来事のあとは全体を取り直す（[`changes_cards`]）ので、
/// 開いていればそこで直る。
fn put_track(snapshot: &mut StateSnapshot, track: Track) {
    let linked = |track: &Track| -> Vec<GitHubItem> {
        let items = track.links.iter().filter_map(|link| link.item.github());
        items.cloned().collect()
    };
    let mut touched = linked(&track);
    if let Some(before) = snapshot.tracks.iter().find(|c| c.track.id == track.id) {
        touched.extend(linked(&before.track));
    }
    TrackCard::apply_update(&mut snapshot.tracks, track);
    if touched.is_empty() {
        return;
    }
    let StateSnapshot { works, tracks, .. } = snapshot;
    for work in works.iter_mut().filter(|w| w.column != Column::Done) {
        let item = GitHubItem::new(work.work.repo.clone(), work.work.issue);
        if !touched.contains(&item) {
            continue;
        }
        work.column = tracks
            .iter()
            .find(|card| {
                let mut items = card.track.links.iter().filter_map(|l| l.item.github());
                items.any(|linked| *linked == item)
            })
            .map_or(Column::Idea, |card| card.track.column);
    }
}

/// 開いている判断待ちだけを一覧に残す。
fn put_attention(snapshot: &mut StateSnapshot, item: AttentionItem) {
    if item.status == AttentionStatus::Open {
        upsert(&mut snapshot.attention, item, |a, b| a.id == b.id);
    } else {
        snapshot.attention.retain(|a| a.id != item.id);
    }
}

/// `snapshot` に出来事を1件当てる。
pub fn apply(snapshot: &mut StateSnapshot, envelope: EventEnvelope) -> Applied {
    // キューとレビューの件は看板のバッジにも効き、バッジはサービスが計算するので、取り直す。
    if matches!(
        envelope.event,
        DeckEvent::Gap(_) | DeckEvent::MergeQueueUpdated(_) | DeckEvent::PrReviewUpdated(_)
    ) {
        return Applied::Resync;
    }
    // 途中経過の文字（`MessageDelta`）は版を進めずに届く。反映済みの版以前は読み飛ばす。
    if envelope.rev <= snapshot.rev {
        return Applied::Stale;
    }
    snapshot.rev = envelope.rev;
    snapshot.generated_at = snapshot.generated_at.max(envelope.at);
    match envelope.event {
        DeckEvent::ProjectUpdated(project) => put_project(snapshot, project),
        DeckEvent::WorkUpdated(work) => {
            upsert(&mut snapshot.works, work, |a, b| a.work == b.work);
        }
        DeckEvent::TrackUpdated(track) => put_track(snapshot, track),
        // snapshot には自動の企画だけを置く（手動は既定）。
        DeckEvent::IdeaIssueSettingUpdated(setting) => {
            let settings = &mut snapshot.idea_issue_settings;
            settings.retain(|s| s.project != setting.project);
            if setting.mode == ApprovalMode::Auto {
                settings.push(setting);
            }
        }
        DeckEvent::SessionUpdated(session) => {
            upsert(&mut snapshot.sessions, session, |a, b| a.id == b.id);
        }
        DeckEvent::BindingAdded(binding) => upsert(&mut snapshot.bindings, binding, |a, b| a == b),
        DeckEvent::BindingRemoved(binding) => snapshot.bindings.retain(|b| *b != binding),
        DeckEvent::SourceUpdated(status) => put_source(snapshot, status),
        DeckEvent::AttentionOpened(item) => put_attention(snapshot, item),
        DeckEvent::AttentionResolved(resolved) => {
            snapshot.attention.retain(|a| a.id != resolved.id);
        }
        DeckEvent::DotApprovalUpdated(approval) => {
            snapshot
                .dot_approvals
                .retain(|a| a.project != approval.project);
            // すべて「自動」に戻した企画は、一覧に持たない。
            if !approval.manual.is_empty() {
                snapshot.dot_approvals.push(approval);
            }
        }
        DeckEvent::AgentSettingsUpdated(settings) => {
            // モデルも推論の強さも指定しない設定は、消したことを表す。
            if settings.is_empty() {
                snapshot
                    .agent_settings
                    .retain(|s| s.target != settings.target);
            } else {
                upsert(&mut snapshot.agent_settings, settings, |a, b| {
                    a.target == b.target
                });
            }
        }
        // 版だけ進める。この画面に出ない出来事と、知らない種類（読めなかったもの）は呼び出し側で捨てる。
        DeckEvent::MessageAppended(_)
        | DeckEvent::MessageDelta(_)
        | DeckEvent::TurnFinished(_)
        | DeckEvent::TimelineAppended(_)
        | DeckEvent::ReportPosted(_)
        | DeckEvent::ThreadCreated(_)
        | DeckEvent::ThreadPostAdded(_)
        | DeckEvent::ThreadPostDraftUpdated(_)
        | DeckEvent::ThreadSessionStarted(_)
        | DeckEvent::MergeQueueUpdated(_)
        | DeckEvent::PrReviewUpdated(_)
        | DeckEvent::Gap(_) => {}
    }
    Applied::Changed
}

/// SSE の `data:` を読む。知らない `kind` などで読めないものは `None`（読み飛ばす）。
///
/// `DeckEvent` の derive した読み取りは使わない。隣接タグ（`kind`・`data`）の derive は、`data` が `kind`
/// より先に来たときのために、中の型すべてを一度ためてから読む道（serde の `Content`）を作り、WASM の最初に
/// 読む分を大きくする（#520、docs/wasm-size.md）。ここでは `data` を手を付けずに取っておき、`kind` を見て
/// から中の型を直接読む。順番によらず読めるので、受け取れるものは derive と同じ。
pub fn parse_event(data: &str) -> Option<EventEnvelope> {
    #[derive(Deserialize)]
    struct Envelope<'a> {
        rev: Rev,
        at: Timestamp,
        #[serde(borrow)]
        event: Event<'a>,
    }
    #[derive(Deserialize)]
    struct Event<'a> {
        #[serde(borrow)]
        kind: Cow<'a, str>,
        #[serde(borrow)]
        data: &'a RawValue,
    }
    let raw: Envelope = serde_json::from_str(data).ok()?;
    Some(EventEnvelope {
        rev: raw.rev,
        at: raw.at,
        event: event_of(&raw.event.kind, raw.event.data.get())?,
    })
}

/// `DeckEvent` の種類（`kind`）の一覧。[`event_of`] が読めるもの。試験でスキーマと突き合わせる。
pub const EVENT_KINDS: [&str; 24] = [
    "project_updated",
    "work_updated",
    "session_updated",
    "binding_added",
    "binding_removed",
    "message_appended",
    "message_delta",
    "turn_finished",
    "attention_opened",
    "attention_resolved",
    "timeline_appended",
    "gap",
    "source_updated",
    "agent_settings_updated",
    "dot_approval_updated",
    "report_posted",
    "thread_created",
    "thread_post_added",
    "thread_post_draft_updated",
    "track_updated",
    "thread_session_started",
    "idea_issue_setting_updated",
    "merge_queue_updated",
    "pr_review_updated",
];

/// 種類と `data` の JSON から出来事を作る。知らない種類や読めない中身は `None`。
fn event_of(kind: &str, data: &str) -> Option<DeckEvent> {
    fn read<T: DeserializeOwned>(data: &str, wrap: fn(T) -> DeckEvent) -> Option<DeckEvent> {
        serde_json::from_str(data).ok().map(wrap)
    }
    match kind {
        "project_updated" => read(data, DeckEvent::ProjectUpdated),
        "work_updated" => read(data, DeckEvent::WorkUpdated),
        "session_updated" => read(data, DeckEvent::SessionUpdated),
        "binding_added" => read(data, DeckEvent::BindingAdded),
        "binding_removed" => read(data, DeckEvent::BindingRemoved),
        "message_appended" => read(data, DeckEvent::MessageAppended),
        "message_delta" => read(data, DeckEvent::MessageDelta),
        "turn_finished" => read(data, DeckEvent::TurnFinished),
        "attention_opened" => read(data, DeckEvent::AttentionOpened),
        "attention_resolved" => read(data, DeckEvent::AttentionResolved),
        "timeline_appended" => read(data, DeckEvent::TimelineAppended),
        "gap" => read(data, DeckEvent::Gap),
        "source_updated" => read(data, DeckEvent::SourceUpdated),
        "agent_settings_updated" => read(data, DeckEvent::AgentSettingsUpdated),
        "dot_approval_updated" => read(data, DeckEvent::DotApprovalUpdated),
        "report_posted" => read(data, DeckEvent::ReportPosted),
        "thread_created" => read(data, DeckEvent::ThreadCreated),
        "thread_post_added" => read(data, DeckEvent::ThreadPostAdded),
        "thread_post_draft_updated" => read(data, DeckEvent::ThreadPostDraftUpdated),
        "track_updated" => read(data, DeckEvent::TrackUpdated),
        "thread_session_started" => read(data, DeckEvent::ThreadSessionStarted),
        "idea_issue_setting_updated" => read(data, DeckEvent::IdeaIssueSettingUpdated),
        "merge_queue_updated" => read(data, DeckEvent::MergeQueueUpdated),
        "pr_review_updated" => read(data, DeckEvent::PrReviewUpdated),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AgentSettings, AttentionId, AttentionKind, Column, Gap, IssueNumber, LinkOrigin, ProjectId,
        ProjectSummary, RepoRef, Rev, SettingsTarget, Timestamp, TrackId, TrackItem, TrackLink,
        WorkRef, WorkSummary,
    };

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn snapshot() -> StateSnapshot {
        StateSnapshot {
            rev: Rev(10),
            generated_at: at(1_000),
            projects: vec![],
            works: vec![],
            sessions: vec![],
            bindings: vec![],
            attention: vec![],
            sources: vec![],
            agent_settings: vec![],
            tracks: vec![],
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

    fn project(id: &str, name: &str) -> ProjectSummary {
        ProjectSummary {
            id: ProjectId(id.into()),
            name: name.into(),
            column: Column::InProgress,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![],
            updated_at: None,
        }
    }

    fn work(project: &str, issue: u32, column: Column) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId(project.into()),
                repo: RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                issue: IssueNumber(issue),
            },
            title: format!("作業 {issue}"),
            column,
            priority: None,
            tags: vec![],
            pr: None,
            updated_at: None,
        }
    }

    fn envelope(rev: i64, event: DeckEvent) -> EventEnvelope {
        EventEnvelope {
            rev: Rev(rev),
            at: at(2_000 + rev),
            event,
        }
    }

    fn attention(id: &str, status: AttentionStatus) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Decision,
            status,
            ask: "どちらにするか".into(),
            options: vec![],
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: at(1_500),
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

    #[test]
    fn adds_then_replaces_a_project() {
        let mut state = snapshot();
        let first = envelope(11, DeckEvent::ProjectUpdated(project("p1", "旧")));
        assert_eq!(apply(&mut state, first), Applied::Changed);
        assert_eq!(state.rev, Rev(11));
        assert_eq!(state.generated_at, at(2_011));

        let second = envelope(12, DeckEvent::ProjectUpdated(project("p1", "新")));
        assert_eq!(apply(&mut state, second), Applied::Changed);
        assert_eq!(state.projects.len(), 1);
        assert_eq!(state.projects[0].name, "新");
    }

    #[test]
    fn moves_a_work_to_another_column() {
        let mut state = snapshot();
        state.works.push(work("p1", 1, Column::Todo));
        let moved = envelope(11, DeckEvent::WorkUpdated(work("p1", 1, Column::Preview)));
        assert_eq!(apply(&mut state, moved), Applied::Changed);
        assert_eq!(state.works.len(), 1);
        assert_eq!(state.works[0].column, Column::Preview);
    }

    fn track(id: &str, column: Column, issues: &[u32]) -> Track {
        let link = |issue: &u32| TrackLink {
            item: TrackItem::Issue(GitHubItem::new(
                work("p1", *issue, column).work.repo,
                IssueNumber(*issue),
            )),
            origin: LinkOrigin::Auto,
        };
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p1".into()),
            title: id.into(),
            column,
            priority: None,
            tags: vec![],
            links: issues.iter().map(link).collect(),
            created_at: at(0),
            updated_at: at(0),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    fn columns(state: &StateSnapshot) -> Vec<Column> {
        state.works.iter().map(|w| w.column).collect()
    }

    /// Track だけが動いても `WorkUpdated` は来ないので、検索などに出す作業の列をここでそろえる。
    #[test]
    fn a_moved_track_moves_its_works_without_a_refetch() {
        let mut state = snapshot();
        state.works = (1..=3).map(|n| work("p1", n, Column::Idea)).collect();
        for (rev, track) in [
            (11, track("a", Column::Idea, &[1])),
            (12, track("b", Column::Idea, &[2])),
            (13, track("a", Column::Todo, &[1])),
        ] {
            let moved = envelope(rev, DeckEvent::TrackUpdated(track));
            assert_eq!(apply(&mut state, moved), Applied::Changed);
        }
        assert_eq!(columns(&state), [Column::Todo, Column::Idea, Column::Idea]);
        let found = crate::search::search(&state, "作業 1", 10);
        let issue = found.ordered().find(|hit| hit.title == "作業 1").unwrap();
        assert_eq!(issue.column, Some(Column::Todo));

        // つなぎ替えたら、外れた Issue は Idea に戻り、足した Issue は Track の列になる。
        let relinked = track("a", Column::Preview, &[3]);
        apply(&mut state, envelope(14, DeckEvent::TrackUpdated(relinked)));
        assert_eq!(
            columns(&state),
            [Column::Idea, Column::Idea, Column::Preview]
        );
        let mut archived = track("a", Column::Preview, &[3]);
        archived.archived_at = Some(at(1));
        apply(&mut state, envelope(15, DeckEvent::TrackUpdated(archived)));
        assert_eq!(columns(&state), [Column::Idea; 3]);
    }

    #[test]
    fn a_moved_track_leaves_closed_works_done() {
        let mut state = snapshot();
        state.works.push(work("p1", 1, Column::Done));
        for (rev, column) in [(11, Column::Done), (12, Column::Todo)] {
            let moved = track("a", column, &[1]);
            apply(&mut state, envelope(rev, DeckEvent::TrackUpdated(moved)));
            assert_eq!(columns(&state), [Column::Done]);
        }
    }

    #[test]
    fn refetches_cards_only_after_events_that_change_computed_fields() {
        let work = DeckEvent::WorkUpdated(work("p1", 1, Column::Todo));
        assert!(changes_cards(&work));
        let opened = DeckEvent::AttentionOpened(attention("a", AttentionStatus::Open));
        assert!(changes_cards(&opened));
        let project = DeckEvent::ProjectUpdated(project("p1", "企画"));
        assert!(!changes_cards(&project));
    }

    #[test]
    fn refetches_said_only_after_messages_that_may_count() {
        let message = |role: deck_api::MessageRole, text: &str| {
            DeckEvent::MessageAppended(deck_api::ConversationMessage {
                session: deck_api::SessionId("s".into()),
                seq: 1,
                role,
                blocks: vec![deck_api::ContentBlock::Text(deck_api::TextBlock {
                    text: text.into(),
                })],
                at: at(0),
                turn_id: None,
                uuid: None,
                parent_uuid: None,
                parent_tool_use_id: None,
                attachments: Vec::new(),
            })
        };
        use deck_api::MessageRole::{Assistant, User};
        assert!(changes_said(&message(Assistant, "直しました")));
        assert!(changes_said(&message(
            User,
            "［Deck からの作業の知らせ］終わりました"
        )));
        assert!(!changes_said(&message(User, "直して")));
        assert!(!changes_said(&message(Assistant, "")));
        assert!(!changes_said(&DeckEvent::ProjectUpdated(project(
            "p1", "企画"
        ))));
    }

    #[test]
    fn refetches_steps_when_the_result_of_a_step_tool_comes() {
        let message = |parent: Option<&str>, block: ContentBlock| {
            DeckEvent::MessageAppended(deck_api::ConversationMessage {
                session: deck_api::SessionId("s".into()),
                seq: 1,
                role: deck_api::MessageRole::Assistant,
                blocks: vec![block],
                at: at(0),
                turn_id: None,
                uuid: None,
                parent_uuid: None,
                parent_tool_use_id: parent.map(Into::into),
                attachments: Vec::new(),
            })
        };
        let call = |id: &str, name: &str| {
            ContentBlock::ToolUse(deck_api::ToolUseBlock {
                block_id: deck_api::BlockId(id.into()),
                tool_use_id: id.into(),
                name: name.into(),
                input_preview: "{}".into(),
                truncation: None,
            })
        };
        let result = |id: &str| {
            message(
                None,
                ContentBlock::ToolResult(deck_api::ToolResultBlock {
                    block_id: deck_api::BlockId(format!("{id}:result")),
                    tool_use_id: id.into(),
                    is_error: false,
                    preview: String::new(),
                    truncation: None,
                }),
            )
        };
        let mut calls = StepCalls::default();
        for name in STEP_TOOLS {
            assert!(!calls.changes_steps(&message(None, call("a", name))));
            assert!(calls.changes_steps(&result("a")), "{name}");
            assert!(!calls.changes_steps(&result("a")), "{name}");
        }
        // サブエージェントの中の呼び出しと、ほかのツールでは取り直さない。
        assert!(!calls.changes_steps(&message(Some("agent"), call("b", "TaskCreate"))));
        assert!(!calls.changes_steps(&message(None, call("c", "Bash"))));
        assert!(!calls.changes_steps(&result("b")) && !calls.changes_steps(&result("c")));
        // 結果の届かない呼び出しは、古いものから忘れる。
        for i in 0..=MAX_STEP_CALLS {
            calls.changes_steps(&message(None, call(&i.to_string(), "TaskUpdate")));
        }
        assert!(!calls.changes_steps(&result("0")));
        assert!(calls.changes_steps(&result("1")));
    }

    #[test]
    fn skips_events_at_or_below_the_current_rev() {
        let mut state = snapshot();
        let old = envelope(10, DeckEvent::ProjectUpdated(project("p1", "古い")));
        assert_eq!(apply(&mut state, old), Applied::Stale);
        assert!(state.projects.is_empty());
        assert_eq!(state.rev, Rev(10));
    }

    #[test]
    fn gap_asks_for_a_full_fetch_without_touching_the_state() {
        let mut state = snapshot();
        let gap = envelope(
            11,
            DeckEvent::Gap(Gap {
                since: Rev(3),
                reason: "古すぎる".into(),
            }),
        );
        assert_eq!(apply(&mut state, gap), Applied::Resync);
        assert_eq!(state, snapshot());
    }

    #[test]
    fn keeps_only_open_attention() {
        let mut state = snapshot();
        let open = envelope(
            11,
            DeckEvent::AttentionOpened(attention("a1", AttentionStatus::Open)),
        );
        assert_eq!(apply(&mut state, open), Applied::Changed);
        assert_eq!(state.attention.len(), 1);

        let answered = envelope(
            12,
            DeckEvent::AttentionOpened(attention("a1", AttentionStatus::Answered)),
        );
        assert_eq!(apply(&mut state, answered), Applied::Changed);
        assert!(state.attention.is_empty());
    }

    #[test]
    fn replaces_then_removes_agent_settings() {
        let mut state = snapshot();
        let setting = |model: Option<&str>| AgentSettings {
            target: SettingsTarget::Project(ProjectId("p1".into())),
            model: model.map(Into::into),
            effort: None,
        };
        let saved = |model| DeckEvent::AgentSettingsUpdated(setting(model));

        apply(&mut state, envelope(11, saved(Some("sonnet"))));
        apply(&mut state, envelope(12, saved(Some("opus"))));
        assert_eq!(state.agent_settings, [setting(Some("opus"))]);

        apply(&mut state, envelope(13, saved(None)));
        assert!(state.agent_settings.is_empty());
    }

    #[test]
    fn parses_events_and_skips_unknown_kinds() {
        let known = r#"{"rev":11,"at":"2026-12-02T00:00:00Z","event":{"kind":"gap","data":{"since":3,"reason":"x"}}}"#;
        assert!(parse_event(known).is_some());
        let unknown = r#"{"rev":12,"at":"2026-12-02T00:00:00Z","event":{"kind":"from_the_future","data":{}}}"#;
        assert!(parse_event(unknown).is_none());
        assert!(parse_event("not json").is_none());
    }

    #[test]
    fn reads_the_same_events_as_the_derive() {
        let events = [
            envelope(1, DeckEvent::ProjectUpdated(project("p", "企画"))),
            envelope(2, DeckEvent::WorkUpdated(work("p", 3, Column::Todo))),
            envelope(
                3,
                DeckEvent::AttentionOpened(attention("a", AttentionStatus::Open)),
            ),
            envelope(
                4,
                DeckEvent::Gap(Gap {
                    since: Rev(1),
                    reason: "x".into(),
                }),
            ),
        ];
        for event in events {
            let text = serde_json::to_string(&event).unwrap();
            assert_eq!(parse_event(&text), Some(event.clone()));
            // `data` が `kind` より先でも読める（derive と同じ）。
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            let reordered = format!(
                r#"{{"event":{{"data":{},"kind":{}}},"at":{},"rev":{}}}"#,
                value["event"]["data"], value["event"]["kind"], value["at"], value["rev"]
            );
            assert_eq!(parse_event(&reordered), Some(event));
        }
        let broken =
            r#"{"rev":5,"at":"2026-12-02T00:00:00Z","event":{"kind":"gap","data":{"since":"x"}}}"#;
        assert!(parse_event(broken).is_none());
    }

    #[test]
    fn every_kind_in_the_schema_is_read() {
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../schema/api/EventEnvelope.schema.json"
        ))
        .unwrap();
        let kinds: Vec<&str> = schema["$defs"]["DeckEvent"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|variant| variant["properties"]["kind"]["const"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, EVENT_KINDS);
    }
}
