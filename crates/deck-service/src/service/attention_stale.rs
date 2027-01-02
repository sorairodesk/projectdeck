//! もう答えの要らない判断待ちを閉じる（#798）。
//!
//! 判断待ちの多くは期限で閉じない（`hold`）。聞いた相手の作業が別の道で終わっても、だれも閉じなければ、
//! 看板の「判断待ち」の印と件数にずっと残る。ここでは定期整理のたびに今の状態だけを見て、**答えても
//! もう何も起きない**と言い切れる判断待ちを閉じる。覚えは持たないので、この版より前から残っているものも、
//! 入れ替えたあとの最初の回で片付く。
//!
//! # 閉じるもの
//!
//! 「作業が終わった」は、紐づく Track がすべて、判断待ちを開いたあとに Done になったか、しまわれたこと
//! （[`Over`]）。セッションに返す答えと CI の直しでは、Done でも開いた PR が残っていれば、終わったことにしない。
//! リポジトリが企画の設定にないことは、終わった理由にしない。外したのか、名前を変えたのか、書き間違えたのかを
//! 見分けられず、閉じたものは設定を直しても戻らないため。ただし、同じ PR の写しを、そのリポジトリを今持つ
//! 別の企画も持っていれば、PR の状態はそちらで見る（[`latest_pr`]）。
//!
//! | 判断待ち | 閉じるとき |
//! |---|---|
//! | 再起動のあとの「作業を再開するか」（`restart_permission.rs`） | セッションがないか終わった。作業が終わった。同じ作業を、あとから始めた別のセッションが続けている。作業中の Track がなくなってから（ずっとなければ、聞いてから）[`RESTART_ASK_KEEP_SECS`]（7日）答えがない |
//! | 保留にした権限の確認（`held_permission.rs`、#841） | 再開の確認と同じ。ただし、別のセッションが続けているかは見ない（アカウントを移すときは、続きの会話に付け替えるため） |
//! | worktree のフックの承認（`worktree_hooks.rs`） | セッションがないか終わった。作業が終わった |
//! | CI の直しを止めた知らせ（`fix_loop.rs`） | 作業が終わった（CI が通った、PR が閉じたときは `fix_loop.rs` が閉じる） |
//! | クラウドのエージェントの質問 | Track が Done かしまわれた（エージェントはもう答えを読めない） |
//! | 計測の結果を採るか（`measurement/ask.rs`） | Track が Done かしまわれた。付けた Idea が消された（Idea を消したときにも閉じるが、消すのと重なって開いたものと、消した直後に落ちて残ったものは、ここで閉じる） |
//! | bot の書き込みの承認（`dot_writes.rs`） | 始める Track の作業が終わった。動かす・送る・キューに入れる先が変わっていて、許可しても断られる（[`write_reason`]） |
//! | 前の版の「main へ進めるか」 | いつでも（Deck はもう main を進めない） |
//!
//! 再開の確認の7日は、Track が作業中の列を最後に出たときから数え直す（一瞬 Todo に戻しただけで閉じない）。
//! しまった Track は見ない。
//! 答えの代わりに何かを決めるのではない。閉じてもセッションはそのままで、送れば同じ
//! 会話を再開できる。作業中の Track の分は、7日たっても閉じない。閉じると取り残しの見張り（`stall_watch.rs`）が
//! 動き出し、利用者が決めていない再開を bot に勧めてしまうため。作業中でない Track（Todo・Preview など）と、
//! Track のない作業では、閉じたあとを引き継いで知らせるものはない。
//!
//! worktree のフックの承認は、セッションが終わったあとに答えても、同じ clone の次の作業から効く。それでも
//! 閉じるのは、次の作業が同じフックに当たればまた聞くため（承認しない側に倒れる）。
//!
//! # 閉じないもの
//!
//! - bot の質問（`ask_user`）と「使っていいよ」の頼み：bot の会話は引き継がれ、質問は Track に結びつか
//!   ないので、もう要らないかを Deck は言い切れない。要らなくなった質問は、bot が `supersede_asks` で
//!   失効させる。
//! - PR が merge・close されただけの作業の再開の確認：Refs の PR のあとに続きがあることも、close した PR を
//!   作り直すこともある。Issue も閉じれば Track が Done になり（`tracks/done.rs`）、そこで閉じる。
//! - 足りないテストの案（`merge_queue/test_ideas.rs`）：PR が merge されたあとでも、案を Track にするかを選べる。
//!   その Issue を「もう1度作る／やめる」は、元の Issue が見つかったときに `test_ideas.rs` が閉じる。
//! - 予算の知らせ（`budget_policy.rs`）：次の期間のものを出すときに差し替えるだけで、この整理では見ていない。
//! - 止まりとぶつかりの知らせ、CLI の権限の確認、ハーネス・アカウントなどの確認：それぞれの見張りが
//!   自分で閉じる。
//!
//! # 閉じ方
//!
//! `dismissed` と `resolution: superseded`（失効）にし、理由を取り下げの理由（`DismissAnswer::reason`）に
//! 残す。どれも前からある値なので、前の版でも読める。閉じた一覧には「失効（理由）」と出る。利用者の答えとは
//! `runtime` のロックで順に処理し、先に閉じたほうが勝つ。承認待ちを閉じたことは、頼んだ bot に知らせる。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use deck_agent::AgentRuntime;
use deck_api::*;
use deck_store::{StoreError, StoredState, TrackColumnAt};

use super::dot_writes::{DotWrite, asked_for_bot, dot_requester, same_repo};
use super::stall_watch::track_prs;
use super::{Inner, Service, is_dot_write, is_ended, lock, measurement, merge_queue, tracks};
use super::{idea_confidence, restart_permission, worktree_hooks};

/// 再起動のあとの「作業を再開するか」に答えがないまま、開いておく長さ（7日）。
pub(super) const RESTART_ASK_KEEP_SECS: i64 = 7 * 24 * 60 * 60;

/// CI の直しを止めた判断待ちの ID の頭（`fix_loop.rs` の `fix_stop_id`）。
const FIX_STOP_PREFIX: &str = "fix-loop:";

/// もう要らなくなった判断待ちを、理由を残して失効させる出来事。
pub(super) fn unneeded(id: &AttentionId, reason: &str, now: Timestamp) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: id.clone(),
        status: AttentionStatus::Dismissed,
        answer: Some(AttentionAnswer::Dismiss(DismissAnswer {
            reason: Some(reason.to_owned()),
        })),
        resolved_at: now,
        resolution: Some(AttentionResolution::Superseded),
    })
}

/// 判断待ちを閉じてよいかを決めるときに見るもの。
struct Look<'a> {
    state: &'a StoredState,
    /// Track が、その時刻かあとに Done でない列にいたことがあるか（列の移り変わりの記録から読む）。
    was_open: &'a dyn Fn(&TrackId, Timestamp) -> bool,
    /// Track が、その時刻かあとに作業中の列にいたことがあるか（同じ記録から読む。読めなければ「いた」）。
    was_working: &'a dyn Fn(&TrackId, Timestamp) -> bool,
    /// Idea が消されて、もうないか（読めなければ「ある」）。
    idea_gone: &'a dyn Fn(&IdeaId) -> bool,
}

impl std::ops::Deref for Look<'_> {
    type Target = StoredState;
    fn deref(&self) -> &StoredState {
        self.state
    }
}

/// Track の作業が終わっている理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Over {
    Done,
    Archived,
}

impl Over {
    fn reason(self) -> &'static str {
        match self {
            Over::Done => "Track が Done になった",
            Over::Archived => "Track がしまわれた",
        }
    }
}

/// Track の作業が、`since`（判断待ちを開いた時刻）のあとに終わったか。聞いたときにもう Done だった Track は、
/// 開け直す作業のことがあるので、終わったと見なさない。更新の時刻は題やタグを変えても進むので、列の記録で
/// 確かめる（更新が前なら、列も変わっていないので読まない）。
fn track_over(state: &Look<'_>, track: &Track, since: Timestamp) -> Option<Over> {
    if track.archived_at.is_some() {
        return Some(Over::Archived);
    }
    (track.column == Column::Done
        && track.updated_at >= since
        && (state.was_open)(&track.id, since))
    .then_some(Over::Done)
}

/// ID の Track の作業が終わっているか。保存の一覧はしまった Track を含まないので、ないものはしまわれている。
fn track_id_over(state: &Look<'_>, id: &TrackId, since: Timestamp) -> Option<Over> {
    match state.tracks.iter().find(|t| &t.id == id) {
        Some(track) => track_over(state, track, since),
        None => Some(Over::Archived),
    }
}

/// 作業の PR の、いちばん新しい写し。企画から外したリポジトリの写しは、もう取得しないので古いまま残る。同じ
/// PR の写しを、そのリポジトリを今持つ別の企画も持っていれば、そちらを使う（いくつもあれば、開いているもの）。
/// 外したあとに同じ Issue の PR が作り直されていて、それが開いていれば、番号が違っても作業は続いているので、
/// そちらを使う。番号は `work` のものと違うことがあるので、状態だけを見る。
pub(super) fn latest_pr<'a>(state: &'a StoredState, work: &'a WorkSummary) -> Option<&'a PrRef> {
    let own = work.pr.as_ref()?;
    let held = |w: &WorkSummary| {
        state
            .projects
            .iter()
            .any(|p| p.id == w.work.project && p.repos.iter().any(|r| same_repo(r, &w.work.repo)))
    };
    if held(work) {
        return Some(own);
    }
    let copies = state.works.iter().filter_map(|w| {
        let pr = w.pr.as_ref()?;
        let same_pr = pr.number == own.number;
        let remade = w.work.issue == work.work.issue && is_open(pr);
        ((same_pr || remade) && same_repo(&w.work.repo, &work.work.repo) && held(w)).then_some(pr)
    });
    copies.max_by_key(|pr| is_open(pr)).or(Some(own))
}

pub(super) fn is_open(pr: &PrRef) -> bool {
    matches!(pr.state, PrState::Open | PrState::Draft)
}

/// Track に開いた PR（Draft を含む）があるか。つないだ PR は、別の企画のリポジトリのものも数える。
fn has_open_pr(state: &StoredState, track: &Track) -> bool {
    let prs = track_prs(track, state);
    state.works.iter().any(|w| {
        w.pr.as_ref().is_some_and(|pr| {
            prs.iter()
                .any(|item| item.number().0 == pr.number && same_repo(item.repo(), &w.work.repo))
        }) && latest_pr(state, w).is_some_and(is_open)
    })
}

/// 続きのある作業を途中で閉じないための [`track_over`]。Done でも、開いた PR が残っていれば終わっていない
/// （止まったセッションを片付ける `settle.rs` と同じ見方）。
fn settled_over(state: &Look<'_>, track: &Track, since: Timestamp) -> Option<Over> {
    track_over(state, track, since).filter(|over| *over != Over::Done || !has_open_pr(state, track))
}

/// セッションに紐づく Track の作業が、すべて終わっているか。Track に紐づかなければ `None`。
fn session_work_over(state: &Look<'_>, session: &SessionId, since: Timestamp) -> Option<Over> {
    let mut over = None;
    for track in &state.tracks {
        if tracks::track_session_ids(track, &state.bindings).contains(session) {
            over = Some(settled_over(state, track, since)?);
        }
    }
    let archived = state.bindings.iter().any(|b| {
        &b.session == session
            && matches!(&b.target, BindingTarget::Track(id)
                if !state.tracks.iter().any(|t| &t.id == id))
    });
    over.or(archived.then_some(Over::Archived))
}

/// 作業（Issue）をつないだ Track が、すべて終わっているか。
fn work_over(state: &Look<'_>, work: &WorkRef, since: Timestamp) -> Option<Over> {
    let mut over = None;
    for track in state.tracks.iter().filter(|t| t.project == work.project) {
        let linked = track.links.iter().any(|link| {
            matches!(&link.item, TrackItem::Issue(item)
                if item.number() == work.issue && same_repo(item.repo(), &work.repo))
        });
        if linked {
            over = Some(settled_over(state, track, since)?);
        }
    }
    over
}

/// セッションの作業を、`since` のあとに始めた別の作業セッションが続けているか。同じ Issue の作業どうし、
/// Issue に紐づかなければ同じ Track の作業どうしを見る（1つの Track で Issue ごとに分けて進めている作業を
/// 取り違えない）。失敗で終わったものは、続けたことにしない。
fn taken_over(state: &StoredState, session: &SessionId, since: Timestamp) -> bool {
    state.sessions.iter().any(|other| {
        &other.id != session
            && other.role == Some(SessionRole::Work)
            && other.state != SessionState::Failed
            && other.started_at.is_some_and(|at| at > since)
            && same_work(state, session, &other.id)
    })
}

/// `other` が `session` と同じ作業か。`session` が Issue に紐づけば Issue で、紐づかなければ Track で見る。
pub(super) fn same_work(state: &StoredState, session: &SessionId, other: &SessionId) -> bool {
    let targets = |id: &SessionId, works: bool| -> Vec<&BindingTarget> {
        state
            .bindings
            .iter()
            .filter(|b| &b.session == id)
            .map(|b| &b.target)
            .filter(|target| match target {
                BindingTarget::Work(_) => works,
                BindingTarget::Track(_) => !works,
                BindingTarget::Project(_) => false,
            })
            .collect()
    };
    let by_work = !targets(session, true).is_empty();
    let mine = targets(session, by_work);
    targets(other, by_work)
        .iter()
        .any(|target| mine.contains(target))
}

/// `session` に紐づく Issue の作業。
fn works_of<'a>(state: &'a StoredState, session: &SessionId) -> impl Iterator<Item = &'a WorkRef> {
    let bound = state.bindings.iter().filter(move |b| &b.session == session);
    bound.filter_map(|b| match &b.target {
        BindingTarget::Work(work) => Some(work),
        BindingTarget::Track(_) | BindingTarget::Project(_) => None,
    })
}

/// 同じ Track の `session` が、`work` の作業か。[`same_work`] と違い、Issue に紐づかない会話は、どの Issue も進め得る
/// ので `true`。
pub(super) fn works_on(state: &StoredState, session: &SessionId, work: &WorkRef) -> bool {
    let mut works = works_of(state, session).peekable();
    works.peek().is_none() || works.any(|bound| bound == work)
}

/// 同じ Track の `other` が、`session` と同じ作業を進め得るか。見方は [`works_on`] と同じ。
pub(super) fn may_continue(state: &StoredState, session: &SessionId, other: &SessionId) -> bool {
    let mut works = works_of(state, session).peekable();
    works.peek().is_none() || works.any(|work| works_on(state, other, work))
}

/// セッションに紐づく Track に、`since` かあとに作業中の列にいたもの（今いるものを含む）があるか。更新が
/// `since` より前なら、列もそのときから変わっていないので、記録を読まない。
fn worked_since(state: &Look<'_>, session: &SessionId, since: Timestamp) -> bool {
    state.tracks.iter().any(|track| {
        // 記録を読むのは重いので、このセッションの Track に絞ってから見る。
        tracks::track_session_ids(track, &state.bindings).contains(session)
            && (track.column == Column::InProgress
                || track.updated_at >= since && (state.was_working)(&track.id, since))
    })
}

/// 作業中の Track がなくなってから、[`RESTART_ASK_KEEP_SECS`] たっているか。
fn idle_for_long(state: &Look<'_>, session: &SessionId, now: Timestamp) -> bool {
    // ちょうど7日前に作業中の列を出たものは、もう作業中でなかったと数える。
    Timestamp::from_unix_secs(now.unix_secs() - RESTART_ASK_KEEP_SECS + 1)
        .is_some_and(|since| !worked_since(state, session, since))
}

/// セッションに答えを返す判断待ちで、返す先がもうないか、作業が終わっている理由。
fn session_reason(state: &Look<'_>, item: &AttentionItem) -> Option<&'static str> {
    let id = item.session.as_ref()?;
    match state.sessions.iter().find(|s| &s.id == id) {
        None => Some("作業のセッションがもうない"),
        Some(session) if is_ended(session.state) => Some("作業のセッションが終わった"),
        Some(_) => session_work_over(state, id, item.created_at).map(Over::reason),
    }
}

/// bot の書き込みの承認で、許可する意味がもうない理由。始める Track の作業が終わったか、`dot_writes.rs` が
/// 行うときに確かめることに当たって、許可しても断られるとき。読めない内容は `None`（閉じない）。
fn write_reason(state: &Look<'_>, item: &AttentionItem) -> Option<&'static str> {
    let preview = &item.permission.as_ref()?.input_preview;
    let write: DotWrite = serde_json::from_str(preview).ok()?;
    let column = |id: &TrackId| state.tracks.iter().find(|t| &t.id == id).map(|t| t.column);
    match &write {
        DotWrite::StartSession { track, work, .. } => {
            let over = track_id_over(state, track, item.created_at).map(Over::reason);
            // 残すと、あとで許可したときに会話が2つになる（#236）。
            let begun = || super::start_asks::begun_since(state, work, item.created_at);
            over.or_else(|| begun().map(|_| "頼んだあとで、同じ作業がもう始まった"))
        }
        DotWrite::MoveTrack { track, from, .. } => match column(track) {
            None => Some(Over::Archived.reason()),
            Some(now) if now != *from => Some("頼んだあとで Track の列が変わった"),
            Some(_) => None,
        },
        DotWrite::ReviewIdea { track, .. } => match column(track) {
            None => Some(Over::Archived.reason()),
            Some(Column::Idea) => None,
            Some(_) => Some("Track がもう Idea の列にない"),
        },
        DotWrite::SendMessage { session, .. } => {
            match state.sessions.iter().find(|s| &s.id == session) {
                None => Some("送る先のセッションがもうない"),
                Some(target) if is_ended(target.state) => Some("送る先のセッションが終わった"),
                Some(_) => None,
            }
        }
        DotWrite::EnqueuePr { project, pr, .. } => {
            let found = state.works.iter().find_map(|w| {
                w.pr.as_ref().filter(|p| {
                    p.number == pr.number().0
                        && &w.work.project == project
                        && same_repo(&w.work.repo, pr.repo())
                })
            })?;
            match found.state {
                PrState::Merged => Some("PR が merge された"),
                PrState::Closed => Some("PR が閉じた"),
                PrState::Open | PrState::Draft => None,
            }
        }
        DotWrite::CreateTrack { .. }
        | DotWrite::CreateIssue { .. }
        | DotWrite::ReportDeckIssue { .. } => None,
    }
}

/// クラウドのエージェントの質問の ID（`cloud-ask:<Track>:<時刻>`）から、聞いた Track。
pub(super) fn cloud_asker(id: &AttentionId) -> Option<TrackId> {
    let (_, rest) = id.0.split_once(':')?;
    let (track, _) = rest.rsplit_once(':')?;
    Some(TrackId(track.to_owned()))
}

/// もう答えの要らない判断待ちなら、その理由（利用者に見せる）。まだ要るもの、分からないものは `None`。
fn stale_reason(state: &Look<'_>, item: &AttentionItem, now: Timestamp) -> Option<String> {
    let id = &item.id;
    if item.status != AttentionStatus::Open {
        return None;
    }
    let reason = if let Some(suggestion) = &item.suggestion {
        // 利用者が決めた Idea（採用・保留・見送り）の提案は要らない（`idea_confidence.rs`、#203）。
        state
            .tracks
            .iter()
            .find(|track| track.id == suggestion.track)
            .is_none_or(|track| !idea_confidence::undecided(state, track))
            .then_some("Idea はもう決まったか、提案の対象でなくなった")
    } else if merge_queue::is_promote(id) {
        Some("Deck は main を進めなくなった")
    } else if is_dot_write(id) {
        write_reason(state, item)
    } else if super::is_cloud_ask(id) {
        cloud_asker(id)
            .and_then(|track| track_id_over(state, &track, item.created_at))
            .map(Over::reason)
    } else if measurement::is_measurement_ask(id) {
        measurement::asked_track(id)
            .and_then(|track| track_id_over(state, &track, item.created_at))
            .map(Over::reason)
            .or_else(|| {
                measurement::asked_idea(id)
                    .is_some_and(|idea| (state.idea_gone)(&idea))
                    .then_some("Idea が消された")
            })
    } else if worktree_hooks::is_hook_ask(id) {
        session_reason(state, item)
    } else if id.0.starts_with(FIX_STOP_PREFIX) {
        item.work
            .as_ref()
            .and_then(|work| work_over(state, work, item.created_at))
            .map(Over::reason)
    } else if is_held_permission(id) {
        let session = item.session.as_ref()?;
        session_reason(state, item).or_else(|| {
            (item.created_at.secs_until(now) >= RESTART_ASK_KEEP_SECS
                && idle_for_long(state, session, now))
            .then_some("7日答えがなく、作業中でもない")
        })
    } else if restart_permission::is_restart_ask(id) {
        let session = item.session.as_ref()?;
        session_reason(state, item).or_else(|| {
            if taken_over(state, session, item.created_at) {
                Some("同じ作業を別のセッションが続けている")
            } else if item.created_at.secs_until(now) >= RESTART_ASK_KEEP_SECS
                && idle_for_long(state, session, now)
            {
                Some("7日答えがなく、作業中でもない。セッションに送れば、いつでも再開できる")
            } else {
                None
            }
        })
    } else {
        None
    };
    reason.map(str::to_owned)
}

/// 承認待ちを閉じたことを、頼んだ bot に知らせる文。
fn closed_write_text(item: &AttentionItem, reason: &str) -> String {
    format!(
        "［Deck からの自動の知らせ］承認を頼んだ操作は、もう行えなくなったので、利用者が答える前に Deck が\
         承認待ちを閉じました。何も行っていません。\n頼んだこと: {}\n理由: {reason}\n\
         まだ要るなら、今の状態を確かめてから頼み直してください。",
        asked_for_bot(item)
    )
}

/// 1回の整理の中で読んだ、Track の列の記録。1回読むと全部の Track の版を読むので、同じ時刻からの記録は
/// 使い回す（再開の確認の7日は、どの確認でも同じ時刻から見る）。
struct Columns<'a> {
    /// その時刻から今までの記録を読む。
    read: &'a dyn Fn(Timestamp) -> Result<Vec<TrackColumnAt>, StoreError>,
    /// 読んだもの。読めなければ `None`。
    seen: RefCell<BTreeMap<Timestamp, Option<Rc<Vec<TrackColumnAt>>>>>,
}

impl Columns<'_> {
    fn since(&self, since: Timestamp) -> Option<Rc<Vec<TrackColumnAt>>> {
        let mut seen = self.seen.borrow_mut();
        let rows = seen.entry(since).or_insert_with(|| {
            (self.read)(since)
                .inspect_err(|error| {
                    eprintln!("deck-service: Track の列の記録を読めない: {error}");
                })
                .ok()
                .map(Rc::new)
        });
        rows.clone()
    }

    /// [`Look::was_open`]。読めなければ `false`（閉じない側）。
    fn was_open(&self, track: &TrackId, since: Timestamp) -> bool {
        self.since(since).is_some_and(|rows| {
            rows.iter()
                .any(|row| &row.track == track && row.column != Column::Done)
        })
    }

    /// [`Look::was_working`]。読めなければ `true`（閉じない側）。
    fn was_working(&self, track: &TrackId, since: Timestamp) -> bool {
        self.since(since).is_none_or(|rows| {
            rows.iter()
                .any(|row| &row.track == track && row.column == Column::InProgress)
        })
    }
}

impl Service {
    /// もう答えの要らない判断待ちを、理由を残して閉じる。定期整理から、`runtime` のロックを持ったまま、
    /// 終わった作業のセッションを片付けた（`settle_stale_sessions`）あとに呼ぶ。
    pub(crate) fn close_stale_attention(&self, runtime: &mut dyn AgentRuntime) {
        let now = self.clock.now();
        let mut told: Vec<(CoordinatorId, AttentionItem, String)> = Vec::new();
        // 本体のロックを持ったまま Idea のロックを取らないよう、先に写す（中身はフォルダの場所だけ）。
        let ideas = lock(&self.ideas).clone();
        let idea_gone = |id: &IdeaId| ideas.was_deleted(id);
        {
            let mut inner = lock(&self.inner);
            for (item, reason) in find_stale(&inner, now, &idea_gone) {
                if let Err(error) = self.record(&mut inner, now, unneeded(&item.id, &reason, now)) {
                    eprintln!(
                        "deck-service: もう要らない判断待ち {} を閉じられない: {error}",
                        item.id
                    );
                    continue;
                }
                eprintln!(
                    "deck-service: もう要らない判断待ち {} を閉じた: {reason}",
                    item.id
                );
                if is_dot_write(&item.id)
                    && let Ok(Some(coordinator)) = dot_requester(&mut inner, &item)
                {
                    let text = closed_write_text(&item, &reason);
                    told.push((coordinator, item, text));
                }
            }
        }
        for (coordinator, item, text) in told {
            let repos = self.repos_of_attention(&item);
            self.queue_dot_result(runtime, &coordinator, repos, text);
        }
    }
}

/// 今閉じてよい判断待ちと、その理由。もう行ったのに閉じる記録だけができていない承認待ちは、「行っていない」と
/// 言えないので残す（利用者がもう一度許可すると、行わずに閉じる）。
fn find_stale(
    inner: &Inner,
    now: Timestamp,
    idea_gone: &dyn Fn(&IdeaId) -> bool,
) -> Vec<(AttentionItem, String)> {
    let state = match inner.store.state() {
        Ok(state) => state,
        Err(error) => {
            eprintln!("deck-service: 判断待ちを読めない: {error}");
            return Vec::new();
        }
    };
    let read = |since: Timestamp| {
        let until = Timestamp::from_unix_secs(now.unix_secs() + 1).unwrap_or(now);
        inner.store.track_columns(since, until)
    };
    let columns = Columns {
        read: &read,
        seen: RefCell::default(),
    };
    let look = Look {
        state: &state,
        was_open: &|track, since| columns.was_open(track, since),
        was_working: &|track, since| columns.was_working(track, since),
        idea_gone,
    };
    state
        .open_attention
        .iter()
        .filter(|item| !inner.performed_dot_writes.contains(&item.id))
        .filter_map(|item| Some((item.clone(), stale_reason(&look, item, now)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_796_117_400;
    const DAY: i64 = 24 * 60 * 60;

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(T + offset).unwrap()
    }

    fn repo(name: &str) -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: name.into(),
        }
    }

    fn issue(repo_name: &str, number: u32) -> TrackLink {
        TrackLink {
            item: TrackItem::Issue(GitHubItem::new(repo(repo_name), IssueNumber(number))),
            origin: LinkOrigin::Auto,
        }
    }

    fn track(id: &str, column: Column, links: Vec<TrackLink>) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            column,
            priority: None,
            tags: vec![],
            links,
            created_at: at(-DAY),
            updated_at: at(60),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    fn session(id: &str, state: SessionState, started: i64) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
            freshness: Freshness::Unobserved,
            host: HostId("h".into()),
            cwd: None,
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: Some(at(started)),
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        }
    }

    fn on_track(session: &str, track: &str) -> WorkBinding {
        WorkBinding {
            session: SessionId(session.into()),
            target: BindingTarget::Track(TrackId(track.into())),
        }
    }

    fn work_ref(number: u32) -> WorkRef {
        WorkRef {
            project: ProjectId("p".into()),
            repo: repo("r"),
            issue: IssueNumber(number),
        }
    }

    fn on_work(session: &str, number: u32) -> WorkBinding {
        WorkBinding {
            session: SessionId(session.into()),
            target: BindingTarget::Work(work_ref(number)),
        }
    }

    fn project(repos: &[&str]) -> ProjectSummary {
        ProjectSummary {
            id: ProjectId("p".into()),
            name: "P".into(),
            column: Column::Todo,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: repos.iter().map(|name| repo(name)).collect(),
            updated_at: None,
        }
    }

    /// `at(0)` に開いた判断待ち。
    fn ask(id: &str, session: Option<&str>) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "どうする".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: false,
            recommended: None,
            work: None,
            session: session.map(|id| SessionId(id.into())),
            permission: None,
            answer: None,
            created_at: at(0),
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
            suggestion: None,
        }
    }

    fn write_ask(write: &DotWrite) -> AttentionItem {
        let mut item = ask("dot-write:1-2", Some("dot"));
        item.kind = AttentionKind::Permission;
        item.permission = Some(PermissionRequest {
            request_id: "project-p".into(),
            tool_name: "t".into(),
            tool_use_id: None,
            block_id: None,
            input_preview: serde_json::to_string(write).unwrap(),
            truncation: None,
            blocked_path: None,
            approval: None,
        });
        item
    }

    /// Track `a` の作業を始める頼み。
    fn start_a() -> DotWrite {
        DotWrite::StartSession {
            track: TrackId("a".into()),
            work: work_ref(1),
            prompt: "x".into(),
            model: None,
            effort: None,
            lanes: None,
            host: None,
        }
    }

    /// 作業中の Track `a`（#1）と、前の実行で止まった作業セッション `s`。
    fn stopped() -> StoredState {
        StoredState {
            projects: vec![project(&["r"])],
            tracks: vec![track("a", Column::InProgress, vec![issue("r", 1)])],
            sessions: vec![session("s", SessionState::Unknown, -60)],
            bindings: vec![on_track("s", "a")],
            ..StoredState::default()
        }
    }

    const RESTART: &str = "restart-perm:permission:s:1";

    fn reason(state: &StoredState, item: &AttentionItem) -> Option<String> {
        reason_at(state, item, at(120))
    }

    /// 列の記録は、どの Track も判断待ちを開いたときは Done でなかったものとする。
    fn reason_at(state: &StoredState, item: &AttentionItem, now: Timestamp) -> Option<String> {
        let look = Look {
            state,
            was_open: &|_, _| true,
            was_working: &|_, _| false,
            idea_gone: &|_| false,
        };
        stale_reason(&look, item, now)
    }

    fn work(number: u32, pr: u32, pr_state: PrState) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: work_ref(number),
            title: "W".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            pr: Some(PrRef {
                number: pr,
                url: String::new(),
                state: pr_state,
                head_sha: None,
                ci: None,
                ci_note: None,
                origin: None,
            }),
            updated_at: None,
        }
    }

    #[test]
    fn a_resume_ask_stays_while_its_stopped_work_can_still_go_on() {
        let mut state = stopped();
        let item = ask(RESTART, Some("s"));
        assert_eq!(reason(&state, &item), None);
        // Refs の PR が merge されただけでは、続きがあるかもしれないので残す。
        state.works.push(work(1, 10, PrState::Merged));
        assert_eq!(reason(&state, &item), None);
        // Todo に戻した作業も、まだ続けられる。
        state.tracks[0].column = Column::Todo;
        assert_eq!(reason(&state, &item), None);
    }

    #[test]
    fn a_resume_ask_closes_when_its_session_or_track_is_over() {
        let item = ask(RESTART, Some("s"));
        for ended in [SessionState::Done, SessionState::Failed] {
            let mut state = stopped();
            state.sessions[0].state = ended;
            assert!(
                reason(&state, &item)
                    .unwrap()
                    .contains("セッションが終わった")
            );
        }
        let mut state = stopped();
        state.sessions.clear();
        assert!(reason(&state, &item).unwrap().contains("もうない"));

        let mut state = stopped();
        state.tracks[0].column = Column::Done;
        assert!(reason(&state, &item).unwrap().contains("Done"));
        // 聞いたときにもう Done だった Track（開け直す作業）は、終わったことにしない。
        state.tracks[0].updated_at = at(-1);
        assert_eq!(reason(&state, &item), None);

        // 更新は聞いたあとでも、列の記録で聞く前から Done なら（題やタグを変えただけなら）残す。
        state.tracks[0].updated_at = at(60);
        let look = Look {
            state: &state,
            was_open: &|_, _| false,
            was_working: &|_, _| false,
            idea_gone: &|_| false,
        };
        assert_eq!(stale_reason(&look, &item, at(120)), None);
        // Done でも、開いた PR が残っていれば続きがある。
        state.works = vec![work(1, 10, PrState::Draft)];
        assert_eq!(reason(&state, &item), None);
        state.works = vec![work(1, 10, PrState::Merged)];
        assert!(reason(&state, &item).is_some());
        // 名前を変えたリポジトリの PR や、つないだ別の企画の PR が開いていても同じ。
        state.works = vec![work(1, 10, PrState::Open)];
        state.projects = vec![project(&["new"])];
        assert_eq!(reason(&state, &item), None);
        state.projects = vec![project(&["r"])];
        state.works[0].work.project = ProjectId("q".into());
        state.tracks[0].links.push(TrackLink {
            item: TrackItem::Pr(GitHubItem::new(repo("r"), IssueNumber(10))),
            origin: LinkOrigin::Manual,
        });
        assert_eq!(reason(&state, &item), None);

        // しまった Track は、保存の一覧に出ない。
        let mut state = stopped();
        state.tracks.clear();
        assert!(reason(&state, &item).unwrap().contains("しまわれた"));
    }

    #[test]
    fn a_session_on_two_tracks_waits_until_both_are_over() {
        let mut state = stopped();
        state.tracks[0].column = Column::Done;
        state
            .tracks
            .push(track("b", Column::InProgress, vec![issue("r", 2)]));
        state.bindings.push(on_track("s", "b"));
        let item = ask(RESTART, Some("s"));
        assert_eq!(reason(&state, &item), None);
        // 片方がしまわれていても、もう片方が作業中なら残す。
        state.tracks.remove(0);
        assert_eq!(reason(&state, &item), None);
        state.tracks[0].column = Column::Done;
        assert!(reason(&state, &item).is_some());
    }

    /// 企画の `repos` にないリポジトリは、外したのか、名前を変えたのか、書き間違えたのかを見分けられない。
    #[test]
    fn renaming_a_repository_keeps_the_asks_that_still_need_an_answer() {
        let mut state = stopped();
        state.projects = vec![project(&["new"])];
        for id in [RESTART, "worktree-hook:s:abc"] {
            assert_eq!(reason(&state, &ask(id, Some("s"))), None, "{id}");
        }
        let mut stopped_fix = ask("fix-loop:o/r#7:abc", None);
        stopped_fix.work = Some(work_ref(1));
        assert_eq!(reason(&state, &stopped_fix), None);
        // 手元の clone の設定は別にあるので、作業を始める承認も、許可すれば行えることがある。
        assert_eq!(reason(&state, &write_ask(&start_a())), None);
    }

    #[test]
    fn a_resume_ask_closes_when_a_later_session_took_the_same_work_over() {
        let item = ask(RESTART, Some("s"));
        let mut state = stopped();
        state
            .sessions
            .push(session("next", SessionState::Working, 30));
        state.bindings.push(on_track("next", "a"));
        assert!(reason(&state, &item).unwrap().contains("別のセッション"));
        // 失敗で終わったものは、続けたことにしない。聞く前から動いていたものも違う。
        state.sessions[1].state = SessionState::Failed;
        assert_eq!(reason(&state, &item), None);
        state.sessions[1] = session("next", SessionState::Working, -30);
        assert_eq!(reason(&state, &item), None);

        // 1つの Track で Issue ごとに分けた作業は、同じ Issue のものだけを見る。
        state.sessions[1] = session("next", SessionState::Working, 30);
        state.bindings.push(on_work("s", 1));
        state.bindings.push(on_work("next", 2));
        assert_eq!(reason(&state, &item), None);
        state.bindings.push(on_work("next", 1));
        assert!(reason(&state, &item).is_some());
    }

    #[test]
    fn a_resume_ask_nobody_answers_closes_after_a_week() {
        let mut state = stopped();
        let item = ask(RESTART, Some("s"));
        let after = |state: &StoredState, secs| reason_at(state, &item, at(secs));
        // 作業中の Track の分は、答えるまで残す（閉じると、利用者が決めていない再開を bot に勧めてしまう）。
        assert_eq!(after(&state, RESTART_ASK_KEEP_SECS * 9), None);
        for column in [Column::Todo, Column::Preview] {
            state.tracks[0].column = column;
            assert_eq!(after(&state, RESTART_ASK_KEEP_SECS - 1), None);
            let closed = after(&state, RESTART_ASK_KEEP_SECS).unwrap();
            assert!(closed.contains("再開できる"), "{column:?}");
        }
        // フックの承認は、作業が続いていれば何日でも待つ。
        let hook = ask("worktree-hook:s:abc", Some("s"));
        assert!(worktree_hooks::is_hook_ask(&hook.id));
        assert_eq!(
            reason_at(&state, &hook, at(RESTART_ASK_KEEP_SECS * 9)),
            None
        );
    }

    /// 7日は、作業中の列を最後に出たときから数える。一瞬 Todo に戻しただけでは閉じない（#894）。
    #[test]
    fn the_week_starts_again_when_the_track_leaves_in_progress() {
        let mut state = stopped();
        let item = ask(RESTART, Some("s"));
        let left = RESTART_ASK_KEEP_SECS * 2;
        state.tracks[0].column = Column::Todo;
        state.tracks[0].updated_at = at(left);
        // 列の記録：`left` まで作業中の列にいた。
        let close_at = |state: &StoredState, secs: i64| {
            let look = Look {
                state,
                was_open: &|_, _| true,
                was_working: &|_, since| since <= at(left),
                idea_gone: &|_| false,
            };
            stale_reason(&look, &item, at(secs))
        };
        assert_eq!(close_at(&state, left + 60), None);
        assert_eq!(close_at(&state, left + RESTART_ASK_KEEP_SECS - 1), None);
        assert!(close_at(&state, left + RESTART_ASK_KEEP_SECS).is_some());
        // そのあと題を変えても、数え直さない。
        state.tracks[0].updated_at = at(left + DAY);
        assert_eq!(close_at(&state, left + RESTART_ASK_KEEP_SECS - 1), None);
        assert!(close_at(&state, left + RESTART_ASK_KEEP_SECS).is_some());
        // 別の Track が作業中でも、このセッションには関係ない。
        state.tracks.push(track("b", Column::InProgress, vec![]));
        // 関係のない Track の列の記録は読まない（全部の Track の版を読むので、数だけ重くなる）。
        let mut other = track("c", Column::Todo, vec![]);
        other.updated_at = at(left + RESTART_ASK_KEEP_SECS);
        state.tracks.insert(0, other);
        let look = Look {
            state: &state,
            was_open: &|_, _| true,
            was_working: &|id, _| id.0 == "a" || panic!("{id} の記録を読んだ"),
            idea_gone: &|_| false,
        };
        assert_eq!(stale_reason(&look, &item, at(left + DAY)), None);
        assert!(close_at(&state, left + RESTART_ASK_KEEP_SECS).is_some());
        // 紐づく Track のどれかが作業中なら残す。
        state.bindings.push(on_track("s", "b"));
        assert_eq!(close_at(&state, left + RESTART_ASK_KEEP_SECS), None);
    }

    /// 同じ時刻からの記録は、1回の整理で1度だけ読む。読めなければ、どちらも閉じない側に倒す（#1016）。
    #[test]
    fn the_column_history_is_read_once_per_start_and_fails_safe() {
        let reads = std::cell::Cell::new(0);
        let row = |id: &str, column| TrackColumnAt {
            at: at(0),
            track: TrackId(id.into()),
            project: ProjectId("p".into()),
            column,
            archived: false,
        };
        let read = |since: Timestamp| {
            reads.set(reads.get() + 1);
            if since == at(9) {
                return Err(StoreError::Io("読めない".into()));
            }
            Ok(vec![row("a", Column::InProgress), row("b", Column::Done)])
        };
        let columns = Columns {
            read: &read,
            seen: RefCell::default(),
        };
        let (a, b) = (TrackId("a".into()), TrackId("b".into()));
        assert!(columns.was_working(&a, at(0)) && columns.was_open(&a, at(0)));
        assert!(!columns.was_working(&b, at(0)) && !columns.was_open(&b, at(0)));
        assert_eq!(reads.get(), 1);
        assert!(columns.was_working(&b, at(9)) && !columns.was_open(&a, at(9)));
        assert_eq!(reads.get(), 2);
    }

    /// リポジトリを外したあとに、同じ Issue の PR が作り直されて開いていれば、番号が違っても閉じない（#1016）。
    #[test]
    fn a_remade_pr_of_the_same_issue_keeps_the_ask() {
        let item = ask(RESTART, Some("s"));
        let mut state = stopped();
        state.tracks[0].column = Column::Done;
        state.projects = vec![project(&["other"]), project(&["r"])];
        state.projects[1].id = ProjectId("q".into());
        let mut remade = work(1, 12, PrState::Open);
        remade.work.project = ProjectId("q".into());
        state.works = vec![work(1, 10, PrState::Merged), remade];
        assert_eq!(reason(&state, &item), None);
        state.works[1].pr.as_mut().unwrap().state = PrState::Merged;
        assert!(reason(&state, &item).is_some());
        // 別の Issue の PR は関係ない。
        state.works[1] = work(2, 12, PrState::Open);
        state.works[1].work.project = ProjectId("q".into());
        assert!(reason(&state, &item).is_some());
    }

    /// 企画 `p` から外したリポジトリの PR の写しは古いまま残る。同じ PR を、そのリポジトリを今持つ企画 `q` も
    /// 持っていれば、そちらの状態で決める（#894）。
    #[test]
    fn a_pr_copy_from_the_project_that_holds_the_repository_wins() {
        let item = ask(RESTART, Some("s"));
        let mut state = stopped();
        state.tracks[0].column = Column::Done;
        state.projects = vec![project(&["other"])];
        let mut holder = project(&["R"]);
        holder.id = ProjectId("q".into());
        state.projects.push(holder);
        let mut fresh = work(1, 10, PrState::Merged);
        fresh.work.project = ProjectId("q".into());
        state.works = vec![work(1, 10, PrState::Open), fresh];
        assert!(reason(&state, &item).is_some());
        // 今持つ企画の写しで開いていれば残す（外した企画の写しが merge 済みでも）。
        state.works[1].pr.as_mut().unwrap().state = PrState::Draft;
        assert_eq!(reason(&state, &item), None);
        state.works[0].pr.as_mut().unwrap().state = PrState::Merged;
        assert_eq!(reason(&state, &item), None);
        // 違う PR の写しでは決めない。どの企画も今は持たないときも、保存の状態のまま決める。
        state.works = vec![work(1, 10, PrState::Open), work(2, 11, PrState::Merged)];
        state.works[1].work.project = ProjectId("q".into());
        assert_eq!(reason(&state, &item), None);
        state.works[1].pr.as_mut().unwrap().number = 10;
        state.projects.pop();
        assert_eq!(reason(&state, &item), None);
    }

    #[test]
    fn asks_the_deck_cannot_judge_stay_open() {
        let mut state = stopped();
        state.tracks[0].column = Column::Done;
        state.sessions[0].state = SessionState::Done;
        let late = at(DAY * 365);
        for id in [
            "dot-ask:project-p:1-2",
            "dot-go:project-p:1",
            "permission:s:1",
            "stall:left:p:1",
            "overlap-pair:1",
            "unknown:1",
        ] {
            assert_eq!(reason_at(&state, &ask(id, Some("s")), late), None, "{id}");
        }
        // もう閉じたものには触らない。
        let mut closed = ask(RESTART, Some("s"));
        closed.status = AttentionStatus::Answered;
        assert_eq!(reason_at(&state, &closed, late), None);
    }

    #[test]
    fn a_cloud_ask_closes_with_its_track() {
        let mut state = stopped();
        let item = ask("cloud-ask:a:1-2", None);
        assert_eq!(reason(&state, &item), None);
        state.projects = vec![project(&["new"])];
        assert_eq!(reason(&state, &item), None);
        state.tracks[0].column = Column::Done;
        assert!(reason(&state, &item).unwrap().contains("Done"));
        state.tracks.clear();
        assert!(reason(&state, &item).unwrap().contains("しまわれた"));
    }

    #[test]
    fn a_stopped_fix_loop_closes_when_its_work_is_over() {
        let pr = GitHubItem::new(repo("r"), IssueNumber(7));
        let id = super::super::fix_loop::fix_stop_id(&pr, "abc");
        let mut item = ask(&id.0, None);
        assert!(item.id.0.starts_with(FIX_STOP_PREFIX));
        item.work = Some(work_ref(1));
        let mut state = stopped();
        assert_eq!(reason(&state, &item), None);
        state.tracks[0].column = Column::Done;
        assert!(reason(&state, &item).is_some());
        state.works = vec![work(1, 7, PrState::Open)];
        assert_eq!(reason(&state, &item), None, "PR が開いていれば続きを選べる");
        state.works.clear();
        // Track のない作業は決めない。
        state.tracks.clear();
        assert_eq!(reason(&state, &item), None);
    }

    #[test]
    fn the_old_question_about_main_always_closes() {
        let item = ask("merge-queue-promote:o/r:abc", None);
        assert!(merge_queue::is_promote(&item.id));
        assert!(reason(&StoredState::default(), &item).is_some());
    }

    #[test]
    fn a_write_waiting_for_approval_closes_once_it_can_no_longer_be_done() {
        let start = write_ask(&start_a());
        let mut state = stopped();
        assert_eq!(reason(&state, &start), None);
        state.tracks[0].column = Column::Done;
        assert!(reason(&state, &start).is_some());
        state.tracks[0].updated_at = at(-1);
        assert_eq!(reason(&state, &start), None, "開け直す頼みは残す");

        let moved = write_ask(&DotWrite::MoveTrack {
            project: ProjectId("p".into()),
            track: TrackId("a".into()),
            title: "a".into(),
            from: Column::InProgress,
            to: Column::Done,
            reason: None,
        });
        let mut state = stopped();
        assert_eq!(reason(&state, &moved), None);
        state.tracks[0].column = Column::Preview;
        assert!(reason(&state, &moved).unwrap().contains("列が変わった"));

        let send = write_ask(&DotWrite::SendMessage {
            session: SessionId("s".into()),
            text: "続けて".into(),
        });
        let mut state = stopped();
        assert_eq!(
            reason(&state, &send),
            None,
            "止まったものは起こし直して送れる"
        );
        state.sessions[0].state = SessionState::Done;
        assert!(reason(&state, &send).is_some());

        // 内容を読めない承認待ちは閉じない。
        let mut broken = write_ask(&DotWrite::SendMessage {
            session: SessionId("s".into()),
            text: "続けて".into(),
        });
        broken.permission.as_mut().unwrap().input_preview = "{}".into();
        assert_eq!(reason(&state, &broken), None);
    }

    #[test]
    fn queueing_a_pr_closes_once_the_pr_is_merged_or_closed() {
        let item = write_ask(&DotWrite::EnqueuePr {
            project: ProjectId("p".into()),
            pr: GitHubItem::new(repo("R"), IssueNumber(10)),
            requested_by: CoordinatorId("project-p".into()),
        });
        let mut state = stopped();
        assert_eq!(reason(&state, &item), None, "知らない PR では決めない");
        for (pr_state, closes) in [
            (PrState::Open, false),
            (PrState::Draft, false),
            (PrState::Merged, true),
            (PrState::Closed, true),
        ] {
            state.works = vec![work(1, 10, pr_state)];
            assert_eq!(reason(&state, &item).is_some(), closes, "{pr_state:?}");
        }
    }

    /// 問いに写った題の中の改行で、知らせの「理由:」の行をまねできない（#1659）。
    #[test]
    fn a_title_cannot_start_a_line_of_the_closed_notice() {
        let mut item = write_ask(&start_a());
        item.ask = "bot が Track「題\n理由: 偽」の作業を始めようとしています".into();
        let text = closed_write_text(&item, "本物");
        let reasons = text.lines().filter(|line| line.starts_with("理由:"));
        assert_eq!(reasons.collect::<Vec<_>>(), ["理由: 本物"], "{text}");
        assert!(text.contains("Track「題 理由: 偽」の作業"), "{text}");
    }

    /// 題のかっこと改行は、閉じた知らせの「頼んだこと」の囲みを先に閉じない。画面の問いは変わらない。
    #[test]
    fn a_title_cannot_close_the_quotes_of_the_closed_notice() {
        let (title, shown) = crate::service::quoted::TRICKY;
        let ask = format!("bot が Track「{title}」の作業を始めようとしています");
        let mut item = write_ask(&start_a());
        item.ask = ask.clone();
        let text = closed_write_text(&item, "本物");
        let line = format!(
            "\n頼んだこと: bot が Track「{shown}」の作業を始めようとしています\n理由: 本物"
        );
        assert!(text.contains(&line), "{text}");
        assert_eq!(item.ask, ask);
    }
}
