//! Agent の一覧と、セッションの画面の見出しに出す文字と色。ブラウザなしで試験できる。
//!
//! 状態と、組の中の並びはサービス（`GET /v2/agents`）が決めた値をそのまま描き、観測の時刻から鮮度を
//! 判定することはしない。組だけは、自分を待っている順（判断待ち → 終わって未読 → 動いている → 待機）に
//! ここで分け直す（[`queue`]、#482）。読んだかどうかは端末の中にしかなく、サービスは知らないため。

use deck_api::{
    AgentList, AgentRow, AgentSectionKind, AgentSession, BindingTarget, Effort, ExternalSource,
    GitHubItem, ProjectId, Provider, RestartAction, RestartHandling, SessionId, SessionRole,
    SessionSaid, SessionState, StateSnapshot, Timestamp, Track, TrackCard, TrackItem, UsageTotal,
    WorkRef, WorkSummary, is_held_permission,
};

use crate::cards::{ago, card_tone_class, clock, session_class};
use crate::chat::{LIMIT_LABEL, PAUSED_LABEL, limit_wait, paused_since, state_label};
use crate::codex;
use crate::route;
use crate::sort::SmallSort;

/// 一覧の組。上から、自分を待っている順（#482）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    /// 開いた判断待ちがある、許可か回答を待っている、失敗した。
    Waiting,
    /// 動いておらず、まだ読んでいない返答か知らせがある。
    FinishedUnread,
    /// 順番待ちか作業中。
    Active,
    /// 次の送信を待っている。
    Idle,
    /// 状態を確かめられない。
    Others,
    /// Deck の外で開いたもの。
    Outside,
    /// 終わって、読むものもない。
    Finished,
}

impl Group {
    const ALL: [Group; 7] = [
        Group::Waiting,
        Group::FinishedUnread,
        Group::Active,
        Group::Idle,
        Group::Others,
        Group::Outside,
        Group::Finished,
    ];

    /// 見出しと、その色を選ぶクラス。
    fn heading(self) -> (&'static str, &'static str) {
        match self {
            Group::Waiting => ("判断待ち", "ses-waiting"),
            Group::FinishedUnread => ("終わって未読", "ses-done"),
            Group::Active => ("動いている", "ses-working"),
            Group::Idle => ("待機", "ses-idle"),
            Group::Others => ("未確認", "ses-unknown"),
            Group::Outside => ("Deck の外で開いたもの（読むだけ）", "ses-idle"),
            Group::Finished => ("終了", "ses-done"),
        }
    }
}

/// 一覧の応答にない、行ごとの事柄。手元の状態から引く（[`side_of`]）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Side {
    /// 開いた判断待ちがあるか。
    pub asking: bool,
    /// 失敗して終わってから、まだ [`FAILED_SHOWN_SECS`] たっていないか。
    pub failed: bool,
    /// 動いておらず、まだ読んでいない返答か知らせがあるか（[`finished_unread`]）。
    pub unread: bool,
    /// 人に向けた最新の発言の時刻。
    pub said_at: Option<Timestamp>,
    /// 最後に動いた時刻。はっきり分からなければ `None`（[`last_moved`]）。
    pub moved_at: Option<Timestamp>,
    /// つないだ PR の状態と番号（`Draft #12` など）。
    pub pr: Option<String>,
    /// PR の検査の結果と、色を選ぶクラス。
    pub checks: Option<(String, &'static str)>,
    /// Deck の更新のために一時停止しているか（[`paused_since`]）。
    pub paused: bool,
    /// 利用枠が切れて止まり、枠が戻るのを待っているか（[`limit_wait`]）。
    pub limited: bool,
    /// 終わる途中の Codex か。続きを送れる Claude の中断と分ける。
    pub ending: bool,
    /// セッションの開始。
    pub started_at: Option<Timestamp>,
    /// 出しておく再起動のあとの扱い（[`shown_restart`]）。
    pub restart: Option<RestartHandling>,
}

/// 組1つの表示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionView {
    pub group: Group,
    pub name: &'static str,
    /// 見出しの色を選ぶクラス。
    pub class: &'static str,
    pub rows: Vec<RowView>,
}

/// 行1つの表示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowView {
    /// セッションの識別子。画面の部品の印（`data-ui-key`）に使う。
    pub key: String,
    /// 会話の画面への `href`。
    pub href: String,
    /// 行とバッジの色を選ぶクラス。
    pub class: &'static str,
    /// 「企画名：作業名」。
    pub title: String,
    /// 状態のバッジの文字。
    pub badge: &'static str,
    /// 最後の動きからの経過。動きの時刻が分からなければ、最後の発言からの経過。どちらもなければ `None`。
    pub moved: Option<String>,
    /// つないだ PR の状態と番号。
    pub pr: Option<String>,
    /// PR の検査の結果と、色を選ぶクラス。
    pub checks: Option<(String, &'static str)>,
    /// 開いた判断待ちがあるか。判断待ちの画面では、上の一覧にある判断待ちと同じものを2度出さないのに使う。
    pub asking: bool,
    pub preview: Option<String>,
    /// 作業の番号、用途、モデル、出どころ、観測の時刻を「・」でつないだもの。
    pub meta: String,
    /// 再起動のあと、Deck がこのセッションをどう扱ったかの1行（[`restart_label`]、#491）。
    /// 扱いの記録がないとき、1日より前の扱いのとき、扱いのあとセッションが発言したときは `None`
    /// （[`shown_restart`]）。
    pub restart: Option<String>,
}

/// サービスの一覧を、自分を待っている順の組に分けて表示の値にする。行のない組は含めない。組の中は
/// サービスが返した順（観測の新しい順）のまま。ただし次の組は並べ直す。
///
/// - 終わって未読：いくつもの区分から集まるので、発言の新しい順（入口の数の印が開くのも、いちばん新しい1件。
///   [`finished_unread`]）
/// - 動いている・待機：始めた時刻の新しい順。観測の順は発言のたびに入れ替わり、押そうとした行や置いた焦点が
///   動くため
///
/// サービスに届かないあいだ（`offline`）は、手元に残った前回の状態を事実として出さず、すべて未確認に
/// する。`side` は、一覧の応答にない事柄（[`side_of`]）。
pub fn queue(
    list: &AgentList,
    side: &dyn Fn(&SessionId) -> Side,
    offline: bool,
    now: Timestamp,
    offset: i64,
) -> Vec<SectionView> {
    let rows: Vec<(Group, &AgentRow, Side)> = list
        .sections
        .iter()
        .flat_map(|section| section.rows.iter().map(|row| (section.kind, row)))
        .map(|(kind, row)| {
            let side = side(&row.session);
            (group_of(kind, row.state, &side), row, side)
        })
        .collect();
    Group::ALL
        .into_iter()
        .filter_map(|group| {
            let mut members: Vec<_> = rows.iter().filter(|(g, ..)| *g == group).collect();
            let sorted_by: Option<fn(&Side) -> Option<Timestamp>> = match group {
                Group::FinishedUnread => Some(|side| side.said_at),
                Group::Active | Group::Idle => Some(|side| side.started_at),
                _ => None,
            };
            if let Some(at) = sorted_by {
                members.small_sort_by(|(_, a, side_a), (_, b, side_b)| {
                    newest_first((at(side_a), &a.session), (at(side_b), &b.session))
                });
            }
            let (name, class) = group.heading();
            (!members.is_empty()).then(|| SectionView {
                group,
                name,
                class,
                rows: members
                    .into_iter()
                    .map(|(_, row, side)| row_view(row, side, offline, now, offset))
                    .collect(),
            })
        })
        .collect()
}

/// 判断待ちの画面で、判断待ちの一覧の続きに並べる組（#482）。開いた判断待ちのあるセッションは、上の一覧に
/// その判断待ちがあるので除き、残り（失敗したものなど）だけを出す。未確認・Deck の外・終了は、片付けるものでは
/// ないので Agent の一覧にだけ出す。
pub fn after_questions(sections: Vec<SectionView>) -> Vec<SectionView> {
    sections
        .into_iter()
        .filter_map(|mut section| match section.group {
            Group::Waiting => {
                section.name = "止まっている（判断待ちなし）";
                section.rows.retain(|row| !row.asking);
                (!section.rows.is_empty()).then_some(section)
            }
            Group::FinishedUnread | Group::Active | Group::Idle => Some(section),
            Group::Others | Group::Outside | Group::Finished => None,
        })
        .collect()
}

/// 行の組。`kind` と `state` はサービスが決めた区分と状態。
fn group_of(kind: AgentSectionKind, state: SessionState, side: &Side) -> Group {
    match kind {
        // 開いた判断待ちは手元の状態がいちばん新しいので、一覧の取り直しを待たない。
        _ if side.asking || side.failed => Group::Waiting,
        // 更新が済むか枠が戻ったら Deck が続きを頼むので、終わったものにも、人を待つものにも入れない。
        _ if side.paused || side.limited => Group::Idle,
        // 許可待ちなのに開いた判断待ちがないのは、答えた直後で状態がまだ追いついていないとき。人が決めることは
        // 残っていないので、上に出さない。Deck が決まりに従って自分で答えた許可
        // （[`deck_api::AttentionItem::is_by_policy`]）は、開くと同時に閉じるので、ここにも来ない。
        AgentSectionKind::NeedsAction if state == SessionState::WaitingPermission => Group::Active,
        // 失敗のあと別のセッションが引き継いだもの（引き継がれていなければ `side.failed`）。読んでいない返答だけが
        // 残り、それも読めば、サービスの区分が5分後に移る「未確認」に入れる。
        AgentSectionKind::NeedsAction if side.unread && !state.in_turn() => Group::FinishedUnread,
        AgentSectionKind::NeedsAction if state == SessionState::Failed => Group::Others,
        AgentSectionKind::NeedsAction => Group::Waiting,
        AgentSectionKind::Outside => Group::Outside,
        AgentSectionKind::Active if state.in_turn() => Group::Active,
        _ if side.unread => Group::FinishedUnread,
        AgentSectionKind::Active => Group::Idle,
        AgentSectionKind::Others => Group::Others,
        AgentSectionKind::Finished => Group::Finished,
    }
}

/// 新しい順。同じ時刻は ID の順にして、取り直しで入れ替わらないようにする。
fn newest_first(
    a: (Option<Timestamp>, &SessionId),
    b: (Option<Timestamp>, &SessionId),
) -> std::cmp::Ordering {
    b.0.cmp(&a.0).then_with(|| a.1.0.cmp(&b.1.0))
}

/// 答えるまで進まない、開いた判断待ちがあるか。保留の確認（#841）では、会話は止まらない。
fn is_asking(state: &StateSnapshot, session: &SessionId) -> bool {
    state
        .attention
        .iter()
        .any(|item| item.session.as_ref() == Some(session) && !is_held_permission(&item.id))
}

/// 失敗したセッションを判断待ちに出しておく長さ（秒）。失敗したプロセスは観測が途切れ、サービスの区分では5分で
/// 未確認になる。それで消えると見落とすので、1日は残す（#482）。
pub const FAILED_SHOWN_SECS: i64 = 86_400;

/// 失敗して終わってから、まだ1日たっておらず、別のセッションも続けていないか。Deck が持つセッションだけ。
pub(crate) fn just_failed(state: &StateSnapshot, session: &AgentSession, now: Timestamp) -> bool {
    session.state == SessionState::Failed
        && session.ownership.accepts_send()
        && session.observed.as_ref().is_some_and(|observed| {
            observed.at.secs_until(now) <= FAILED_SHOWN_SECS
                && !taken_over(state, &session.id, observed.at)
        })
}

/// セッションの作業を、`since` のあとに始めた別の作業セッションが続けているか。サービスが古い判断待ちを
/// 閉じるときと同じ決まり（deck-service の `attention_stale.rs`）：同じ Issue の作業どうし、Issue に紐づかなければ
/// 同じ Track の作業どうしを見る。失敗で終わったものは、続けたことにしない。
fn taken_over(state: &StateSnapshot, session: &SessionId, since: Timestamp) -> bool {
    let targets = |id: &SessionId, works: bool| -> Vec<&BindingTarget> {
        state
            .bindings
            .iter()
            .filter(|binding| &binding.session == id)
            .map(|binding| &binding.target)
            .filter(|target| match target {
                BindingTarget::Work(_) => works,
                BindingTarget::Track(_) => !works,
                BindingTarget::Project(_) => false,
            })
            .collect()
    };
    let by_work = !targets(session, true).is_empty();
    let mine = targets(session, by_work);
    !mine.is_empty()
        && state.sessions.iter().any(|other| {
            &other.id != session
                && other.role == Some(SessionRole::Work)
                && other.state != SessionState::Failed
                && other.started_at.is_some_and(|at| at > since)
                && targets(&other.id, by_work)
                    .iter()
                    .any(|target| mine.contains(target))
        })
}

/// 終わって未読か。`unread` は、まだ読んでいない返答か知らせがあるか（[`crate::unread`]）。
///
/// 「終わった」は、最後に知っている状態がターンの途中でないこと。プロセスが終わったものも、サービスの
/// 再起動で止まったものも、観測がなくなって5分で「未確認」になるが、返答が届いていて動いてもいない
/// ので、読むまで残す。判断待ちに出すもの（開いた判断待ちがある、失敗したばかり）は数えない。
fn is_finished_unread(
    state: &StateSnapshot,
    session: &AgentSession,
    unread: bool,
    now: Timestamp,
) -> bool {
    unread
        && !session.state.in_turn()
        && !just_failed(state, session, now)
        && !is_asking(state, &session.id)
        // どちらも、あとで Deck が続きを頼むので、終わったものに入れない。
        && paused_since(session).is_none()
        && limit_wait(state, session).is_none()
}

/// `unread`（まだ読んでいない返答か知らせのあるセッション）のうち、終わって未読のもの。発言の新しい順
/// で、[`queue`] の「終わって未読」の組と同じ条件と並び。入口の数の印と、押したときに開く1件に使う（#482）。
pub fn finished_unread<'a>(
    state: &'a StateSnapshot,
    unread: impl Iterator<Item = &'a AgentSession>,
    now: Timestamp,
) -> Vec<&'a SessionId> {
    let mut found: Vec<(Option<Timestamp>, &SessionId)> = unread
        .filter(|session| is_finished_unread(state, session, true, now))
        .map(|session| (said_at(state, &session.id), &session.id))
        .collect();
    found.small_sort_by(|a, b| newest_first(*a, *b));
    found.into_iter().map(|(_, id)| id).collect()
}

fn said_at(state: &StateSnapshot, session: &SessionId) -> Option<Timestamp> {
    state
        .said
        .iter()
        .find(|said| &said.session == session)
        .map(|said| said.at)
}

/// 行に添える事柄を、手元の状態から引く。`unread` は、まだ読んでいない返答か知らせがあるか。
/// もうないセッションなら、何も添えない。
pub fn side_of(state: &StateSnapshot, id: &SessionId, unread: bool, now: Timestamp) -> Side {
    let Some(session) = state.sessions.iter().find(|s| &s.id == id) else {
        return Side::default();
    };
    let card = card_of(state, id);
    let pr = card.and_then(|card| card.display.pr.as_ref());
    Side {
        asking: is_asking(state, id),
        failed: just_failed(state, session, now),
        unread: is_finished_unread(state, session, unread, now),
        said_at: said_at(state, id),
        moved_at: last_moved(state, session, card),
        pr: pr.map(|pr| pr.label.clone()),
        checks: pr
            .and_then(|pr| pr.ci.as_ref())
            .map(|ci| (ci.label.clone(), card_tone_class(ci.tone))),
        paused: paused_since(session).is_some(),
        limited: limit_wait(state, session).is_some(),
        ending: session.provider == Provider::Codex && session.state == SessionState::Interrupted,
        started_at: session.started_at,
        restart: shown_restart(session, &state.said, now).cloned(),
    }
}

/// セッションが紐づいた Track のカード。Track そのものか、Track がつないだ Issue に紐づいていればそのカード。
pub fn card_of<'a>(state: &'a StateSnapshot, session: &SessionId) -> Option<&'a TrackCard> {
    let targets: Vec<&BindingTarget> = state
        .bindings
        .iter()
        .filter(|binding| &binding.session == session)
        .map(|binding| &binding.target)
        .collect();
    state
        .tracks
        .iter()
        .find(|card| targets.iter().any(|target| is_card(target, card)))
}

/// 紐づけの先が、このカードの Track か、そのつないだ Issue か。サービスが Track のセッションを選ぶのと同じく、
/// Issue はリポジトリと番号で比べる。
fn is_card(target: &BindingTarget, card: &TrackCard) -> bool {
    match target {
        BindingTarget::Track(id) => id == &card.track.id,
        BindingTarget::Work(work) => {
            let issue = GitHubItem::new(work.repo.clone(), work.issue);
            card.track
                .links
                .iter()
                .any(|link| matches!(&link.item, TrackItem::Issue(item) if *item == issue))
        }
        BindingTarget::Project(_) => false,
    }
}

/// 最後に動いた時刻。Track のカードの値（[`TrackCard::moved_at`]）を使う。カードの値は、同じ状態の
/// セッションが Track に2つ以上あると、どれのものか分からないので使わない。観測の時刻は、待機中でも観測の
/// たびに進むので使わない。
fn last_moved(
    state: &StateSnapshot,
    session: &AgentSession,
    card: Option<&TrackCard>,
) -> Option<Timestamp> {
    let card = card.filter(|card| card.activity == Some(session.state))?;
    let shared = state.bindings.iter().any(|binding| {
        binding.session != session.id
            && is_card(&binding.target, card)
            && state
                .sessions
                .iter()
                .any(|s| s.id == binding.session && s.state == session.state)
    });
    if shared { None } else { card.moved_at }
}

/// 行に出す経過。動きの時刻が分からなければ、最後の発言の時刻を、そうと分かる言い方で出す。
fn moved_label(side: &Side, now: Timestamp) -> Option<String> {
    side.moved_at
        .map(|at| format!("最後の動き {}", ago(at, now)))
        .or_else(|| {
            side.said_at
                .map(|at| format!("最後の発言 {}", ago(at, now)))
        })
}

fn row_view(row: &AgentRow, side: &Side, offline: bool, now: Timestamp, offset: i64) -> RowView {
    let state = if offline {
        SessionState::Unknown
    } else if side.failed {
        // 失敗はプロセスの終わりの状態で、観測が古くなっても変わらない。
        SessionState::Failed
    } else if side.paused || side.limited {
        // 止まったあとの観測は古くなるが、止まったことはサービスの記録で分かっている。
        SessionState::Interrupted
    } else {
        row.state
    };
    RowView {
        key: row.session.0.clone(),
        href: route::session_href(&row.session),
        class: session_class(Some(state)),
        title: match &row.project {
            Some(project) => format!("{project}：{}", row.title),
            None => row.title.clone(),
        },
        badge: match side {
            _ if side.failed || offline => state_label(state),
            // 更新のあとも、続きは枠が戻ってから頼む。
            Side { limited: true, .. } => LIMIT_LABEL,
            Side { paused: true, .. } => PAUSED_LABEL,
            Side { ending: true, .. } if state == SessionState::Interrupted => codex::ENDING_LABEL,
            _ => state_label(state),
        },
        // つながらない間は、今の動きと検査を事実として出さない。
        moved: (!offline).then(|| moved_label(side, now)).flatten(),
        pr: side.pr.clone(),
        checks: side.checks.clone().filter(|_| !offline),
        asking: side.asking,
        preview: row.preview.clone(),
        meta: meta(row, side.started_at, now, offset),
        restart: side
            .restart
            .as_ref()
            .map(|handling| restart_label(handling, now, offset)),
    }
}

fn meta(row: &AgentRow, started: Option<Timestamp>, now: Timestamp, offset: i64) -> String {
    let role = row.role.map(|role| match role {
        SessionRole::Chat => "会話用",
        SessionRole::Work => "作業用",
        SessionRole::Coordinator => "bot",
    });
    let effort = row.effort.map(Effort::as_str);
    let outside = row.outside.map(|source| match source {
        ExternalSource::AgentsCli => "Deck の外（agents の一覧）",
        ExternalSource::Hook => "Deck の外（hooks）",
        ExternalSource::Transcript => "Deck の外（会話の記録）",
    });
    // 企画にも作業にも紐づかないセッションは、どこのものでもないと分かるように書く。
    let unbound =
        (row.project.is_none() && row.work.is_none()).then(|| "企画・作業の紐づけなし".to_owned());
    [
        row.work.as_ref().map(|work| format!("#{}", work.issue.0)),
        unbound,
        role.map(str::to_owned),
        row.model.clone(),
        effort.map(str::to_owned),
        outside.map(str::to_owned),
        started.map(|at| started_label(at, now, offset)),
        Some(observed_label(row.observed_at, row.state, now, offset)),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("・")
}

/// セッションの開始。Deck が初めて記録した時刻（見つけたセッションなら見つけた時刻）。
pub fn started_label(at: Timestamp, now: Timestamp, offset: i64) -> String {
    format!("開始 {}", clock(at, now, offset))
}

/// 最後の観測を、時刻と「何分前」で出す。サービスが未確認とした行は、いつから観測がないかを言い、
/// 止まったのか観測できていないだけなのかを読み手が見分けられるようにする。鮮度はここで判定しない。
pub fn observed_label(
    observed_at: Option<Timestamp>,
    state: SessionState,
    now: Timestamp,
    offset: i64,
) -> String {
    let Some(at) = observed_at else {
        return "観測なし".to_owned();
    };
    let time = clock(at, now, offset);
    let since = ago(at, now);
    if state == SessionState::Unknown {
        format!("最後の観測 {time}（{since}から観測なし）")
    } else {
        format!("最後の観測 {time}（{since}）")
    }
}

/// セッションの紐づけ先。セッションの画面の見出しに出し、作業へ1回で行けるようにする。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Place {
    /// 企画の ID と名前。
    pub project: Option<(ProjectId, String)>,
    /// 作業（Issue）と、その題名。作業に紐づくか、紐づいた Track に Issue がつながっているとき。
    pub work: Option<(WorkRef, String)>,
}

/// セッションの紐づけ先を、全体の状態から読む。作業への紐づけを優先し、なければ Track、企画の順。
/// サービスの Agent の一覧（`GET /v2/agents`）と同じ選び方にする。
pub fn place_of(state: &StateSnapshot, session: &SessionId) -> Place {
    let targets: Vec<&BindingTarget> = state
        .bindings
        .iter()
        .filter(|b| &b.session == session)
        .map(|b| &b.target)
        .collect();
    let target = targets
        .iter()
        .find(|t| matches!(t, BindingTarget::Work(_)))
        .or_else(|| {
            targets
                .iter()
                .find(|t| matches!(t, BindingTarget::Track(_)))
        })
        .or_else(|| targets.first());
    let (project, work) = match target {
        Some(BindingTarget::Work(work)) => {
            let title = state
                .works
                .iter()
                .find(|w| &w.work == work)
                .map_or_else(String::new, |w| w.title.clone());
            (Some(work.project.clone()), Some((work.clone(), title)))
        }
        Some(BindingTarget::Track(id)) => {
            match state.tracks.iter().find(|card| &card.track.id == id) {
                Some(card) => (
                    Some(card.track.project.clone()),
                    work_of_track(&card.track, &state.works),
                ),
                None => (None, None),
            }
        }
        Some(BindingTarget::Project(id)) => (Some(id.clone()), None),
        None => (None, None),
    };
    let project = project.map(|id| {
        let name = state
            .projects
            .iter()
            .find(|p| p.id == id)
            .map_or_else(|| id.0.clone(), |p| p.name.clone());
        (id, name)
    });
    Place { project, work }
}

/// Track につながった最初の Issue を作業として読む。題名は作業の一覧にあればそれ、なければ Track の題名。
pub fn work_of_track(track: &Track, works: &[WorkSummary]) -> Option<(WorkRef, String)> {
    let issue = track.links.iter().find_map(|link| match &link.item {
        TrackItem::Issue(item) => Some(item),
        _ => None,
    })?;
    let same_repo = |work: &WorkRef| {
        work.repo.owner.eq_ignore_ascii_case(&issue.repo().owner)
            && work.repo.name.eq_ignore_ascii_case(&issue.repo().name)
    };
    let found = works.iter().find(|w| {
        w.work.project == track.project && w.work.issue == issue.number() && same_repo(&w.work)
    });
    Some(match found {
        Some(w) => (w.work.clone(), w.title.clone()),
        None => (
            WorkRef {
                project: track.project.clone(),
                repo: issue.repo().clone(),
                issue: issue.number(),
            },
            track.title.clone(),
        ),
    })
}

/// セッションの画面の見出しの下に並べる事柄：相手（Claude でないとき）、モデル、推論の強さ、端末、最後の観測、使用量。
/// 分からないものは出さない。開始時刻はサービスが持っていないので出さない。
pub fn session_facts(session: &AgentSession, now: Timestamp, offset: i64) -> Vec<String> {
    let observed = match &session.observed {
        Some(observed) => format!("最後の観測 {}", clock(observed.at, now, offset)),
        None => "観測なし".to_owned(),
    };
    [
        codex::tag(session.provider).map(str::to_owned),
        session.model.clone(),
        session.effort.map(|e| format!("推論 {}", e.as_str())),
        Some(format!("端末 {}", session.host.0)),
        session.started_at.map(|at| started_label(at, now, offset)),
        Some(observed),
        session.usage.as_ref().map(usage_label),
        session
            .context_tokens
            .map(|t| format!("コンテキスト {}", tokens(i64::from(t)))),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// サービスの再起動や版の切り替えのあと、Deck がこのセッションをどう扱ったかの1行（#491）。
/// 扱い・時刻・理由。扱いの記録がないセッションでは出さない。
pub fn restart_label(handling: &RestartHandling, now: Timestamp, offset: i64) -> String {
    let action = match handling.action {
        RestartAction::Resumed => "続きを頼んだ",
        RestartAction::DotNotified => "bot に知らせた",
        RestartAction::AwaitingPr => "PR の結果を待っている",
        RestartAction::AskedUser => "利用者に聞いた",
        RestartAction::Left => "何もしなかった",
    };
    let time = clock(handling.at, now, offset);
    let reason = handling.reason.trim();
    if reason.is_empty() {
        format!("再起動のあと：{action}（{time}）")
    } else {
        format!("再起動のあと：{action}（{time}）。{reason}")
    }
}

/// 再起動のあとの扱いを一覧と看板に出しておく長さ（秒）。そのあとはセッションの画面にだけ出す。
pub const RESTART_SHOWN_SECS: i64 = 86_400;

/// 一覧と看板に出す再起動のあとの扱い（#491）。扱いを決めてから1日以内で、そのあとセッションが
/// 人に向けて何も言っていない（[`StateSnapshot::said`] にそれより新しい発言がない）ものだけ。
/// 言ったなら、もう再起動のあとの話ではない。そのあとの再起動で扱わなかったセッションには前の扱いが
/// 残るが、時刻を添えて出すので、いつの扱いかは読める。
pub fn shown_restart<'a>(
    session: &'a AgentSession,
    said: &[SessionSaid],
    now: Timestamp,
) -> Option<&'a RestartHandling> {
    let handling = session.restart_handling.as_ref()?;
    let recent = handling.at.secs_until(now) <= RESTART_SHOWN_SECS;
    let spoke = said
        .iter()
        .any(|s| s.session == session.id && s.at > handling.at);
    (recent && !spoke).then_some(handling)
}

/// 使用量の1行。費用と、入力・出力のトークン数。
pub fn usage_label(usage: &UsageTotal) -> String {
    format!(
        "使用量 ${:.2}（入力 {}・出力 {}）",
        usage.cost_usd,
        tokens(usage.input_tokens),
        tokens(usage.output_tokens)
    )
}

/// トークン数を短く書く（1,234 → 1.2k、1,234,567 → 1.2M）。
pub(crate) fn tokens(count: i64) -> String {
    let n = count.max(0) as f64;
    if n >= 1_000_000.0 {
        format!("{:.1}M", n / 1_000_000.0)
    } else if n >= 1_000.0 {
        format!("{:.1}k", n / 1_000.0)
    } else {
        count.max(0).to_string()
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{AgentSection, IssueNumber, RepoRef, WorkBinding};

    use super::*;

    const NOW: i64 = 1_000_000_000;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn row(id: &str, state: SessionState, observed_at: Option<i64>) -> AgentRow {
        AgentRow {
            session: SessionId(id.into()),
            project: None,
            work: None,
            title: id.into(),
            preview: None,
            state,
            observed_at: observed_at.map(at),
            model: None,
            effort: None,
            role: None,
            outside: None,
        }
    }

    fn section(kind: AgentSectionKind, rows: Vec<AgentRow>) -> AgentSection {
        AgentSection { kind, rows }
    }

    /// 組の見出しと、その中のセッションの並び。
    fn shape(shown: &[SectionView]) -> Vec<(&'static str, Vec<&str>)> {
        shown
            .iter()
            .map(|s| (s.name, s.rows.iter().map(|r| r.key.as_str()).collect()))
            .collect()
    }

    /// サービスの区分から、自分を待っている順の組に分け直す。
    #[test]
    fn groups_rows_by_what_waits_on_the_user() {
        let list = AgentList {
            sections: vec![
                section(
                    AgentSectionKind::NeedsAction,
                    vec![
                        row("asked", SessionState::Working, Some(NOW)),
                        row("failed", SessionState::Failed, Some(NOW)),
                    ],
                ),
                section(
                    AgentSectionKind::Active,
                    vec![
                        row("idle", SessionState::Idle, Some(NOW)),
                        row("working", SessionState::Working, Some(NOW)),
                        row("read-me", SessionState::Idle, Some(NOW)),
                        row("queued", SessionState::Queued, Some(NOW)),
                        row("stopped", SessionState::Interrupted, Some(NOW)),
                    ],
                ),
                section(
                    AgentSectionKind::Others,
                    vec![
                        row("ended", SessionState::Unknown, None),
                        row("lost", SessionState::Unknown, None),
                    ],
                ),
                section(
                    AgentSectionKind::Outside,
                    vec![row("outside", SessionState::Idle, Some(NOW))],
                ),
                section(
                    AgentSectionKind::Finished,
                    vec![
                        row("done", SessionState::Done, Some(NOW)),
                        row("done-new", SessionState::Done, Some(NOW)),
                    ],
                ),
            ],
        };
        let side = |id: &SessionId| Side {
            asking: id.0 == "asked",
            failed: id.0 == "failed",
            unread: ["read-me", "ended", "done-new"].contains(&id.0.as_str()),
            said_at: match id.0.as_str() {
                "read-me" => Some(at(NOW - 60)),
                "ended" => Some(at(NOW - 600)),
                "done-new" => Some(at(NOW - 30)),
                _ => None,
            },
            ..Side::default()
        };
        let shown = queue(&list, &side, false, at(NOW), 0);
        assert_eq!(
            shape(&shown),
            vec![
                ("判断待ち", vec!["asked", "failed"]),
                // いくつもの区分から集まるので、発言の新しい順。
                ("終わって未読", vec!["done-new", "read-me", "ended"]),
                ("動いている", vec!["queued", "working"]),
                ("待機", vec!["idle", "stopped"]),
                ("未確認", vec!["lost"]),
                ("Deck の外で開いたもの（読むだけ）", vec!["outside"]),
                ("終了", vec!["done"]),
            ]
        );
        // 判断待ちの画面では、上の一覧にある判断待ちを2度出さず、4つの組のほかは出さない。
        assert_eq!(
            shape(&after_questions(shown.clone())),
            vec![
                ("止まっている（判断待ちなし）", vec!["failed"]),
                ("終わって未読", vec!["done-new", "read-me", "ended"]),
                ("動いている", vec!["queued", "working"]),
                ("待機", vec!["idle", "stopped"]),
            ]
        );
        assert_eq!(shown[0].group, Group::Waiting);
        assert!(shown[0].rows[0].asking);
        assert_eq!(shown[4].rows[0].meta, "企画・作業の紐づけなし・観測なし");
        assert_eq!(
            queue(&AgentList { sections: vec![] }, &side, false, at(NOW), 0),
            vec![]
        );
    }

    /// 答え終わった許可は、状態が追いつく前でも判断待ちに出さない。一覧より手元の判断待ちのほうが新しければ、
    /// 手元に合わせる。
    #[test]
    fn only_what_the_user_can_answer_is_on_top() {
        let list = AgentList {
            sections: vec![
                section(
                    AgentSectionKind::NeedsAction,
                    vec![
                        row("answered", SessionState::WaitingPermission, Some(NOW)),
                        row("open", SessionState::WaitingPermission, Some(NOW)),
                        row("question", SessionState::WaitingInput, Some(NOW)),
                    ],
                ),
                section(
                    AgentSectionKind::Active,
                    vec![row("just-asked", SessionState::Working, Some(NOW))],
                ),
            ],
        };
        let side = |id: &SessionId| Side {
            asking: ["open", "just-asked"].contains(&id.0.as_str()),
            ..Side::default()
        };
        assert_eq!(
            shape(&queue(&list, &side, false, at(NOW), 0)),
            vec![
                ("判断待ち", vec!["open", "question", "just-asked"]),
                ("動いている", vec!["answered"]),
            ]
        );
    }

    /// 届かない間も組は変えず、状態だけを未確認にする。
    #[test]
    fn an_offline_list_shows_no_state_as_fact() {
        let list = AgentList {
            sections: vec![section(
                AgentSectionKind::Finished,
                vec![row("a", SessionState::Done, Some(NOW))],
            )],
        };
        let side = |_: &SessionId| Side {
            moved_at: Some(at(NOW)),
            pr: Some("Open #1".into()),
            checks: Some(("CI 成功".into(), "ses-done")),
            ..Side::default()
        };
        let shown = queue(&list, &side, true, at(NOW), 0);
        let row = &shown[0].rows[0];
        assert_eq!((row.badge, row.class), ("未確認", "ses-unknown"));
        assert_eq!((&row.moved, &row.checks), (&None, &None));
        assert_eq!(row.pr.as_deref(), Some("Open #1"));
    }

    fn session(id: &str, state: &str, freshness: &str) -> AgentSession {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "provider": "claude_code",
            "ownership": {"kind": "owned", "data": {"pid": 1}},
            "state": state,
            "freshness": freshness,
            "host": "h",
        }))
        .unwrap()
    }

    fn said(id: &str, ago: i64) -> SessionSaid {
        SessionSaid {
            session: SessionId(id.into()),
            seq: 1,
            at: at(NOW - ago),
        }
    }

    /// 入口の数の印が数えて開くものは、一覧の「終わって未読」の組と同じものを、同じ順で返す。
    #[test]
    fn the_count_matches_the_finished_unread_group() {
        let mut state = snapshot();
        state.sessions = vec![
            session("idle", "idle", "fresh"),
            // 終わったプロセスは、5分で観測が古くなる。読むまで残す。
            session("done", "done", "stale"),
            session("restarted", "unknown", "unobserved"),
            session("interrupted", "interrupted", "fresh"),
            session("working", "working", "fresh"),
            session("lost", "working", "stale"),
            session("asked", "idle", "fresh"),
            session("failed", "failed", "stale"),
            session("failed-old", "failed", "stale"),
            session("read", "idle", "fresh"),
        ];
        state.said = vec![
            said("idle", 50),
            said("done", 900),
            said("restarted", 20),
            said("interrupted", 50),
            said("working", 5),
            said("lost", 5),
            said("asked", 5),
            said("failed", 5),
            said("failed-old", 90_000),
            said("read", 5),
        ];
        state.attention = serde_json::from_value(serde_json::json!([{
            "id": "q", "kind": "question", "status": "open", "ask": "?", "session": "asked",
            "created_at": "2001-09-09T01:46:40Z",
        }]))
        .unwrap();
        let unread = |id: &SessionId| id.0 != "read";
        // 失敗は1日は判断待ちに置き、過ぎて未読なら読むまで残す。
        for (id, ago) in [("failed", 3600), ("failed-old", FAILED_SHOWN_SECS + 1)] {
            let found = state.sessions.iter_mut().find(|s| s.id.0 == id).unwrap();
            found.observed = Some(deck_api::SessionObservation {
                at: at(NOW - ago),
                source: deck_api::ObservationSource::StreamJson,
            });
        }
        let unread_of = |skip: &str| -> Vec<&str> {
            let unread = state
                .sessions
                .iter()
                .filter(|s| unread(&s.id) && s.id.0 != skip);
            finished_unread(&state, unread, at(NOW))
                .into_iter()
                .map(|id| id.0.as_str())
                .collect()
        };
        let count = unread_of("");
        assert_eq!(
            count,
            vec!["restarted", "idle", "interrupted", "done", "failed-old"]
        );
        // bot が知らせる作業を印から除くと、組の件数より少なくなり、残りは同じ順で数える。
        assert_eq!(
            unread_of("restarted"),
            vec!["idle", "interrupted", "done", "failed-old"]
        );

        let list = AgentList {
            sections: vec![
                section(
                    AgentSectionKind::NeedsAction,
                    vec![row("asked", SessionState::Idle, None)],
                ),
                section(
                    AgentSectionKind::Active,
                    vec![
                        row("idle", SessionState::Idle, None),
                        row("interrupted", SessionState::Interrupted, None),
                        row("read", SessionState::Idle, None),
                        row("working", SessionState::Working, None),
                    ],
                ),
                section(
                    AgentSectionKind::Others,
                    vec![
                        row("done", SessionState::Unknown, None),
                        row("failed", SessionState::Unknown, None),
                        row("failed-old", SessionState::Unknown, None),
                        row("lost", SessionState::Unknown, None),
                        row("restarted", SessionState::Unknown, None),
                    ],
                ),
            ],
        };
        let side = |id: &SessionId| side_of(&state, id, unread(id), at(NOW));
        let shown = queue(&list, &side, false, at(NOW), 0);
        assert_eq!(shown[0].rows[1].badge, "失敗");
        assert_eq!(
            shape(&shown),
            vec![
                ("判断待ち", vec!["asked", "failed"]),
                ("終わって未読", count),
                ("動いている", vec!["working"]),
                ("待機", vec!["read"]),
                ("未確認", vec!["lost"]),
            ]
        );
    }

    /// 動いているものは、発言のたびに入れ替わる観測の順ではなく、始めた時刻の新しい順に並べる。
    #[test]
    fn working_rows_stay_put_while_they_speak() {
        let side = |id: &SessionId| Side {
            started_at: (id.0 != "unknown-start")
                .then(|| at(NOW - if id.0 == "late" { 60 } else { 600 })),
            ..Side::default()
        };
        let order = |ids: [&str; 3]| -> Vec<String> {
            let rows = ids
                .iter()
                .map(|id| row(id, SessionState::Working, Some(NOW)))
                .collect();
            let list = AgentList {
                sections: vec![section(AgentSectionKind::Active, rows)],
            };
            let shown = queue(&list, &side, false, at(NOW), 0);
            shown[0].rows.iter().map(|r| r.key.clone()).collect()
        };
        assert_eq!(
            order(["unknown-start", "early", "late"]),
            ["late", "early", "unknown-start"]
        );
        assert_eq!(
            order(["early", "late", "unknown-start"]),
            ["late", "early", "unknown-start"]
        );
    }

    /// 失敗のあと、同じ作業を別のセッションが続けていれば、判断待ちには置かない。
    #[test]
    fn a_failure_someone_took_over_is_not_on_top() {
        let track = |id: &str| WorkBinding {
            target: BindingTarget::Track(deck_api::TrackId("t".into())),
            session: SessionId(id.into()),
        };
        let mut state = snapshot();
        let mut failed = session("failed", "failed", "stale");
        failed.observed = Some(deck_api::SessionObservation {
            at: at(NOW - 3600),
            source: deck_api::ObservationSource::StreamJson,
        });
        let mut next = session("next", "working", "fresh");
        next.role = Some(SessionRole::Work);
        next.started_at = Some(at(NOW - 1800));
        state.sessions = vec![failed, next];
        state.bindings = vec![track("failed")];
        let failed =
            |state: &StateSnapshot| side_of(state, &SessionId("failed".into()), true, at(NOW));
        // 別の Track の作業は、引き継いだことにしない。
        assert_eq!(
            (failed(&state).failed, failed(&state).unread),
            (true, false)
        );
        state.bindings.push(track("next"));
        let side = failed(&state);
        assert_eq!((side.failed, side.unread), (false, true));
        // 5分たつ前（サービスの区分ではまだ対応が必要）でも、印の数と同じ組に入れる。
        assert_eq!(
            group_of(AgentSectionKind::NeedsAction, SessionState::Failed, &side),
            Group::FinishedUnread
        );
        // 読んだあとに、判断待ちへ上がらない。
        let read = side_of(&state, &SessionId("failed".into()), false, at(NOW));
        assert_eq!(
            group_of(AgentSectionKind::NeedsAction, SessionState::Failed, &read),
            Group::Others
        );
        // 続きも失敗したか、失敗より前に始まったものなら、続けたことにしない。
        state.sessions[1].state = SessionState::Failed;
        assert!(failed(&state).failed);
        state.sessions[1].state = SessionState::Working;
        state.sessions[1].started_at = Some(at(NOW - 7200));
        assert!(failed(&state).failed);
    }

    fn card(id: &str, activity: &str, moved_ago: i64) -> TrackCard {
        serde_json::from_value(serde_json::json!({
            "track": {
                "id": id, "project": "p", "title": id, "column": "in_progress", "links": [],
                "created_at": "2001-09-09T01:46:40Z", "updated_at": "2001-09-09T01:46:40Z",
            },
            "activity": activity,
            "freshness": "fresh",
            "moved_at": at(NOW - moved_ago),
            "open_attention": 0,
            "sort_key": "a",
            "display": {
                "tags": [],
                "agent": {"label": "", "tone": "idle"},
                "stale_agent": {"label": "", "tone": "idle"},
                "pr": {
                    "label": "Draft #12", "url": "https://github.com/o/r/pull/12",
                    "ci": {"label": "CI 失敗", "tone": "failed"},
                },
            },
        }))
        .unwrap()
    }

    /// 最後の動きと PR の検査は、紐づいた Track のカードから引く。
    #[test]
    fn a_row_shows_the_last_move_and_the_checks_of_its_pr() {
        let mut state = snapshot();
        state.sessions = vec![session("s", "working", "fresh")];
        state.said = vec![said("s", 7200)];
        state.tracks = vec![card("other", "working", 60), card("t", "working", 180)];
        state.bindings = vec![bind(BindingTarget::Track(deck_api::TrackId("t".into())))];
        let id = SessionId("s".into());
        let side = side_of(&state, &id, false, at(NOW));
        let view = row_view(
            &row("s", SessionState::Working, None),
            &side,
            false,
            at(NOW),
            0,
        );
        assert_eq!(view.moved.as_deref(), Some("最後の動き 3分前"));
        assert_eq!(view.pr.as_deref(), Some("Draft #12"));
        assert_eq!(view.checks, Some(("CI 失敗".to_owned(), "ses-failed")));

        // 同じ状態のセッションがもう1つ紐づくと、カードの時刻がどちらのものか分からない。Issue に紐づいた
        // ものも、取得した作業にない Issue でも数える。そのときは最後の発言の時刻を、そうと書いて出す。
        state.sessions.push(session("s2", "working", "fresh"));
        state.tracks[1].track.links = serde_json::from_value(serde_json::json!([{
            "item": {"kind": "issue", "data": {"repo": {"owner": "o", "name": "r"}, "number": 5}},
            "origin": "auto",
        }]))
        .unwrap();
        state.bindings.push(WorkBinding {
            target: BindingTarget::Work(WorkRef {
                project: ProjectId("p".into()),
                repo: RepoRef {
                    owner: "O".into(),
                    name: "R".into(),
                },
                issue: IssueNumber(5),
            }),
            session: SessionId("s2".into()),
        });
        let side = side_of(&state, &id, false, at(NOW));
        assert_eq!(side.moved_at, None);
        assert_eq!(
            moved_label(&side, at(NOW)).as_deref(),
            Some("最後の発言 2時間前")
        );
        // Track に紐づかなければ PR は出さない。
        state.bindings.clear();
        let side = side_of(&state, &id, false, at(NOW));
        assert_eq!((side.pr, side.checks), (None, None));
        assert_eq!(
            side_of(&state, &SessionId("gone".into()), true, at(NOW)),
            Side::default()
        );
    }

    #[test]
    fn a_row_shows_the_project_work_model_and_source() {
        let mut full = row("s 1", SessionState::WaitingInput, Some(NOW));
        full.project = Some("企画".into());
        full.title = "作業名".into();
        full.work = Some(WorkRef {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(139),
        });
        full.role = Some(SessionRole::Work);
        full.model = Some("sonnet".into());
        full.effort = Some(Effort::High);
        full.outside = Some(ExternalSource::Hook);
        let view = row_view(&full, &Side::default(), false, at(NOW), 0);
        assert_eq!(view.title, "企画：作業名");
        assert_eq!(view.href, "#/sessions/s%201");
        assert_eq!(view.key, "s 1");
        assert_eq!(view.class, "ses-waiting");
        assert_eq!(
            view.meta,
            format!(
                "#139・作業用・sonnet・high・Deck の外（hooks）・最後の観測 {}（たった今）",
                clock(at(NOW), at(NOW), 0)
            )
        );
    }

    #[test]
    fn an_unknown_row_says_how_long_it_has_not_been_seen() {
        let stale = row("s", SessionState::Unknown, Some(NOW - 38 * 60));
        assert_eq!(
            row_view(&stale, &Side::default(), false, at(NOW), 0).meta,
            format!(
                "企画・作業の紐づけなし・最後の観測 {}（38分前から観測なし）",
                clock(at(NOW - 38 * 60), at(NOW), 0)
            )
        );
        let fresh = row("s", SessionState::Working, Some(NOW - 2 * 60));
        assert!(
            row_view(&fresh, &Side::default(), false, at(NOW), 0)
                .meta
                .ends_with("（2分前）")
        );
        // 紐づけがあれば、紐づけなしとは書かない。
        let mut bound = fresh.clone();
        bound.project = Some("企画".into());
        assert!(
            !row_view(&bound, &Side::default(), false, at(NOW), 0)
                .meta
                .contains("紐づけなし")
        );
    }

    #[test]
    fn a_row_shows_when_the_session_started_if_known() {
        let r = row("s", SessionState::Working, Some(NOW));
        let started = at(NOW - 7200);
        let side = Side {
            started_at: Some(started),
            ..Side::default()
        };
        assert_eq!(
            row_view(&r, &side, false, at(NOW), 0).meta,
            format!(
                "企画・作業の紐づけなし・開始 {}・最後の観測 {}（たった今）",
                clock(started, at(NOW), 0),
                clock(at(NOW), at(NOW), 0)
            )
        );
        assert!(
            !row_view(&r, &Side::default(), false, at(NOW), 0)
                .meta
                .contains("開始")
        );
    }

    fn snapshot() -> StateSnapshot {
        serde_json::from_value(serde_json::json!({
            "rev": 1,
            "generated_at": "2001-09-09T01:46:40Z",
            "projects": [],
            "works": [],
            "sessions": [],
            "bindings": [],
            "attention": [],
            "sources": [],
        }))
        .unwrap()
    }

    fn work(issue: u64, title: &str) -> WorkSummary {
        serde_json::from_value(serde_json::json!({
            "work": {"project": "p", "repo": {"owner": "Org", "name": "Deck"}, "issue": issue},
            "title": title,
            "column": "in_progress",
        }))
        .unwrap()
    }

    fn track(links: serde_json::Value) -> Track {
        serde_json::from_value(serde_json::json!({
            "id": "t1",
            "project": "p",
            "title": "Track の題名",
            "column": "in_progress",
            "links": links,
            "created_at": "2001-09-09T01:46:40Z",
            "updated_at": "2001-09-09T01:46:40Z",
        }))
        .unwrap()
    }

    fn bind(target: BindingTarget) -> WorkBinding {
        WorkBinding {
            target,
            session: SessionId("s".into()),
        }
    }

    #[test]
    fn place_prefers_the_work_and_names_the_project() {
        let mut state = snapshot();
        let w = work(44, "段0 の実装");
        state.works.push(w.clone());
        state.projects = serde_json::from_value(serde_json::json!([{
            "id": "p", "name": "ProjectDeck", "column": "in_progress", "active": true,
        }]))
        .unwrap();
        state.bindings = vec![
            bind(BindingTarget::Project(ProjectId("p".into()))),
            bind(BindingTarget::Work(w.work.clone())),
        ];
        let place = place_of(&state, &SessionId("s".into()));
        assert_eq!(
            place.project,
            Some((ProjectId("p".into()), "ProjectDeck".to_owned()))
        );
        assert_eq!(place.work, Some((w.work, "段0 の実装".to_owned())));
        // 紐づけのないセッションは、どちらもない。
        assert_eq!(
            place_of(&state, &SessionId("other".into())),
            Place::default()
        );
    }

    #[test]
    fn a_track_leads_to_its_first_issue() {
        let links = serde_json::json!([
            {"item": {"kind": "pr", "data": {"repo": {"owner": "org", "name": "deck"}, "number": 9}}, "origin": "auto"},
            {"item": {"kind": "issue", "data": {"repo": {"owner": "org", "name": "deck"}, "number": 44}}, "origin": "auto"},
        ]);
        let t = track(links);
        // 作業の一覧にあれば、その題名（リポジトリ名の大小は問わない）。
        let (found, title) = work_of_track(&t, &[work(44, "段0 の実装")]).unwrap();
        assert_eq!(found.issue, IssueNumber(44));
        assert_eq!(title, "段0 の実装");
        // なければ Track の題名で、Issue へは行ける。
        let (found, title) = work_of_track(&t, &[]).unwrap();
        assert_eq!(found.issue, IssueNumber(44));
        assert_eq!(
            found.repo,
            RepoRef {
                owner: "org".into(),
                name: "deck".into()
            }
        );
        assert_eq!(title, "Track の題名");
        assert_eq!(work_of_track(&track(serde_json::json!([])), &[]), None);
    }

    /// 更新のために止めたセッション（#1237）は、観測が古くても待機に入れてそう出し、読んでいない返答があっても
    /// 終わったものにしない。サービスに届かない間は、ほかと同じく未確認にする。
    #[test]
    fn a_session_paused_for_an_update_waits_among_the_idle() {
        let mut state = snapshot();
        let mut paused = session("p", "interrupted", "stale");
        paused.paused_for_update = Some(at(NOW - 60));
        state.sessions = vec![paused];
        let id = SessionId("p".into());
        let side = side_of(&state, &id, true, at(NOW));
        assert!(side.paused && !side.unread);
        assert!(finished_unread(&state, state.sessions.iter(), at(NOW)).is_empty());
        assert_eq!(
            group_of(AgentSectionKind::Others, SessionState::Unknown, &side),
            Group::Idle
        );
        let row = row("p", SessionState::Unknown, Some(NOW - 60));
        assert_eq!(row_view(&row, &side, false, at(NOW), 0).class, "ses-idle");
        let badge = |offline| row_view(&row, &side, offline, at(NOW), 0).badge;
        assert_eq!((badge(false), badge(true)), (PAUSED_LABEL, "未確認"));

        // 判断待ちと失敗は、止めていても上に出す。
        for side in [
            Side {
                asking: true,
                ..side.clone()
            },
            Side {
                failed: true,
                ..side
            },
        ] {
            let group = group_of(AgentSectionKind::NeedsAction, SessionState::Failed, &side);
            assert_eq!(group, Group::Waiting);
        }

        // 続きが動き出したら、返事が来るまで印が残っていても、動いているものとして出す。
        state.sessions[0].state = SessionState::Working;
        assert!(!side_of(&state, &id, false, at(NOW)).paused);
    }

    /// 枠が戻るのを待つセッション（#1223）も同じ。更新をはさんで一時停止の印もあれば、枠のほうを言う。
    #[test]
    fn a_session_waiting_for_the_usage_limit_is_not_finished() {
        let mut state = snapshot();
        let mut limited = session("l", "unknown", "stale");
        limited.paused_for_update = Some(at(NOW - 60));
        state.sessions = vec![limited];
        let id = SessionId("l".into());
        state.limit_waits = vec![deck_api::LimitWaiting {
            session: id.clone(),
            hold: None,
        }];
        let side = side_of(&state, &id, true, at(NOW));
        assert!(side.limited && !side.unread);
        assert!(finished_unread(&state, state.sessions.iter(), at(NOW)).is_empty());
        let group = group_of(AgentSectionKind::Others, SessionState::Unknown, &side);
        assert_eq!(group, Group::Idle);
        let row = row("l", SessionState::Unknown, Some(NOW - 60));
        let badge = |offline| row_view(&row, &side, offline, at(NOW), 0).badge;
        assert_eq!((badge(false), badge(true)), (LIMIT_LABEL, "未確認"));
        // 利用者が話しかけて動き出したら、そちらを出す。
        state.sessions[0].state = SessionState::Working;
        assert!(!side_of(&state, &id, false, at(NOW)).limited);
    }

    #[test]
    fn restart_handling_says_what_deck_did_when_and_why() {
        let handling = RestartHandling {
            at: at(NOW - 600),
            action: RestartAction::DotNotified,
            reason: "止まった作業を bot に知らせた".into(),
        };
        assert_eq!(
            restart_label(&handling, at(NOW), 0),
            format!(
                "再起動のあと：bot に知らせた（{}）。止まった作業を bot に知らせた",
                clock(at(NOW - 600), at(NOW), 0)
            )
        );
        let quiet = RestartHandling {
            action: RestartAction::Left,
            reason: "  ".into(),
            ..handling
        };
        assert!(restart_label(&quiet, at(NOW), 0).starts_with("再起動のあと：何もしなかった（"));
        assert!(restart_label(&quiet, at(NOW), 0).ends_with('）'));
    }

    /// 一覧と看板に出すのは、1日以内で、そのあと発言していない扱いだけ（#491）。
    #[test]
    fn a_restart_is_shown_for_a_day_until_the_session_speaks() {
        let mut session: AgentSession = serde_json::from_value(serde_json::json!({
            "id": "a",
            "provider": "claude_code",
            "ownership": { "kind": "external", "data": { "source": "agents_cli" } },
            "state": "idle",
            "freshness": "unobserved",
            "host": "h",
        }))
        .unwrap();
        assert_eq!(shown_restart(&session, &[], at(NOW)), None);
        let handling = RestartHandling {
            at: at(NOW - 300),
            action: RestartAction::Resumed,
            reason: "続きを頼んだ".into(),
        };
        session.restart_handling = Some(handling.clone());
        assert_eq!(shown_restart(&session, &[], at(NOW)), Some(&handling));
        // ちょうど1日はまだ出す。それより前は出さない。
        assert!(shown_restart(&session, &[], at(NOW - 300 + RESTART_SHOWN_SECS)).is_some());
        assert_eq!(
            shown_restart(&session, &[], at(NOW - 300 + RESTART_SHOWN_SECS + 1)),
            None
        );
        // 扱いの前の発言と、ほかのセッションの発言は数えない。扱いのあとに発言したら出さない。
        let said = |id: &str, secs_before: i64| SessionSaid {
            session: SessionId(id.into()),
            seq: 1,
            at: at(NOW - secs_before),
        };
        assert!(shown_restart(&session, &[said("a", 600), said("b", 60)], at(NOW)).is_some());
        assert!(shown_restart(&session, &[said("a", 300)], at(NOW)).is_some());
        assert_eq!(shown_restart(&session, &[said("a", 60)], at(NOW)), None);

        let list = AgentList {
            sections: vec![AgentSection {
                kind: AgentSectionKind::Active,
                rows: vec![
                    row("a", SessionState::Working, Some(NOW)),
                    row("b", SessionState::Idle, Some(NOW)),
                ],
            }],
        };
        let side = |id: &SessionId| Side {
            restart: (id.0 == "a").then(|| handling.clone()),
            ..Side::default()
        };
        let shown = queue(&list, &side, false, at(NOW), 0);
        assert_eq!(
            shown[0].rows[0].restart.as_deref(),
            Some(restart_label(&handling, at(NOW), 0).as_str())
        );
        assert_eq!(shown[1].rows[0].restart, None);
    }

    #[test]
    fn facts_show_what_is_known() {
        let mut session: AgentSession = serde_json::from_value(serde_json::json!({
            "id": "s",
            "provider": "claude_code",
            "ownership": {"kind": "owned", "data": {"pid": 1}},
            "state": "working",
            "freshness": "fresh",
            "host": "thinkpad",
        }))
        .unwrap();
        assert_eq!(
            session_facts(&session, at(NOW), 0),
            ["端末 thinkpad", "観測なし"]
        );
        let codex = AgentSession {
            provider: deck_api::Provider::Codex,
            ..session.clone()
        };
        assert_eq!(
            session_facts(&codex, at(NOW), 0),
            ["Codex", "端末 thinkpad", "観測なし"]
        );
        session.model = Some("claude-opus-5-5".into());
        session.effort = Some(Effort::High);
        session.usage = Some(UsageTotal {
            input_tokens: 1_234_567,
            output_tokens: 4_321,
            cache_read_tokens: 0,
            cost_usd: 1.5,
        });
        session.context_tokens = Some(800);
        session.started_at = Some(at(NOW - 3600));
        assert_eq!(
            session_facts(&session, at(NOW), 0),
            [
                "claude-opus-5-5",
                "推論 high",
                "端末 thinkpad",
                &format!("開始 {}", clock(at(NOW - 3600), at(NOW), 0)),
                "観測なし",
                "使用量 $1.50（入力 1.2M・出力 4.3k）",
                "コンテキスト 800",
            ]
        );
    }

    /// 終わる途中の Codex を、会話の画面と同じ言葉で出す（#2173）。
    #[test]
    fn an_ending_codex_is_named_as_in_its_session() {
        let mut state = snapshot();
        let mut ending = session("x", "interrupted", "fresh");
        ending.provider = Provider::Codex;
        state.sessions = vec![ending.clone()];
        let side = side_of(&state, &ending.id, false, at(NOW));
        let badge = |shown| row_view(&row("x", shown, Some(NOW)), &side, false, at(NOW), 0).badge;
        assert_eq!(badge(SessionState::Interrupted), codex::ENDING_LABEL);
        // 観測が古ければ、終わる途中とも言い切らない。
        assert_eq!(
            badge(SessionState::Unknown),
            state_label(SessionState::Unknown)
        );
    }
}
