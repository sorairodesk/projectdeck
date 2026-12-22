//! おやすみモード（#412）の夜に、やり直せる判断待ちへ Deck が答える。どれに答えるかは
//! `docs/overnight-mode.md` の表（利用者が確かめたもの）どおりにする。
//!
//! 定期整理（[`Service::tick_coordinators`]）が、期限の整理のあとに開いている判断待ちを見て、表で
//! 「決める」ものだけに、利用者が答えたときと同じ道（[`Service::answer_attention_locked`]）で答える。
//! 関門の確かめは利用者の答えと同じに通る。答えた判断待ちは `overnight.json` に残し、朝のまとめの
//! `decided` に載せる。
//!
//! 決めるもの:
//!
//! - 作業セッションの権限の確認のうち、読み取りと元に戻せる書き込み：その1回だけ許可する。
//! - dot の書き込みのうち、Idea の列に Track を作る、Idea の外で Track を動かす、採用した
//!   Track（Todo・作業中・Preview）の Issue の作業を始める、同じ企画の作業のセッションに送る、採用していない Track に Issue を作る、
//!   Deck の名義で立てた Issue に Idea の精査を書く：許可する。
//! - 再起動のあとの再開：再開する（セッションへの知らせは「おやすみモードで再開した」と書く）。
//!
//! - dot・クラウドのエージェントの質問のうち、頼んだ側が「やり直せる」の印（`ask_user` の
//!   `reversible`）を付けた、推す案のある選択肢の問い：推す案を選ぶ。
//!
//! ほかは決めない（分からないものも決めない）。

use std::collections::HashSet;

use deck_agent::AgentRuntime;
use deck_api::*;
use deck_store::{CoordinatorRecord, StoredState};

use super::cloud::is_cloud_ask;
use super::dot_writes::{DotWrite, adopted_work, same_repo};
use super::{Service, is_dot_ask, is_dot_write, lock, merge_queue, restart_permission};

/// おやすみモードで答えるときの再送の鍵の頭。判断待ちごとに1つ。
const OVERNIGHT_KEY_PREFIX: &str = "deck-overnight:";

/// 作業セッションの権限の確認の ID の頭（deck-agent の `machine.rs`）。
const PERMISSION_PREFIX: &str = "permission:";

impl Service {
    /// おやすみモードの夜なら、表で「決める」判断待ちに答える。定期整理から、`runtime` のロックを
    /// 持ったまま呼ぶ。
    pub(crate) fn decide_overnight(&self, runtime: &mut dyn AgentRuntime) {
        if !self.is_overnight() {
            return;
        }
        let read = {
            let inner = lock(&self.inner);
            inner
                .store
                .state()
                .and_then(|state| Ok((state, inner.store.coordinators()?)))
        };
        let (state, dots) = match read {
            Ok(read) => read,
            Err(error) => {
                eprintln!("deck-service: 判断待ちを読めない: {error}");
                return;
            }
        };
        let decided = self.overnight_decided_ids();
        let seen = Seen {
            state: &state,
            dots: &dots,
            decided: &decided,
        };
        for item in &state.open_attention {
            // 答えたものは、閉じる出来事が届く前でも二度は答えない。答えられなかったものも、同じ夜には
            // 答え直さない。
            if item.status != AttentionStatus::Open
                || self.decided_overnight(&item.id)
                || self.tried_overnight(&item.id)
            {
                continue;
            }
            let Some(answer) = overnight_answer(item, &seen) else {
                continue;
            };
            // 見回りの途中で夜が終わったら、そこでやめる。
            if !self.is_overnight() {
                return;
            }
            let now = self.clock.now();
            // 答えたあとの知らせ（再開の文）が記録を見るので、先に残す。
            self.record_overnight_decision(&item.id, now);
            let request = AnswerRequest {
                answer,
                idempotency_key: IdempotencyKey(format!("{OVERNIGHT_KEY_PREFIX}{}", item.id.0)),
                approval: None,
            };
            // この答えで閉じたら、おやすみモードで Deck が決めた判断として控えを残す（#246）。
            let _deciding = self.deciding(&item.id, super::decision_packs::DecidedBy::Overnight);
            if let Err(error) = self.answer_attention_locked(runtime, &item.id, request, None) {
                self.answer_failed(&item.id, now, &error);
            }
        }
    }
}

impl Service {
    /// おやすみモードの答えが `Err` で返ったあとの片付け。
    ///
    /// - まだ開いている：答えは届いていない。記録を消し、同じ夜には答え直さない。
    /// - `at` より後に閉じた：答えは閉じたが、その後（再開の知らせなど）が失敗した。Deck が決めたものとして
    ///   記録を残す。
    /// - `at` より前に閉じた：利用者が先に答えた。記録を消す。
    fn answer_failed(&self, id: &AttentionId, at: Timestamp, error: &ApiError) {
        let item = lock(&self.inner).store.attention(id).ok();
        let closed_after = item.as_ref().and_then(|item| {
            (item.status != AttentionStatus::Open)
                .then(|| item.resolved_at.is_some_and(|resolved| resolved >= at))
        });
        match closed_after {
            Some(true) => {}
            Some(false) => {
                self.forget_overnight_decision(id);
                return;
            }
            None => {
                self.forget_overnight_decision(id);
                self.mark_overnight_tried(id);
            }
        }
        eprintln!(
            "deck-service: おやすみモードで判断待ち {id} に答えられない: {}",
            error.message
        );
    }
}

/// おやすみモードで Deck が決めた判断 `item` の戻し方（朝のまとめの `undo`）。書けなければ `None`。
pub(super) fn undo_hint(item: &AttentionItem, state: &StoredState) -> Option<String> {
    let track_title = |id: &TrackId| {
        state
            .tracks
            .iter()
            .find(|t| &t.id == id)
            .map(|t| t.title.clone())
    };
    if restart_permission::is_restart_ask(&item.id) {
        return Some(
            "再開したセッションは、いらなければ止めてください。止めても、それまでの作業はブランチに残ります。"
                .into(),
        );
    }
    if is_dot_ask(&item.id) {
        return Some(
            "dot に、選んだ案を取り消して別の案で進めるよう伝えてください（dot はやり直せる問いとして出しています）。"
                .into(),
        );
    }
    if is_cloud_ask(&item.id) {
        return Some(
            "クラウドのエージェントに、選んだ案を取り消して別の案で進めるよう伝えてください（やり直せる問いとして出しています）。"
                .into(),
        );
    }
    if is_dot_write(&item.id) {
        let preview = &item.permission.as_ref()?.input_preview;
        let write: DotWrite = serde_json::from_str(preview).ok()?;
        return Some(match write {
            DotWrite::CreateTrack { title, .. } => format!(
                "Track「{title}」は Idea の列に作っただけで、bot は拾いません。いらなければ、つないだ Issue を見送りにしてください（Issue がなければ Done に動かします。Done は終わった扱いになり、この Track を待っている Track が動き出すことがあります）。"
            ),
            DotWrite::MoveTrack {
                title, from, to, ..
            } => format!(
                "Track「{title}」を{}から{}に動かしました。戻すなら{}に動かしてください。",
                column_name(from),
                column_name(to),
                column_name(from)
            ),
            DotWrite::StartSession { track, .. } => format!(
                "Track「{}」の作業を始めました。いらなければ作業のセッションを止め、できた PR があれば閉じてください。",
                track_title(&track).unwrap_or_else(|| track.0.clone())
            ),
            DotWrite::SendMessage { session, .. } => format!(
                "作業のセッション{}に dot の指示を送りました。取り消すなら、そのセッションに前の指示に戻るよう伝えてください。",
                session_label(&session, state)
            ),
            DotWrite::CreateIssue { title, .. } => format!(
                "Issue「{title}」を立てました。いらなければ GitHub で閉じてください（立てたときの通知はもう届いています。Track につないだ Issue を閉じると、Track が Done に動くことがあります）。"
            ),
            DotWrite::ReviewIdea { issues, .. } => format!(
                "Idea の精査のコメントを {} 件の Issue に書きました。勧めに従う必要はなく、いらなければ GitHub でコメントを消してください。",
                issues.len()
            ),
            DotWrite::EnqueuePr { .. } | DotWrite::ReportDeckIssue { .. } => return None,
        });
    }
    if item.id.0.starts_with(PERMISSION_PREFIX) {
        let tool = item
            .permission
            .as_ref()
            .map_or("操作", |p| p.tool_name.as_str());
        return Some(match item.risk {
            Some(RiskTier::Read) => format!("読み取り（{tool}）だけなので、戻すものはありません。"),
            _ => format!(
                "作業のセッションの {tool} を1回だけ許可しました。コミット前の変更は git restore で捨て、コミットや push のあとは、その作業のブランチで git revert で戻せます。"
            ),
        });
    }
    None
}

/// 作業のセッションの、利用者が読む呼び名（「「名前」」か、つないだ Track の名前。なければ ID）。
fn session_label(session: &SessionId, state: &StoredState) -> String {
    let named = state
        .sessions
        .iter()
        .find(|s| &s.id == session)
        .and_then(|s| s.name.clone());
    let track = || {
        state.bindings.iter().find_map(|b| match &b.target {
            BindingTarget::Track(id) if &b.session == session => state
                .tracks
                .iter()
                .find(|t| &t.id == id)
                .map(|t| format!("（Track「{}」）", t.title)),
            _ => None,
        })
    };
    named
        .map(|name| format!("「{name}」"))
        .or_else(track)
        .unwrap_or_else(|| format!(" {session} "))
}

/// 列の名前（利用者が読む文）。
fn column_name(column: Column) -> &'static str {
    match column {
        Column::Idea => "Idea",
        Column::Todo => "Todo",
        Column::InProgress => "作業中",
        Column::Preview => "Preview",
        Column::Done => "Done",
    }
}

/// 決めるのに読むもの。
struct Seen<'a> {
    state: &'a StoredState,
    dots: &'a [CoordinatorRecord],
    /// おやすみモードで Deck が答えた判断待ち（今の夜と最後の夜の分）。
    decided: &'a HashSet<AttentionId>,
}

impl Seen<'_> {
    fn decided(&self, id: &AttentionId) -> bool {
        self.decided.contains(id)
    }
}

/// 表で「決める」判断待ちへの答え。決めないものは `None`。
fn overnight_answer(item: &AttentionItem, seen: &Seen) -> Option<AttentionAnswer> {
    if restart_permission::is_restart_ask(&item.id) {
        // 再開できずに出し直した問いには答えない（夜のあいだ、見回りのたびに再開を試し続けないように）。
        let reissued = item
            .replaces
            .as_ref()
            .is_some_and(restart_permission::is_restart_ask);
        // 先頭の選択肢が再開（`restart_permission::OPTIONS`）。
        return (!reissued && item.options.len() == restart_permission::OPTIONS.len()).then(|| {
            AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0],
                edits: None,
            })
        });
    }
    // dot とクラウドのエージェントの質問は、頼んだ側が「やり直せる」の印（`ask_user` の `reversible`）を
    // 付けた、推す案のある選択肢の問いだけ、推す案で答える。
    if is_dot_ask(&item.id) || is_cloud_ask(&item.id) {
        // 夜に答えた問いを出し直したものには答えない（不具合で出し直し続ける dot を、見回りのたびに
        // 起こし続けないように）。
        if item.replaces.as_ref().is_some_and(|old| seen.decided(old)) {
            return None;
        }
        let recommended = item.recommended?;
        let marked = item.risk == Some(RiskTier::ReversibleWrite);
        return (marked
            && item.kind == AttentionKind::Decision
            && (recommended as usize) < item.options.len())
        .then(|| {
            AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![recommended],
                edits: None,
            })
        });
    }
    if item.kind != AttentionKind::Permission {
        return None;
    }
    let allow_once = || {
        AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: None,
            edited_risk: None,
        })
    };
    if is_dot_write(&item.id) {
        let preview = &item.permission.as_ref()?.input_preview;
        let write: DotWrite = serde_json::from_str(preview).ok()?;
        return dot_write_allowed(&write, item, seen).then(allow_once);
    }
    if item.id.0.starts_with(PERMISSION_PREFIX)
        && matches!(item.risk, Some(RiskTier::Read | RiskTier::ReversibleWrite))
    {
        return Some(allow_once());
    }
    None
}

/// dot の書き込みの承認待ちが、許可してもやり直せるもの（表で「決める」もの）か。窓口（Duet・Muse）から
/// 答えてよいかの線にも同じ表を使う（`cloud/answer_line.rs`、#791）。
pub(super) fn undoable_dot_write(
    item: &AttentionItem,
    state: &StoredState,
    dots: &[CoordinatorRecord],
) -> bool {
    let write = item
        .permission
        .as_ref()
        .and_then(|p| serde_json::from_str::<DotWrite>(&p.input_preview).ok());
    let seen = Seen {
        state,
        dots,
        decided: &HashSet::new(),
    };
    write.is_some_and(|write| dot_write_allowed(&write, item, &seen))
}

/// dot の書き込みのうち、夜に許可するものか。
fn dot_write_allowed(write: &DotWrite, item: &AttentionItem, seen: &Seen) -> bool {
    let state = seen.state;
    let track = |id: &TrackId| state.tracks.iter().find(|t| &t.id == id);
    match write {
        // 採用（Idea から先の列）は利用者だけが決める。Idea の列に作るものだけ。
        DotWrite::CreateTrack { column, .. } => *column == Column::Idea,
        // Idea から出すのは採用なので許可しない。Idea に戻すのは許可する（採用をやめる側）。
        DotWrite::MoveTrack {
            track: id, from, ..
        } => *from != Column::Idea && track(id).is_some_and(|t| t.column == *from),
        DotWrite::StartSession { work, .. } => adopted_work(state, work),
        DotWrite::SendMessage { session, .. } => sends_to_own_work(item, session, seen),
        // Deck の不具合の報告は、ほかの企画から公開の場所に出るので、利用者が全文を見て決める（#796）。
        DotWrite::ReportDeckIssue { .. } => false,
        // 採用した Track に足す Issue は採用でもあるので、利用者が決める。
        DotWrite::CreateIssue {
            track: Some(id), ..
        } => track(id).is_some_and(|t| !merge_queue::adopted_column(t.column)),
        DotWrite::CreateIssue { track: None, .. } => true,
        // 外の人が立てた Issue に夜中に勧めを書かない。Deck が知っていて、外の人の Issue でないものだけ。
        // `outside_author` が None なのは、Deck の名義が書いたか、名義か書いた人が読めないとき。Idea の
        // 精査（`deck-sources` の github.rs）と同じく、Deck の Issue として扱う。
        DotWrite::ReviewIdea { issues, .. } => {
            let project = dot_project(item, seen.dots);
            !issues.is_empty()
                && issues.iter().all(|issue| {
                    state.works.iter().any(|w| {
                        same_repo(&w.work.repo, issue.repo())
                            && w.work.issue == issue.number()
                            && w.outside_author.is_none()
                            && project.as_ref().is_none_or(|p| &w.work.project == p)
                    })
                })
        }
        // マージキューは本番が追うブランチが見えないので、朝まで待たせる。
        DotWrite::EnqueuePr { .. } => false,
    }
}

/// 送り先が、頼んだ dot の企画の作業（Work）のセッションか。
fn sends_to_own_work(item: &AttentionItem, session: &SessionId, seen: &Seen) -> bool {
    let state = seen.state;
    let Some(project) = dot_project(item, seen.dots) else {
        return false;
    };
    let is_work = state
        .sessions
        .iter()
        .any(|s| &s.id == session && s.role == Some(SessionRole::Work));
    is_work
        && state.bindings.iter().any(|b| {
            &b.session == session
                && match &b.target {
                    BindingTarget::Work(work) => work.project == project,
                    BindingTarget::Project(p) => *p == project,
                    BindingTarget::Track(id) => state
                        .tracks
                        .iter()
                        .any(|t| &t.id == id && t.project == project),
                }
        })
}

/// 書き込みを頼んだ dot の企画（`dot_writes.rs` の `dot_requester` と同じ見つけ方）。企画を持たない
/// dot なら `None`。
fn dot_project(item: &AttentionItem, dots: &[CoordinatorRecord]) -> Option<ProjectId> {
    let by_request = item
        .permission
        .as_ref()
        .and_then(|p| dots.iter().find(|r| r.id.0 == p.request_id));
    let by_session = || {
        dots.iter()
            .find(|r| item.session.is_some() && r.session == item.session)
    };
    by_request.or_else(by_session)?.project.clone()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn work(issue: u32, tags: &[&str], outside: Option<&str>) -> WorkSummary {
        WorkSummary {
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: format!("#{issue}"),
            column: Column::Idea,
            priority: None,
            tags: tags.iter().map(|t| Tag((*t).into())).collect(),
            pr: None,
            updated_at: None,
            outside_author: outside.map(String::from),
            triage: None,
        }
    }

    fn track(id: &str, column: Column) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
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
        }
    }

    fn session(id: &str, role: SessionRole) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: Some(role),
            ownership: Ownership::Owned(OwnedProcess { pid: 0 }),
            state: SessionState::Idle,
            observed: None,
            freshness: Freshness::Stale,
            host: HostId("h".into()),
            cwd: Some("/tmp".into()),
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: None,
            restart_handling: None,
        }
    }

    fn state() -> StoredState {
        StoredState {
            tracks: vec![
                linked(track("idea", Column::Idea), 2),
                track("todo", Column::Todo),
                linked(track("wip", Column::InProgress), 1),
            ],
            // 拾う条件は Track の列。ラベルは見ない（#1 にはなく、#2 にはある）。
            works: vec![
                work(1, &[], None),
                work(2, &["採用"], None),
                work(3, &[], Some("someone")),
            ],
            sessions: vec![
                session("w-own", SessionRole::Work),
                session("w-other", SessionRole::Work),
                session("chat", SessionRole::Chat),
            ],
            bindings: vec![
                WorkBinding {
                    target: BindingTarget::Track(TrackId("wip".into())),
                    session: SessionId("w-own".into()),
                },
                WorkBinding {
                    target: BindingTarget::Project(ProjectId("other".into())),
                    session: SessionId("w-other".into()),
                },
                WorkBinding {
                    target: BindingTarget::Project(ProjectId("p".into())),
                    session: SessionId("chat".into()),
                },
            ],
            ..StoredState::default()
        }
    }

    fn linked(mut track: Track, issue: u32) -> Track {
        track.links.push(TrackLink {
            item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(issue))),
            origin: LinkOrigin::Auto,
        });
        track
    }

    fn dots() -> Vec<CoordinatorRecord> {
        vec![CoordinatorRecord {
            id: CoordinatorId("dot-p".into()),
            project: Some(ProjectId("p".into())),
            created_at: at(1),
            generation: 0,
            session: Some(SessionId("dot".into())),
            generation_started_at: None,
            used: false,
            context_tokens: None,
            last_handoff_at: None,
            last_handoff_file: None,
            last_error: None,
        }]
    }

    fn item(id: &str, kind: AttentionKind) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind,
            status: AttentionStatus::Open,
            ask: "どうする".into(),
            options: vec![],
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: at(1),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            by_policy: None,
            reversal: None,
            display: None,
        }
    }

    fn dot_write(write: serde_json::Value) -> AttentionItem {
        let mut item = item("dot-write:1-0", AttentionKind::Permission);
        item.session = Some(SessionId("dot".into()));
        item.permission = Some(PermissionRequest {
            request_id: "x".into(),
            tool_name: "create_track".into(),
            tool_use_id: None,
            block_id: None,
            input_preview: write.to_string(),
            truncation: None,
            blocked_path: None,
            approval: None,
        });
        item
    }

    fn decides(item: &AttentionItem) -> bool {
        let (state, dots) = (state(), dots());
        let decided = HashSet::new();
        let seen = Seen {
            state: &state,
            dots: &dots,
            decided: &decided,
        };
        overnight_answer(item, &seen).is_some()
    }

    fn issue(number: u32) -> serde_json::Value {
        json!({"repo": {"owner": "o", "name": "r"}, "number": number})
    }

    #[test]
    fn only_reversible_permissions_are_allowed_once() {
        let mut read = item("permission:s:1", AttentionKind::Permission);
        read.risk = Some(RiskTier::Read);
        let mut write = read.clone();
        write.risk = Some(RiskTier::ReversibleWrite);
        let mut irreversible = read.clone();
        irreversible.risk = Some(RiskTier::Irreversible);
        let mut unknown = read.clone();
        unknown.risk = None;
        let mut other = read.clone();
        other.id = AttentionId("gateway-connect:1".into());
        assert!(decides(&read));
        assert!(decides(&write));
        assert!(!decides(&irreversible));
        assert!(!decides(&unknown), "段階の分からないものは決めない");
        assert!(!decides(&other), "MCP 窓口の接続は決めない");

        let (state, dots) = (state(), dots());
        let decided = HashSet::new();
        let seen = Seen {
            state: &state,
            dots: &dots,
            decided: &decided,
        };
        let Some(AttentionAnswer::Allow(allow)) = overnight_answer(&read, &seen) else {
            panic!("許可する");
        };
        assert!(!allow.remember, "以後も許可にはしない");
    }

    #[test]
    fn track_writes_never_adopt() {
        let create = |column: &str| {
            dot_write(json!({"op": "create_track", "project": "p", "title": "t",
                "column": column, "tags": [], "links": []}))
        };
        assert!(decides(&create("idea")));
        assert!(!decides(&create("todo")), "Idea より先の列に作るのは採用");
        let moving = |track: &str, from: &str, to: &str| {
            dot_write(json!({"op": "move_track", "project": "p", "track": track,
                "title": "t", "from": from, "to": to}))
        };
        assert!(
            !decides(&moving("idea", "idea", "todo")),
            "Idea から出すのは採用"
        );
        assert!(decides(&moving("wip", "in_progress", "preview")));
        assert!(
            decides(&moving("todo", "todo", "idea")),
            "Idea に戻すのは許す"
        );
        assert!(
            !decides(&moving("todo", "in_progress", "preview")),
            "今の列と違う"
        );
    }

    #[test]
    fn sessions_start_only_on_adopted_issues_and_messages_go_only_to_own_work() {
        let start = |issue: u32| {
            dot_write(json!({"op": "start_session", "track": "wip",
                "work": {"project": "p", "repo": {"owner": "o", "name": "r"}, "issue": issue},
                "prompt": "やる"}))
        };
        assert!(decides(&start(1)));
        assert!(
            !decides(&start(2)),
            "Idea の Track の Issue（ラベルがあっても）"
        );
        assert!(!decides(&start(4)), "Track につないでいない Issue");
        let send = |session: &str| {
            dot_write(json!({"op": "send_message", "session": session, "text": "続けて"}))
        };
        assert!(decides(&send("w-own")));
        assert!(!decides(&send("w-other")), "ほかの企画の作業");
        assert!(!decides(&send("chat")), "会話用のセッション");
        assert!(!decides(&send("gone")), "知らないセッション");
        let mut unknown_dot = send("w-own");
        unknown_dot.session = Some(SessionId("someone".into()));
        assert!(!decides(&unknown_dot), "企画の分からない dot");
    }

    #[test]
    fn issues_and_reviews_stay_on_our_side() {
        let create = |track: Option<&str>| {
            dot_write(json!({"op": "create_issue", "project": "p", "title": "t",
                "body": "b", "track": track}))
        };
        assert!(decides(&create(None)));
        assert!(decides(&create(Some("idea"))));
        let report = dot_write(json!({"op": "report_deck_issue", "project": "p",
            "repo": {"owner": "o", "name": "r"}, "title": "t", "body": "b"}));
        assert!(
            !decides(&report),
            "ほかの企画から公開の場所に出る Deck の不具合の報告"
        );
        assert!(
            !decides(&create(Some("todo"))),
            "採用した Track に足すのは採用"
        );
        let review = |issues: Vec<serde_json::Value>| {
            dot_write(json!({"op": "review_idea", "project": "p", "track": "idea",
                "issues": issues, "recommend": "adopt", "text": "よさそう"}))
        };
        assert!(decides(&review(vec![issue(2)])));
        assert!(
            !decides(&review(vec![issue(2), issue(3)])),
            "外の人の Issue"
        );
        assert!(!decides(&review(vec![issue(9)])), "Deck の知らない Issue");
        assert!(!decides(&review(vec![])));
        let enqueue = dot_write(json!({"op": "enqueue_pr", "project": "p",
            "pr": issue(5), "requested_by": "dot-p"}));
        assert!(!decides(&enqueue), "マージキューは朝まで待たせる");
    }

    #[test]
    fn a_restart_ask_is_resumed_once_and_other_questions_wait() {
        let mut ask = item("restart-perm:permission:s:1", AttentionKind::Decision);
        ask.options = restart_permission::OPTIONS.map(String::from).into();
        ask.replaces = Some(AttentionId("permission:s:1".into()));
        assert!(decides(&ask));
        let mut again = ask.clone();
        again.id = AttentionId("restart-perm:permission:s:1~5".into());
        again.replaces = Some(ask.id.clone());
        assert!(!decides(&again), "再開できずに出し直した問いは待たせる");

        let mut question = item("dot-ask:1", AttentionKind::Decision);
        question.options = vec!["A".into(), "B".into()];
        question.recommended = Some(0);
        assert!(!decides(&question), "印のない質問には答えない");
    }

    #[test]
    fn only_asks_marked_reversible_with_a_recommendation_are_decided() {
        let mut marked = item("dot-ask:c:1", AttentionKind::Decision);
        marked.options = vec!["A".into(), "B".into()];
        marked.recommended = Some(1);
        marked.risk = Some(RiskTier::ReversibleWrite);
        let mut cloud = marked.clone();
        cloud.id = AttentionId("cloud-ask:t:1".into());
        let mut unmarked = marked.clone();
        unmarked.risk = None;
        let mut not_reversible = marked.clone();
        not_reversible.risk = Some(RiskTier::Irreversible);
        let mut no_pick = marked.clone();
        no_pick.recommended = None;
        let mut free = marked.clone();
        free.kind = AttentionKind::Question;
        free.options = vec![];
        free.recommended = None;
        let mut other = marked.clone();
        other.id = AttentionId("dot-go:c:1".into());
        assert!(decides(&marked));
        assert!(decides(&cloud));
        for waits in [&unmarked, &not_reversible, &no_pick, &free, &other] {
            assert!(!decides(waits), "{}", waits.id);
        }
        let (state, dots) = (state(), dots());
        let decided = HashSet::new();
        let seen = Seen {
            state: &state,
            dots: &dots,
            decided: &decided,
        };
        let Some(AttentionAnswer::Choice(choice)) = overnight_answer(&marked, &seen) else {
            panic!("推す案を選ぶ");
        };
        assert_eq!(choice.indexes, [1]);

        // 夜に答えた問いを出し直したものには答えない。
        let mut again = marked.clone();
        again.id = AttentionId("dot-ask:c:2".into());
        again.replaces = Some(marked.id.clone());
        let decided = HashSet::from([marked.id.clone()]);
        let seen = Seen {
            state: &state,
            dots: &dots,
            decided: &decided,
        };
        assert!(overnight_answer(&again, &seen).is_none());
    }

    #[test]
    fn the_morning_summary_says_how_to_undo_each_decision() {
        let state = state();
        let moved = dot_write(json!({"op": "move_track", "project": "p", "track": "wip",
            "title": "画面", "from": "in_progress", "to": "preview"}));
        let how = undo_hint(&moved, &state).unwrap();
        assert!(how.contains("作業中に動かして"), "{how}");
        let mut read = item("permission:s:1", AttentionKind::Permission);
        read.risk = Some(RiskTier::Read);
        assert!(
            undo_hint(&read, &state)
                .unwrap()
                .contains("戻すものはありません")
        );
        let mut write = read.clone();
        write.risk = Some(RiskTier::ReversibleWrite);
        assert!(undo_hint(&write, &state).unwrap().contains("revert"));
        let enqueue = dot_write(json!({"op": "enqueue_pr", "project": "p",
            "pr": issue(1), "requested_by": "c"}));
        assert_eq!(undo_hint(&enqueue, &state), None, "決めないものは書かない");
    }
}
