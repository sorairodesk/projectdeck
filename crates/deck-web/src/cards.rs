//! スナップショットから、画面に出す値（企画のプレート、看板のカード、判断待ちの行など）を作る。
//!
//! 値だけで、Leptos にもブラウザにも依存しない。値が同じなら画面は作り直さない
//! （`view` が、値全体をキーにして変わったものだけを描き直す）。
//! 並べ方と文言は egui の deck-ui（`crates/deck-ui/src/ui/`）の `/` の画面に合わせる。

use deck_api::{
    AgentSession, AttentionItem, BindingTarget, BranchPush, CardTone, Column, Coordinator,
    FetchState, Freshness, GitHubItem, IdeaRecommendation, MergeQueueEntry, MergeQueueEntryId,
    MergeQueueState, PausedHold, PrReview, PrReviewId, PrReviewState, PrState, Priority, ProjectId,
    ProjectRoute, ProjectSummary, Provider, RepoRef, RestartHandling, SessionId, SessionRole,
    SessionState, SourceKind, SourceStatus, StateSnapshot, Tag, Timestamp, TrackActor, TrackCard,
    TrackItem, TrackPlaces, TrackProvenance, TrackWorktree, WeeklyTimeUse, WorkRef, WorktreeState,
    percent_encode, project_hue,
};

use crate::chat;
use crate::day_break::LocalDate;
use crate::deck::is_active;
use crate::kind::kind_labels;
use crate::markdown::safe_href;
use crate::pulse::Pulse;
use crate::route;
use crate::sort::SmallSort;
use crate::weekly_review::time_span;

/// 企画1つ分のプレート（Deck の上の層）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProjectCard {
    pub id: String,
    pub name: String,
    /// 押したときに開く、作業の看板への `href`。
    pub href: String,
    /// アイコンの画像の URL（版つき。アイコンがなければ `None`）。
    pub icon_url: Option<String>,
    pub priority: Option<Priority>,
    /// 種類のタグの名前。定義の順に並べる。色は企画の色相の淡い色で描く。
    pub kinds: Vec<&'static str>,
    /// 企画の色相（0〜359 度、#172）。左端の棒・アイコン・種類のタグの色と、一覧の並びに使う。
    pub hue: u32,
    /// この端末でピン留めしているか（[`crate::pin`]）。ピンした企画は一覧の最上部に置く。
    pub pinned: bool,
    /// Active かどうか。色ではなく、枠と文字で表す。
    pub active: bool,
    /// 作業（要件）の数。
    pub works: u32,
    /// PR が付いた作業の数。
    pub prs: u32,
    /// 開いている判断待ちの数。
    pub attention: u32,
    /// 列ごとの Track の数。
    pub columns: ColumnCounts,
}

/// 企画の列ごとの Track の数（案C の企画のカードと左の欄の進みの横棒）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ColumnCounts {
    pub idea: u32,
    pub todo: u32,
    pub wip: u32,
    pub review: u32,
    pub done: u32,
}

impl ColumnCounts {
    /// 全部の Track の数。
    pub fn total(self) -> u32 {
        self.idea + self.todo + self.wip + self.review + self.done
    }

    /// Done になっていない Track の数（看板の見出しの「Track N」）。
    pub fn open(self) -> u32 {
        self.total() - self.done
    }

    /// 進みの横棒の長さ（0〜100）。Done の数を全体で割る。Track がなければ 0。
    pub fn progress(self) -> u32 {
        match self.total() {
            0 => 0,
            total => self.done * 100 / total,
        }
    }
}

/// 企画の列ごとの Track の数。
pub fn column_counts(snapshot: &StateSnapshot, project: &ProjectId) -> ColumnCounts {
    let mut counts = ColumnCounts::default();
    for card in snapshot
        .tracks
        .iter()
        .filter(|c| c.track.project == *project)
    {
        let slot = match card.track.column {
            Column::Idea => &mut counts.idea,
            Column::Todo => &mut counts.todo,
            Column::InProgress => &mut counts.wip,
            Column::Preview => &mut counts.review,
            Column::Done => &mut counts.done,
        };
        *slot += 1;
    }
    counts
}

/// 企画の一覧。Active と非アクティブに分け、それぞれ [`sort_projects`] の順（ピン留めを最上部に、
/// ほかは色相環の順）に並べる。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Board {
    pub active: Vec<ProjectCard>,
    pub inactive: Vec<ProjectCard>,
}

/// 看板のカード1枚（Deck の下の層）。1枚が1つの Track を表す。
///
/// 状態、新しさ、判断待ち、PR、並びは [`TrackCard`] の計算した欄をそのまま使い、ここでは決め直さない。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BoardCard {
    /// Track の ID。
    pub id: String,
    pub title: String,
    pub column: Column,
    pub priority: Option<Priority>,
    /// 出すタグ（3つまで）。種類の `kind:` タグは札（`kind`）で出すので外してある。
    pub tags: Vec<String>,
    /// 仕事の種類（#247、[`TRACK_KINDS`] の値）。付いていなければ `None`。
    pub kind: Option<&'static str>,
    /// Track のタグすべて。作業の詳細で種類を選び直すとき、ほかのタグを残して送るのに使う。
    pub track_tags: Vec<Tag>,
    /// 振り分けの提案（#247 の④）に使う種類（[`work_kind`]：Track のタグ、なければつないだ Issue のラベル）。
    pub work_kind: Option<&'static str>,
    /// つないだ最初の Issue。Issue のない Track は `None`。
    pub issue: Option<IssueEntry>,
    /// つないだ PR。なければ `None`。
    pub pr: Option<PrEntry>,
    /// エージェントの状態のバッジの文言。
    pub agent: String,
    /// バッジとカードの色を選ぶクラス（`ses-*`）。判断待ちのカードは黄色（`ses-waiting`）。
    pub tone: &'static str,
    /// エージェントの状態の元にした観測の時刻。セッションか観測がなければ `None`。
    pub observed_at: Option<Timestamp>,
    /// bot の動きの様子（最後の動きからの経過、観測できているか）。セッションがなければ `None`。
    pub pulse: Option<Pulse>,
    /// Track に開いている判断待ちがあるか。
    pub waiting: bool,
    /// 紐づいたセッション。
    pub sessions: CardSessions,
    /// マージキューでの状態のバッジの文言。キューで処理中でなければ `None`。
    pub queue: Option<String>,
    /// この PR をマージキューに入れるか、待っているキューから外すか。どちらもできなければ `None`。
    pub queue_move: Option<QueueMove>,
    /// 前後の Track とのつながり（サービスの [`deck_api::CardOrder`]）。なければ `None`。
    pub order: Option<OrderEntry>,
    /// 前の Track の設定の今の値。設定の欄の初めの値にする。
    pub order_setting: OrderSetting,
    /// この Track の作業に使うモデル（[`deck_api::Track::model`]）。継承なら `None`。
    pub model: Option<String>,
    /// 区画の見込みと重なり（#309）。見込みも重なりもなければ `None`（カードは今のまま）。
    pub lanes: Option<LaneEntry>,
    /// 提案したエージェント（#289。今は Muse だけ）。利用者や bot の Track なら `None`。
    pub proposed_by: Option<String>,
    /// Idea の精査と保留（#163）。Idea の列で、精査か続いている保留があるときだけ。
    pub idea: Option<IdeaEntry>,
    /// 続いている実行（#1769）。作業中でなければ `None`。
    pub running: Option<Running>,
}

/// 続いている実行の始まりと、「遅い」になる時刻（[`TrackCard::running_since`]・[`TrackCard::slow_at`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Running {
    pub since: Timestamp,
    /// 警告しない企画では `None`。
    pub slow_at: Option<Timestamp>,
}

impl Running {
    /// カードに出す文と、「遅い」か。`now` はサービスの時計に寄せた今。
    pub fn line(self, now: Timestamp) -> (String, bool) {
        let span = match now.unix_secs() - self.since.unix_secs() {
            // 描き直しは1分ごとなので、秒は出さない。
            secs if secs < 60 => "1分未満".to_owned(),
            secs => time_span(secs),
        };
        let slow = self.slow_at.is_some_and(|at| now >= at);
        let head = if slow { "遅い・" } else { "" };
        (format!("{head}実行 {span}"), slow)
    }
}

/// 看板のカードからできる、マージキューの出し入れ（#2213）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum QueueMove {
    /// 入れる。入れられる PR かはサービスが決める（[`deck_api::CardDisplay::enqueue`]）。
    Enqueue(GitHubItem),
    /// 外す。待っている件の ID と PR の番号。
    Remove(MergeQueueEntryId, u32),
}

/// Track の PR がキューで待っていれば外す口、なければサービスの言う入れる口。
///
/// 件は PR のリポジトリと番号で引く。merge したあとの件は外せないので出さない。待っている件がいくつもあれば、
/// 札（サービスの `card_badge`）と同じ、あとから入れたほうにする。
fn queue_move(snapshot: &StateSnapshot, card: &TrackCard) -> Option<QueueMove> {
    let linked = |pr: &GitHubItem| {
        let links = &card.track.links;
        links
            .iter()
            .any(|link| matches!(&link.item, TrackItem::Pr(item) if item == pr))
    };
    snapshot
        .merge_queue
        .iter()
        .filter(|e| e.state == MergeQueueState::Waiting && linked(&e.pr))
        .max_by_key(|e| e.enqueued_at)
        .map(|e| QueueMove::Remove(e.id.clone(), e.pr.number().0))
        .or_else(|| card.display.enqueue.clone().map(QueueMove::Enqueue))
}

/// カードに出す Idea の精査と保留（#163）。サービスが表示の時点で決めた
/// [`deck_api::CardIdea`] をそのまま写し、保留中かを画面で決め直さない。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdeaEntry {
    /// いちばん新しい AI の精査の勧めの札（文言と色のクラス）。精査がなければ `None`。
    pub review: Option<(&'static str, &'static str)>,
    /// 続いている保留の期限。保留がなければ `None`。
    pub held_until: Option<Timestamp>,
    /// いちばん新しい精査の確度（#203）。一括の判定の確度は入れない。
    pub confidence: Option<u8>,
    /// 精査済みの印。サービスが決めたものをそのまま出す。
    pub vetted: bool,
}

impl IdeaEntry {
    /// 精査の札（`data-ui`、色のクラス、文言）。確度がないことも、色でなく文で出す。
    pub fn chips(&self) -> Vec<(&'static str, &'static str, String)> {
        let review = self
            .review
            .map(|(label, class)| ("idea-review", class, label.to_owned()));
        let confidence = self.confidence.map_or_else(
            || "精査の確度なし".to_owned(),
            |confidence| format!("精査の確度 {confidence}%"),
        );
        let vetted = self
            .vetted
            .then(|| ("idea-vetted", "chip", "✓ 精査済み".to_owned()));
        review
            .into_iter()
            .chain([("idea-confidence", "chip", confidence)])
            .chain(vetted)
            .collect()
    }
}

/// AI の精査の勧めの札。勧めは AI の意見なので、利用者の判断（保留の札）と色を分ける。
pub fn recommend_chip(recommend: IdeaRecommendation) -> (&'static str, &'static str) {
    match recommend {
        IdeaRecommendation::Adopt => ("精査：採用を勧める", "chip chip-info"),
        IdeaRecommendation::Hold => ("精査：保留を勧める", "chip chip-violet"),
        IdeaRecommendation::Decline => ("精査：見送りを勧める", "chip chip-warn"),
    }
}

/// 1枚ずつ捌く画面（#163）に出す Idea 1件。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdeaSlide {
    /// Track の ID。
    pub id: String,
    pub title: String,
    /// つないだ最初の Issue の番号と、開く先。
    pub number: u32,
    pub href: String,
    /// 開く先が GitHub のページ（作業がまだ取れていない）か。
    pub external: bool,
    /// AI の精査の勧めの札（文言と色のクラス）。精査がなければ `None`。
    pub review: Option<(&'static str, &'static str)>,
    /// 精査の本文（Markdown）と、書いたエージェント。作業が取れていて精査があるときだけ。
    pub review_text: Option<String>,
    pub review_by: Option<String>,
    /// 提案したエージェント（#289）。
    pub proposed_by: Option<String>,
}

/// 企画の Idea の列のうち、1枚ずつ捌く Track。看板と同じ順で、Issue のない Track と、保留中の
/// Track（サービスが [`deck_api::CardDisplay::idea`] に期限を出したもの）は除く。
pub fn idea_slides(snapshot: &StateSnapshot, project: &str) -> Vec<IdeaSlide> {
    let mut cards: Vec<&TrackCard> = snapshot
        .tracks
        .iter()
        .filter(|c| c.track.project.0 == project && c.track.column == Column::Idea)
        .filter(|c| {
            !c.display
                .idea
                .as_ref()
                .is_some_and(|i| i.held_until.is_some())
        })
        .collect();
    cards.small_sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
    cards
        .into_iter()
        .filter_map(|card| {
            let issue = card.display.issue.as_ref()?;
            let review = card
                .display
                .idea
                .as_ref()
                .and_then(|i| i.recommend)
                .map(recommend_chip);
            let written = issue.work.as_ref().and_then(|work| {
                snapshot
                    .works
                    .iter()
                    .find(|w| &w.work == work)
                    .and_then(|w| w.triage.as_ref())
                    .and_then(|t| t.review.as_ref())
            });
            Some(IdeaSlide {
                id: card.track.id.0.clone(),
                title: card.track.title.clone(),
                number: issue.number.0,
                href: issue
                    .work
                    .as_ref()
                    .map_or_else(|| issue.url.clone(), route::work_href),
                external: issue.work.is_none(),
                review,
                review_text: written.map(|r| r.text_markdown.clone()),
                review_by: written.and_then(|r| r.by.clone()),
                proposed_by: card.display.proposed_by.clone(),
            })
        })
        .collect()
}

/// スワイプの向き（Idea を1枚ずつ捌く画面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Swipe {
    Left,
    Right,
    Up,
    Down,
}

/// 押した所から離した所までの動き（px、右と下が正）を向きにする。どちらの向きも `threshold` に
/// 届かなければタップなので `None`。大きく動いた軸で決める。
pub fn swipe_direction(dx: f64, dy: f64, threshold: f64) -> Option<Swipe> {
    if dx.abs() < threshold && dy.abs() < threshold {
        return None;
    }
    Some(if dx.abs() >= dy.abs() {
        if dx > 0.0 { Swipe::Right } else { Swipe::Left }
    } else if dy < 0.0 {
        Swipe::Up
    } else {
        Swipe::Down
    })
}

/// 日付の入力の値（`YYYY-MM-DD`）を年・月・日に読む。ない日付や読めない値は `None`。
/// その日の地域の 0 時は画面がブラウザの暦で作る（夏時間のある地域でも、その日の時差で決まる）。
pub fn parse_day(date: &str) -> Option<(u32, u32, u32)> {
    let mut parts = date.trim().splitn(3, '-');
    let y: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    let valid = (1970..=9999).contains(&y)
        && (1..=12).contains(&m)
        && d >= 1
        && d <= days_in_month(i64::from(y), m);
    valid.then_some((y, m, d))
}

/// 年・月・日を日付の入力の値（`YYYY-MM-DD`）にする。
pub fn day_value(y: i32, m: u32, d: u32) -> String {
    format!("{y:04}-{m:02}-{d:02}")
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// カードに出す区画（#309）。見込みはロックに使わないので、確定の区画と見分けて出す。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LaneEntry {
    /// 確定した区画（[`deck_api::Track::lanes`]）。ロックに使う。
    pub fixed: Vec<String>,
    /// 区画の見込み（つないだ Issue の `area:` ラベル）。確定にある名前は除く。
    pub planned: Vec<String>,
    /// 区画が重なり、今ぶつかりうる Track（作業中と Preview の、まだ develop に入っていないもの）。
    /// サービスは Todo どうしも数えるが、Todo は始めるときに区画のロックで順番になるので、ここでは除く
    /// （[`collides_now`]）。カードには件数だけを出し、一覧は作業の詳細で出す。
    pub overlaps: Vec<LaneOverlap>,
    /// 重なりがなく、採用しても並列に走れる見込みか。見込みのある Idea・Todo のカードだけ。
    pub parallel: bool,
}

/// 区画が重なる Track 1つ。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LaneOverlap {
    pub title: String,
    /// 重なる区画の名前。
    pub lanes: Vec<String>,
}

/// 区画が重なる相手が、今ぶつかりうるか。作業中（WIP）と Preview（マージ待ち）だけを数える。
/// Todo・Idea どうしはまだ走っておらず、Done は develop に入っている。見つからない Track も数えない。
fn collides_now(snapshot: &StateSnapshot, track: &deck_api::TrackId) -> bool {
    snapshot.tracks.iter().any(|other| {
        &other.track.id == track
            && matches!(other.track.column, Column::InProgress | Column::Preview)
    })
}

/// カードの区画の欄。見込みも、今ぶつかりうる重なりもなければ `None`。
fn lane_entry(snapshot: &StateSnapshot, card: &TrackCard) -> Option<LaneEntry> {
    let display = &card.display;
    let colliding = display
        .lane_overlaps
        .iter()
        .filter(|o| collides_now(snapshot, &o.track))
        .collect::<Vec<_>>();
    if display.planned_lanes.is_empty() && colliding.is_empty() {
        return None;
    }
    let fixed = card.track.lanes.clone();
    let planned = display
        .planned_lanes
        .iter()
        .filter(|lane| !fixed.contains(lane))
        .cloned()
        .collect::<Vec<_>>();
    let overlaps = colliding
        .into_iter()
        .map(|o| LaneOverlap {
            title: o.title.clone(),
            lanes: o.lanes.clone(),
        })
        .collect::<Vec<_>>();
    let parallel = overlaps.is_empty()
        && !display.planned_lanes.is_empty()
        && matches!(card.track.column, Column::Idea | Column::Todo);
    Some(LaneEntry {
        fixed,
        planned,
        overlaps,
        parallel,
    })
}

/// カードに出す、前後の Track とのつながり。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OrderEntry {
    /// 待っているか、自動で始めたかの文言と色のクラス。
    pub badge: Option<(String, &'static str)>,
    /// 前の Track。
    pub after: Vec<OrderLine>,
    /// 後の Track。
    pub next: Vec<OrderLine>,
}

/// カードの面で「bot の様子」の行に代えて出す札の文と色のクラス（#2219）。出すのは止まっている・
/// 待っているわけの札だけで、進みを言う札（自動で始めた、前の Track は終わった）は重ねに置いたままにする。
/// 黄色は判断待ちだけに使うので、前の Track の問題の札も面では待ちの色にする。
pub fn face_reason(order: Option<&OrderEntry>) -> Option<(String, &'static str)> {
    let (label, tone) = order?.badge.as_ref()?;
    let tone = match *tone {
        "ses-working" | "ses-done" => return None,
        "ses-waiting" => "ses-idle",
        other => other,
    };
    Some((label.clone(), tone))
}

/// 前後につながった Track 1つ。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OrderLine {
    pub title: String,
    /// 終わったか（Done の列にある、または PR が merge された）。前の Track のうち、同じ区画を持つものは区画を手放したとき、利用者が Done から戻したものはまた Done に入ったとき。
    pub done: bool,
}

/// 前の Track の設定（`POST /v2/tracks/{track}/after` に送る値）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct OrderSetting {
    /// 前の Track の ID。
    pub after: Vec<String>,
    pub auto_start: bool,
    /// 自動で始めるセッションへの指示。空ならサービスの既定の文。
    pub prompt: String,
}

/// 前の Track に選べる Track 1つ（設定の欄の選択肢）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OrderChoice {
    pub id: String,
    /// 列と題名（`WIP・題名`）。
    pub label: String,
}

/// カードから Issue を開く先。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IssueEntry {
    pub number: u32,
    pub href: String,
    /// GitHub のページを開くか。取得した作業にない Issue は、画面の中では読めない。
    pub external: bool,
}

/// カードから PR を開く先（GitHub のページ）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PrEntry {
    /// PR の状態と番号（`Draft #12` など）。
    pub label: String,
    pub url: String,
    /// CI の結果の文言と色のクラス。
    pub ci: Option<(String, &'static str)>,
}

/// カードの入口から開く会話への `href`。入口の種類ごとに、最後の観測がいちばん新しいものを選ぶ。
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct CardSessions {
    /// 実装する作業用のセッション。役割が分からない（取り込んだ）セッションも含める。
    pub work: Option<String>,
    /// 相談・壁打ち用の会話のセッション。
    pub chat: Option<String>,
    /// `work` の画面を「アプリを見る」（作っているアプリ、#102）で開く。その画面にアプリの欄が出るとき
    /// （Deck が持つ作業用のセッションで、この Track のもの）だけ。
    pub app: Option<String>,
    /// 作業のセッションが、利用枠が戻るのを待っているか（[`chat::limit_wait`]）。
    pub limited: bool,
    /// カードに出す `Interrupted` が、終わる途中の Codex か（サービスの札と同じ決め方）。
    pub ending: bool,
    /// 作業のセッションを、Deck の更新のために一時停止した時刻（[`chat::paused_since`]）。`limited` のときは、続きは枠が
    /// 戻ってから頼むので、枠のほうだけを言うよう `None`。
    pub paused: Option<Timestamp>,
    /// その続きを、更新が済んでもまだ頼めないわけ。
    pub paused_hold: Option<PausedHold>,
    /// `work` の画面を「ターミナル」（#170）で開く。その画面にターミナルの欄が出るとき（Deck が持つ作業用の
    /// セッション）だけ。
    pub terminal: Option<String>,
    /// 作業のセッションを、再起動のあと Deck がどう扱ったか（#491）。扱いの記録がないとき、扱いが
    /// 1日より前のとき、扱いのあとそのセッションが発言したときは `None`
    /// （[`crate::agent_list::shown_restart`]）。
    pub restart: Option<RestartHandling>,
    /// 作業のセッションが書いた手順の、進みの1行（「3/7 試験を直す」、#1226）。一覧がないとき、進みを見せる列に
    /// ないとき（[`shows_steps`]）は `None`。
    pub steps: Option<String>,
}

/// カードに手順の進みを出すか。候補と済みの列には出さない。作業中の列のほかでは、残りがあるときだけ出す。
fn shows_steps(column: Column, steps: &deck_api::SessionSteps) -> bool {
    match column {
        Column::InProgress => true,
        Column::Todo | Column::Preview => steps.done < steps.total,
        Column::Idea | Column::Done => false,
    }
}

/// 列の表示名。In progress は「WIP」と出す（API の値は変えない）。
pub fn column_label(column: Column) -> &'static str {
    match column {
        Column::Idea => "Idea",
        Column::Todo => "Todo",
        Column::InProgress => "WIP",
        Column::Preview => "Preview",
        Column::Done => "Done",
    }
}

/// 画面の印（`data-ui-key`）に入れる列の名前。API の値と同じにする。
pub fn column_key(column: Column) -> &'static str {
    match column {
        Column::Idea => "idea",
        Column::Todo => "todo",
        Column::InProgress => "in_progress",
        Column::Preview => "preview",
        Column::Done => "done",
    }
}

/// 列の色を選ぶ CSS のクラスの名前。色は deck-ui の列の色（`Tone::column`）と同じにする。
pub fn column_class(column: Column) -> &'static str {
    match column {
        Column::Idea => "col-idea",
        Column::Todo => "col-todo",
        Column::InProgress => "col-wip",
        Column::Preview => "col-preview",
        Column::Done => "col-done",
    }
}

/// 列の段階の色を選ぶ CSS のクラスの名前。上面の進捗バーに使う。`col-*` は枠の色（`--tone`）も
/// 決めるので、カードの面にはこちらの専用の名前を使う。
pub fn column_stage_class(column: Column) -> &'static str {
    match column {
        Column::Idea => "stage-idea",
        Column::Todo => "stage-todo",
        Column::InProgress => "stage-wip",
        Column::Preview => "stage-preview",
        Column::Done => "stage-done",
    }
}

/// 列の進みの割合（0〜100）。上面の進捗バーが左から満たす長さ。段階の位置だけを表し、作業量
/// ではない（Idea 10・Todo 30・WIP 55・Preview 85・Done 100）。
pub fn column_progress(column: Column) -> u8 {
    match column {
        Column::Idea => 10,
        Column::Todo => 30,
        Column::InProgress => 55,
        Column::Preview => 85,
        Column::Done => 100,
    }
}

/// タグの色を選ぶ CSS のクラスの名前。API はラベルの色を持たないので、deck-ui と同じく名前から選ぶ
/// （`needs:` は黄、`priority:` は赤、ほかは文字のバイトの和で4色から）。
pub fn tag_class(name: &str) -> &'static str {
    if name.starts_with("needs:") {
        return "tag tag-needs";
    }
    if name.starts_with("priority:") {
        return "tag tag-priority";
    }
    let sum: usize = name.bytes().map(usize::from).sum();
    ["tag tag-0", "tag tag-1", "tag tag-2", "tag tag-3"][sum % 4]
}

/// カードの面に出す札（1つ）。面には区画（`area:`）を出し、状態管理の札は出さない。
/// `area:` がなければ、状態管理の札以外の最初の札を出す。どれもなければ `None`。
pub fn face_tag(tags: &[String]) -> Option<&str> {
    tags.iter()
        .find(|tag| tag.starts_with("area:"))
        .map(String::as_str)
        .or_else(|| {
            tags.iter()
                .find(|tag| !is_state_tag(tag))
                .map(String::as_str)
        })
}

/// 状態管理の札（進捗バーと色で示すので、カードの面には出さない）。
fn is_state_tag(tag: &str) -> bool {
    [
        "design:",
        "design-review:",
        "impl:",
        "impl-review:",
        "triage:",
        "user-review:",
        "needs:",
        "kanban:",
        "priority:",
        "kind:",
    ]
    .iter()
    .any(|prefix| tag.starts_with(prefix))
}

/// Track の仕事の種類（#247）。bot が Track に付けるタグ `kind:<種類>` の値と、画面に出す名前。
/// 並びは作業の詳細で選ぶ欄の順。サービスの `run_outcomes::TASK_KINDS` と同じ5つ。
pub const TRACK_KINDS: [(&str, &str); 5] = [
    ("implement", "実装"),
    ("research", "調査"),
    ("review", "レビュー"),
    ("optimize", "最適化"),
    ("docs", "文書"),
];

/// 仕事の種類のタグの頭。サービスと同じく大文字と小文字は区別しない。
const TRACK_KIND_PREFIX: &str = "kind:";

/// タグが知っている種類の `kind:` タグなら、その種類の値（[`TRACK_KINDS`] の書き方）。
/// 知らない値の `kind:` タグはふつうのタグとして扱う（隠さずにそのまま出す）。
fn known_kind_tag(tag: &str) -> Option<&'static str> {
    let head = tag.get(..TRACK_KIND_PREFIX.len())?;
    if !head.eq_ignore_ascii_case(TRACK_KIND_PREFIX) {
        return None;
    }
    let value = tag[TRACK_KIND_PREFIX.len()..].trim();
    TRACK_KINDS
        .iter()
        .map(|(known, _)| *known)
        .find(|known| known.eq_ignore_ascii_case(value))
}

/// Track の仕事の種類。タグのうち最初に見つかった、知っている種類の `kind:` タグから取る。
/// 付いていなければ `None`（題や本文から推し量っては付けない）。
pub fn track_kind(tags: &[Tag]) -> Option<&'static str> {
    tags.iter().find_map(|tag| known_kind_tag(&tag.0))
}

/// カードと作業の詳細に出す種類の札の文言。「種類：実装」、付いていなければ「種類なし」。
pub fn track_kind_label(kind: Option<&str>) -> String {
    let name = kind.and_then(|kind| {
        TRACK_KINDS
            .iter()
            .find(|(value, _)| *value == kind)
            .map(|(_, name)| *name)
    });
    match name {
        Some(name) => format!("種類：{name}"),
        None => "種類なし".to_owned(),
    }
}

/// 生のタグの一覧から、種類の札で出す `kind:` タグを外す（api の `visible_tags` が外すまでの間、
/// Web の側で外す）。
pub fn without_kind_tags(tags: impl IntoIterator<Item = String>) -> Vec<String> {
    tags.into_iter()
        .filter(|tag| known_kind_tag(tag).is_none())
        .collect()
}

/// 種類を選び直したあとの Track のタグ。知っている種類の `kind:` タグを外して、選んだ種類のタグを
/// 1つだけ入れる（前の種類のタグがあった位置に。なければ最後に）。ほかのタグは順も含めてそのまま。
/// `None` なら種類のタグを外すだけ。
pub fn with_track_kind(tags: &[Tag], kind: Option<&str>) -> Vec<Tag> {
    let at = tags.iter().position(|tag| known_kind_tag(&tag.0).is_some());
    let mut next: Vec<Tag> = tags
        .iter()
        .filter(|tag| known_kind_tag(&tag.0).is_none())
        .cloned()
        .collect();
    if let Some(kind) = kind {
        let tag = Tag(format!("{TRACK_KIND_PREFIX}{kind}"));
        // 前の種類のタグより前にあった、外していないタグの数が入れる位置。
        let index = at.map_or(next.len(), |at| {
            tags[..at]
                .iter()
                .filter(|tag| known_kind_tag(&tag.0).is_none())
                .count()
        });
        next.insert(index, tag);
    }
    next
}

/// 狭い画面の看板を左右にスワイプしたとき、次に開く列（`delta` は右の列へ 1、左の列へ -1）。
/// 端では動かない。全部畳んでいるときは、画面を開いたときと同じ WIP から開く。
pub fn swipe_column(columns: &[Column], open: Option<Column>, delta: isize) -> Option<Column> {
    let Some(open) = open else {
        return Some(Column::InProgress);
    };
    let at = columns.iter().position(|c| *c == open).unwrap_or(0);
    let last = columns.len().saturating_sub(1);
    columns
        .get(at.saturating_add_signed(delta).min(last))
        .copied()
        .or(Some(open))
}

/// Track の出所（#319）を取る口のパス（`GET /v2/track-provenance?track=…`）。
pub fn track_provenance_path(track: &str) -> String {
    format!(
        "{}?track={}",
        deck_api::TRACK_PROVENANCE_PATH,
        percent_encode(track)
    )
}

/// Track を作った・採用したのがだれかの名前（#319）。
pub fn track_actor_label(actor: &TrackActor) -> String {
    match actor {
        TrackActor::User => "利用者".to_owned(),
        TrackActor::Dot(_) => "統括の bot".to_owned(),
        TrackActor::Duet => "Duet".to_owned(),
        TrackActor::Gateway(name) => format!("窓口の {name}"),
        TrackActor::Imported => "GitHub の Issue から取り込み".to_owned(),
    }
}

/// 作業の詳細の「出どころ」の行（#319）。作った人と、採用の記録を古い順に。時刻は [`clock`] の書き方。
pub fn track_provenance_lines(
    provenance: &TrackProvenance,
    now: Timestamp,
    offset: i64,
) -> Vec<String> {
    let when = |at: Option<Timestamp>| at.map(|at| format!("（{}）", clock(at, now, offset)));
    let mut lines = vec![format!(
        "作った：{}{}",
        track_actor_label(&provenance.created_by),
        when(provenance.created_at).unwrap_or_default()
    )];
    if provenance.adoptions.is_empty() {
        lines.push("採用：まだ".to_owned());
    }
    for adoption in &provenance.adoptions {
        let mut line = format!(
            "採用：{}{}",
            track_actor_label(&adoption.by),
            when(Some(adoption.at)).unwrap_or_default()
        );
        if let Some(approval) = &adoption.approval {
            line.push_str(&format!("・承認：{approval}"));
        }
        lines.push(line);
    }
    lines
}

/// 企画の Track ごとの時間の使い方を取る口のパス（`GET /v2/time-use?project=…`、#254）。期間は
/// api の既定（直近 [`deck_api::TIME_USE_DAYS`] 日）のまま。
pub fn time_use_path(project: &str) -> String {
    format!(
        "{}?project={}",
        deck_api::TIME_USE_PATH,
        percent_encode(project)
    )
}

/// 時間の使い方の行から、その Track の行を選ぶ。
pub fn track_time_use<'a>(rows: &'a [WeeklyTimeUse], track: &str) -> Option<&'a WeeklyTimeUse> {
    rows.iter().find(|row| row.track.0 == track)
}

/// 作業の詳細に出す、その Track の時間の使い方の1行（#254）。「着手待ち 5時間0分・作業中 40分・
/// 判断待ち 3時間0分・開いた判断待ち 2 件」。0 の項目は省き、全部 0 なら `None`（欄ごと出さない）。
/// 時間の書き方は週の振り返りと同じ（[`crate::weekly_review::time_span`]）。
pub fn track_time_use_line(row: &WeeklyTimeUse) -> Option<String> {
    let mut parts: Vec<String> = [
        ("着手待ち", row.todo_secs),
        ("作業中", row.in_progress_secs),
        ("Preview", row.preview_secs),
        ("止まり", row.blocked_secs),
        ("判断待ち", row.waiting_secs),
    ]
    .into_iter()
    .filter(|(_, secs)| *secs > 0)
    .map(|(label, secs)| format!("{label} {}", crate::weekly_review::time_span(secs)))
    .collect();
    if row.attention_opened > 0 {
        parts.push(format!("開いた判断待ち {} 件", row.attention_opened));
    }
    (!parts.is_empty()).then(|| parts.join("・"))
}

/// 企画の Track の場所を取る口のパス（`GET /v2/track-places?project=…`、#488）。
pub fn track_places_path(project: &str) -> String {
    format!(
        "{}?project={}",
        deck_api::TRACK_PLACES_PATH,
        percent_encode(project)
    )
}

/// 作業の詳細に「場所」の欄を出す列（#488）。まだ始めていない列では、行き先がないので出さない。
pub fn shows_places(column: Column) -> bool {
    matches!(column, Column::InProgress | Column::Preview | Column::Done)
}

/// 「場所」の欄を開いたときに、一覧を読み直すか（時刻は秒）。`found` は、最後の読み取りが通っていて、その
/// Track の場所が一覧にあるか。作業中に worktree や PR は増えるので、見つかっていても1分で読み直す。
/// 見つかっていないときと失敗したあとは、続けて開け閉めした分だけを省く。
pub fn places_due(now: i64, tried_at: Option<i64>, found: bool) -> bool {
    let fresh = if found { 60 } else { 5 };
    // 端末の時計が戻ったとき（負になる）も読み直す。
    tried_at.is_none_or(|at| !(0..fresh).contains(&(now - at)))
}

/// 作業の詳細の「場所」の欄（#488）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceRows {
    pub worktrees: Vec<WorktreeRow>,
    /// ブランチ、PR の順。
    pub links: Vec<PlaceLink>,
}

/// worktree 1つの行。ブラウザからは開けないので、写して使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeRow {
    pub host: String,
    pub path: String,
    /// 端末に貼る行（[`cd_line`]）。片付いた worktree と、1行で書けないパスでは `None` で、パスも写させない。
    pub cd: Option<String>,
    /// 今の様子と、写せない理由。
    pub notes: Vec<String>,
}

/// GitHub への行き先1つ。`href` がなければ押せない文字で出し、`note` に理由がある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceLink {
    pub label: String,
    pub href: Option<String>,
    pub note: Option<&'static str>,
}

/// 企画の Track の場所から、その Track の欄を作る。worktree も PR もない Track は一覧にないので `None`。
pub fn track_place_rows(items: &[TrackPlaces], track: &str) -> Option<PlaceRows> {
    let places = items.iter().find(|places| places.track.0 == track)?;
    // ふつうは1つのリポジトリなので、2つ以上にまたがるときだけリポジトリの名前を添える。
    let mut repos = places
        .branches
        .iter()
        .filter_map(|branch| branch.repo.as_ref())
        .chain(places.prs.iter().map(|pr| &pr.repo));
    let first = repos.next();
    let named = repos.any(|repo| Some(repo) != first);
    let prefix = |repo: Option<&RepoRef>| match repo {
        Some(repo) if named => format!("{}/{} ", repo.owner, repo.name),
        _ => String::new(),
    };
    let branches = places.branches.iter().map(|branch| {
        let label = format!("ブランチ {}{}", prefix(branch.repo.as_ref()), branch.name);
        match branch.push {
            BranchPush::Pushed => place_link(
                label,
                branch.url.as_deref(),
                None,
                "リポジトリが分からないので、リンクにできない",
            ),
            BranchPush::NotPushed => PlaceLink {
                label,
                href: None,
                note: Some("まだ push していないので、GitHub にない"),
            },
            BranchPush::Unknown => PlaceLink {
                label,
                href: None,
                note: Some("GitHub に今もあるか分からないので、リンクにしない"),
            },
        }
    });
    let prs = places.prs.iter().map(|pr| {
        let mut label = format!("PR {}#{}", prefix(Some(&pr.repo)), pr.number.0);
        if let Some(state) = pr.state {
            label.push_str(&format!("（{}）", pr_state_label(state)));
        }
        let fork = pr.from_fork.then_some("ブランチは fork にある");
        place_link(label, Some(&pr.url), fork, "URL を開けない")
    });
    Some(PlaceRows {
        worktrees: places.worktrees.iter().map(worktree_row).collect(),
        links: branches.chain(prs).collect(),
    })
}

/// 開いてよい URL ならリンクに、そうでなければ押せない文字と `missing` の理由にする。
fn place_link(
    label: String,
    url: Option<&str>,
    note: Option<&'static str>,
    missing: &'static str,
) -> PlaceLink {
    let href = url.filter(|url| safe_href(url)).map(str::to_owned);
    let note = if href.is_some() { note } else { Some(missing) };
    PlaceLink { label, href, note }
}

fn worktree_row(worktree: &TrackWorktree) -> WorktreeRow {
    let host = worktree
        .host_name
        .clone()
        .unwrap_or_else(|| worktree.host.0.clone());
    let mut notes = Vec::new();
    match worktree.state {
        WorktreeState::Present if worktree.branch.is_none() => {
            notes.push("ブランチを選んでいない（detached HEAD）".to_owned());
        }
        WorktreeState::Present => {}
        WorktreeState::Removed => {
            notes.push("もう片付いていて、フォルダがない".to_owned());
        }
        WorktreeState::Remote => {
            notes.push("別の端末にある。今もあるかは確かめていない".to_owned());
        }
        WorktreeState::Unread => {
            notes.push("フォルダはあるが、worktree として読めない".to_owned());
        }
    }
    if worktree.main {
        // clone の本体のブランチは、この Track のものとは限らないのでブランチの行に出ない。
        notes.push(match &worktree.branch {
            Some(branch) => format!("clone の本体（今のブランチは {branch}）"),
            None => "clone の本体".to_owned(),
        });
    }
    let mut cd = None;
    if worktree.state != WorktreeState::Removed {
        cd = cd_line(&host, &worktree.path);
        if cd.is_none() {
            notes.push("パスに改行などの特別な文字があるので、コピーできない".to_owned());
        }
    }
    WorktreeRow {
        cd,
        host,
        path: worktree.path.clone(),
        notes,
    }
}

/// 端末に貼る、端末の名前を付けた `cd` の行（`: deck-server; cd /w/issue-1`）。
///
/// 名前は、何もしない命令 `:` の引数にする。`#` のコメントは、zsh の対話の画面では既定でコメントに
/// ならず `cd` が失敗するため使わない。改行などの制御文字があるパスは、貼ると途中で実行されるので作らない。
pub fn cd_line(host: &str, path: &str) -> Option<String> {
    if [host, path].iter().any(|s| s.contains(char::is_control)) {
        return None;
    }
    Some(format!(": {}; cd {}", shell_word(host), shell_word(path)))
}

/// シェルの1語にする。そのままで安全な文字だけならそのまま、ほかは単引用符で囲む。
fn shell_word(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+@".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// 振り分けの提案（#247 の④）に使う、Track の仕事の種類。Track のタグ `kind:` が先で、なければつないだ
/// Issue のラベル `kind:`（つないだ順）。サービスの実績の数え方（`run_outcomes::kind_of`）と同じ決まりで、
/// 5つの種類のどれでもなければ `None`（分からない）。
pub fn work_kind(snapshot: &StateSnapshot, track: &deck_api::Track) -> Option<&'static str> {
    track_kind(&track.tags).or_else(|| {
        track.links.iter().find_map(|link| {
            let TrackItem::Issue(item) = &link.item else {
                return None;
            };
            snapshot
                .works
                .iter()
                .find(|w| &GitHubItem::new(w.work.repo.clone(), w.work.issue) == item)
                .and_then(|w| track_kind(&w.tags))
        })
    })
}

/// 振り分けの提案を取る口のパス（`GET /v2/model-suggestion?kind=…&project=…`）。企画を省けば全部の企画。
pub fn model_suggestion_path(kind: &str, project: Option<&str>) -> String {
    let mut path = format!(
        "{}?kind={}",
        deck_api::MODEL_SUGGESTION_PATH,
        percent_encode(kind)
    );
    if let Some(project) = project {
        path.push_str("&project=");
        path.push_str(&percent_encode(project));
    }
    path
}

/// 提案の実行役の名前（「sonnet（claude_code・high）」）。実行役と推論の強さは分かるものだけ添える。
fn suggested_name(executor: &deck_api::SuggestedExecutor) -> String {
    let extra: Vec<&str> = [
        executor.executor.as_deref(),
        executor.effort.map(deck_api::Effort::as_str),
    ]
    .into_iter()
    .flatten()
    .collect();
    if extra.is_empty() {
        executor.model.clone()
    } else {
        format!("{}（{}）", executor.model, extra.join("・"))
    }
}

/// 提案の根拠の数（「12 件中 9 件採用・費用の中央値 $0.42」）。
fn suggested_basis(executor: &deck_api::SuggestedExecutor) -> String {
    format!(
        "{} 件中 {} 件採用・費用の中央値 {}",
        executor.runs,
        executor.adopted,
        crate::claude_usage::usd(executor.median_cost_micro_usd)
    )
}

/// モデルの欄に出す振り分けの提案の文（#247 の④）。`all_projects` は企画の実績で提案がなく、全部の
/// 企画で聞き直した答えか。提案がなければ「件数が足りないので提案なし」。応答の注記も最後に添える。
pub fn model_suggestion_lines(
    suggestion: &deck_api::ModelSuggestion,
    all_projects: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    if !suggestion.recording {
        lines.push("実績の台帳を今は記録していない（読めないファイルがある）ので、実績が足りないことがある".to_owned());
    }
    match &suggestion.pick {
        Some(pick) => {
            let scope = if all_projects {
                "（全部の企画の実績から）"
            } else {
                ""
            };
            lines.push(format!("提案：{}{scope}", suggested_name(pick)));
            lines.push(format!("根拠：{}", suggested_basis(pick)));
        }
        None => lines.push("件数が足りないので提案なし".to_owned()),
    }
    if let Some(explore) = &suggestion.explore {
        lines.push(format!(
            "試す候補：{}・{}",
            suggested_name(explore),
            suggested_basis(explore)
        ));
    }
    let note = suggestion.note.trim();
    if !note.is_empty() {
        lines.push(note.to_owned());
    }
    lines
}

/// #775 で決めた表示名（0 最優先〜4 いつか）。
pub fn priority_label(priority: Priority) -> &'static str {
    priority.label()
}

/// 企画のアイコンの画像の URL（版つき）。アイコンがなければ `None`。
pub fn icon_url(project: &ProjectSummary) -> Option<String> {
    let version = project.icon_version.as_ref()?;
    let path = ProjectRoute::GetProjectIcon
        .path()
        .replace("{project}", &percent_encode(&project.id.0));
    Some(format!("{path}?v={}", percent_encode(version)))
}

fn open_attention<'a>(
    snapshot: &'a StateSnapshot,
    matches: impl Fn(&WorkRef) -> bool + 'a,
) -> impl Iterator<Item = &'a AttentionItem> {
    snapshot
        .attention
        .iter()
        .filter(move |a| a.work.as_ref().is_some_and(&matches))
}

/// 判断待ちの数から除くもの（この端末でスヌーズ中のもの、[`crate::snooze`]）を選ぶ関数。
pub type Hidden<'a> = &'a dyn Fn(&AttentionItem) -> bool;

/// この端末でピン留めした企画を選ぶ関数（[`crate::pin`]）。
pub type Pinned<'a> = &'a dyn Fn(&ProjectId) -> bool;

fn card(
    snapshot: &StateSnapshot,
    project: &ProjectSummary,
    hidden: Hidden,
    pinned: Pinned,
) -> ProjectCard {
    let (works, prs) = snapshot
        .works
        .iter()
        .filter(|w| w.work.project == project.id)
        .fold((0, 0), |(count, prs), w| {
            (count + 1, prs + u32::from(w.pr.is_some()))
        });
    let attention = open_attention(snapshot, |w| w.project == project.id)
        .filter(|a| !hidden(a))
        .count();
    ProjectCard {
        id: project.id.0.clone(),
        name: project.name.clone(),
        href: route::works_href(&project.id),
        icon_url: icon_url(project),
        priority: project.priority,
        kinds: kind_labels(project),
        hue: project_hue(project),
        pinned: pinned(&project.id),
        active: is_active(snapshot, project),
        works,
        prs,
        attention: u32::try_from(attention).unwrap_or(u32::MAX),
        columns: column_counts(snapshot, &project.id),
    }
}

/// 企画1つのプレートの値。看板の見出しと左の欄に使う。企画がなければ `None`。
pub fn project_card(snapshot: &StateSnapshot, project: &ProjectId) -> Option<ProjectCard> {
    project_card_except(snapshot, project, &|_| false)
}

/// [`project_card`] の、判断待ちの数から `hidden` を除くもの。
pub fn project_card_except(
    snapshot: &StateSnapshot,
    project: &ProjectId,
    hidden: Hidden,
) -> Option<ProjectCard> {
    snapshot
        .projects
        .iter()
        .find(|p| p.id == *project)
        .map(|p| card(snapshot, p, hidden, &|_| false))
}

/// スナップショットから企画の一覧を作る（ピン留めなし）。
pub fn board(snapshot: &StateSnapshot) -> Board {
    board_except(snapshot, &|_| false, &|_| false)
}

/// [`board`] の、判断待ちの数から `hidden` を除き、`pinned` の企画をピン留めとして扱うもの。
pub fn board_except(snapshot: &StateSnapshot, hidden: Hidden, pinned: Pinned) -> Board {
    let mut board = Board::default();
    for project in &snapshot.projects {
        let card = card(snapshot, project, hidden, pinned);
        if card.active {
            board.active.push(card);
        } else {
            board.inactive.push(card);
        }
    }
    sort_projects(&mut board.active);
    sort_projects(&mut board.inactive);
    board
}

/// 企画の並び（#172）。ピン留めした企画を最上部に置き、そのあと（ピン留めした企画どうしも）色相環の順
/// （色相の小さい順）に並べる。スマホの縦の並びで、上から下へ色相が滑らかに移る。色相が同じなら名前、ID の順。
pub fn sort_projects(cards: &mut [ProjectCard]) {
    cards.small_sort_by(|a, b| {
        (!a.pinned, a.hue, &a.name, &a.id).cmp(&(!b.pinned, b.hue, &b.name, &b.id))
    });
}

/// 企画の開いている判断待ちの1行ずつ。新しい順に `limit` 件まで。企画の画面の dot の欄が、変わったら報告を
/// 取り直すきっかけに使う（欄に出すのは、サービスが返す報告の中身）。
/// `hidden`（この端末でスヌーズ中のもの）は除く。正式パックの対象（`display.explained`、#246）は、問いの
/// 代わりに種類と作業を出す（[`crate::answer::ask_or_label`]）。
pub fn project_attention(
    snapshot: &StateSnapshot,
    project: &ProjectId,
    limit: usize,
    hidden: Hidden,
) -> Vec<String> {
    let mut items: Vec<&AttentionItem> = open_attention(snapshot, |w| &w.project == project)
        .filter(|a| !hidden(a))
        .collect();
    items.small_sort_by_key(|a| std::cmp::Reverse(a.created_at));
    items
        .into_iter()
        .take(limit)
        .map(|a| crate::answer::ask_or_label(a, &attention_origin(snapshot, a)))
        .collect()
}

/// 企画を受け持つ dot の名前。企画を名指しで受け持つ dot を、全体の dot（`scope` が空）より先に選ぶ。
pub fn project_dot<'a>(
    coordinators: &'a [Coordinator],
    project: &ProjectId,
) -> Option<&'a Coordinator> {
    coordinators
        .iter()
        .find(|c| c.scope.contains(project))
        .or_else(|| coordinators.iter().find(|c| c.scope.is_empty()))
}

/// カードに出す候補のセッション（観測の時刻・ID・中身）。
type Picked<'a> = (Option<Timestamp>, &'a SessionId, &'a AgentSession);

/// Track に直接、またはつないだ Issue の作業に紐づくセッション（サービスがカードの状態を選ぶ範囲と同じ）。
/// 作業のセッションに、出す再起動のあとの扱い（[`crate::agent_list::shown_restart`]）があれば、それも返す。
fn card_sessions(snapshot: &StateSnapshot, card: &TrackCard, now: Timestamp) -> CardSessions {
    let on_issue = |work: &WorkRef| {
        let item = GitHubItem::new(work.repo.clone(), work.issue);
        card.track
            .links
            .iter()
            .any(|link| matches!(&link.item, TrackItem::Issue(issue) if *issue == item))
    };
    let mut work = None;
    let mut chat = None;
    let mut stopped = None;
    let mut failed = Vec::new();
    // 終わる途中の Codex だけか。続きを送れる Claude の中断もあれば、そちらを言う。
    let (mut ending, mut interrupted) = (false, false);
    for binding in &snapshot.bindings {
        let bound = match &binding.target {
            BindingTarget::Track(id) => *id == card.track.id,
            BindingTarget::Work(work) => on_issue(work),
            BindingTarget::Project(_) => false,
        };
        if !bound {
            continue;
        }
        let Some(session) = snapshot
            .sessions
            .iter()
            .find(|session| session.id == binding.session)
        else {
            continue;
        };
        if session.state == SessionState::Interrupted {
            match session.provider {
                Provider::Codex => ending = true,
                Provider::ClaudeCode => interrupted = true,
            }
        }
        let latest = match session.role {
            Some(SessionRole::Chat) => &mut chat,
            Some(SessionRole::Work) | None => &mut work,
            Some(SessionRole::Coordinator) => continue,
        };
        let observed = session.observed.as_ref().map(|o| o.at);
        if session.role != Some(SessionRole::Chat) {
            // 止めた作業がいくつもあれば、いちばん後に始めたもの。
            if (chat::paused_since(session).is_some()
                || chat::limit_wait(snapshot, session).is_some())
                && stopped.is_none_or(|(_, _, other): Picked| other.started_at < session.started_at)
            {
                stopped = Some((observed, &session.id, session));
            }
            if session.state == SessionState::Failed {
                failed.push(session);
            }
        }
        if latest.is_none_or(|(at, _, _)| at < observed) {
            *latest = Some((observed, &session.id, session));
        }
    }
    // 更新のために止めた作業と枠が戻るのを待つ作業は、Deck が続きを頼む相手なので、終わった作業や手すきの作業より
    // 先に選ぶ（止めたあとは観測の時刻がなくなり、新しさでは選べない）。ほかの作業が動いているか、だれも続けて
    // いない失敗があれば、そちらを出す。失敗を調べるのは重いので、止めた作業があるときだけにする。
    let stopped = stopped.filter(|_| {
        !card.activity.is_some_and(SessionState::in_turn)
            && !failed
                .iter()
                .any(|session| crate::agent_list::just_failed(snapshot, session, now))
    });
    let work = stopped.or(work);
    let limited =
        stopped.is_some_and(|(_, _, session)| chat::limit_wait(snapshot, session).is_some());
    let paused = stopped.filter(|_| !limited);
    let paused_hold = paused.and_then(|(_, _, session)| session.paused_hold);
    let paused = paused.and_then(|(_, _, session)| chat::paused_since(session));
    let restart = work.and_then(|(_, _, session)| {
        crate::agent_list::shown_restart(session, &snapshot.said, now).cloned()
    });
    let steps = work
        .and_then(|(_, id, _)| crate::steps::of(snapshot, id))
        .filter(|steps| shows_steps(card.track.column, steps))
        .map(crate::steps::line);
    let owned = work.filter(|(_, _, session)| {
        session.role == Some(SessionRole::Work) && session.ownership.accepts_send()
    });
    let terminal = owned.map(|(_, id, _)| route::session_terminal_href(id));
    let app = owned
        .filter(|(_, id, _)| {
            crate::preview::track_of(&snapshot.bindings, &snapshot.tracks, id).as_ref()
                == Some(&card.track.id)
        })
        .map(|(_, id, _)| route::session_app_href(id));
    let href = |found: Option<(_, &SessionId, _)>| found.map(|(_, id, _)| route::session_href(id));
    CardSessions {
        work: href(work),
        chat: href(chat),
        app,
        limited,
        ending: ending && !interrupted,
        paused,
        paused_hold,
        terminal,
        restart,
        steps,
    }
}

/// セッションの状態の色を選ぶクラス（deck-ui の `Tone::session`）。観測がない・古いときは未確認の色。
pub fn session_class(state: Option<SessionState>) -> &'static str {
    match state {
        Some(SessionState::Working) => "ses-working",
        Some(SessionState::WaitingPermission | SessionState::WaitingInput) => "ses-waiting",
        Some(SessionState::Done) => "ses-done",
        Some(SessionState::Failed) => "ses-failed",
        Some(SessionState::Queued | SessionState::Idle | SessionState::Interrupted) => "ses-idle",
        Some(SessionState::Unknown) | None => "ses-unknown",
    }
}

pub fn pr_state_label(state: PrState) -> &'static str {
    match state {
        PrState::Draft => "Draft",
        PrState::Open => "Open",
        PrState::Merged => "Merged",
        PrState::Closed => "Closed",
    }
}

/// すべての列の並び。
pub const ALL_COLUMNS: [Column; 5] = [
    Column::Idea,
    Column::Todo,
    Column::InProgress,
    Column::Preview,
    Column::Done,
];

/// 下の層の列の並び。案C のとおり Todo・WIP・Preview を出し、Idea と Done は `show_more` のときだけ足す。
pub fn board_columns(show_more: bool) -> Vec<Column> {
    if show_more {
        ALL_COLUMNS.to_vec()
    } else {
        vec![Column::Todo, Column::InProgress, Column::Preview]
    }
}

/// カードを移せる左右の列。端の列は片方がない。
pub fn adjacent_columns(column: Column) -> (Option<Column>, Option<Column>) {
    let all = ALL_COLUMNS;
    let at = all.iter().position(|c| *c == column);
    (
        at.and_then(|i| i.checked_sub(1)).map(|i| all[i]),
        at.and_then(|i| all.get(i + 1)).copied(),
    )
}

/// バッジの色の種類に対応する CSS のクラス。
pub(crate) fn card_tone_class(tone: CardTone) -> &'static str {
    match tone {
        CardTone::Working => "ses-working",
        CardTone::Waiting => "ses-waiting",
        CardTone::Done => "ses-done",
        CardTone::Failed => "ses-failed",
        CardTone::Idle => "ses-idle",
        CardTone::Unknown => "ses-unknown",
    }
}

/// サービスが計算した [`deck_api::CardDisplay`] を、画面の値にする。`live` は出来事のストリームが
/// つながっているか（[`board_cards`]）。
fn board_card(snapshot: &StateSnapshot, card: &TrackCard, now: Timestamp, live: bool) -> BoardCard {
    // 観測の新しさを、いつの時点の値として見るか。ストリームがつながっていれば、サービスが記録した
    // 値をそのまま使う：観測が古くなるとサービスが `SessionUpdated` を記録し、それを受けて全体を
    // 取り直すので、出来事が来ない間も手元の値は今のもの。応答の時刻（`generated_at`）は出来事が来た
    // ときしか進まないので、それで下げると、静かに観測できている bot まで5分で「未確認」になる。
    // 切れていれば手元の値が古いかもしれないので、応答の時刻から下げる。
    let as_of = if live { now } else { snapshot.generated_at };
    let agent = card.agent_badge(as_of, now);
    let sessions = card_sessions(snapshot, card, now);
    // 作業のセッションが枠の戻りを待っているか、更新のために止めているなら、「次の送信待ち」や「未確認」のかわりにそう
    // 出す（会話の画面と同じく、枠が先で、つながらずに応答が古くなったら出さない）。人を待っていれば、
    // そちらを出す（計測の結果の問いは、答えなくても作業が進むので、待ちに入れない。サービスが札の色で分けている。
    // 状態の色に隠れないよう、観測が古いときの札で見る）。
    let asks = card.open_attention > 0 && card.display.stale_agent.tone == CardTone::Waiting;
    let says = !asks && Freshness::Fresh.for_display(as_of, now).is_fresh();
    let limited = sessions.limited && says;
    let paused = sessions.paused.filter(|_| says);
    let stopped = match paused {
        _ if limited => Some(chat::LIMIT_LABEL),
        Some(_) => Some(chat::PAUSED_LABEL),
        None => None,
    };
    BoardCard {
        id: card.track.id.0.clone(),
        title: card.track.title.clone(),
        column: card.track.column,
        priority: card.track.priority,
        tags: without_kind_tags(card.display.tags.iter().cloned()),
        kind: track_kind(&card.track.tags),
        track_tags: card.track.tags.clone(),
        work_kind: work_kind(snapshot, &card.track),
        issue: card.display.issue.as_ref().map(|issue| IssueEntry {
            number: issue.number.0,
            href: issue
                .work
                .as_ref()
                .map_or_else(|| issue.url.clone(), route::work_href),
            external: issue.work.is_none(),
        }),
        pr: card.display.pr.as_ref().map(|pr| PrEntry {
            label: pr.label.clone(),
            url: pr.url.clone(),
            ci: pr
                .ci
                .as_ref()
                .map(|ci| (ci.label.clone(), card_tone_class(ci.tone))),
        }),
        agent: stopped.unwrap_or(&agent.label).to_owned(),
        tone: card_tone_class(match stopped {
            Some(_) => CardTone::Idle,
            None => agent.tone,
        }),
        observed_at: card.activity.and(card.observed_at),
        pulse: card.activity.map(|activity| Pulse {
            // 枠の戻りを待つのは、起こす順番を待つのと同じ。止まったあとの観測は古くなるが、待っていることはサービスの
            // 記録で分かっている。
            activity: match limited {
                true => SessionState::Queued,
                false => activity,
            },
            ending: sessions.ending && activity == SessionState::Interrupted,
            observing: limited || card.freshness.for_display(as_of, now).is_fresh(),
            observed_at: card.observed_at,
            moved_at: card.moved_at,
            paused_at: paused,
            paused_hold: sessions.paused_hold,
        }),
        waiting: card.open_attention > 0,
        sessions,
        queue: card.display.queue.as_ref().map(|q| q.label.clone()),
        queue_move: queue_move(snapshot, card),
        order: card.display.order.as_ref().map(|order| {
            let line = |t: &deck_api::CardOrderTrack| OrderLine {
                title: t.title.clone(),
                done: t.done,
            };
            OrderEntry {
                badge: order
                    .badge
                    .as_ref()
                    .map(|b| (b.label.clone(), card_tone_class(b.tone))),
                after: order.after.iter().map(line).collect(),
                next: order.next.iter().map(line).collect(),
            }
        }),
        order_setting: OrderSetting {
            after: card.track.after.iter().map(|id| id.0.clone()).collect(),
            auto_start: card.track.auto_start.is_some(),
            prompt: card
                .track
                .auto_start
                .as_ref()
                .and_then(|auto| auto.prompt.clone())
                .unwrap_or_default(),
        },
        model: card.track.model.clone(),
        lanes: lane_entry(snapshot, card),
        proposed_by: card.display.proposed_by.clone(),
        // 精査も保留もない Idea はサービスが欄を省くが、「確度なし」は出す。
        idea: (card.track.column == Column::Idea).then(|| {
            let idea = card.display.idea.as_ref();
            IdeaEntry {
                review: idea.and_then(|i| i.recommend).map(recommend_chip),
                held_until: idea.and_then(|i| i.held_until),
                confidence: idea.and_then(|i| i.confidence),
                vetted: idea.is_some_and(|i| i.vetted),
            }
        }),
        running: card.running_since.map(|since| Running {
            since,
            slow_at: card.slow_at,
        }),
    }
}

/// 取り込む前の、外の人が書いた Issue 1件（#438、決まりは docs/security.md「Issue の取り込み」）。
/// 題名は外の人の文なので、画面では文字として出すだけにする。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OutsideIssue {
    /// 見送りを覚えるキー（`owner/repo#番号`、小文字）。
    pub key: String,
    pub repo: RepoRef,
    pub number: u32,
    pub title: String,
    /// 書いた GitHub のアカウント。
    pub author: String,
    /// GitHub の Issue の URL。
    pub url: String,
}

/// 企画の、外の人が書いてまだどの Track にも入っていない Issue。閉じたもの（Done）は除き、新しい
/// 番号から並べる。サービスの `untaken_outside`（MCP）と同じ見分け方。
pub fn outside_issues(snapshot: &StateSnapshot, project: &str) -> Vec<OutsideIssue> {
    let taken = |work: &WorkRef| {
        snapshot.tracks.iter().any(|card| {
            card.track.links.iter().any(|link| {
                link.item.github().is_some_and(|item| {
                    item.number() == work.issue
                        && item.repo().owner.eq_ignore_ascii_case(&work.repo.owner)
                        && item.repo().name.eq_ignore_ascii_case(&work.repo.name)
                })
            })
        })
    };
    let mut list: Vec<OutsideIssue> = snapshot
        .works
        .iter()
        .filter(|w| w.work.project.0 == project && w.column != Column::Done)
        .filter(|w| !taken(&w.work))
        .filter_map(|w| {
            let author = w.outside_author.clone()?;
            let repo = &w.work.repo;
            Some(OutsideIssue {
                key: format!("{}/{}#{}", repo.owner, repo.name, w.work.issue.0).to_lowercase(),
                repo: repo.clone(),
                number: w.work.issue.0,
                title: w.title.clone(),
                author,
                url: issue_url(&w.work),
            })
        })
        .collect();
    list.small_sort_by(|a, b| b.number.cmp(&a.number).then_with(|| a.key.cmp(&b.key)));
    list
}

/// 前の Track に選べる、同じ企画のほかの Track。列の順、列の中は `sort_key` の順に並べる。
pub fn order_choices(snapshot: &StateSnapshot, project: &str, track: &str) -> Vec<OrderChoice> {
    let mut cards: Vec<&TrackCard> = snapshot
        .tracks
        .iter()
        .filter(|c| c.track.project.0 == project && c.track.id.0 != track)
        .collect();
    let place = |column: Column| ALL_COLUMNS.iter().position(|c| *c == column);
    cards.small_sort_by(|a, b| {
        (place(a.track.column), &a.sort_key).cmp(&(place(b.track.column), &b.sort_key))
    });
    cards
        .into_iter()
        .map(|c| OrderChoice {
            id: c.track.id.0.clone(),
            label: format!("{}・{}", column_label(c.track.column), c.track.title),
        })
        .collect()
}

/// 企画の、ある列のカード。サービスが返す `sort_key` の昇順に並べる。
/// `live` は出来事のストリームがつながっているか。つながっていれば観測の新しさはサービスの値を信じ、
/// 切れていれば応答の時刻から [`deck_api::Freshness::for_display`] で下げる。
pub fn board_cards(
    snapshot: &StateSnapshot,
    project: &str,
    column: Column,
    now: Timestamp,
    live: bool,
) -> Vec<BoardCard> {
    board_cards_where(snapshot, project, column, now, live, |_| true)
}

/// [`board_cards`] のうち、`keep` が選んだ Track だけ。
pub fn board_cards_where(
    snapshot: &StateSnapshot,
    project: &str,
    column: Column,
    now: Timestamp,
    live: bool,
    keep: impl Fn(&TrackCard) -> bool,
) -> Vec<BoardCard> {
    let mut cards: Vec<&TrackCard> = snapshot
        .tracks
        .iter()
        .filter(|c| c.track.project.0 == project && c.track.column == column && keep(c))
        .collect();
    cards.small_sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
    cards
        .into_iter()
        .map(|c| board_card(snapshot, c, now, live))
        .collect()
}

/// 完了の列を「今日」に絞るときに出すか（#2295）。`date` は、見ている端末の時間帯の日付。
/// Done に入った時刻が分からないものは、今日の完了とは数えない。
pub fn done_today(
    done_at: Option<Timestamp>,
    now: Timestamp,
    date: impl Fn(Timestamp) -> LocalDate,
) -> bool {
    done_at.is_some_and(|at| date(at) == date(now))
}

/// レビュー（独立レビューと bot の判断）の一覧の1行。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReviewLine {
    pub id: PrReviewId,
    /// `#12 題`。
    pub title: String,
    pub url: String,
    pub state: &'static str,
    /// bot の判断の理由、独立レビューの要点、または状態の説明。
    pub detail: Option<String>,
    /// 畳んで出す独立レビューの記録（理由とテストの対応表）。差し戻しのときは理由を `detail` に
    /// 出すので、ここには残り（テストの対応表）だけを入れる。
    pub record: Option<String>,
    /// 終わった件か（キューに入れた・閉じた）。
    pub finished: bool,
}

/// 独立レビューの記録の末尾に付くテストの対応表の見出し（deck-service の `test_map::SECTION`）。
const TEST_MAP_SECTION: &str = "［テストの対応］";

/// 独立レビューの記録を、理由とテストの対応表に分ける。どちらも空なら `None`。
fn split_review(text: &str) -> (Option<&str>, Option<&str>) {
    let (reason, table) = match text.find(TEST_MAP_SECTION) {
        Some(at) => (&text[..at], Some(&text[at..])),
        None => (text, None),
    };
    (present(reason), table.and_then(present))
}

/// 前後の空白を除いて、空でなければ返す。
fn present(text: &str) -> Option<&str> {
    Some(text.trim()).filter(|s| !s.is_empty())
}

/// 企画のレビュー。進んでいる件と差し戻しを先に、終わった件を新しい順にあとへ並べる。
pub fn review_lines(snapshot: &StateSnapshot, project: &str) -> Vec<ReviewLine> {
    let mut reviews: Vec<&PrReview> = snapshot
        .pr_reviews
        .iter()
        .filter(|r| r.project.0 == project)
        .collect();
    let finished =
        |r: &PrReview| matches!(r.state, PrReviewState::Enqueued | PrReviewState::Closed);
    reviews.small_sort_by_key(|r| (finished(r), std::cmp::Reverse(r.updated_at)));
    reviews
        .into_iter()
        .map(|r| {
            let declined = r.state == PrReviewState::Declined;
            let (reason, table) = r.review.as_deref().map_or((None, None), split_review);
            let record = if declined {
                table.map(str::to_owned)
            } else {
                r.review.as_deref().and_then(present).map(str::to_owned)
            };
            ReviewLine {
                id: r.id.clone(),
                title: format!("#{} {}", r.pr.number().0, r.title),
                url: r.url.clone(),
                state: r.state_label(),
                detail: r
                    .judgment
                    .clone()
                    .filter(|_| r.state == PrReviewState::Held)
                    .or_else(|| reason.filter(|_| declined).map(str::to_owned))
                    .or_else(|| r.message.clone()),
                record,
                finished: finished(r),
            }
        })
        .collect()
}

/// マージキューの一覧の1行。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct QueueLine {
    pub id: MergeQueueEntryId,
    /// `#12 題`。
    pub title: String,
    pub url: String,
    pub state: &'static str,
    pub message: Option<String>,
    /// 待っている件か（外す・並びを変えるが使える）。
    pub waiting: bool,
    /// 待っている件の中の何番目か（0 が先頭）。
    pub index: u32,
    /// 終わった件か。
    pub finished: bool,
}

/// 終わった件を一覧に出す数。
const QUEUE_FINISHED_LINES: usize = 5;

/// 企画のマージキュー。待っている件を並びの順に、次に merge したあとの件、最後に終わった件を
/// 新しい順に（いくつかだけ）並べる。
pub fn queue_lines(snapshot: &StateSnapshot, project: &str) -> Vec<QueueLine> {
    let entries: Vec<&MergeQueueEntry> = snapshot
        .merge_queue
        .iter()
        .filter(|e| e.project.0 == project)
        .collect();
    let mut waiting: Vec<&MergeQueueEntry> = entries
        .iter()
        .copied()
        .filter(|e| e.state == MergeQueueState::Waiting)
        .collect();
    waiting.small_sort_by_key(|e| (e.pr.repo().clone(), e.position));
    let mut going: Vec<&MergeQueueEntry> = entries
        .iter()
        .copied()
        .filter(|e| {
            matches!(
                e.state,
                MergeQueueState::Merged | MergeQueueState::Deploying
            )
        })
        .collect();
    going.small_sort_by_key(|e| std::cmp::Reverse(e.updated_at));
    let mut finished: Vec<&MergeQueueEntry> = entries
        .iter()
        .copied()
        .filter(|e| {
            matches!(
                e.state,
                MergeQueueState::Deployed | MergeQueueState::Failed | MergeQueueState::Removed
            )
        })
        .collect();
    finished.small_sort_by_key(|e| std::cmp::Reverse(e.updated_at));
    finished.truncate(QUEUE_FINISHED_LINES);
    let line = |entry: &MergeQueueEntry, index: u32| QueueLine {
        id: entry.id.clone(),
        title: format!("#{} {}", entry.pr.number().0, entry.title),
        url: entry.url.clone(),
        state: entry.state_label(),
        message: entry.message.clone(),
        waiting: entry.state == MergeQueueState::Waiting,
        index,
        finished: !entry.state.is_active(),
    };
    let mut lines: Vec<QueueLine> = Vec::new();
    let mut index = 0;
    let mut repo = None;
    for entry in waiting {
        if repo != Some(entry.pr.repo()) {
            repo = Some(entry.pr.repo());
            index = 0;
        }
        lines.push(line(entry, index));
        index += 1;
    }
    lines.extend(going.into_iter().map(|e| line(e, 0)));
    lines.extend(finished.into_iter().map(|e| line(e, 0)));
    lines
}

/// 読む作業を選ぶ一覧の1行。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReadingLine {
    pub href: String,
    pub issue: u32,
    pub title: String,
    pub column: Column,
}

/// 企画ごとの、読む作業の一覧。作業のない企画は出さない。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReadingGroup {
    pub name: String,
    pub lines: Vec<ReadingLine>,
}

pub fn reading_groups(snapshot: &StateSnapshot) -> Vec<ReadingGroup> {
    snapshot
        .projects
        .iter()
        .filter_map(|project| {
            let lines: Vec<ReadingLine> = snapshot
                .works
                .iter()
                .filter(|w| w.work.project == project.id)
                .map(|w| ReadingLine {
                    href: route::work_href(&w.work),
                    issue: w.work.issue.0,
                    title: w.title.clone(),
                    column: w.column,
                })
                .collect();
            (!lines.is_empty()).then(|| ReadingGroup {
                name: project.name.clone(),
                lines,
            })
        })
        .collect()
}

/// どの作業の判断待ちか（`・企画名 #番号`）。作業がなければ空。
pub fn attention_origin(snapshot: &StateSnapshot, item: &AttentionItem) -> String {
    let Some(work) = &item.work else {
        return String::new();
    };
    let project = snapshot
        .projects
        .iter()
        .find(|project| project.id == work.project)
        .map_or(work.project.0.as_str(), |project| &project.name);
    format!("・{project} #{}", work.issue.0)
}

/// 作業の Issue の GitHub の URL（作業の詳細を取れなかったときの「GitHub で開く」）。
pub fn issue_url(work: &WorkRef) -> String {
    format!(
        "https://github.com/{}/{}/issues/{}",
        work.repo.owner, work.repo.name, work.issue.0
    )
}

/// 取得元の失敗の知らせ（本文の上に出す赤い帯）の中身。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFailure {
    /// 閉じた帯を覚える鍵。取得元の種類ごとに1つ。失敗の回数や時刻が変わっても同じにして、閉じたままにする。
    pub key: &'static str,
    /// 閉じたあとに1行で残す名前（「Claude Code の取得」など）。
    pub name: &'static str,
    /// 何が起きて、何が見えているか。
    pub text: String,
    /// 何をすればよいか。
    pub remedy: &'static str,
    /// サービスが返した失敗の説明。「詳しく」に畳む。
    pub detail: Option<String>,
}

/// 取得元の失敗の知らせ。サービスの説明は `detail` に分け、本文は人が読める文にする（#310）。
pub fn source_failures(
    snapshot: &StateSnapshot,
    now: Timestamp,
    offset: i64,
) -> Vec<SourceFailure> {
    snapshot
        .sources
        .iter()
        .filter(|s| s.state == FetchState::Failed)
        .map(|source| {
            let (key, name, remedy) = match source.source {
                SourceKind::GitHub => (
                    "github",
                    "GitHub の取得",
                    "Deck のサービスを動かしている PC で gh が使えるか（ログインしているか）を確かめてから、右上の「取り直す」を押してください。",
                ),
                SourceKind::ClaudeCode => (
                    "claude-code",
                    "Claude Code の取得",
                    "Deck のサービスを動かしている PC で claude コマンドが動くかを確かめてください。動くようになれば、しばらくして自動で読み直します。",
                ),
                SourceKind::GitHubProjects => (
                    "github-projects",
                    "GitHub Projects との同期",
                    "サービスの設定ファイル（config.json）の企画の board（owner と number）と、gh の権限（project）を確かめてください。GitHub の利用の上限に達しているときは、しばらく待つと戻ります。",
                ),
            };
            let last = source.last_success_at.map_or_else(
                || "まだ一度も取得できていません".to_owned(),
                |at| format!("{} に取得した内容を表示しています", clock(at, now, offset)),
            );
            let detail = source
                .message
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_owned);
            SourceFailure {
                key,
                name,
                text: format!(
                    "{name}に失敗しています。{last}。企画・判断待ち・Idea の画面はこのまま使えます。"
                ),
                remedy,
                detail,
            }
        })
        .collect()
}

/// 取得元1つの様子と、全部をまとめた「接続」の印。正常と失敗のほかに、どちらとも言えないときを分ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceHealth {
    Ok,
    /// まだ取得していない、取得している途中、またはサービスにつながっておらず今の様子が分からない。
    Unknown,
    Failed,
}

/// 「その他」の「通信と取得」に並べる、取得元1つの行（#315）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRow {
    pub key: &'static str,
    pub name: &'static str,
    pub health: SourceHealth,
    /// 名前の横の文。色が見えなくても分かるよう、失敗は言葉でも書く。
    pub text: String,
    /// 行のすぐ下に薄い字で出す補足。失敗ではないので、`health` には数えない。
    pub note: Option<String>,
}

/// GitHub Projects への書き込みを止めていることの文。止めていない取得元には出さない。
fn held_writes(source: &SourceStatus) -> Option<String> {
    let unsent = match source.held_writes? {
        0 => String::new(),
        count => format!("送っていない変更が {count} 件あります。"),
    };
    Some(format!("書き込みは止めてあります。{unsent}"))
}

/// 取得元の行。帯（[`source_failures`]）を閉じていても、失敗している間は失敗のまま並べる。
/// `online` はサービスにつながっているか。切れている間は、正常だった取得元を正常と言い切らない。
pub fn source_rows(
    snapshot: &StateSnapshot,
    online: bool,
    now: Timestamp,
    offset: i64,
) -> Vec<SourceRow> {
    snapshot
        .sources
        .iter()
        .map(|source| {
            let (key, name) = match source.source {
                SourceKind::GitHub => ("github", "GitHub"),
                SourceKind::ClaudeCode => ("claude-code", "Claude Code"),
                SourceKind::GitHubProjects => ("github-projects", "GitHub Projects"),
            };
            let fetched = source.last_success_at.map(|at| clock(at, now, offset));
            let health = match source.state {
                FetchState::Failed => SourceHealth::Failed,
                FetchState::Ok if online => SourceHealth::Ok,
                FetchState::Ok | FetchState::NotFetched | FetchState::Fetching => {
                    SourceHealth::Unknown
                }
            };
            let text = match (source.state, fetched) {
                (FetchState::Failed, Some(at)) => format!("失敗（{at} の内容を表示）"),
                (FetchState::Failed, None) => "失敗（まだ取得できていない）".to_owned(),
                (FetchState::Fetching, _) => "取得中".to_owned(),
                (_, Some(at)) => format!("{at} 取得"),
                (_, None) => "未取得".to_owned(),
            };
            SourceRow {
                key,
                name,
                health,
                text,
                note: held_writes(source),
            }
        })
        .collect()
}

/// サービスにつながっているときの「接続」の印。取得元が全部正常なときだけ `Ok` にし、1つでも失敗して
/// いれば `Failed` にする。取得元の様子がまだ1つも届いていなければ、正常とは言わない。
pub fn sources_health(rows: &[SourceRow]) -> SourceHealth {
    let any = |health| rows.iter().any(|row| row.health == health);
    if any(SourceHealth::Failed) {
        SourceHealth::Failed
    } else if rows.is_empty() || any(SourceHealth::Unknown) {
        SourceHealth::Unknown
    } else {
        SourceHealth::Ok
    }
}

/// 時刻を、今日なら `9:38`、昨日なら `昨日 23:00`、それより前なら `3日前 9:38` にする。
/// `offset` は UTC からの差（秒）。
pub fn clock(at: Timestamp, now: Timestamp, offset: i64) -> String {
    let local = at.unix_secs() + offset;
    let days = (now.unix_secs() + offset).div_euclid(86_400) - local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let time = format!("{}:{:02}", secs / 3600, secs % 3600 / 60);
    match days {
        0 => time,
        1 => format!("昨日 {time}"),
        _ => format!("{days}日前 {time}"),
    }
}

pub fn ago(at: Timestamp, now: Timestamp) -> String {
    match at.secs_until(now) {
        s if s < 60 => "たった今".to_owned(),
        s if s < 3600 => format!("{}分前", s / 60),
        s if s < 86_400 => format!("{}時間前", s / 3600),
        s => format!("{}日前", s / 86_400),
    }
}

/// 差分の1行の色を選ぶクラス。
pub fn diff_class(line: &str) -> &'static str {
    if line.starts_with('+') {
        "diff-add"
    } else if line.starts_with('-') {
        "diff-del"
    } else if line.starts_with('@') {
        "diff-hunk"
    } else {
        "diff-ctx"
    }
}

/// 1ファイルの差分のうち、画面に出す行の上限（deck-ui と同じ）。
pub const DIFF_LINE_LIMIT: usize = 1500;

#[cfg(test)]
mod tests {
    use deck_api::{
        AgentSession, AttentionId, AttentionKind, AttentionStatus, AutoStart, CardBadge,
        CardDisplay, CardIssue, CardOrder, CardOrderTrack, CardPr, Freshness, IssueNumber,
        LinkOrigin, ObservationSource, PrRef, ProjectId, RepoRef, RestartAction, Rev, SessionId,
        SessionObservation, SessionSaid, SourceStatus, Tag, Track, TrackId, TrackLink, WorkBinding,
        WorkSummary,
    };

    use super::*;
    use crate::pulse::PulseKind;

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_000).unwrap()
    }

    fn project(id: &str, name: &str, active: bool, priority: Option<Priority>) -> ProjectSummary {
        ProjectSummary {
            id: ProjectId(id.into()),
            name: name.into(),
            column: Column::InProgress,
            active,
            icon_version: None,
            priority,
            tags: vec![
                Tag("research".into()),
                Tag("kanban:wip".into()),
                Tag("priority:1".into()),
            ],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![],
            updated_at: None,
        }
    }

    fn work_ref(project: &str, issue: u32) -> WorkRef {
        WorkRef {
            project: ProjectId(project.into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(issue),
        }
    }

    fn work(project: &str, issue: u32, title: &str, column: Column) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: work_ref(project, issue),
            title: title.into(),
            column,
            priority: None,
            tags: vec![],
            pr: None,
            updated_at: None,
        }
    }

    fn attention(project: &str, id: &str) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "どちらにするか".into(),
            options: vec![],
            multi_select: false,
            recommended: None,
            work: Some(work_ref(project, 1)),
            session: None,
            permission: None,
            answer: None,
            created_at: at(),
            resolved_at: None,
            deadline: None,
            on_timeout: deck_api::TimeoutDefault::Hold,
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

    fn track(id: &str, project: &str, column: Column, links: Vec<TrackItem>) -> TrackCard {
        TrackCard::unobserved(Track {
            id: TrackId(id.into()),
            project: ProjectId(project.into()),
            title: format!("Track {id}"),
            column,
            priority: None,
            tags: vec![],
            links: links
                .into_iter()
                .map(|item| TrackLink {
                    item,
                    origin: LinkOrigin::Auto,
                })
                .collect(),
            created_at: at(),
            updated_at: at(),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        })
    }

    fn item(number: u32) -> GitHubItem {
        GitHubItem::new(work_ref("p", number).repo, IssueNumber(number))
    }

    fn snapshot(
        projects: Vec<ProjectSummary>,
        works: Vec<WorkSummary>,
        attention: Vec<AttentionItem>,
    ) -> StateSnapshot {
        StateSnapshot {
            rev: Rev(1),
            generated_at: at(),
            projects,
            works,
            sessions: vec![],
            bindings: vec![],
            attention,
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

    fn pr_review(n: u32, project: &str, state: PrReviewState, secs: i64) -> PrReview {
        PrReview {
            id: PrReviewId(format!("rv{n}")),
            project: ProjectId(project.into()),
            pr: item(n),
            title: format!("題{n}"),
            url: format!("https://github.com/o/r/pull/{n}"),
            base: "develop".into(),
            head_sha: "abc".into(),
            state,
            review: Some("要点".into()),
            judgment: Some("CI 待ちの PR と同じファイルを触る".into()),
            entry: None,
            message: Some("説明".into()),
            text_print: None,
            basis: None,
            started_at: at(),
            updated_at: Timestamp::from_unix_secs(secs).unwrap(),
        }
    }

    #[test]
    fn face_shows_only_the_reasons_for_stopping_or_waiting() {
        let order = |tone| OrderEntry {
            badge: Some(("札".to_owned(), tone)),
            after: Vec::new(),
            next: Vec::new(),
        };
        let shown = |tone| face_reason(Some(&order(tone))).map(|(_, tone)| tone);
        assert_eq!(shown("ses-idle"), Some("ses-idle"));
        assert_eq!(shown("ses-failed"), Some("ses-failed"));
        assert_eq!(shown("ses-waiting"), Some("ses-idle"));
        assert_eq!(shown("ses-working"), None);
        assert_eq!(shown("ses-done"), None);
        assert_eq!(face_reason(None), None);
    }

    #[test]
    fn review_lines_put_the_open_ones_first_and_show_the_reason() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.pr_reviews = vec![
            pr_review(1, "p", PrReviewState::Enqueued, 3_000),
            pr_review(2, "p", PrReviewState::Held, 1_000),
            pr_review(3, "p", PrReviewState::Declined, 2_000),
            pr_review(4, "q", PrReviewState::Reviewing, 2_000),
        ];
        let lines = review_lines(&state, "p");
        let titles: Vec<_> = lines.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(titles, ["#3 題3", "#2 題2", "#1 題1"]);
        assert_eq!(lines[0].detail.as_deref(), Some("要点"));
        assert_eq!(
            lines[1].detail.as_deref(),
            Some("CI 待ちの PR と同じファイルを触る")
        );
        assert_eq!(lines[2].detail.as_deref(), Some("説明"));
        assert!(lines[2].finished && !lines[0].finished);
        // 通った件も、独立レビューの記録を畳んで見られる。
        assert_eq!(lines[1].record.as_deref(), Some("要点"));
        assert_eq!(lines[2].record.as_deref(), Some("要点"));
        // 差し戻しは理由を1行に出すので、記録の側には重ねない。
        assert_eq!(lines[0].record, None);
    }

    #[test]
    fn review_lines_keep_the_test_map_out_of_the_declined_reason() {
        let table = "［テストの対応］変えた本体のファイル 1 件\nテストも変えた:\n- `a.rs`（同じファイルの中）";
        let mut state = snapshot(vec![], vec![], vec![]);
        let mut declined = pr_review(1, "p", PrReviewState::Declined, 2_000);
        declined.review = Some(format!("直す点\n\n{table}"));
        let mut passed = pr_review(2, "p", PrReviewState::Enqueued, 1_000);
        passed.review = Some(format!("問題なし\n\n{table}"));
        state.pr_reviews = vec![declined, passed];
        let lines = review_lines(&state, "p");
        assert_eq!(lines[0].detail.as_deref(), Some("直す点"));
        assert_eq!(lines[0].record.as_deref(), Some(table));
        assert_eq!(lines[1].detail.as_deref(), Some("説明"));
        assert_eq!(
            lines[1].record.as_deref(),
            Some(format!("問題なし\n\n{table}").as_str())
        );
    }

    fn hued(mut project: ProjectSummary, hue: u32) -> ProjectSummary {
        project.hue = Some(hue);
        project
    }

    #[test]
    fn sorts_by_hue_and_splits_inactive() {
        let state = snapshot(
            vec![
                hued(project("b", "ばら", true, None), 300),
                hued(project("a", "あお", true, None), 20),
                hued(project("c", "かぜ", true, Some(Priority::P2)), 140),
                hued(project("d", "そら", false, Some(Priority::P1)), 0),
                hued(project("e", "あめ", true, None), 140),
            ],
            vec![],
            vec![],
        );
        let board = board(&state);
        let names: Vec<_> = board.active.iter().map(|c| c.name.as_str()).collect();
        // 色相環の順。色相が同じなら名前の順。
        assert_eq!(names, ["あお", "あめ", "かぜ", "ばら"]);
        let hues: Vec<_> = board.active.iter().map(|c| c.hue).collect();
        assert_eq!(hues, [20, 140, 140, 300]);
        assert_eq!(board.inactive.len(), 1);
        assert_eq!(board.inactive[0].name, "そら");
        assert_eq!(board.active[0].href, "#/projects/a");
        // 自由なタグは企画のプレートに出さない。
        assert!(board.active[0].kinds.is_empty());
        assert!(board.active[0].active);
        assert!(!board.inactive[0].active);
        assert!(board.active.iter().all(|c| !c.pinned));
    }

    /// 設定のファイルから消えた企画は、Active のままでも、使っている企画と分けて並べる（#2220）。
    #[test]
    fn a_project_gone_from_the_config_is_listed_as_inactive() {
        let mut state = snapshot(
            vec![
                project("a", "あお", true, None),
                project("gone", "そら", true, None),
            ],
            vec![],
            vec![],
        );
        state.idle_projects = vec![deck_api::IdleProject {
            project: ProjectId("gone".into()),
            reason: "設定のファイルから消えています。".into(),
            can_add_again: true,
        }];
        let board = board(&state);
        let ids = |cards: &[ProjectCard]| cards.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&board.active), ["a"]);
        assert_eq!(ids(&board.inactive), ["gone"]);
        assert!(!board.inactive[0].active);
    }

    #[test]
    fn pinned_projects_come_first_in_hue_order() {
        let state = snapshot(
            vec![
                hued(project("b", "ばら", true, None), 300),
                hued(project("a", "あお", true, None), 20),
                hued(project("c", "かぜ", true, None), 140),
                hued(project("z", "ゆき", true, None), 200),
                hued(project("d", "そら", false, None), 90),
                hued(project("f", "つき", false, None), 10),
            ],
            vec![],
            vec![],
        );
        let pinned = |id: &ProjectId| matches!(id.0.as_str(), "b" | "z" | "d");
        let board = board_except(&state, &|_| false, &pinned);
        let names: Vec<_> = board
            .active
            .iter()
            .map(|c| (c.name.as_str(), c.pinned))
            .collect();
        assert_eq!(
            names,
            [
                ("ゆき", true),
                ("ばら", true),
                ("あお", false),
                ("かぜ", false)
            ]
        );
        let inactive: Vec<_> = board.inactive.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(inactive, ["そら", "つき"]);
    }

    #[test]
    fn hue_falls_back_to_the_id() {
        let state = snapshot(vec![project("p", "企画", true, None)], vec![], vec![]);
        assert_eq!(
            board(&state).active[0].hue,
            deck_api::derived_hue(&ProjectId("p".into()))
        );
    }

    #[test]
    fn counts_works_and_prs_per_project() {
        let mut with_pr = work("p", 2, "WIP", Column::InProgress);
        with_pr.pr = Some(PrRef {
            number: 9,
            url: "u".into(),
            state: PrState::Draft,
            head_sha: None,
            ci: None,
            ci_note: None,
            origin: None,
        });
        let state = snapshot(
            vec![project("p", "企画", true, None)],
            vec![
                work("p", 1, "着手前", Column::Todo),
                with_pr,
                work("p", 4, "終わった", Column::Done),
                work("other", 5, "別の企画", Column::InProgress),
            ],
            vec![],
        );
        let card = &board(&state).active[0];
        assert_eq!((card.works, card.prs), (3, 1));
    }

    #[test]
    fn counts_open_attention_per_project() {
        let state = snapshot(
            vec![
                hued(project("p", "企画", true, None), 10),
                hued(project("q", "別", true, None), 20),
            ],
            vec![work("p", 1, "聞きたい", Column::InProgress)],
            vec![
                attention("p", "a1"),
                attention("p", "a2"),
                attention("q", "a3"),
            ],
        );
        let board = board(&state);
        assert_eq!(board.active[0].attention, 2);
        assert_eq!(board.active[1].attention, 1);
        // スヌーズ中のものは数えない。
        let hidden = |a: &AttentionItem| a.id.0 == "a1";
        let shown = board_except(&state, &hidden, &|_| false);
        assert_eq!(shown.active[0].attention, 1);
        assert_eq!(
            project_card_except(&state, &ProjectId("p".into()), &hidden).map(|c| c.attention),
            Some(1)
        );
        assert_eq!(attention_origin(&state, &state.attention[0]), "・企画 #1");
    }

    #[test]
    fn board_cards_follow_the_column_and_the_sort_key() {
        let mut state = snapshot(vec![], vec![], vec![]);
        let keyed = |id, project, column, key: &str| TrackCard {
            sort_key: key.into(),
            ..track(id, project, column, vec![])
        };
        state.tracks = vec![
            keyed("b", "p", Column::Todo, "2"),
            keyed("a", "p", Column::Todo, "1"),
            keyed("c", "p", Column::Done, "0"),
            keyed("d", "other", Column::Todo, "0"),
        ];
        let ids: Vec<String> = board_cards(&state, "p", Column::Todo, at(), true)
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, ["a", "b"]);
    }

    /// 日本時間の日付。試験はブラウザの時間帯の代わりに、時差を決めて渡す。
    fn jst_date(at: Timestamp) -> LocalDate {
        let days = (at.unix_secs() + 9 * 60 * 60).div_euclid(24 * 60 * 60);
        LocalDate {
            year: 1970,
            month: 1,
            day: u32::try_from(days).unwrap(),
            weekday: 0,
        }
    }

    #[test]
    fn done_today_starts_at_the_local_midnight() {
        let time = |text: &str| -> Timestamp { serde_json::from_value(text.into()).unwrap() };
        let shown = |done: &str, now: &str| done_today(Some(time(done)), time(now), jst_date);
        // 日本時間の 0 時は、UTC の前の日の 15 時。
        let now = "2026-12-02T03:00:00Z";
        assert!(shown("2026-12-01T15:00:00Z", now));
        assert!(!shown("2026-12-01T14:59:59Z", now));
        // 画面を開いたまま日付が変わると、前の日の完了は外れる。
        let done = "2026-12-02T14:59:00Z";
        assert!(shown(done, "2026-12-02T14:59:59Z"));
        assert!(!shown(done, "2026-12-02T15:00:00Z"));
    }

    #[test]
    fn done_today_leaves_out_tracks_without_a_done_time() {
        assert!(!done_today(None, at(), jst_date));
        let mut state = snapshot(vec![], vec![], vec![]);
        let done = |id: &str, done_at: Option<Timestamp>| TrackCard {
            done_at,
            ..track(id, "p", Column::Done, vec![])
        };
        state.tracks = vec![done("today", Some(at())), done("unknown", None)];
        let ids = |cards: Vec<BoardCard>| cards.into_iter().map(|c| c.id).collect::<Vec<_>>();
        let today = board_cards_where(&state, "p", Column::Done, at(), true, |c| {
            done_today(c.done_at, at(), jst_date)
        });
        assert_eq!(ids(today), ["today"]);
        let all = board_cards(&state, "p", Column::Done, at(), true);
        assert_eq!(ids(all).len(), 2);
    }

    #[test]
    fn board_card_draws_the_order_and_its_setting() {
        let mut state = snapshot(vec![], vec![], vec![]);
        let mut waiting = track("b", "p", Column::Todo, vec![]);
        waiting.track.after = vec![TrackId("a".into())];
        waiting.track.auto_start = Some(AutoStart {
            prompt: Some("続きを実装する".into()),
            started: None,
        });
        waiting.track.model = Some("opus".into());
        waiting.display.order = Some(CardOrder {
            after: vec![CardOrderTrack {
                track: TrackId("a".into()),
                title: "Track a".into(),
                done: false,
            }],
            next: vec![],
            badge: Some(CardBadge {
                label: "待ち：「Track a」".into(),
                tone: CardTone::Idle,
            }),
        });
        state.tracks = vec![waiting, track("a", "p", Column::InProgress, vec![])];
        let cards = board_cards(&state, "p", Column::Todo, at(), true);
        let card = &cards[0];
        let order = card.order.as_ref().unwrap();
        assert_eq!(order.badge, Some(("待ち：「Track a」".into(), "ses-idle")));
        assert_eq!(
            order.after,
            [OrderLine {
                title: "Track a".into(),
                done: false
            }]
        );
        assert_eq!(
            card.order_setting,
            OrderSetting {
                after: vec!["a".into()],
                auto_start: true,
                prompt: "続きを実装する".into(),
            }
        );
        // 作業のモデル（#308）。選んでいなければ継承。
        assert_eq!(card.model.as_deref(), Some("opus"));
        let plain = &board_cards(&state, "p", Column::InProgress, at(), true)[0];
        assert_eq!(plain.order, None);
        assert_eq!(plain.order_setting, OrderSetting::default());
        assert_eq!(plain.model, None);
    }

    #[test]
    fn order_choices_list_the_other_tracks_of_the_project_by_column() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.tracks = vec![
            track("done", "p", Column::Done, vec![]),
            track("me", "p", Column::Todo, vec![]),
            track("wip", "p", Column::InProgress, vec![]),
            track("idea", "p", Column::Idea, vec![]),
            track("other", "q", Column::Todo, vec![]),
        ];
        let labels: Vec<String> = order_choices(&state, "p", "me")
            .into_iter()
            .map(|c| c.label)
            .collect();
        assert_eq!(
            labels,
            ["Idea・Track idea", "WIP・Track wip", "Done・Track done"]
        );
    }

    fn queue_entry(id: &str, pr: GitHubItem, state: MergeQueueState) -> MergeQueueEntry {
        MergeQueueEntry {
            id: MergeQueueEntryId(id.into()),
            project: ProjectId("p".into()),
            title: format!("題 {id}"),
            url: "https://github.com/o/r/pull/9".into(),
            base: "develop".into(),
            head_sha: "abc".into(),
            state,
            position: 0,
            enqueued_at: at(),
            updated_at: at(),
            requested_by: None,
            updating_from: None,
            merge_sha: None,
            message: None,
            pr,
        }
    }

    #[test]
    fn board_card_takes_a_waiting_pr_out_of_the_queue() {
        let moves = |entries: Vec<MergeQueueEntry>, enqueue: Option<GitHubItem>| {
            let mut state = snapshot(vec![], vec![], vec![]);
            let mut card = track("t", "p", Column::Preview, vec![TrackItem::Pr(item(9))]);
            card.display.enqueue = enqueue;
            state.tracks = vec![card];
            state.merge_queue = entries;
            board_cards(&state, "p", Column::Preview, at(), true)[0]
                .queue_move
                .clone()
        };
        let waiting = MergeQueueState::Waiting;
        let out = |id: &str| Some(QueueMove::Remove(MergeQueueEntryId(id.into()), 9));
        assert_eq!(
            moves(vec![queue_entry("a", item(9), waiting)], None),
            out("a")
        );
        // 外したあとの件が残っていても、待っている件のほうを引く。
        let mut later = queue_entry("b", item(9), waiting);
        later.enqueued_at = Timestamp::from_unix_secs(at().unix_secs() + 60).unwrap();
        let both = vec![
            later.clone(),
            queue_entry("a", item(9), waiting),
            queue_entry("c", item(9), MergeQueueState::Removed),
        ];
        assert_eq!(moves(both, None), out("b"));
        // 待っていない件、ほかの番号、同じ番号の別のリポジトリでは出さない。
        for state in [
            MergeQueueState::Merged,
            MergeQueueState::Deploying,
            MergeQueueState::Deployed,
            MergeQueueState::Failed,
            MergeQueueState::Removed,
        ] {
            assert_eq!(moves(vec![queue_entry("a", item(9), state)], None), None);
        }
        let other = GitHubItem::new(
            deck_api::RepoRef {
                owner: "o".into(),
                name: "other".into(),
            },
            IssueNumber(9),
        );
        let elsewhere = vec![
            queue_entry("a", item(8), waiting),
            queue_entry("b", other, waiting),
        ];
        assert_eq!(moves(elsewhere.clone(), None), None);
        // 外したら、サービスの言うとおり「キューに入れる」に戻る。
        assert_eq!(
            moves(elsewhere, Some(item(9))),
            Some(QueueMove::Enqueue(item(9)))
        );
    }

    #[test]
    fn board_card_draws_the_computed_fields() {
        let mut state = snapshot(vec![], vec![], vec![]);
        let badge = |label: &str, tone| CardBadge {
            label: label.into(),
            tone,
        };
        let issue = |work| CardIssue {
            number: IssueNumber(1),
            work,
            url: "https://github.com/o/r/issues/1".into(),
        };
        state.tracks = vec![TrackCard {
            activity: Some(SessionState::WaitingInput),
            freshness: Freshness::Fresh,
            observed_at: Some(at()),
            open_attention: 1,
            display: CardDisplay {
                tags: vec!["ui".into()],
                issue: Some(issue(Some(work_ref("p", 1)))),
                issues: vec![],
                pr: Some(CardPr {
                    label: "Draft #9".into(),
                    url: "https://github.com/o/r/pull/9".into(),
                    ci: Some(badge("CI 失敗", CardTone::Failed)),
                }),
                agent: badge("Agent・回答待ち", CardTone::Waiting),
                stale_agent: badge("Agent・未確認", CardTone::Waiting),
                queue: None,
                enqueue: None,
                order: None,
                planned_lanes: vec![],
                lane_overlaps: vec![],
                proposed_by: None,
                idea: None,
                run: None,
            },
            ..track("t", "p", Column::Todo, vec![])
        }];
        let card = &board_cards(&state, "p", Column::Todo, at(), true)[0];
        assert_eq!(card.tags, ["ui"]);
        assert_eq!(
            card.issue,
            Some(IssueEntry {
                number: 1,
                href: "#/reading/p/o/r/1".into(),
                external: false,
            })
        );
        assert_eq!(card.pr.as_ref().unwrap().label, "Draft #9");
        assert_eq!(
            card.pr.as_ref().unwrap().ci,
            Some(("CI 失敗".into(), "ses-failed"))
        );
        assert_eq!(card.agent, "Agent・回答待ち");
        assert_eq!(card.tone, "ses-waiting");
        assert_eq!(card.observed_at, Some(at()));
        assert_eq!(
            card.pulse,
            Some(Pulse {
                activity: SessionState::WaitingInput,
                ending: false,
                observing: true,
                observed_at: Some(at()),
                moved_at: None,
                paused_at: None,
                paused_hold: None,
            })
        );
        assert!(card.waiting);
        // ストリームがつながっていれば、出来事が来ないまま5分たっても、サービスの新しさを信じる
        // （観測が古くなれば、サービスが出来事を記録して取り直しになる）。
        let later = Timestamp::from_unix_secs(1_300).unwrap();
        let card = &board_cards(&state, "p", Column::Todo, later, true)[0];
        assert_eq!(card.agent, "Agent・回答待ち");
        assert!(card.pulse.unwrap().observing);
        // 切れていれば、応答から5分たつと古いときのバッジにし、観測できていないとして出す。
        let card = &board_cards(&state, "p", Column::Todo, later, false)[0];
        assert_eq!(card.agent, "Agent・未確認");
        assert!(!card.pulse.unwrap().observing);
        // サービスが古いと記録した観測は、つながっていても観測できていないとして出す。
        state.tracks[0].freshness = Freshness::Stale;
        let card = &board_cards(&state, "p", Column::Todo, at(), true)[0];
        assert_eq!(card.agent, "Agent・未確認");
        assert!(!card.pulse.unwrap().observing);
        state.tracks[0].freshness = Freshness::Fresh;
        // セッションのないカードは動きの様子を出さない。
        state.tracks[0].activity = None;
        assert_eq!(
            board_cards(&state, "p", Column::Todo, at(), true)[0].pulse,
            None
        );
        state.tracks[0].activity = Some(SessionState::WaitingInput);
        // 取得した作業にない Issue は GitHub を開く。
        state.tracks[0].display.issue = Some(issue(None));
        let card = &board_cards(&state, "p", Column::Todo, at(), true)[0];
        let entry = card.issue.as_ref().unwrap();
        assert_eq!(entry.href, "https://github.com/o/r/issues/1");
        assert!(entry.external);
    }

    #[test]
    fn outside_issues_list_the_untaken_ones_of_the_project() {
        let outside = |project: &str, issue: u32, column: Column| WorkSummary {
            outside_author: Some("someone".into()),
            triage: None,
            ..work(project, issue, &format!("外の {issue}"), column)
        };
        let mut state = snapshot(
            vec![],
            vec![
                work("p", 1, "Deck の Issue", Column::Idea),
                outside("p", 2, Column::Idea),
                outside("p", 3, Column::Todo),
                outside("p", 4, Column::Done),
                outside("q", 5, Column::Idea),
            ],
            vec![],
        );
        // 取り込んだもの（どれかの Track の link）は出さない。リポジトリは大文字小文字を見ない。
        state.tracks = vec![track(
            "t",
            "p",
            Column::Idea,
            vec![TrackItem::Issue(GitHubItem::new(
                RepoRef {
                    owner: "O".into(),
                    name: "R".into(),
                },
                IssueNumber(3),
            ))],
        )];
        let list = outside_issues(&state, "p");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].number, 2);
        assert_eq!(list[0].author, "someone");
        assert_eq!(list[0].key, "o/r#2");
        assert_eq!(list[0].url, "https://github.com/o/r/issues/2");
        // 取り込む前のものは新しい番号から。
        state.tracks.clear();
        let numbers: Vec<u32> = outside_issues(&state, "p")
            .iter()
            .map(|i| i.number)
            .collect();
        assert_eq!(numbers, [3, 2]);
    }

    #[test]
    fn swipe_moves_the_open_column_and_stops_at_the_ends() {
        let columns = [Column::Todo, Column::InProgress, Column::Preview];
        let swipe = |open, delta| swipe_column(&columns, open, delta);
        assert_eq!(swipe(Some(Column::InProgress), 1), Some(Column::Preview));
        assert_eq!(swipe(Some(Column::InProgress), -1), Some(Column::Todo));
        // 端では動かない。
        assert_eq!(swipe(Some(Column::Preview), 1), Some(Column::Preview));
        assert_eq!(swipe(Some(Column::Todo), -1), Some(Column::Todo));
        // 全部畳んでいるときは WIP から開く。
        assert_eq!(swipe(None, 1), Some(Column::InProgress));
        assert_eq!(swipe(None, -1), Some(Column::InProgress));
        // 並びにない列・空の並びでも壊れない。
        assert_eq!(swipe(Some(Column::Done), 1), Some(Column::InProgress));
        assert_eq!(swipe_column(&[], Some(Column::Todo), 1), Some(Column::Todo));
    }

    #[test]
    fn provenance_lines_name_the_maker_and_each_adoption() {
        use deck_api::{CoordinatorId, TrackAdoption};
        let made = Timestamp::from_unix_secs(at().unix_secs() - 3600).unwrap();
        let mut provenance = TrackProvenance {
            track: TrackId("t".into()),
            created_by: TrackActor::Gateway("Muse".into()),
            created_at: Some(made),
            adoptions: vec![],
        };
        let lines = |p: &TrackProvenance| track_provenance_lines(p, at(), 0);
        assert_eq!(
            lines(&provenance),
            [
                format!("作った：窓口の Muse（{}）", clock(made, at(), 0)),
                "採用：まだ".to_owned()
            ]
        );
        provenance.created_by = TrackActor::Imported;
        provenance.created_at = None;
        provenance.adoptions = vec![
            TrackAdoption {
                at: at(),
                by: TrackActor::Dot(CoordinatorId("c".into())),
                approval: Some("チャットで 12/14 11:38 に指示".into()),
            },
            TrackAdoption {
                at: at(),
                by: TrackActor::User,
                approval: None,
            },
        ];
        let now = clock(at(), at(), 0);
        assert_eq!(
            lines(&provenance),
            [
                "作った：GitHub の Issue から取り込み".to_owned(),
                format!("採用：統括の bot（{now}）・承認：チャットで 12/14 11:38 に指示"),
                format!("採用：利用者（{now}）"),
            ]
        );
        assert_eq!(track_actor_label(&TrackActor::Duet), "Duet");
        assert_eq!(
            track_provenance_path("a b"),
            "/v2/track-provenance?track=a%20b"
        );
    }

    #[test]
    fn time_use_line_picks_the_track_and_skips_zeros() {
        let row = |track: &str| WeeklyTimeUse {
            track: TrackId(track.into()),
            project: ProjectId("p".into()),
            title: Some("題".into()),
            todo_secs: 0,
            in_progress_secs: 0,
            preview_secs: 0,
            blocked_secs: 0,
            waiting_secs: 0,
            attention_opened: 0,
        };
        let mut busy = row("t");
        busy.todo_secs = 5 * 3600;
        busy.in_progress_secs = 40 * 60;
        busy.waiting_secs = 3 * 3600;
        busy.attention_opened = 2;
        let rows = vec![row("other"), busy];
        let picked = track_time_use(&rows, "t").unwrap();
        assert_eq!(
            track_time_use_line(picked).as_deref(),
            Some("着手待ち 5時間0分・作業中 40分・判断待ち 3時間0分・開いた判断待ち 2 件")
        );
        // 全部 0 の行と、行のない Track は欄ごと出さない。
        assert_eq!(
            track_time_use_line(track_time_use(&rows, "other").unwrap()),
            None
        );
        assert!(track_time_use(&rows, "none").is_none());
        let mut stuck = row("s");
        stuck.preview_secs = 2 * 86_400 + 3600;
        stuck.blocked_secs = 30;
        assert_eq!(
            track_time_use_line(&stuck).as_deref(),
            Some("Preview 2日1時間・止まり 30秒")
        );
        assert_eq!(time_use_path("a b"), "/v2/time-use?project=a%20b");
    }

    /// 場所の応答の見本。`parts` は `worktrees`・`branches`・`prs`。
    fn places(track: &str, mut parts: serde_json::Value) -> TrackPlaces {
        parts["track"] = track.into();
        parts["project"] = "p".into();
        parts["title"] = "題".into();
        serde_json::from_value(parts).unwrap()
    }

    fn worktree(state: &str) -> serde_json::Value {
        serde_json::json!({
            "host": "deck-server", "path": "/w/issue-1", "state": state,
            "branch": "issue-1", "sessions": ["s1"],
        })
    }

    #[test]
    fn a_running_card_reaches_its_worktree_branch_and_pr() {
        let items = vec![
            places("other", serde_json::json!({})),
            places(
                "t",
                serde_json::json!({
                    "worktrees": [worktree("present")],
                    "branches": [{
                        "repo": { "owner": "o", "name": "r" }, "name": "issue-1", "push": "pushed",
                        "url": "https://github.com/o/r/tree/issue-1",
                    }],
                    "prs": [{
                        "repo": { "owner": "o", "name": "r" }, "number": 12, "state": "open",
                        "url": "https://github.com/o/r/pull/12", "branch": "issue-1",
                    }],
                }),
            ),
        ];
        let rows = track_place_rows(&items, "t").unwrap();
        assert_eq!(
            rows.worktrees,
            [WorktreeRow {
                host: "deck-server".into(),
                path: "/w/issue-1".into(),
                cd: Some(": deck-server; cd /w/issue-1".into()),
                notes: vec![],
            }]
        );
        assert_eq!(
            rows.links,
            [
                PlaceLink {
                    label: "ブランチ issue-1".into(),
                    href: Some("https://github.com/o/r/tree/issue-1".into()),
                    note: None,
                },
                PlaceLink {
                    label: "PR #12（Open）".into(),
                    href: Some("https://github.com/o/r/pull/12".into()),
                    note: None,
                },
            ]
        );
        // まだ worktree も PR もない Track は、一覧にない。
        assert_eq!(track_place_rows(&items, "none"), None);
        assert_eq!(track_places_path("a b"), "/v2/track-places?project=a%20b");
    }

    #[test]
    fn a_place_that_cannot_be_opened_is_not_a_link_and_says_why() {
        let items = [places(
            "t",
            serde_json::json!({
                "worktrees": [worktree("removed")],
                "branches": [
                    { "repo": { "owner": "o", "name": "r" }, "name": "local", "push": "not_pushed" },
                    { "repo": { "owner": "o", "name": "r" }, "name": "old", "push": "unknown" },
                    { "name": "lost", "push": "pushed" },
                ],
                "prs": [{ "repo": { "owner": "o", "name": "r" }, "number": 3, "url": "javascript:alert(1)" }],
            }),
        )];
        let rows = track_place_rows(&items, "t").unwrap();
        let gone = &rows.worktrees[0];
        assert_eq!(gone.cd, None);
        assert_eq!(gone.notes, ["もう片付いていて、フォルダがない"]);
        assert_eq!(rows.links.len(), 4);
        for link in &rows.links {
            assert_eq!(link.href, None, "{}", link.label);
            assert!(link.note.is_some(), "{}", link.label);
        }
    }

    #[test]
    fn worktrees_elsewhere_can_be_copied_with_a_note() {
        let mut remote = worktree("remote");
        remote["host_name"] = "自宅の PC".into();
        let mut main = worktree("present");
        main["main"] = true.into();
        let mut detached = worktree("present");
        detached["branch"] = serde_json::Value::Null;
        let items = [places(
            "t",
            serde_json::json!({ "worktrees": [remote, worktree("unread"), main, detached] }),
        )];
        let rows = track_place_rows(&items, "t").unwrap().worktrees;
        assert!(rows.iter().all(|row| row.cd.is_some()));
        assert_eq!(rows[0].host, "自宅の PC");
        assert_eq!(rows[0].cd.as_deref(), Some(": '自宅の PC'; cd /w/issue-1"));
        assert_eq!(
            rows[0].notes,
            ["別の端末にある。今もあるかは確かめていない"]
        );
        assert_eq!(rows[1].notes, ["フォルダはあるが、worktree として読めない"]);
        assert_eq!(rows[2].notes, ["clone の本体（今のブランチは issue-1）"]);
        assert_eq!(rows[3].notes, ["ブランチを選んでいない（detached HEAD）"]);
    }

    #[test]
    fn places_name_the_repo_only_when_there_are_two() {
        let items = [places(
            "t",
            serde_json::json!({
                "branches": [{ "repo": { "owner": "o", "name": "a" }, "name": "x", "push": "not_pushed" }],
                "prs": [{
                    "repo": { "owner": "o", "name": "b" }, "number": 3, "state": "merged", "from_fork": true,
                    "url": "https://github.com/o/b/pull/3",
                }],
            }),
        )];
        let rows = track_place_rows(&items, "t").unwrap();
        assert_eq!(rows.links[0].label, "ブランチ o/a x");
        assert_eq!(rows.links[1].label, "PR o/b #3（Merged）");
        assert_eq!(rows.links[1].note, Some("ブランチは fork にある"));
    }

    #[test]
    fn the_cd_line_is_one_safe_shell_line() {
        assert_eq!(
            cd_line("mac", "/w/it's $HOME; rm").as_deref(),
            Some(r": mac; cd '/w/it'\''s $HOME; rm'")
        );
        assert_eq!(cd_line("mac", "/w/a\nrm"), None);
        assert_eq!(cd_line("", "/w").as_deref(), Some(": ''; cd /w"));
    }

    #[test]
    fn a_path_that_cannot_be_one_line_is_not_copied_and_says_why() {
        let mut broken = worktree("present");
        broken["path"] = "/w/a\nrm".into();
        let items = [places("t", serde_json::json!({ "worktrees": [broken] }))];
        let row = &track_place_rows(&items, "t").unwrap().worktrees[0];
        assert_eq!(row.cd, None);
        assert_eq!(
            row.notes,
            ["パスに改行などの特別な文字があるので、コピーできない"]
        );
    }

    #[test]
    fn places_are_read_again_when_old_missing_or_failed() {
        assert!(places_due(1000, None, false));
        // 見つかっていれば1分は使い回す。
        assert!(!places_due(1000, Some(1000), true));
        assert!(!places_due(1059, Some(1000), true));
        assert!(places_due(1060, Some(1000), true));
        // まだ見つからない・失敗したあとは、すぐの開け閉めだけを省く。
        assert!(!places_due(1004, Some(1000), false));
        assert!(places_due(1005, Some(1000), false));
        // 端末の時計が戻った。
        assert!(places_due(900, Some(1000), true));
    }

    #[test]
    fn places_are_shown_only_after_the_work_started() {
        assert!(!shows_places(Column::Idea));
        assert!(!shows_places(Column::Todo));
        assert!(shows_places(Column::InProgress));
        assert!(shows_places(Column::Preview));
        assert!(shows_places(Column::Done));
    }

    #[test]
    fn work_kind_prefers_the_track_tag_then_the_linked_issue() {
        let mut state = snapshot(vec![], vec![], vec![]);
        let mut card = track("t", "p", Column::Todo, vec![TrackItem::Issue(item(1))]);
        let mut issue = work("p", 1, "Issue", Column::Todo);
        issue.tags = tags(&["kind:docs"]);
        state.works = vec![issue];
        assert_eq!(work_kind(&state, &card.track), Some("docs"));
        card.track.tags = tags(&["kind:review"]);
        assert_eq!(work_kind(&state, &card.track), Some("review"));
        // 5つのどれでもなければ分からない。
        card.track.tags = tags(&["kind:design"]);
        state.works[0].tags = tags(&["ui"]);
        assert_eq!(work_kind(&state, &card.track), None);
        assert_eq!(
            model_suggestion_path("docs", Some("a b")),
            "/v2/model-suggestion?kind=docs&project=a%20b"
        );
        assert_eq!(
            model_suggestion_path("docs", None),
            "/v2/model-suggestion?kind=docs"
        );
    }

    #[test]
    fn model_suggestion_lines_give_the_pick_and_its_basis() {
        use deck_api::{Effort, ModelSuggestion, SuggestedExecutor};
        let executor = |model: &str, runs, adopted| SuggestedExecutor {
            executor: Some("claude_code".into()),
            model: model.into(),
            effort: Some(Effort::High),
            runs,
            adopted,
            adoption_permille: 700,
            low_permille: 500,
            high_permille: 850,
            median_cost_micro_usd: 420_000,
            evidence: String::new(),
        };
        let mut suggestion = ModelSuggestion {
            kind: "implement".into(),
            project: None,
            recording: true,
            pick: Some(executor("sonnet", 12, 9)),
            explore: Some(SuggestedExecutor {
                executor: None,
                effort: None,
                ..executor("opus", 6, 5)
            }),
            note: "Track と企画の設定のモデルが優先する".into(),
        };
        assert_eq!(
            model_suggestion_lines(&suggestion, true),
            [
                "提案：sonnet（claude_code・high）（全部の企画の実績から）",
                "根拠：12 件中 9 件採用・費用の中央値 $0.42",
                "試す候補：opus・6 件中 5 件採用・費用の中央値 $0.42",
                "Track と企画の設定のモデルが優先する",
            ]
        );
        suggestion.pick = None;
        suggestion.explore = None;
        suggestion.recording = false;
        suggestion.note = String::new();
        let lines = model_suggestion_lines(&suggestion, false);
        assert!(lines[0].starts_with("実績の台帳を今は記録していない"));
        assert_eq!(lines[1], "件数が足りないので提案なし");
        assert_eq!(lines.len(), 2);
    }

    fn tags(names: &[&str]) -> Vec<Tag> {
        names.iter().map(|name| Tag((*name).into())).collect()
    }

    #[test]
    fn track_kind_reads_only_known_kind_tags() {
        assert_eq!(track_kind(&tags(&["ui", "kind:review"])), Some("review"));
        // サービスと同じく、頭と値の大文字と小文字、値の前後の空白は区別しない。
        assert_eq!(track_kind(&tags(&["KIND: Docs "])), Some("docs"));
        // 知らない値と、種類のタグのない Track は種類なし。言葉から推し量っては付けない。
        assert_eq!(track_kind(&tags(&["kind:design", "調査"])), None);
        assert_eq!(track_kind(&tags(&[])), None);
        // 頭の途中に日本語があっても落ちない。
        assert_eq!(track_kind(&tags(&["種類:実装"])), None);
    }

    #[test]
    fn track_kind_label_names_the_kind_or_none() {
        assert_eq!(track_kind_label(Some("implement")), "種類：実装");
        assert_eq!(track_kind_label(Some("optimize")), "種類：最適化");
        assert_eq!(track_kind_label(None), "種類なし");
        assert_eq!(track_kind_label(Some("design")), "種類なし");
    }

    #[test]
    fn with_track_kind_swaps_exactly_one_kind_tag() {
        let current = tags(&["ui", "kind:implement", "lane:web", "Kind:docs"]);
        // 前の種類のタグの位置に1つだけ入り、ほかのタグは順もそのまま。
        assert_eq!(
            with_track_kind(&current, Some("review")),
            tags(&["ui", "kind:review", "lane:web"])
        );
        // 種類のタグがなければ最後に入る。
        assert_eq!(
            with_track_kind(&tags(&["ui"]), Some("research")),
            tags(&["ui", "kind:research"])
        );
        // 種類なしを選ぶと外すだけ。知らない値の kind: タグは触らない。
        assert_eq!(
            with_track_kind(&tags(&["kind:design", "kind:docs", "ui"]), None),
            tags(&["kind:design", "ui"])
        );
    }

    #[test]
    fn board_card_shows_the_kind_as_a_badge_not_a_raw_tag() {
        let mut state = snapshot(vec![], vec![], vec![]);
        let mut card = track("t", "p", Column::Todo, vec![]);
        card.track.tags = tags(&["ui", "kind:research"]);
        card.display.tags = vec!["ui".into(), "kind:research".into()];
        state.tracks = vec![card];
        let shown = &board_cards(&state, "p", Column::Todo, at(), true)[0];
        assert_eq!(shown.kind, Some("research"));
        assert_eq!(shown.tags, ["ui"]);
        assert_eq!(shown.track_tags, tags(&["ui", "kind:research"]));
        state.tracks[0].track.tags = tags(&["ui"]);
        assert_eq!(
            board_cards(&state, "p", Column::Todo, at(), true)[0].kind,
            None
        );
    }

    #[test]
    fn board_card_marks_an_agent_proposal() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.tracks = vec![track("t", "p", Column::Idea, vec![])];
        assert_eq!(
            board_cards(&state, "p", Column::Idea, at(), true)[0].proposed_by,
            None
        );
        state.tracks[0].display.proposed_by = Some("Muse".into());
        assert_eq!(
            board_cards(&state, "p", Column::Idea, at(), true)[0]
                .proposed_by
                .as_deref(),
            Some("Muse")
        );
    }

    #[test]
    fn idea_cards_show_the_review_and_the_hold_only_in_the_idea_column() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.tracks = vec![track("t", "p", Column::Idea, vec![])];
        // 精査のない Idea にも「確度なし」を出す。
        let labels = |state: &StateSnapshot| -> Vec<String> {
            let idea = board_cards(state, "p", Column::Idea, at(), true)[0]
                .idea
                .clone();
            let chips = idea.map(|idea| idea.chips()).unwrap_or_default();
            chips.into_iter().map(|(_, _, label)| label).collect()
        };
        assert_eq!(labels(&state), ["精査の確度なし"]);
        let until = Timestamp::parse_rfc3339("2027-01-15T00:00:00Z").unwrap();
        state.tracks[0].display.idea = Some(deck_api::CardIdea {
            recommend: Some(IdeaRecommendation::Decline),
            held_until: Some(until),
            confidence: None,
            vetted: false,
        });
        assert_eq!(
            board_cards(&state, "p", Column::Idea, at(), true)[0].idea,
            Some(IdeaEntry {
                review: Some(("精査：見送りを勧める", "chip chip-warn")),
                held_until: Some(until),
                confidence: None,
                vetted: false,
            })
        );
        let idea = state.tracks[0].display.idea.as_mut().unwrap();
        idea.confidence = Some(85);
        idea.vetted = true;
        assert_eq!(
            labels(&state),
            ["精査：見送りを勧める", "精査の確度 85%", "✓ 精査済み"]
        );
        // 採用して Todo に移ったカードには、古い値が残っていても出さない。
        state.tracks[0].track.column = Column::Todo;
        assert_eq!(
            board_cards(&state, "p", Column::Todo, at(), true)[0].idea,
            None
        );
    }

    #[test]
    fn a_running_card_says_how_long_and_turns_slow_at_slow_at() {
        let after = |secs| Timestamp::from_unix_secs(at().unix_secs() + secs).unwrap();
        let mut state = snapshot(vec![], vec![], vec![]);
        state.tracks = vec![track("a", "p", Column::InProgress, vec![])];
        let running = |state: &StateSnapshot| {
            board_cards(state, "p", Column::InProgress, at(), true)[0].running
        };
        assert_eq!(running(&state), None);
        state.tracks[0].running_since = Some(at());
        state.tracks[0].slow_at = Some(after(1_800));
        let run = running(&state).unwrap();
        assert_eq!(run.line(after(59)), ("実行 1分未満".into(), false));
        assert_eq!(run.line(after(1_799)), ("実行 29分".into(), false));
        assert_eq!(run.line(after(1_800)), ("遅い・実行 30分".into(), true));
        assert_eq!(run.line(after(3_900)), ("遅い・実行 1時間5分".into(), true));
        // 警告しない企画は `slow_at` がないので、長く続いても「遅い」にしない。
        state.tracks[0].slow_at = None;
        let run = running(&state).unwrap();
        assert_eq!(run.line(after(3_900)), ("実行 1時間5分".into(), false));
    }

    #[test]
    fn idea_slides_skip_held_tracks_and_tracks_without_issues() {
        let mut state = snapshot(vec![], vec![], vec![]);
        let issue = |n: u32| deck_api::CardIssue {
            number: IssueNumber(n),
            work: None,
            url: format!("https://github.com/o/r/issues/{n}"),
        };
        let mut plain = track("a", "p", Column::Idea, vec![]);
        plain.display.issue = Some(issue(1));
        plain.display.idea = Some(deck_api::CardIdea {
            recommend: Some(IdeaRecommendation::Adopt),
            held_until: None,
            confidence: None,
            vetted: false,
        });
        let mut held = track("b", "p", Column::Idea, vec![]);
        held.display.issue = Some(issue(2));
        held.display.idea = Some(deck_api::CardIdea {
            recommend: None,
            held_until: Some(Timestamp::parse_rfc3339("2027-01-15T00:00:00Z").unwrap()),
            confidence: None,
            vetted: false,
        });
        let memo = track("c", "p", Column::Idea, vec![]);
        let mut todo = track("d", "p", Column::Todo, vec![]);
        todo.display.issue = Some(issue(4));
        state.tracks = vec![plain, held, memo, todo];
        let slides = idea_slides(&state, "p");
        assert_eq!(slides.len(), 1);
        assert_eq!(slides[0].id, "a");
        assert_eq!(slides[0].number, 1);
        assert!(slides[0].external);
        assert_eq!(
            slides[0].review,
            Some(("精査：採用を勧める", "chip chip-info"))
        );
        // 作業が取れていなければ、精査の本文はない。
        assert_eq!(slides[0].review_text, None);
        // 作業が取れていれば、その精査の本文を出し、画面の中の作業の画面を開く。
        let mut summary = work("p", 1, "案", Column::Idea);
        summary.triage = Some(deck_api::IdeaTriage {
            review: Some(deck_api::IdeaReview {
                recommend: IdeaRecommendation::Adopt,
                text_markdown: "良い点：速い".into(),
                by: Some("muse".into()),
                at: at(),
                url: "https://github.com/o/r/issues/1#c".into(),
                confidence: None,
            }),
            hold: None,
        });
        state.tracks[0].display.issue.as_mut().unwrap().work = Some(summary.work.clone());
        state.works = vec![summary];
        let slides = idea_slides(&state, "p");
        assert!(!slides[0].external);
        assert_eq!(slides[0].review_text.as_deref(), Some("良い点：速い"));
        assert_eq!(slides[0].review_by.as_deref(), Some("muse"));
        assert!(idea_slides(&state, "q").is_empty());
    }

    #[test]
    fn small_moves_are_taps_and_the_larger_axis_decides_the_swipe() {
        assert_eq!(swipe_direction(10.0, -20.0, 60.0), None);
        assert_eq!(swipe_direction(80.0, 10.0, 60.0), Some(Swipe::Right));
        assert_eq!(swipe_direction(-80.0, 30.0, 60.0), Some(Swipe::Left));
        assert_eq!(swipe_direction(20.0, -90.0, 60.0), Some(Swipe::Up));
        assert_eq!(swipe_direction(-20.0, 90.0, 60.0), Some(Swipe::Down));
    }

    #[test]
    fn hold_dates_read_only_real_days() {
        assert_eq!(parse_day("2027-01-15"), Some((2027, 1, 15)));
        assert_eq!(parse_day("2028-02-29"), Some((2028, 2, 29)));
        assert_eq!(parse_day(" 2027-12-31 "), Some((2027, 12, 31)));
        for bad in [
            "",
            "2027-13-01",
            "2027-02-29",
            "1900-02-29",
            "2027-04-31",
            "2027-01-00",
            "2027/01/15",
            "x-1-1",
            "10000-01-01",
            "1969-12-31",
        ] {
            assert_eq!(parse_day(bad), None, "{bad}");
        }
        assert_eq!(day_value(2027, 1, 5), "2027-01-05");
    }

    #[test]
    fn only_running_or_unmerged_tracks_count_as_overlaps() {
        let mut state = snapshot(vec![], vec![], vec![]);
        let overlap = |id: &str| deck_api::CardLaneOverlap {
            track: TrackId(id.into()),
            title: format!("Track {id}"),
            lanes: vec!["api".into()],
        };
        let mut card = track("t", "p", Column::Todo, vec![]);
        card.display.lane_overlaps = ["todo", "wip", "preview", "done", "gone"]
            .into_iter()
            .map(overlap)
            .collect();
        state.tracks = vec![
            card,
            track("todo", "p", Column::Todo, vec![]),
            track("wip", "p", Column::InProgress, vec![]),
            track("preview", "p", Column::Preview, vec![]),
            track("done", "p", Column::Done, vec![]),
        ];
        let lanes = board_cards(&state, "p", Column::Todo, at(), true)[0]
            .lanes
            .clone()
            .unwrap();
        let titles = lanes
            .overlaps
            .iter()
            .map(|o| o.title.as_str())
            .collect::<Vec<_>>();
        assert_eq!(titles, ["Track wip", "Track preview"]);
        // Todo どうしの重なりだけなら、区画の欄は出さない。
        state.tracks[0].display.lane_overlaps = vec![overlap("todo")];
        assert_eq!(
            board_cards(&state, "p", Column::Todo, at(), true)[0].lanes,
            None
        );
    }

    #[test]
    fn board_card_tells_planned_lanes_from_fixed_ones() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.tracks = vec![track("t", "p", Column::Idea, vec![])];
        // 見込みも重なりもないカードは今のまま。
        assert_eq!(
            board_cards(&state, "p", Column::Idea, at(), true)[0].lanes,
            None
        );
        // 見込みだけで重なりがなければ、並列に走れる見込み。
        state.tracks[0].display.planned_lanes = vec!["web.board".into()];
        let lanes = board_cards(&state, "p", Column::Idea, at(), true)[0]
            .lanes
            .clone()
            .unwrap();
        assert_eq!(lanes.planned, ["web.board"]);
        assert!(lanes.fixed.is_empty() && lanes.overlaps.is_empty());
        assert!(lanes.parallel);
        // 重なりがあれば、並列とは言わない。確定にある名前は見込みに出さない。
        state.tracks[0].track.lanes = vec!["web.board".into()];
        state.tracks[0].display.planned_lanes = vec!["web.board".into(), "api".into()];
        state.tracks[0].display.lane_overlaps = vec![deck_api::CardLaneOverlap {
            track: TrackId("u".into()),
            title: "別の作業".into(),
            lanes: vec!["api".into()],
        }];
        state
            .tracks
            .push(track("u", "p", Column::InProgress, vec![]));
        let lanes = board_cards(&state, "p", Column::Idea, at(), true)[0]
            .lanes
            .clone()
            .unwrap();
        assert_eq!(lanes.fixed, ["web.board"]);
        assert_eq!(lanes.planned, ["api"]);
        assert_eq!(
            lanes.overlaps,
            [LaneOverlap {
                title: "別の作業".into(),
                lanes: vec!["api".into()],
            }]
        );
        assert!(!lanes.parallel);
        state.tracks.pop();
        // 作業中のカードは重なりがなくても「並列に走れる見込み」は出さない。
        state.tracks[0].display.lane_overlaps = vec![];
        state.tracks[0].track.column = Column::InProgress;
        let lanes = board_cards(&state, "p", Column::InProgress, at(), true)[0]
            .lanes
            .clone()
            .unwrap();
        assert!(!lanes.parallel);
    }

    /// 外部で動いている（Deck が起動していない）セッション。役割のほかは判定に使わない。
    fn session(id: &str, role: Option<SessionRole>) -> AgentSession {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "provider": "claude_code",
            "role": role,
            "ownership": { "kind": "external", "data": { "source": "agents_cli" } },
            "state": "idle",
            "freshness": "unobserved",
            "host": "h",
        }))
        .unwrap()
    }

    #[test]
    fn board_card_tells_work_and_chat_sessions_apart() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.tracks = vec![track(
            "t",
            "p",
            Column::Todo,
            vec![TrackItem::Issue(item(1))],
        )];
        let sessions = |state: &StateSnapshot| {
            board_cards(state, "p", Column::Todo, at(), true)[0]
                .sessions
                .clone()
        };
        state.sessions = vec![
            session("chat", Some(SessionRole::Chat)),
            session("imported", None),
        ];
        assert_eq!(sessions(&state), CardSessions::default());

        // Track に直接つないだ会話。
        state.bindings = vec![WorkBinding {
            target: BindingTarget::Track(TrackId("t".into())),
            session: SessionId("chat".into()),
        }];
        assert_eq!(
            sessions(&state),
            CardSessions {
                work: None,
                chat: Some(route::session_href(&SessionId("chat".into()))),
                app: None,
                limited: false,
                ending: false,
                paused: None,
                paused_hold: None,
                terminal: None,
                restart: None,
                steps: None,
            }
        );

        // つないだ Issue の作業に紐づくセッションも数える。
        state.bindings = vec![WorkBinding {
            target: BindingTarget::Work(work_ref("p", 1)),
            session: SessionId("imported".into()),
        }];
        assert_eq!(
            sessions(&state),
            CardSessions {
                work: Some(route::session_href(&SessionId("imported".into()))),
                chat: None,
                app: None,
                limited: false,
                ending: false,
                paused: None,
                paused_hold: None,
                terminal: None,
                restart: None,
                steps: None,
            }
        );

        // 同じ種類が複数あれば、最後の観測が新しいものを開く。
        let mut newer = session("newer", None);
        newer.observed = Some(SessionObservation {
            at: at(),
            source: ObservationSource::AgentsCli,
        });
        state.sessions.push(newer);
        state.bindings.push(WorkBinding {
            target: BindingTarget::Track(TrackId("t".into())),
            session: SessionId("newer".into()),
        });
        assert_eq!(
            sessions(&state).work,
            Some(route::session_href(&SessionId("newer".into())))
        );
    }

    /// アプリの入口（#102）は、開いた画面にアプリの欄が出るときだけ出す。
    #[test]
    fn a_card_links_to_the_app_only_when_its_session_can_show_it() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.tracks = vec![
            track(
                "t",
                "p",
                Column::InProgress,
                vec![TrackItem::Issue(item(1))],
            ),
            track("other", "p", Column::InProgress, vec![]),
        ];
        let sessions = |state: &StateSnapshot| {
            board_cards(state, "p", Column::InProgress, at(), true)
                .iter()
                .find(|card| card.id == "t")
                .unwrap()
                .sessions
                .clone()
        };
        let app = |state: &StateSnapshot| sessions(state).app;
        // ターミナル（#170）は作業のフォルダで開くので、どの Track のものでも出す。
        let terminal = |state: &StateSnapshot| sessions(state).terminal;
        let terminal_href = Some(route::session_terminal_href(&SessionId("w".into())));
        let mut work = session("w", Some(SessionRole::Work));
        work.ownership =
            serde_json::from_value(serde_json::json!({ "kind": "owned", "data": { "pid": 1 } }))
                .unwrap();
        state.sessions = vec![work];
        let bind = |target| WorkBinding {
            target,
            session: SessionId("w".into()),
        };
        state.bindings = vec![bind(BindingTarget::Work(work_ref("p", 1)))];
        let href = Some(route::session_app_href(&SessionId("w".into())));
        assert_eq!(app(&state), href);
        assert_eq!(terminal(&state), terminal_href);

        // 別の Track に直接つないだセッションは、開くとその Track のアプリになる。
        state
            .bindings
            .push(bind(BindingTarget::Track(TrackId("other".into()))));
        assert_eq!(app(&state), None);
        assert_eq!(terminal(&state), terminal_href);
        state.bindings.pop();

        // 観測しているだけのセッションと、役割の分からないセッションの画面には、アプリの欄がない。
        state.sessions[0].role = None;
        assert_eq!((app(&state), terminal(&state)), (None, None));
        state.sessions = vec![session("w", Some(SessionRole::Work))];
        assert_eq!((app(&state), terminal(&state)), (None, None));
    }

    /// 手順の進み（#1226）は、カードが開く作業のセッションの分だけを、進みを見せる列に出す。
    #[test]
    fn a_card_shows_the_steps_of_its_work_session() {
        use deck_api::StepState::{self, Completed, InProgress};
        use deck_api::{SessionSteps, Step};
        let mut state = snapshot(vec![], vec![], vec![]);
        state.sessions = vec![
            session("w", Some(SessionRole::Work)),
            session("c", Some(SessionRole::Chat)),
        ];
        state.bindings = ["w", "c"]
            .into_iter()
            .map(|id| WorkBinding {
                target: BindingTarget::Track(TrackId("t".into())),
                session: SessionId(id.into()),
            })
            .collect();
        let steps = |id: &str, states: &[StepState]| SessionSteps {
            session: SessionId(id.into()),
            done: states.iter().filter(|s| **s == Completed).count() as u32,
            total: states.len() as u32,
            steps: states
                .iter()
                .map(|state| Step {
                    text: format!("{id} の手順"),
                    state: *state,
                })
                .collect(),
        };
        let mut line = |column: Column, steps: Vec<SessionSteps>| {
            state.tracks = vec![track("t", "p", column, vec![])];
            state.steps = steps;
            board_cards(&state, "p", column, at(), true)[0]
                .sessions
                .steps
                .clone()
        };
        assert_eq!(line(Column::InProgress, vec![]), None);
        let chat = steps("c", &[InProgress]);
        assert_eq!(line(Column::InProgress, vec![chat.clone()]), None);
        let running = vec![chat, steps("w", &[Completed, InProgress])];
        let shown = Some("1/2 w の手順".to_owned());
        assert_eq!(line(Column::InProgress, running.clone()), shown);
        assert_eq!(line(Column::Preview, running.clone()), shown);
        assert_eq!(line(Column::Done, running.clone()), None);
        assert_eq!(line(Column::Idea, running), None);
        let finished = vec![steps("w", &[Completed])];
        assert_eq!(
            line(Column::InProgress, finished.clone()),
            Some("1/1 すべて済み".into())
        );
        assert_eq!(line(Column::Preview, finished), None);
    }

    /// 更新のために止めた作業（#1237）は、「中断」のかわりにそう出す。人を待っているときと、続きが動いたあとは出さない。
    #[test]
    fn a_card_says_its_work_is_paused_for_an_update() {
        let mut state = snapshot(vec![], vec![], vec![]);
        let mut card = track("t", "p", Column::InProgress, vec![]);
        card.activity = Some(SessionState::Interrupted);
        card.open_attention = 0;
        state.tracks = vec![card];
        let mut work = session("w", Some(SessionRole::Work));
        work.state = SessionState::Interrupted;
        work.paused_for_update = Some(at());
        state.sessions = vec![work];
        state.bindings = vec![WorkBinding {
            target: BindingTarget::Track(TrackId("t".into())),
            session: SessionId("w".into()),
        }];
        let shown_at = |state: &StateSnapshot, now: Timestamp, live: bool| {
            let card = board_cards(state, "p", Column::InProgress, now, live).remove(0);
            let paused = card.pulse.unwrap().paused_at.is_some();
            assert_eq!(paused, card.agent == chat::PAUSED_LABEL);
            assert!(!paused || card.tone == "ses-idle");
            (paused, card.sessions.work.unwrap())
        };
        let shown = |state: &StateSnapshot| shown_at(state, at(), true);
        let href = |id: &str| route::session_href(&SessionId(id.into()));
        assert_eq!(shown(&state), (true, href("w")));
        // 止めたのでなく、終わる途中の Codex なら、そう言う。中断した Claude もいれば、そちらを言う（#2173）。
        let mut ending = state.clone();
        ending.sessions[0].paused_for_update = None;
        ending.sessions[0].provider = Provider::Codex;
        let is_ending = |state: &StateSnapshot| {
            let card = board_cards(state, "p", Column::InProgress, at(), true).remove(0);
            card.pulse.unwrap().ending
        };
        assert!(is_ending(&ending));
        let mut claude = ending.sessions[0].clone();
        claude.id = SessionId("c".into());
        claude.provider = Provider::ClaudeCode;
        ending.sessions.push(claude);
        ending.bindings.push(WorkBinding {
            target: BindingTarget::Track(TrackId("t".into())),
            session: SessionId("c".into()),
        });
        assert!(!is_ending(&ending));
        // 続きをまだ頼めないわけは、カードの説明にも出す。
        let mut held = state.clone();
        held.sessions[0].paused_hold = Some(PausedHold::BotStopped);
        let card = board_cards(&held, "p", Column::InProgress, at(), true).remove(0);
        assert_eq!(
            card.pulse.unwrap().paused_hold,
            Some(PausedHold::BotStopped)
        );
        // つながっていなければ、応答が古くなったところで未確認に戻す。
        let later = Timestamp::from_unix_secs(at().unix_secs() + 3600).unwrap();
        assert!(shown_at(&state, later, true).0);
        assert!(!shown_at(&state, later, false).0);
        state.tracks[0].open_attention = 1;
        state.tracks[0].display.stale_agent.tone = CardTone::Waiting;
        assert!(!shown(&state).0);
        // 計測の結果の問いだけなら、サービスは待ちの色にしない。
        state.tracks[0].display.stale_agent.tone = CardTone::Unknown;
        assert!(shown(&state).0);
        state.tracks[0].open_attention = 0;

        // 更新のあとは観測の時刻がない。前に終わった作業が同じ Track にあっても、止めた作業のほうを出す。
        state.sessions[0].state = SessionState::Unknown;
        state.sessions[0].observed = None;
        let mut old = session("old", Some(SessionRole::Work));
        old.state = SessionState::Done;
        old.observed = Some(deck_api::SessionObservation {
            at: at(),
            source: deck_api::ObservationSource::StreamJson,
        });
        state.sessions.push(old);
        let mut bound = state.bindings[0].clone();
        bound.session = SessionId("old".into());
        state.bindings.push(bound);
        state.tracks[0].activity = Some(SessionState::Done);
        assert_eq!(shown(&state), (true, href("w")));

        // 相談の会話は見ない。止めた作業がいくつもあれば、いちばん後に始めたものを出す。
        let mut other = state.clone();
        other.sessions[0].role = Some(SessionRole::Chat);
        assert_eq!(shown(&other), (false, href("old")));
        for (first, second, picked) in [(1, 2, "old"), (2, 1, "w")] {
            let mut two = state.clone();
            two.sessions[0].started_at = Some(Timestamp::from_unix_secs(first).unwrap());
            two.sessions[1].started_at = Some(Timestamp::from_unix_secs(second).unwrap());
            two.sessions[1].paused_for_update = Some(at());
            assert_eq!(shown(&two), (true, href(picked)));
        }

        // ほかの作業が動いているか、だれも続けていない失敗があれば、そちらを出す。
        state.tracks[0].activity = Some(SessionState::Working);
        assert_eq!(shown(&state), (false, href("old")));
        state.tracks[0].activity = Some(SessionState::Failed);
        state.sessions[1].state = SessionState::Failed;
        state.sessions[1].ownership =
            serde_json::from_value(serde_json::json!({ "kind": "owned", "data": { "pid": 1 } }))
                .unwrap();
        assert_eq!(shown(&state), (false, href("old")));
        // 失敗した相談の会話は、作業の失敗に数えない。
        state.sessions[1].role = Some(SessionRole::Chat);
        assert_eq!(shown(&state), (true, href("w")));
        state.sessions[1].role = Some(SessionRole::Work);
        // 失敗のあとに始めた作業なら、引き継いでいる。
        state.sessions[0].started_at =
            Some(Timestamp::from_unix_secs(at().unix_secs() + 60).unwrap());
        assert_eq!(shown(&state), (true, href("w")));
    }

    /// 枠が戻るのを待つ作業（#1764）は、更新の一時停止と重なっても、会話の画面と同じく枠のほうだけを言う。出す・出さない
    /// の決まりは一時停止と同じ。
    #[test]
    fn a_card_says_only_the_usage_limit_when_an_update_overlaps() {
        let mut state = snapshot(vec![], vec![], vec![]);
        let later = |secs: i64| Timestamp::from_unix_secs(at().unix_secs() + secs).unwrap();
        let mut card = track("t", "p", Column::InProgress, vec![]);
        card.activity = Some(SessionState::Unknown);
        card.moved_at = Some(at());
        state.tracks = vec![card];
        let mut work = session("w", Some(SessionRole::Work));
        work.state = SessionState::Unknown;
        work.paused_for_update = Some(at());
        work.paused_hold = Some(PausedHold::BotStopped);
        state.sessions = vec![work];
        let bind = |id: &str| WorkBinding {
            target: BindingTarget::Track(TrackId("t".into())),
            session: SessionId(id.into()),
        };
        state.bindings = vec![bind("w")];
        let wait = |id: &str| deck_api::LimitWaiting {
            session: SessionId(id.into()),
            hold: None,
        };
        state.limit_waits = vec![wait("w")];
        let shown = |state: &StateSnapshot, now: Timestamp, live: bool| {
            let card = board_cards(state, "p", Column::InProgress, now, live).remove(0);
            let line = card.pulse.unwrap().line(card.column, card.waiting, now);
            (card.agent, card.tone, line, card.sessions.work.unwrap())
        };
        let href = |id: &str| route::session_href(&SessionId(id.into()));

        // 長く動かなくても止まったようには見せず、一時停止とも言わない。
        let day = later(86_400);
        let (agent, tone, line, _) = shown(&state, day, true);
        assert_eq!((agent.as_str(), tone), (chat::LIMIT_LABEL, "ses-idle"));
        assert_eq!((line.kind, line.warn), (PulseKind::Waiting, false));
        assert_eq!(line.text, "最後の動き 1日前");
        // 枠だけを待っているときも同じ。
        let mut only = state.clone();
        only.sessions[0].paused_for_update = None;
        only.sessions[0].state = SessionState::Idle;
        only.tracks[0].activity = Some(SessionState::Idle);
        only.tracks[0].freshness = Freshness::Fresh;
        let (agent, tone, line, _) = shown(&only, day, true);
        assert_eq!((agent.as_str(), tone), (chat::LIMIT_LABEL, "ses-idle"));
        assert_eq!((line.kind, line.warn), (PulseKind::Waiting, false));
        // 待つ会話の一覧にいなければ、一時停止のほうを言う。
        let mut paused = state.clone();
        paused.limit_waits = vec![wait("other")];
        assert_eq!(shown(&paused, at(), true).0, chat::PAUSED_LABEL);

        // 枠待ちと一時停止が別の作業なら、後に始めたほうを言い、その会話を開く。
        let mut two = state.clone();
        let mut newer = session("newer", Some(SessionRole::Work));
        newer.state = SessionState::Unknown;
        newer.paused_for_update = Some(at());
        newer.started_at = Some(later(60));
        two.sessions[0].paused_for_update = None;
        two.sessions[0].started_at = Some(at());
        two.sessions.push(newer);
        two.bindings.push(bind("newer"));
        let (agent, _, _, open) = shown(&two, later(60), true);
        assert_eq!((agent.as_str(), open), (chat::PAUSED_LABEL, href("newer")));
        two.sessions[0].started_at = Some(later(120));
        let (agent, _, _, open) = shown(&two, later(120), true);
        assert_eq!((agent.as_str(), open), (chat::LIMIT_LABEL, href("w")));

        // つながっていなければ、応答が古くなったところで、どちらも言わない。
        let label = |state: &StateSnapshot, now, live| shown(state, now, live).0;
        assert_eq!(label(&state, later(60), false), chat::LIMIT_LABEL);
        for state in [&state, &only] {
            let (agent, _, line, _) = shown(state, later(3600), false);
            assert_eq!(agent, state.tracks[0].display.stale_agent.label);
            assert_ne!(line.kind, PulseKind::Waiting);
        }
        // 人を待っていれば、そちらを出す。
        let mut asked = state.clone();
        asked.tracks[0].open_attention = 1;
        asked.tracks[0].display.stale_agent.tone = CardTone::Waiting;
        assert_ne!(label(&asked, at(), true), chat::LIMIT_LABEL);
        assert_ne!(label(&asked, at(), true), chat::PAUSED_LABEL);
        // 続きが動き出したら、そちらを出す。
        let mut moving = state.clone();
        moving.sessions[0].state = SessionState::Working;
        moving.tracks[0].activity = Some(SessionState::Working);
        assert_ne!(label(&moving, at(), true), chat::LIMIT_LABEL);

        // 前に終わった作業が同じ Track にあっても、Deck が続きを頼む会話を開く。相談の会話の枠待ちは見ない。
        let mut old = session("old", Some(SessionRole::Work));
        old.state = SessionState::Done;
        old.observed = Some(SessionObservation {
            at: at(),
            source: ObservationSource::StreamJson,
        });
        only.sessions.push(old);
        only.bindings.push(bind("old"));
        let (agent, _, _, open) = shown(&only, at(), true);
        assert_eq!((agent.as_str(), open), (chat::LIMIT_LABEL, href("w")));
        only.sessions[0].role = Some(SessionRole::Chat);
        let (agent, _, _, open) = shown(&only, at(), true);
        assert_ne!(agent, chat::LIMIT_LABEL);
        assert_eq!(open, href("old"));
    }

    /// 再起動のあとの扱い（#491）は、カードが開く作業のセッションの分を、1日以内で、そのあと
    /// そのセッションが発言していないときだけ出す。
    #[test]
    fn a_card_shows_how_deck_handled_its_work_after_a_restart() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.tracks = vec![track("t", "p", Column::InProgress, vec![])];
        let before = |secs: i64| Timestamp::from_unix_secs(at().unix_secs() - secs).unwrap();
        let handled = |secs_before: i64, action: RestartAction| RestartHandling {
            at: before(secs_before),
            action,
            reason: "理由".into(),
        };
        let mut work = session("w", Some(SessionRole::Work));
        work.restart_handling = Some(handled(120, RestartAction::AwaitingPr));
        let mut chat = session("c", Some(SessionRole::Chat));
        chat.restart_handling = Some(handled(60, RestartAction::Resumed));
        state.sessions = vec![work, chat];
        state.bindings = ["w", "c"]
            .into_iter()
            .map(|id| WorkBinding {
                target: BindingTarget::Track(TrackId("t".into())),
                session: SessionId(id.into()),
            })
            .collect();
        let restart = |state: &StateSnapshot| {
            board_cards(state, "p", Column::InProgress, at(), true)[0]
                .sessions
                .restart
                .clone()
        };
        // 相談のセッションの扱いではなく、作業のセッションの扱いを出す。
        let shown = restart(&state).unwrap();
        assert_eq!(shown.action, RestartAction::AwaitingPr);
        assert!(
            crate::agent_list::restart_label(&shown, at(), 0)
                .starts_with("再起動のあと：PR の結果を待っている（")
        );

        // 相談のセッションが話しても消えない。作業のセッションが扱いのあとに話したら消える。
        let said = |id: &str, secs_before: i64| SessionSaid {
            session: SessionId(id.into()),
            seq: 1,
            at: before(secs_before),
        };
        state.said = vec![said("c", 10)];
        assert!(restart(&state).is_some());
        state.said.push(said("w", 10));
        assert_eq!(restart(&state), None);
        state.said.clear();

        // 作業のセッションが2つあれば、カードが開く（観測の新しい）ほうの扱いを出す。
        let mut newer = session("n", Some(SessionRole::Work));
        newer.observed = Some(SessionObservation {
            at: at(),
            source: ObservationSource::AgentsCli,
        });
        newer.restart_handling = Some(handled(7_200, RestartAction::Left));
        state.sessions.push(newer);
        state.bindings.push(WorkBinding {
            target: BindingTarget::Track(TrackId("t".into())),
            session: SessionId("n".into()),
        });
        assert_eq!(restart(&state).unwrap().action, RestartAction::Left);

        // 1日より前の扱いは出さない。
        state.sessions[2].restart_handling = Some(handled(86_401, RestartAction::Left));
        assert_eq!(restart(&state), None);
    }

    #[test]
    fn cards_move_only_to_the_next_column() {
        assert_eq!(adjacent_columns(Column::Idea), (None, Some(Column::Todo)));
        assert_eq!(
            adjacent_columns(Column::Preview),
            (Some(Column::InProgress), Some(Column::Done))
        );
        assert_eq!(
            adjacent_columns(Column::Done),
            (Some(Column::Preview), None)
        );
    }

    #[test]
    fn reading_groups_skip_projects_without_works() {
        let state = snapshot(
            vec![
                project("p", "企画", true, None),
                project("q", "空", true, None),
            ],
            vec![work("p", 3, "読む", Column::Preview)],
            vec![],
        );
        let groups = reading_groups(&state);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "企画");
        assert_eq!(groups[0].lines[0].href, "#/reading/p/o/r/3");
    }

    #[test]
    fn a_failure_says_what_is_shown_and_keeps_the_reason_apart() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.sources = vec![SourceStatus {
            source: SourceKind::GitHub,
            state: FetchState::Failed,
            last_success_at: Some(at()),
            message: Some("gh が見つからない".into()),
            held_writes: None,
        }];
        let failures = source_failures(&state, at(), 0);
        assert_eq!(failures.len(), 1);
        assert_eq!(
            failures[0].text,
            "GitHub の取得に失敗しています。0:16 に取得した内容を表示しています。企画・判断待ち・Idea の画面はこのまま使えます。"
        );
        assert_eq!(failures[0].detail.as_deref(), Some("gh が見つからない"));
    }

    fn source(source: SourceKind, state: FetchState, last: Option<Timestamp>) -> SourceStatus {
        SourceStatus {
            source,
            state,
            last_success_at: last,
            message: None,
            held_writes: None,
        }
    }

    #[test]
    fn a_failed_source_shows_in_the_list_and_takes_the_ok_mark_off_the_connection() {
        let mut state = snapshot(vec![], vec![], vec![]);
        // #315 の状態。GitHub は取れていて、Claude Code だけが失敗している。
        state.sources = vec![
            source(SourceKind::GitHub, FetchState::Ok, Some(at())),
            source(SourceKind::ClaudeCode, FetchState::Failed, Some(at())),
            source(SourceKind::GitHubProjects, FetchState::Failed, None),
        ];
        let rows = source_rows(&state, true, at(), 0);
        let shown: Vec<_> = rows
            .iter()
            .map(|row| (row.name, row.health, row.text.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("GitHub", SourceHealth::Ok, "0:16 取得"),
                (
                    "Claude Code",
                    SourceHealth::Failed,
                    "失敗（0:16 の内容を表示）"
                ),
                (
                    "GitHub Projects",
                    SourceHealth::Failed,
                    "失敗（まだ取得できていない）"
                ),
            ]
        );
        assert_eq!(sources_health(&rows), SourceHealth::Failed);
    }

    #[test]
    fn the_connection_is_ok_only_when_every_source_is_ok() {
        use FetchState::{Failed, Fetching, NotFetched, Ok};
        let states = [Ok, NotFetched, Fetching, Failed];
        let mut state = snapshot(vec![], vec![], vec![]);
        for github in states {
            for claude in states {
                for board in states {
                    let all = [github, claude, board];
                    state.sources = vec![
                        source(SourceKind::GitHub, github, Some(at())),
                        source(SourceKind::ClaudeCode, claude, Some(at())),
                        source(SourceKind::GitHubProjects, board, Some(at())),
                    ];
                    let expected = if all.contains(&Failed) {
                        SourceHealth::Failed
                    } else if all == [Ok, Ok, Ok] {
                        SourceHealth::Ok
                    } else {
                        SourceHealth::Unknown
                    };
                    let rows = source_rows(&state, true, at(), 0);
                    assert_eq!(sources_health(&rows), expected, "{all:?}");
                }
            }
        }
    }

    #[test]
    fn sources_are_not_called_ok_before_they_are_known() {
        let mut state = snapshot(vec![], vec![], vec![]);
        assert_eq!(
            sources_health(&source_rows(&state, true, at(), 0)),
            SourceHealth::Unknown
        );
        state.sources = vec![
            source(SourceKind::GitHub, FetchState::NotFetched, None),
            source(SourceKind::ClaudeCode, FetchState::Fetching, Some(at())),
        ];
        let rows = source_rows(&state, true, at(), 0);
        assert_eq!(rows[0].text, "未取得");
        assert_eq!(rows[1].text, "取得中");
        // サービスにつながっていない間は、正常だったものは分からないにし、失敗は失敗のまま出す。
        state.sources = vec![
            source(SourceKind::GitHub, FetchState::Ok, Some(at())),
            source(SourceKind::ClaudeCode, FetchState::Failed, Some(at())),
        ];
        let rows = source_rows(&state, false, at(), 0);
        assert_eq!(rows[0].health, SourceHealth::Unknown);
        assert_eq!(rows[0].text, "0:16 取得");
        assert_eq!(rows[1].health, SourceHealth::Failed);
    }

    #[test]
    fn stopped_board_writes_leave_the_connection_ok() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.sources = vec![SourceStatus {
            held_writes: Some(3),
            ..source(SourceKind::GitHubProjects, FetchState::Ok, Some(at()))
        }];
        assert_eq!(
            sources_health(&source_rows(&state, true, at(), 0)),
            SourceHealth::Ok
        );
    }

    #[test]
    fn a_failed_detail_links_to_the_issue_on_github() {
        let work = WorkRef {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(44),
        };
        assert_eq!(issue_url(&work), "https://github.com/o/r/issues/44");
    }

    #[test]
    fn a_source_failure_keeps_its_key_while_the_count_and_time_change() {
        let mut state = snapshot(vec![], vec![], vec![]);
        let failed = |message: &str, last: Option<Timestamp>| SourceStatus {
            source: SourceKind::GitHubProjects,
            state: FetchState::Failed,
            last_success_at: last,
            message: Some(message.into()),
            held_writes: None,
        };
        state.sources = vec![failed("書き込めない（1回失敗）", None)];
        let first = source_failures(&state, at(), 0).remove(0);
        assert!(!first.text.contains("書き込めない"));
        assert!(first.text.contains("まだ一度も取得できていません"));
        assert_eq!(first.detail.as_deref(), Some("書き込めない（1回失敗）"));
        state.sources = vec![failed("書き込めない（2回失敗）", Some(at()))];
        assert_eq!(source_failures(&state, at(), 0)[0].key, first.key);
    }

    #[test]
    fn stopped_writes_are_not_a_failure() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.sources = vec![SourceStatus {
            source: SourceKind::GitHubProjects,
            state: FetchState::Ok,
            last_success_at: Some(at()),
            message: None,
            held_writes: Some(0),
        }];
        assert!(source_failures(&state, at(), 0).is_empty());
    }

    #[test]
    fn held_writes_are_noted_only_under_their_source() {
        let mut state = snapshot(vec![], vec![], vec![]);
        state.sources = vec![
            source(SourceKind::GitHub, FetchState::Ok, Some(at())),
            source(SourceKind::GitHubProjects, FetchState::Ok, Some(at())),
        ];
        let notes = |state: &StateSnapshot| -> Vec<Option<String>> {
            let rows = source_rows(state, true, at(), 0);
            rows.into_iter().map(|row| row.note).collect()
        };
        assert_eq!(notes(&state), [None, None]);
        state.sources[1].held_writes = Some(0);
        assert_eq!(
            notes(&state),
            [None, Some("書き込みは止めてあります。".to_owned())]
        );
        state.sources[1].held_writes = Some(3);
        let text = "書き込みは止めてあります。送っていない変更が 3 件あります。";
        assert_eq!(notes(&state), [None, Some(text.to_owned())]);
    }

    #[test]
    fn clock_uses_the_local_day() {
        let at = |s| Timestamp::parse_rfc3339(s).unwrap();
        let jst = 9 * 3600;
        assert_eq!(
            clock(at("2026-12-01T00:38:00Z"), at("2026-12-01T01:00:00Z"), jst),
            "9:38"
        );
        assert_eq!(
            clock(at("2026-11-30T14:00:00Z"), at("2026-12-01T01:00:00Z"), jst),
            "昨日 23:00"
        );
        assert_eq!(
            ago(at("2026-12-01T00:00:00Z"), at("2026-12-01T00:02:30Z")),
            "2分前"
        );
    }

    #[test]
    fn icon_url_is_versioned_and_encoded() {
        let mut with_icon = hued(project("a b", "企画", true, None), 1);
        with_icon.icon_version = Some("abc123".into());
        let state = snapshot(
            vec![with_icon, hued(project("c", "無し", true, None), 2)],
            vec![],
            vec![],
        );
        let board = board(&state);
        assert_eq!(
            board.active[0].icon_url.as_deref(),
            Some("/v2/projects/a%20b/icon?v=abc123")
        );
        assert_eq!(board.active[1].icon_url, None);
    }

    #[test]
    fn counts_tracks_per_column_and_progress() {
        let mut state = snapshot(vec![project("p", "企画", true, None)], vec![], vec![]);
        state.tracks = vec![
            track("1", "p", Column::Todo, vec![]),
            track("2", "p", Column::InProgress, vec![]),
            track("3", "p", Column::Preview, vec![]),
            track("4", "p", Column::Done, vec![]),
            track("5", "other", Column::Done, vec![]),
        ];
        let counts = board(&state).active[0].columns;
        assert_eq!(
            (counts.todo, counts.wip, counts.review, counts.done),
            (1, 1, 1, 1)
        );
        assert_eq!(counts.open(), 3);
        assert_eq!(counts.progress(), 25);
        assert_eq!(ColumnCounts::default().progress(), 0);
        let card = project_card(&state, &ProjectId("p".into())).unwrap();
        assert_eq!(card.columns, counts);
        assert_eq!(project_card(&state, &ProjectId("none".into())), None);
    }

    #[test]
    fn labels_match_deck_ui() {
        assert_eq!(column_label(Column::InProgress), "WIP");
        assert_eq!(column_label(Column::Preview), "Preview");
        assert_eq!(column_class(Column::InProgress), "col-wip");
        assert_eq!(column_stage_class(Column::Todo), "stage-todo");
        assert_eq!(column_stage_class(Column::Preview), "stage-preview");
        assert_eq!(column_progress(Column::Idea), 10);
        assert_eq!(column_progress(Column::Todo), 30);
        assert_eq!(column_progress(Column::InProgress), 55);
        assert_eq!(column_progress(Column::Preview), 85);
        assert_eq!(column_progress(Column::Done), 100);
        assert_eq!(
            board_columns(false),
            [Column::Todo, Column::InProgress, Column::Preview]
        );
        assert_eq!(board_columns(true).first(), Some(&Column::Idea));
        assert_eq!(board_columns(true).last(), Some(&Column::Done));
        assert_eq!(diff_class("+a"), "diff-add");
        assert_eq!(diff_class("@@ -1"), "diff-hunk");
    }

    #[test]
    fn tag_class_matches_the_deck_ui_rule() {
        assert_eq!(tag_class("needs:decision"), "tag tag-needs");
        assert_eq!(tag_class("priority:1"), "tag tag-priority");
        // "Rust" のバイトの和は 82+117+115+116=430、430 % 4 = 2。
        assert_eq!(tag_class("Rust"), "tag tag-2");
        assert_eq!(tag_class(""), "tag tag-0");
    }

    #[test]
    fn priority_label_shows_the_names_decided_in_775() {
        assert_eq!(priority_label(Priority::P0), "最優先");
        assert_eq!(priority_label(Priority::P1), "急ぎ");
        assert_eq!(priority_label(Priority::P2), "普通");
        assert_eq!(priority_label(Priority::P3), "後でいい");
        assert_eq!(priority_label(Priority::P4), "いつか");
    }

    #[test]
    fn face_tag_prefers_area_and_hides_state_tags() {
        // 区画が先頭になくても、状態管理の札より区画を出す。
        assert_eq!(
            face_tag(&[
                "design:done".to_owned(),
                "area:deck-web".to_owned(),
                "impl:wip".to_owned(),
            ]),
            Some("area:deck-web")
        );
        // 区画がなければ、状態管理の札以外の最初の札を出す。
        assert_eq!(
            face_tag(&["triage:candidate".to_owned(), "Rust".to_owned()]),
            Some("Rust")
        );
        // 状態管理の札だけなら出さない。
        assert_eq!(
            face_tag(&[
                "design:done".to_owned(),
                "design-review:blocked".to_owned(),
                "impl:wip".to_owned(),
                "impl-review:pass".to_owned(),
                "triage:accepted".to_owned(),
                "user-review:done".to_owned(),
                "needs:decision".to_owned(),
                "kanban:wip".to_owned(),
                "priority:1".to_owned(),
            ]),
            None
        );
        assert_eq!(face_tag(&[]), None);
    }

    fn coordinator(name: &str, scope: &[&str]) -> Coordinator {
        Coordinator {
            id: deck_api::CoordinatorId(name.into()),
            name: name.into(),
            scope: scope.iter().map(|p| ProjectId((*p).into())).collect(),
            session: None,
            generation: 0,
            context_tokens: None,
            handing_off: false,
            last_error: None,
            idle_shutdown_after_secs: None,
            housekeeping: deck_api::Housekeeping {
                every_secs: 3600,
                on_tokens: 100_000,
            },
            last_handoff_at: None,
        }
    }

    #[test]
    fn project_attention_returns_newest_asks_up_to_limit() {
        let mut old = attention("p1", "a1");
        old.ask = "古い".into();
        let mut new = attention("p1", "a2");
        new.ask = "新しい".into();
        new.created_at = Timestamp::from_unix_secs(2_000).unwrap();
        let other = attention("p2", "a3");
        let snap = snapshot(vec![], vec![], vec![old, new, other]);
        let p1 = ProjectId("p1".into());
        assert_eq!(
            project_attention(&snap, &p1, 3, &|_| false),
            vec!["新しい", "古い"]
        );
        assert_eq!(project_attention(&snap, &p1, 1, &|_| false), vec!["新しい"]);
        // スヌーズ中のものは除く。
        let hidden = |a: &AttentionItem| a.id.0 == "a2";
        assert_eq!(project_attention(&snap, &p1, 3, &hidden), vec!["古い"]);
        assert!(project_attention(&snap, &ProjectId("p9".into()), 3, &|_| false).is_empty());
    }

    #[test]
    fn project_attention_names_an_explained_question_without_its_live_text() {
        let p1 = ProjectId("p1".into());
        let shown = |item: AttentionItem| {
            let snap = snapshot(vec![], vec![], vec![item]);
            project_attention(&snap, &p1, 3, &|_| false)
        };
        let marked = |explained: Option<bool>| {
            let mut item = attention("p1", "a1");
            item.ask = "今の問い".into();
            item.display = Some(deck_api::AttentionDisplay {
                kind_label: "質問".into(),
                title: item.ask.clone(),
                recommendation: None,
                permission_input: None,
                answer_summary: None,
                can_remember: false,
                one_tap: true,
                can_edit: false,
                impact: None,
                missing: vec![],
                explained,
            });
            item
        };
        let line = shown(marked(Some(true)));
        assert_eq!(line.len(), 1);
        assert!(line[0].starts_with("質問・p1 #"), "{line:?}");
        assert_eq!(shown(marked(Some(false))), ["今の問い"]);
        assert_eq!(shown(marked(None)), ["今の問い"]);
        let mut old = marked(None);
        old.display = None;
        assert_eq!(shown(old), ["今の問い"]);
    }

    #[test]
    fn project_dot_prefers_named_scope_over_global() {
        let list = vec![coordinator("全体", &[]), coordinator("deck-dot", &["p1"])];
        let p1 = ProjectId("p1".into());
        assert_eq!(
            project_dot(&list, &p1).map(|c| c.name.as_str()),
            Some("deck-dot")
        );
        let p2 = ProjectId("p2".into());
        assert_eq!(
            project_dot(&list, &p2).map(|c| c.name.as_str()),
            Some("全体")
        );
        assert!(project_dot(&list[1..], &p2).is_none());
    }
}
