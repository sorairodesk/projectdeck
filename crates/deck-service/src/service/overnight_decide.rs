//! おやすみモード（#412）の夜に、やり直せる判断待ちへ Deck が答える。どれに答えるかは
//! `docs/overnight-mode.md` の表（利用者が確かめたもの）どおりにする。
//!
//! 定期整理（[`Service::tick_coordinators`]）が、期限の整理のあとに開いている判断待ちを見て、窓口と同じ線
//! （[`refusal`]、`cloud/answer_line.rs`）を通り、しかも表で「決める」ものだけに、利用者が答えたときと同じ
//! 道（[`Service::answer_attention_locked`]）で答える。1件ごとに、答える直前に読み直して決め直す。
//! 関門の確かめは利用者の答えと同じに通る。答えた判断待ちは `overnight.json` に残し、朝のまとめの
//! `decided` に載せる。
//!
//! 決めるもの:
//!
//! - 作業セッションの権限の確認のうち、読み取りと元に戻せる書き込み：その1回だけ許可する。
//! - dot の書き込みのうち、Idea の列に Track を作る、Idea の外で Track を動かす（Done を除く）、採用した
//!   Track（Todo・作業中・Preview）の Issue の作業を始める、同じ企画の採用した作業のセッションに送る、
//!   採用していない Track に Issue を作る、Deck の名義で立てた Issue に Idea の精査を書く：許可する。
//! - 再起動のあとの再開：再開する（セッションへの知らせは「おやすみモードで再開した」と書く）。
//!
//! - dot・クラウドのエージェントの質問のうち、頼んだ側が「やり直せる」の印（`ask_user` の
//!   `reversible`）と、main・費用・権限・公開にかかわらないの印（`high_impact: false`）を付けた、推す案の
//!   ある選択肢の問い：推す案を選ぶ。印のないものは、朝まで待たせる。
//!
//! ほかは決めない（分からないものも決めない）。

use std::collections::HashSet;

use deck_agent::AgentRuntime;
use deck_api::*;
use deck_store::{CoordinatorRecord, StoredState};

use super::cloud::answer_line::{By, refusal};
use super::cloud::is_cloud_ask;
use super::dot_writes::{DotWrite, adopted_work, same_repo};
use super::{Service, is_dot_ask, is_dot_write, lock, merge_queue, restart_permission};

/// おやすみモードで答えるときの再送の鍵の頭。判断待ちごとに1つ。
const OVERNIGHT_KEY_PREFIX: &str = "deck-overnight:";

/// おやすみモードで Deck が出した答えか。
pub(super) fn answers_overnight(request: &AnswerRequest) -> bool {
    request.idempotency_key.0.starts_with(OVERNIGHT_KEY_PREFIX)
}

/// 作業セッションの権限の確認の ID の頭（deck-agent の `machine.rs`）。
const PERMISSION_PREFIX: &str = "permission:";

impl Service {
    /// おやすみモードの夜なら、表で「決める」判断待ちに答える。定期整理から、`runtime` のロックを
    /// 持ったまま呼ぶ。
    pub(crate) fn decide_overnight(&self, runtime: &mut dyn AgentRuntime) {
        let Some(first) = self.look_overnight() else {
            return;
        };
        for item in &first.state.open_attention {
            // 答えたものは、閉じる出来事が届く前でも二度は答えない。答えられなかったものも、同じ夜には
            // 答え直さない。
            if self.decided_overnight(&item.id)
                || self.tried_overnight(&item.id)
                || first.answer_to(item).is_none()
                || !self.deck_may_answer(item)
            {
                continue;
            }
            // 前の答えで状態が変わったり、時間がたったりするので、答える直前にもう一度全部を読み直して
            // 決め直す。見回りの途中で夜が終わったら、そこでやめる。もう開いていなければ答えない。
            let Some(look) = self.look_overnight() else {
                return;
            };
            let still = look
                .state
                .open_attention
                .iter()
                .find(|now| now.id == item.id);
            // 保護中の仕事の分は、答えずに開いたまま残す。試したとも数えないので、解けたら同じ夜に選べる（#773）。
            let Some(answer) = still
                .filter(|item| self.deck_may_answer(item))
                .and_then(|item| look.answer_to(item))
            else {
                continue;
            };
            let now = look.now;
            // 答えたあとの知らせ（再開の文）が記録を見るので、先に残す。
            self.record_overnight_decision(&item.id, now);
            self.bot_boundary("overnight_answer");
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

    /// 決めるのに要るものを、今の時刻で読む。夜でないか、読めなければ `None`。
    fn look_overnight(&self) -> Option<Look> {
        let night = self.overnight().active?;
        let read = {
            let inner = lock(&self.inner);
            inner
                .store
                .state()
                .and_then(|state| Ok((state, inner.store.coordinators()?)))
        };
        match read {
            Ok((state, dots)) => Some(Look {
                state,
                dots,
                decided: self.overnight_decided_ids(),
                ends: night.until,
                now: self.clock.now(),
            }),
            Err(error) => {
                eprintln!("deck-service: 判断待ちを読めない: {error}");
                None
            }
        }
    }
}

impl Service {
    /// おやすみモードの答えが `Err` で返ったあとの片付け。
    ///
    /// - まだ開いている：答えは届いていない。記録を消し、同じ夜には答え直さない。bot の停止か保護で届かなかった
    ///   だけなら、解けたあとにもう一度選べるように、答え直さない印は付けない（#773）。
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
                if item.as_ref().is_none_or(|item| self.deck_may_answer(item)) {
                    self.mark_overnight_tried(id);
                }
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
struct Look {
    state: StoredState,
    dots: Vec<CoordinatorRecord>,
    /// おやすみモードで Deck が答えた判断待ち（今の夜と最後の夜の分）。
    decided: HashSet<AttentionId>,
    /// 今の夜の終わる時刻。
    ends: Timestamp,
    now: Timestamp,
}

impl Look {
    /// 表で「決める」判断待ちへの答え。決めないものは `None`。
    fn answer_to(&self, item: &AttentionItem) -> Option<AttentionAnswer> {
        if item.status != AttentionStatus::Open {
            return None;
        }
        // 線は窓口（Duet・Muse）と同じ関数（#829）。通らないものは、下の表がどうでも待たせる。
        let by = By::Overnight { ends: self.ends };
        if refusal(item, &self.state, &self.dots, by, self.now).is_some() {
            return None;
        }
        overnight_answer(item, &self.decided)
    }
}

/// 線（[`refusal`]）を通った判断待ちのうち、夜に「決める」ものへの答え。決めないものは `None`。
fn overnight_answer(
    item: &AttentionItem,
    decided: &HashSet<AttentionId>,
) -> Option<AttentionAnswer> {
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
    // dot とクラウドのエージェントの質問は、推す案のある選択肢の問いだけ、推す案で答える。やり直せるか
    // （`reversible`）と、main・費用・権限・公開にかかわらないか（`high_impact`）は、線で見ている。
    if is_dot_ask(&item.id) || is_cloud_ask(&item.id) {
        // 夜に答えた問いを出し直したものには答えない（不具合で出し直し続ける dot を、見回りのたびに
        // 起こし続けないように）。
        if item
            .replaces
            .as_ref()
            .is_some_and(|old| decided.contains(old))
        {
            return None;
        }
        let recommended = item.recommended?;
        return (item.kind == AttentionKind::Decision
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
    // どの書き込み・操作なら許可してよいかも、線で見ている（[`undoable_dot_write`] と、段階）。
    (is_dot_write(&item.id) || item.id.0.starts_with(PERMISSION_PREFIX)).then(allow_once)
}

/// dot の書き込みの承認待ちが、許可してもやり直せるもの（表で「決める」もの）か。夜と窓口の両方の線
/// （`cloud/answer_line.rs`）が使う。
pub(super) fn undoable_dot_write(
    item: &AttentionItem,
    state: &StoredState,
    dots: &[CoordinatorRecord],
) -> bool {
    let write = item
        .permission
        .as_ref()
        .and_then(|p| serde_json::from_str::<DotWrite>(&p.input_preview).ok());
    write.is_some_and(|write| dot_write_allowed(&write, item, state, dots))
}

/// dot の書き込みのうち、夜に許可するものか。
fn dot_write_allowed(
    write: &DotWrite,
    item: &AttentionItem,
    state: &StoredState,
    dots: &[CoordinatorRecord],
) -> bool {
    let track = |id: &TrackId| state.tracks.iter().find(|t| &t.id == id);
    match write {
        // 採用（Idea から先の列）は利用者だけが決める。Idea の列に作るものだけ。
        DotWrite::CreateTrack { column, .. } => *column == Column::Idea,
        // Idea から出すのは採用なので許可しない。Idea に戻すのは許可する（採用をやめる側）。
        DotWrite::MoveTrack {
            track: id, from, ..
        } => *from != Column::Idea && track(id).is_some_and(|t| t.column == *from),
        DotWrite::StartSession { work, .. } => adopted_work(state, work),
        DotWrite::SendMessage { session, .. } => sends_to_own_work(item, session, state, dots),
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
            let project = dot_project(item, dots);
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

/// 送り先が、頼んだ dot の企画の作業（Work）のセッションで、その作業を利用者が今も採用しているか（#852）。
///
/// 始めたときに採用していても、あとで Track を Idea に戻したりしまったりしたら送らない。企画の合う結びつきが
/// いくつもあれば、全部が採用のときだけ許す。
fn sends_to_own_work(
    item: &AttentionItem,
    session: &SessionId,
    state: &StoredState,
    dots: &[CoordinatorRecord],
) -> bool {
    let Some(project) = dot_project(item, dots) else {
        return false;
    };
    let is_work = state
        .sessions
        .iter()
        .any(|s| &s.id == session && s.role == Some(SessionRole::Work));
    let mut adopted = state
        .bindings
        .iter()
        .filter(|b| &b.session == session)
        .filter_map(|b| match &b.target {
            BindingTarget::Work(work) => {
                (work.project == project).then(|| adopted_work(state, work))
            }
            // どの作業か分からないので、利用者を待つ。
            BindingTarget::Project(p) => (*p == project).then_some(false),
            BindingTarget::Track(id) => match state.tracks.iter().find(|t| &t.id == id) {
                Some(track) => (track.project == project).then(|| {
                    track.archived_at.is_none() && merge_queue::adopted_column(track.column)
                }),
                // しまった Track は一覧にない。どの企画のものかも分からないので、採用していないと見る。
                None => Some(false),
            },
        })
        .peekable();
    is_work && adopted.peek().is_some() && adopted.all(|adopted| adopted)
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
            paused_for_update: None,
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
            high_impact: None,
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

    fn look(decided: &[&AttentionItem]) -> Look {
        Look {
            state: state(),
            dots: dots(),
            decided: decided.iter().map(|item| item.id.clone()).collect(),
            ends: at(8 * 3600),
            now: at(1000),
        }
    }

    fn decides(item: &AttentionItem) -> bool {
        look(&[]).answer_to(item).is_some()
    }

    fn issue(number: u32) -> serde_json::Value {
        json!({"repo": {"owner": "o", "name": "r"}, "number": number})
    }

    #[test]
    fn only_reversible_permissions_are_allowed_once() {
        let mut read = item("permission:s:1", AttentionKind::Permission);
        read.session = Some(SessionId("s".into()));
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

        let Some(AttentionAnswer::Allow(allow)) = look(&[]).answer_to(&read) else {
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
            !decides(&moving("wip", "in_progress", "done")),
            "Done にすると作業のセッションが終わり、戻らない"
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

    /// 送り先のセッションの結びつきの形ごとに、送ってよいか（#852）。
    #[test]
    fn messages_go_only_to_work_that_is_still_adopted() {
        let track = |id: &str| BindingTarget::Track(TrackId(id.into()));
        let issue = |number: u32, project: &str| {
            BindingTarget::Work(WorkRef {
                project: ProjectId(project.into()),
                ..work(number, &[], None).work
            })
        };
        let project = |id: &str| BindingTarget::Project(ProjectId(id.into()));
        let sends = |targets: Vec<BindingTarget>, change: &dyn Fn(&mut StoredState)| {
            let mut look = look(&[]);
            look.state.bindings = targets
                .into_iter()
                .map(|target| WorkBinding {
                    target,
                    session: SessionId("w-own".into()),
                })
                .collect();
            change(&mut look.state);
            let send =
                dot_write(json!({"op": "send_message", "session": "w-own", "text": "続けて"}));
            look.answer_to(&send).is_some()
        };
        let as_is = |_: &mut StoredState| {};
        for column in [
            Column::Idea,
            Column::Todo,
            Column::InProgress,
            Column::Preview,
            Column::Done,
        ] {
            let adopted = matches!(column, Column::Todo | Column::InProgress | Column::Preview);
            let moved = |state: &mut StoredState| {
                let wip = state.tracks.iter_mut().find(|t| t.id.0 == "wip");
                wip.unwrap().column = column;
            };
            for targets in [
                vec![track("wip")],
                vec![issue(1, "p")],
                vec![issue(1, "p"), track("wip")],
            ] {
                assert_eq!(sends(targets, &moved), adopted, "{column:?}");
            }
        }
        // しまった Track は、ふつうは一覧にない。
        let gone = |state: &mut StoredState| state.tracks.retain(|t| t.id.0 != "wip");
        let archived = |state: &mut StoredState| {
            for track in &mut state.tracks {
                track.archived_at = Some(at(1));
            }
        };
        for change in [&gone as &dyn Fn(&mut StoredState), &archived] {
            assert!(!sends(vec![track("wip")], change), "しまった Track");
            assert!(!sends(vec![issue(1, "p")], change), "しまった Track の作業");
        }
        assert!(
            !sends(vec![track("todo"), track("wip")], &gone),
            "採用した Track と、しまった Track"
        );
        assert!(!sends(vec![project("p")], &as_is), "企画だけ");
        assert!(
            !sends(vec![track("wip"), project("p")], &as_is),
            "採用した Track と、企画だけ"
        );
        assert!(
            sends(vec![track("wip"), track("todo")], &as_is),
            "どちらも採用した Track"
        );
        for targets in [
            vec![track("wip"), track("idea")],
            vec![track("idea"), track("wip")],
            vec![issue(1, "p"), issue(2, "p")],
        ] {
            assert!(!sends(targets, &as_is), "片方は採用していない");
        }
        assert!(!sends(vec![issue(3, "p")], &as_is), "Track のない Issue");
        assert!(
            sends(vec![track("wip"), project("other")], &as_is),
            "ほかの企画の結びつきは見ない"
        );
        assert!(!sends(vec![issue(1, "other")], &as_is), "ほかの企画だけ");
        assert!(!sends(vec![], &as_is), "結びつきのないセッション");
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
        marked.high_impact = Some(false);
        let mut cloud = marked.clone();
        cloud.id = AttentionId("cloud-ask:t:1".into());
        let mut unmarked = marked.clone();
        unmarked.risk = None;
        let mut not_reversible = marked.clone();
        not_reversible.risk = Some(RiskTier::Irreversible);
        // main・費用・権限・公開にかかわるもの、かかわるか分からないものは、戻せると付いていても待たせる
        // （#829）。
        let mut high_impact = marked.clone();
        high_impact.high_impact = Some(true);
        let mut impact_unknown = marked.clone();
        impact_unknown.high_impact = None;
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
        for waits in [
            &unmarked,
            &not_reversible,
            &high_impact,
            &impact_unknown,
            &no_pick,
            &free,
            &other,
        ] {
            assert!(!decides(waits), "{}", waits.id);
        }
        let Some(AttentionAnswer::Choice(choice)) = look(&[]).answer_to(&marked) else {
            panic!("推す案を選ぶ");
        };
        assert_eq!(choice.indexes, [1]);

        // 夜に答えた問いを出し直したものには答えない。
        let mut again = marked.clone();
        again.id = AttentionId("dot-ask:c:2".into());
        again.replaces = Some(marked.id.clone());
        assert!(look(&[]).answer_to(&again).is_some());
        assert!(look(&[&marked]).answer_to(&again).is_none());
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
