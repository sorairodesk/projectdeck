//! 作業の始まっていない Todo の Track を、企画の dot に知らせる（#376）。
//!
//! Track が Todo に入っても、だれかが話しかけるまで dot は起きない。定期の処理でこの知らせを
//! ためた知らせ（`push_dot_result`）と同じ道で送り、止まっている dot は起こす。
//!
//! - 対象：しまっていない Todo の Track で、自動で始める設定（`auto_start`）も前の Track（`after`）も
//!   なく、終わっていない作業のセッションがなく、クラウドで作業する印もないもの。自動で始める Track と
//!   順番を待つ Track は、Deck が始める（`track_order.rs`）。Idea のまま、ラベルだけ付いた Issue は
//!   対象にしない。
//! - dot が承認なしで始められるものだけを知らせる。Issue をつないでいて（採用した Track の Issue は
//!   承認なしに始められる。`adopted_work`）、企画の作業の開始の承認が「自動」か、「使っていいよ」が ON のとき。承認が要るなら知らせない
//!   （起こすたびに判断待ちを開かない）。
//! - 前の段の PR が merge 済みで、開いた PR がない Track には、その PR の番号を添え、続きがあるかを先に確かめて
//!   もらう（終わった作業をもう一度始めないため）。続きがなければ、始めずに Done へ移してよいと書く。この知らせを
//!   送る Track には、`track_leftover.rs` の知らせを重ねない（#1485）。利用者が手で Done から戻した Track
//!   （`done:manual`）には添えない。
//! - 前の知らせがまだ dot に届かずにたまっていれば、新しい知らせを積まない。
//! - 同じ Track は、知らせてから [`REMIND_SECS`] 秒たつまで知らせ直さない。Todo から出た Track の印は
//!   消すので、また Todo に入れば知らせる。知らせた印は `todo_notices.json` に残し、版の切り替えでは
//!   知らせ直さない。
//! - 1つの dot に送るのは [`EVERY_SECS`] 秒に1通までで、1通に載せる Track は [`MAX_TRACKS`] 件まで。
//!   残りは次の回に送る。
//! - 動いている作業の数では絞らない（#807）。始められないほど混んでいれば、Deck が待ち行列に入れて、空き
//!   しだい始める（`start_queue.rs`）。dot の頼みがもう [`MAX_TRACKS`] 件以上そこで待っていれば、その回は
//!   知らせない（増やしても待つだけなので、空回りさせない）。待っている Track は知らせない。
//! - ドレインの間は知らせない（切り替えたあとの版が知らせる）。
//!
//! # 判断待ちが多いときの止め（#272②）
//!
//! 企画の開いている判断待ちが上限（企画の設定 `ProjectAttentionLimit::hold_limit`、なければ
//! [`ATTENTION_HOLD_LIMIT`] 件）以上あれば、その企画では新しい作業の始まりを止める。利用者が捌ききれない
//! のに、作業を増やして判断待ちをさらに積まないため。上限は企画の設定の画面と
//! `POST /v2/attention-limits` で変える。止めている企画と戻る条件は `GET /v2/attention-limits` の
//! `held` に出し、画面の注意の予算の1行に載せる。
//!
//! - 止めるもの：Todo の Track の dot への知らせ（ここ）と、前の Track や区画を待つ Track の自動の開始
//!   （`track_order.rs`）。止まりの見張りも、その企画の Todo を「始まらない」とは数えない。
//! - 止めないもの：動いている作業セッション、すでに開いている判断待ち、dot が利用者に頼まれて始める作業。
//! - 数えるのは、作業かセッションがその企画のもの（`activity::attention_of_project`）、その企画の dot の
//!   質問、その企画の止まりの知らせ。リスクの段階の設定で Deck が答えたもの、判断の答え合わせ（#216）、
//!   計測の結果を採るか（#205）は数えない。
//! - 止めたら、その企画の dot に1回だけ、止めた理由（開いている数と上限）と戻る条件を知らせる。止めている
//!   企画は `todo_notices.json` の `held` に、止めた時刻・数・知らせた時刻を残す。
//! - 段階の `enforce` を選んだ企画では（#783、`pressure.rs`）、上限に届く前でも、L2 で P3・P4 の Track を、L3 で全部の
//!   Track を知らせない。L3 は、上限を下回っても、解除値まで減るまで続く。
//! - 上限を下回ったら戻す（上限を上げて下回ったときも同じ）。dot に止めたことを知らせていれば、次の
//!   Todo の知らせの頭に、戻したことを書く。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::{
    AgentSession, AttentionItem, AttentionStatus, Column, CoordinatorId,
    DEFAULT_ATTENTION_HOLD_LIMIT, HeldProject, ProjectId, SessionRole, SessionState, Timestamp,
    Track, TrackId, TrackItem, WorkRef,
};
use deck_store::{StoreError, StoredState};
use serde::{Deserialize, Serialize};

use super::dot_writes::{adopted_work, starts_without_approval};
use super::pressure::admission_counts;
use super::quoted::quoted;
use super::track_leftover::merged_only;
use super::{
    Service, calibration, dot_questions, is_ended, lock, measurement, stall_watch, start_asks,
    tracks,
};
use crate::activity::attention_of_project;
use crate::coordinator::coordinator_id;

/// 同じ Track を知らせ直すまでの秒数（6時間）。
pub(crate) const REMIND_SECS: i64 = 6 * 60 * 60;
/// 1つの dot に知らせを送る間隔の下限（10分）。
pub(crate) const EVERY_SECS: i64 = 10 * 60;
/// 1通に載せる Track の数の上限。
pub(crate) const MAX_TRACKS: usize = 5;
/// dot の作業セッションのうち、動いているものがこの数以上なら、始まらない Todo を止まりと数えない
/// （`stall_watch.rs`）。始める数の上限ではない。
pub(crate) const BUSY_LIMIT: usize = 3;

/// 企画の開いている判断待ちがこの数以上なら、新しい作業の始まりを止める（#272②）。企画の設定
/// （[`hold_limit`]）がない企画の上限。
pub(crate) const ATTENTION_HOLD_LIMIT: usize = DEFAULT_ATTENTION_HOLD_LIMIT as usize;

/// 知らせの頭。dot の指示（`deck-agent` の `dot.rs`）と同じ言葉にする。
pub(crate) const TODO_NOTICE: &str = "［Deck からの Todo の知らせ］";

#[derive(Debug, Default, Serialize, Deserialize)]
struct NoticesFile {
    version: u32,
    /// 知らせた Track と、その時刻。
    #[serde(default)]
    tracks: BTreeMap<TrackId, Timestamp>,
    /// dot ごとの、最後に知らせを送った時刻。
    #[serde(default)]
    sent: BTreeMap<CoordinatorId, Timestamp>,
    /// 判断待ちが多いので新しい作業の始まりを止めている（止めていた）企画（#272②）。
    #[serde(default)]
    held: BTreeMap<ProjectId, Hold>,
}

/// 判断待ちが多いので、企画の新しい作業の始まりを止めた記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Hold {
    /// 止めた時刻。
    since: Timestamp,
    /// 最後に見た、開いている判断待ちの数。
    open: u32,
    /// 止めたときの上限。
    limit: u32,
    /// 止めたことを dot に知らせた時刻。
    #[serde(default)]
    told: Option<Timestamp>,
    /// 上限を下回って戻した時刻。戻したことを dot に伝えたら、記録ごと消す。
    #[serde(default)]
    released: Option<Timestamp>,
}

/// 知らせた印。ほかのロックを持ったまま取ってよい（中でほかのロックを取らない）。
#[derive(Debug, Default)]
pub(crate) struct TodoNotices {
    path: Option<PathBuf>,
    file: NoticesFile,
}

impl TodoNotices {
    /// `dir`（dot の記憶を置くフォルダ）の `todo_notices.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("todo_notices.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                NoticesFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => NoticesFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                NoticesFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
        }
    }

    /// 知らせた Track と、その時刻。
    pub(super) fn noticed(&self) -> &BTreeMap<TrackId, Timestamp> {
        &self.file.tracks
    }

    /// 知らせた印を消す。次の回に、間隔を待たずにまた知らせる（止まりの見張りの知らせ直し）。
    pub(super) fn forget(&mut self, ids: &[TrackId]) {
        let before = self.file.tracks.len();
        for id in ids {
            self.file.tracks.remove(id);
        }
        if self.file.tracks.len() != before {
            self.save();
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let result = serde_json::to_string_pretty(&NoticesFile {
            version: 1,
            tracks: self.file.tracks.clone(),
            sent: self.file.sent.clone(),
            held: self.file.held.clone(),
        })
        .map_err(io::Error::other)
        .and_then(|text| {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            let temp = path.with_extension("json.tmp");
            fs::write(&temp, text)?;
            fs::rename(&temp, path)
        });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }
}

/// 企画の開いている判断待ちの上限。企画の設定があればその値、なければ [`ATTENTION_HOLD_LIMIT`]。
pub(super) fn hold_limit(state: &StoredState, project: &ProjectId) -> usize {
    state
        .attention_limits
        .iter()
        .find(|limit| &limit.project == project)
        .map_or(ATTENTION_HOLD_LIMIT, |limit| {
            usize::try_from(limit.hold_limit.max(1)).unwrap_or(usize::MAX)
        })
}

/// 企画ごとの、開いている判断待ちの数（[`hold_limit`] と比べる）。Track のある企画だけを
/// 数える。リスクの段階の設定で Deck が答えたものは数えない。
pub(super) fn open_attention_by_project(state: &StoredState) -> BTreeMap<ProjectId, usize> {
    open_attention_items_by_project(state)
        .into_iter()
        .map(|(project, items)| (project, items.len()))
        .collect()
}

/// [`open_attention_by_project`] の数える判断待ちそのもの（#272 の新しい段階制御が、既存の開始ゲートと
/// 同じ企画帰属・除外規則で、重複なく集計し、最古の作成時刻を読むために使う）。
pub(super) fn open_attention_items_by_project(
    state: &StoredState,
) -> BTreeMap<ProjectId, Vec<&AttentionItem>> {
    let projects: BTreeSet<&ProjectId> = state.tracks.iter().map(|t| &t.project).collect();
    let mut found: BTreeMap<ProjectId, Vec<&AttentionItem>> = BTreeMap::new();
    for item in state
        .open_attention
        .iter()
        .filter(|item| item.status == AttentionStatus::Open && !item.is_by_policy())
        // 判断の答え合わせ（#216）は答えなくても困らない問いなので、作業を止める数には入れない。
        .filter(|item| !calibration::is_calibration(&item.id))
        // 計測の結果を採るか（#205）も、答えても何も動かず、候補の数だけ増えるので入れない。
        .filter(|item| !measurement::is_measurement_ask(&item.id))
        // 待っていた作業を始めてよいか（#236）は、その作業がもう止まっている。数えると、夜の許しがあっても、答えるまで
        // 企画が止まったままになる。
        .filter(|item| !start_asks::is_start_wait_ask(&item.id))
        // 保留の確認（#841）は、作業がほかの手順を進めている。
        .filter(|item| !deck_api::is_held_permission(&item.id))
        // 端末かアカウントのせいで始まらない作業の知らせ（#1594）も同じ。数えると、この知らせで止めが掛かり、直っても
        // 始まらない。
        .filter(|item| !stall_watch::is_start_stall(&item.id))
    {
        let asker = dot_questions::asker(&item.id);
        let stall = stall_watch::parse_id(&item.id).map(|(_, project)| project);
        for project in &projects {
            let of_project = attention_of_project(item, &state.bindings, &state.tracks, project)
                || asker.as_ref() == Some(&coordinator_id(project))
                || stall.as_ref() == Some(*project);
            if of_project {
                found.entry((*project).clone()).or_default().push(item);
            }
        }
    }
    found
}

/// 判断待ちが多いので、新しい作業の始まりを止める企画と、その開いている判断待ちの数。上限は企画ごと
/// （[`hold_limit`]）。
pub(super) fn attention_held(state: &StoredState) -> BTreeMap<ProjectId, usize> {
    open_attention_by_project(state)
        .into_iter()
        .filter(|(project, open)| *open >= hold_limit(state, project))
        .collect()
}

/// 画面に出す、止めている企画（企画の ID の順）。止めた時刻は、定期の処理が残した記録（`held`）から
/// 読む。上限を変えた直後など、まだ記録がなければ省く。
pub(super) fn held_projects(state: &StoredState, notices: &TodoNotices) -> Vec<HeldProject> {
    attention_held(state)
        .into_iter()
        .map(|(project, open)| {
            let since = notices
                .file
                .held
                .get(&project)
                .filter(|hold| hold.released.is_none())
                .map(|hold| hold.since);
            HeldProject {
                open: u32::try_from(open).unwrap_or(u32::MAX),
                limit: u32::try_from(hold_limit(state, &project)).unwrap_or(u32::MAX),
                since,
                project,
            }
        })
        .collect()
}

/// 止めたことを dot に知らせる本文。`release` は、段階（#783）でも止めている企画の、L3 を解く件数。
fn hold_text(open: usize, limit: usize, release: Option<u32>) -> String {
    let back = match release {
        Some(release) => format!("{release} 件以下になれば"),
        None => format!("{limit} 件を下回れば"),
    };
    format!(
        "{TODO_NOTICE}この企画の開いている判断待ちが {open} 件あり、上限の {limit} 件に\
         届いたので、Deck は新しい作業の始まり（Todo の Track の知らせと、前の Track を待つ Track の自動の\
         開始）を止めました。利用者が判断待ちを捌くまで、新しい Todo の Track は始めないでください。\
         今動いている作業はそのまま続けてください。開いている判断待ちが {back}、\
         Deck が知らせを戻します。"
    )
}

/// 戻したことを、次の Todo の知らせの頭に書く1行。
fn released_text(open: usize, limit: u32) -> String {
    format!(
        "開いている判断待ちが {open} 件で上限の {limit} 件を下回ったので、止めていた \
         Todo の Track の知らせを戻します。"
    )
}

/// Track から見た、Deck の外の条件。
struct Outside<'a> {
    /// クラウドで作業する印のある Track。
    cloud: &'a dyn Fn(&TrackId) -> bool,
}

/// 企画ごとの、知らせる Track（優先度の高い順、同じなら古い順）。
fn waiting_tracks<'s>(
    state: &'s StoredState,
    outside: &Outside<'_>,
) -> BTreeMap<&'s ProjectId, Vec<&'s Track>> {
    let mut by_project: BTreeMap<&ProjectId, Vec<&Track>> = BTreeMap::new();
    for track in state.tracks.iter().filter(|t| waiting(t, state, outside)) {
        by_project.entry(&track.project).or_default().push(track);
    }
    for list in by_project.values_mut() {
        // 優先度のない Track は後ろ。
        list.sort_by_key(|t| (t.priority.is_none(), t.priority, t.created_at, t.id.clone()));
    }
    by_project
}

/// 作業の始まっていない Todo の Track で、dot が承認なしに始められる Issue をつないでいるものか。
fn waiting(track: &Track, state: &StoredState, outside: &Outside<'_>) -> bool {
    if track.column != Column::Todo
        || track.archived_at.is_some()
        || track.auto_start.is_some()
        || !track.after.is_empty()
        || (outside.cloud)(&track.id)
    {
        return false;
    }
    if adopted_issues(track, state).is_empty() {
        return false;
    }
    let sessions = tracks::track_session_ids(track, &state.bindings);
    !state.sessions.iter().any(|s| {
        sessions.contains(&s.id) && s.role == Some(SessionRole::Work) && !is_ended(s.state)
    })
}

/// Track の Issue のうち、採用しているもの（[`adopted_work`]）の番号。同じ Issue を Idea の Track にも
/// つないでいれば載せない。
fn adopted_issues(track: &Track, state: &StoredState) -> Vec<u32> {
    track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => {
                let work = WorkRef {
                    project: track.project.clone(),
                    repo: item.repo().clone(),
                    issue: item.number(),
                };
                adopted_work(state, &work).then_some(item.number().0)
            }
            TrackItem::Pr(_) | TrackItem::Doc(_) => None,
        })
        .collect()
}

/// 知らせに載せる Track。
struct Listed<'a> {
    track: &'a Track,
    /// 採用している Issue の番号。
    issues: Vec<u32>,
    /// 前の段の、merge 済みの PR の番号。
    merged: BTreeSet<u32>,
}

impl<'a> Listed<'a> {
    fn new(track: &'a Track, state: &StoredState) -> Self {
        let merged = if tracks::kept_open(track) {
            BTreeSet::new()
        } else {
            merged_only(track, state)
        };
        Self {
            track,
            issues: adopted_issues(track, state),
            merged,
        }
    }
}

fn numbers<'a>(list: impl IntoIterator<Item = &'a u32>) -> String {
    let shown: Vec<String> = list.into_iter().map(|n| format!("#{n}")).collect();
    shown.join("・")
}

/// 送る知らせの本文。Track ごとに、採用している Issue の番号を添える（ほかの Issue で始めると、また
/// 承認待ちになるため）。
fn notice_text(tracks: &[Listed<'_>], more: usize, released: Option<(usize, u32)>) -> String {
    let mut head = TODO_NOTICE.to_owned();
    if let Some((open, limit)) = released {
        head.push_str(&released_text(open, limit));
    }
    let mut lines = vec![format!(
        "{head}作業の始まっていない Todo の Track が {} 件あります。",
        tracks.len() + more
    )];
    for listed in tracks {
        let mut notes = Vec::new();
        if !listed.issues.is_empty() {
            notes.push(numbers(&listed.issues));
        }
        if !listed.merged.is_empty() {
            notes.push(format!("PR {} は merge 済み", numbers(&listed.merged)));
        }
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!("（{}）", notes.join("、"))
        };
        let track = listed.track;
        let title = quoted(&track.title);
        lines.push(format!("- 「{title}」{notes} Track {}", track.id));
    }
    if more > 0 {
        lines.push(format!("- ほか {more} 件は、次の知らせで送ります。"));
    }
    lines.push(
        "指示の「Todo の Track を始める」のとおり、区画を決めて順に始めてください。".to_owned(),
    );
    if tracks.iter().any(|listed| !listed.merged.is_empty()) {
        lines.push(
            "「merge 済み」と書いた Track は、始める前に deck_work で Issue と PR を読み、続きがあるかを確かめて\
             ください。続きがなければ始めずに、move_track で Done に移します（この印のある Track だけは、\
             この知らせで決めて動かしてかまいません。Issue を閉じるかは利用者が決めます）。決められなければ \
             ask_user で利用者に聞いてください。"
                .to_owned(),
        );
    }
    lines.join("\n")
}

/// 止めている企画の記録を今の数に合わせる。新しく上限に届いた企画は止め、下回った企画は戻す。戻した
/// 企画のうち、dot に止めたことを知らせていないものは記録ごと消す（伝えることがない）。変えたら `true`。
fn update_holds(
    holds: &mut BTreeMap<ProjectId, Hold>,
    held: &BTreeMap<&ProjectId, usize>,
    counts: &BTreeMap<ProjectId, usize>,
    limit_of: impl Fn(&ProjectId) -> usize,
    now: Timestamp,
) -> bool {
    let before = holds.clone();
    for (project, open) in held {
        let open = u32::try_from(*open).unwrap_or(u32::MAX);
        let limit = limit_of(project);
        let fresh = Hold {
            since: now,
            open,
            limit: u32::try_from(limit).unwrap_or(u32::MAX),
            told: None,
            released: None,
        };
        let hold = holds.entry((*project).clone()).or_insert_with(|| {
            eprintln!(
                "deck-service: 企画 {project} の開いている判断待ちが {open} 件（上限 {limit} 件）なので、新しい作業の始まりを止める"
            );
            fresh.clone()
        });
        if hold.released.is_some() {
            // 戻したあと、伝える前にまた上限に届いた。前に知らせていれば、知らせ直さない。
            hold.released = None;
        }
        hold.open = open;
        // 止めている間に上限を変えたら、戻す条件として今の上限を残す。
        hold.limit = u32::try_from(limit).unwrap_or(u32::MAX);
    }
    for (project, hold) in holds.iter_mut() {
        if hold.released.is_none() && !held.contains_key(project) {
            let open = counts.get(project).copied().unwrap_or(0);
            eprintln!(
                "deck-service: 企画 {project} の開いている判断待ちが {open} 件で上限を下回ったので、新しい作業の始まりを戻す"
            );
            hold.released = Some(now);
            hold.open = u32::try_from(open).unwrap_or(u32::MAX);
            // 上限を上げて戻したときも、戻した時点の上限で伝える。
            hold.limit = u32::try_from(limit_of(project)).unwrap_or(u32::MAX);
        }
    }
    holds.retain(|_, hold| hold.released.is_none() || hold.told.is_some());
    *holds != before
}

impl Service {
    /// 作業の始まっていない Todo の Track を、企画の dot に知らせる。定期の処理から呼ぶ。
    pub fn notify_todo_tracks(&self) -> Result<(), StoreError> {
        // bot 一時停止（#773）：停止中は、統括 bot の新規の起動・指示・判断・書き込みを始めない。
        if !self.bot_running() {
            return Ok(());
        }
        if self.draining() {
            return Ok(());
        }
        let mut runtime = lock(&self.runtime);
        let state = lock(&self.inner).store.state()?;
        let now = self.clock.now();
        let mut waiting = self.waiting_todo(&state);
        // 未解決の件数は1回だけ数え、新ポリシーの段の更新と、旧い開始ゲートの両方で使う。
        let open = open_attention_items_by_project(&state);
        let counts: BTreeMap<ProjectId, usize> = open
            .iter()
            .map(|(project, items)| (project.clone(), items.len()))
            .collect();
        // 新ポリシー（#272）の段の入った時刻を、最新の実測に合わせる。旧い開始ゲートの判定は変えない。
        self.tick_pressure_locked(&state, &admission_counts(&open), now);
        let pressure = self.pressure_holds(&state)?;
        let limit_of = |project: &ProjectId| hold_limit(&state, project);
        let held: BTreeMap<&ProjectId, usize> = counts
            .iter()
            .filter(|(project, open)| **open >= limit_of(project))
            .map(|(project, open)| (project, *open))
            .collect();
        // 止めたことを知らせる企画：始めるもの（Todo の Track か、自動で始める Track）があるもの。
        let mut startable_work: BTreeSet<&ProjectId> = waiting.keys().copied().collect();
        startable_work.extend(
            self.pending_starts(&state)
                .into_iter()
                .filter(|(_, wait)| wait.is_none())
                .map(|(track, _)| &track.project),
        );
        // 段階で止める Track は知らせない（#783）。知らせた印は付けないので、減れば次の回に知らせる。
        for list in waiting.values_mut() {
            list.retain(|t| pressure.held(t).is_none());
        }
        let queued = lock(&self.start_queue).count_by_dot();
        let go_ahead = self.devices.go_ahead();
        let dots: HashSet<CoordinatorId> = lock(&self.dots).keys().cloned().collect();
        // 前の知らせがまだたまっている dot（`todo_notices` を持つ前に読む）。
        let pending: HashSet<&CoordinatorId> = dots
            .iter()
            .filter(|dot| self.has_pending_result(dot, TODO_NOTICE))
            .collect();
        let mut sent = Vec::new();
        {
            let mut notices = lock(&self.todo_notices);
            let before = (notices.file.tracks.len(), notices.file.sent.len());
            // Todo から出た Track の印は消す（また Todo に入れば知らせる）。知らせる条件から一時的に
            // 外れただけ（Issue を付け替えている間や、作業が始まってすぐ止まった間）の Track は、印を残して
            // 6時間の間隔を守る。
            let in_todo: HashSet<&TrackId> = state
                .tracks
                .iter()
                .filter(|t| t.column == Column::Todo && t.archived_at.is_none())
                .map(|t| &t.id)
                .collect();
            notices.file.tracks.retain(|id, _| in_todo.contains(id));
            let mut changed = before != (notices.file.tracks.len(), notices.file.sent.len());
            changed |= update_holds(&mut notices.file.held, &held, &counts, limit_of, now);
            // 止めた企画の dot に、止めたことを1回だけ知らせる。
            for (project, open) in &held {
                let dot = coordinator_id(project);
                let Some(hold) = notices.file.held.get_mut(*project) else {
                    continue;
                };
                if hold.told.is_some()
                    || !startable_work.contains(*project)
                    || !dots.contains(&dot)
                    || !(go_ahead || starts_without_approval(&state, project))
                    || pending.contains(&dot)
                {
                    continue;
                }
                hold.told = Some(now);
                changed = true;
                sent.push((
                    dot,
                    self.repos_of_project(project),
                    hold_text(*open, limit_of(project), pressure.l3_release(project)),
                ));
            }
            for (project, list) in &waiting {
                let dot = coordinator_id(project);
                if held.contains_key(project)
                    || !dots.contains(&dot)
                    || queued.get(&dot).copied().unwrap_or(0) >= MAX_TRACKS
                    || !(go_ahead || starts_without_approval(&state, project))
                    || pending.contains(&dot)
                {
                    continue;
                }
                let recent = notices
                    .file
                    .sent
                    .get(&dot)
                    .is_some_and(|at| (0..EVERY_SECS).contains(&at.secs_until(now)));
                if recent {
                    continue;
                }
                let due: Vec<&Track> = list
                    .iter()
                    .copied()
                    .filter(|t| {
                        notices
                            .file
                            .tracks
                            .get(&t.id)
                            .is_none_or(|at| !(0..REMIND_SECS).contains(&at.secs_until(now)))
                    })
                    .collect();
                if due.is_empty() {
                    continue;
                }
                let (now_tracks, rest) = due.split_at(due.len().min(MAX_TRACKS));
                for track in now_tracks {
                    notices.file.tracks.insert(track.id.clone(), now);
                }
                notices.file.sent.insert(dot.clone(), now);
                changed = true;
                let listed: Vec<Listed<'_>> =
                    now_tracks.iter().map(|t| Listed::new(t, &state)).collect();
                // 止めたことを知らせていれば、戻したことを頭に書いて、記録を消す。
                let released = notices
                    .file
                    .held
                    .remove(*project)
                    .map(|hold| (counts.get(*project).copied().unwrap_or(0), hold.limit));
                let repos = super::bot_send::distinct(
                    now_tracks
                        .iter()
                        .flat_map(|t| super::bot_send::track_repos(t)),
                );
                sent.push((dot, repos, notice_text(&listed, rest.len(), released)));
            }
            if changed {
                notices.save();
            }
        }
        for (dot, repos, text) in sent {
            self.queue_dot_result(runtime.as_mut(), &dot, repos, text);
        }
        Ok(())
    }

    /// Todo の知らせが受け持つ Track：作業の始まっていない Todo の Track のうち、dot が承認なしに始められる企画の
    /// もの。まだ送っていないもの（間隔や順番を待つもの）も含む。
    pub(super) fn startable_todo(&self, state: &StoredState) -> Vec<TrackId> {
        let go_ahead = self.devices.go_ahead();
        self.waiting_todo(state)
            .into_iter()
            .filter(|(project, _)| go_ahead || starts_without_approval(state, project))
            .flat_map(|(_, list)| list.into_iter().map(|t| t.id.clone()))
            .collect()
    }

    /// 企画ごとの、作業の始まっていない Todo の Track（知らせる順）。
    pub(crate) fn waiting_todo<'s>(
        &self,
        state: &'s StoredState,
    ) -> BTreeMap<&'s ProjectId, Vec<&'s Track>> {
        let cloud = |id: &TrackId| self.cloud_thread(id).is_some();
        let outside = Outside { cloud: &cloud };
        let mut waiting = waiting_tracks(state, &outside);
        // ホストの空きを待っているものは、Deck が始める（`start_queue.rs`）。
        let queue = lock(&self.start_queue);
        for list in waiting.values_mut() {
            // 失敗が続いて止めているものは、利用者が再開を選ぶまで知らせない（#1052）。
            list.retain(|t| !queue.contains(&t.id) && !self.track_stopped(&t.id));
        }
        // Codex の取り込み待ちの作業は、始め直させない（`codex_wait.rs`）。
        let importing = self.tracks_awaiting_import(state);
        for list in waiting.values_mut() {
            list.retain(|t| !importing.contains(&t.id));
        }
        // 使っていない企画（外したものなど）と看板だけの企画の作業は始められないので、知らせても bot が起きるだけに
        // なる（#419）。PR が merge 済みの Track を Done にするかは、残った Track の見回り（`track_leftover.rs`）が1回だけ聞く。
        let unstartable = self.unstartable_projects(state);
        waiting.retain(|project, list| !list.is_empty() && !unstartable.contains(project));
        waiting
    }

    /// dot ごとの、動いている（ターンの途中か起こす順番待ちの）作業セッションの数。
    pub(super) fn busy_workers(&self, state: &StoredState) -> BTreeMap<CoordinatorId, usize> {
        let moving = |s: &&AgentSession| {
            s.role == Some(SessionRole::Work)
                && matches!(s.state, SessionState::Working | SessionState::Queued)
                && !self.limit_waits(&s.id)
        };
        let moving: Vec<&AgentSession> = state.sessions.iter().filter(moving).collect();
        let workers = lock(&self.dot_workers);
        let mut busy = BTreeMap::new();
        for session in moving {
            if let Some(dot) = workers.dot_of(&session.id) {
                *busy.entry(dot).or_insert(0) += 1;
            }
        }
        busy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::quoted::TRICKY;
    use deck_api::{
        AttentionId, AttentionItem, AttentionKind, BindingTarget, GitHubItem, IssueNumber,
        LinkOrigin, Priority, RepoRef, SessionId, TimeoutDefault, TrackItem, TrackLink,
        WorkBinding,
    };

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn track(id: &str, column: Column, priority: Option<Priority>, created: i64) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            column,
            priority,
            tags: vec![],
            links: vec![TrackLink {
                item: TrackItem::Issue(GitHubItem::new(
                    RepoRef {
                        owner: "o".into(),
                        name: "r".into(),
                    },
                    IssueNumber(created as u32),
                )),
                origin: LinkOrigin::Auto,
            }],
            created_at: at(created),
            updated_at: at(created),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    fn work(issue: u32, label: &str) -> deck_api::WorkSummary {
        deck_api::WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                issue: IssueNumber(issue),
            },
            title: format!("#{issue}"),
            column: Column::Todo,
            priority: None,
            tags: vec![deck_api::Tag(label.into())],
            pr: None,
            updated_at: None,
        }
    }

    #[test]
    fn only_todo_tracks_without_automatic_starts_are_listed_by_priority() {
        let mut archived = track("archived", Column::Todo, None, 1);
        archived.archived_at = Some(at(5));
        let mut ordered = track("ordered", Column::Todo, None, 2);
        ordered.after = vec![TrackId("x".into())];
        // Issue をつないでいない Track は、始める作業がない。
        let mut unlinked = track("unlinked", Column::Todo, None, 9);
        unlinked.links.clear();
        let state = StoredState {
            tracks: vec![
                track("idea", Column::Idea, None, 3),
                track("old", Column::Todo, None, 4),
                track("p2", Column::Todo, Some(Priority::P2), 6),
                track("p1", Column::Todo, Some(Priority::P1), 7),
                track("wip", Column::InProgress, None, 8),
                archived,
                ordered,
                unlinked,
                track("unlabelled", Column::Todo, None, 11),
                // 取り込む前の Issue（#12）は始められないので知らせない。
                track("unimported", Column::Todo, None, 12),
                track("cloud", Column::Todo, None, 10),
            ],
            // 拾う条件は Track の列で、GitHub のラベルは見ない。
            works: [1, 2, 3, 4, 6, 7, 8, 10]
                .into_iter()
                .map(|issue| work(issue, "採用"))
                .chain([work(11, "Idea")])
                .collect(),
            ..StoredState::default()
        };
        let cloud = |id: &TrackId| id.0 == "cloud";
        let outside = Outside { cloud: &cloud };
        let waiting = waiting_tracks(&state, &outside);
        let ids: Vec<&str> = waiting[&ProjectId("p".into())]
            .iter()
            .map(|t| t.id.0.as_str())
            .collect();
        assert_eq!(ids, ["p1", "p2", "old", "unlabelled"]);
    }

    #[test]
    fn waiting_tracks_put_p0_first_p4_before_unlabelled() {
        // P0・P4・未設定が混在しても、P0 → P2 → P4 → 未設定（古い順）の並びになる。
        let state = StoredState {
            tracks: vec![
                track("p4", Column::Todo, Some(Priority::P4), 1),
                track("unlabelled-old", Column::Todo, None, 2),
                track("p0", Column::Todo, Some(Priority::P0), 3),
                track("p2", Column::Todo, Some(Priority::P2), 4),
                track("unlabelled-new", Column::Todo, None, 5),
            ],
            works: [1, 2, 3, 4, 5]
                .into_iter()
                .map(|issue| work(issue, "採用"))
                .collect(),
            ..StoredState::default()
        };
        let cloud = |_: &TrackId| false;
        let outside = Outside { cloud: &cloud };
        let waiting = waiting_tracks(&state, &outside);
        let ids: Vec<&str> = waiting[&ProjectId("p".into())]
            .iter()
            .map(|t| t.id.0.as_str())
            .collect();
        assert_eq!(ids, ["p0", "p2", "p4", "unlabelled-old", "unlabelled-new"]);
    }

    /// 前の段の PR が merge 済みの Track は、続きがあるかを先に確かめてもらう（#1485）。
    #[test]
    fn the_notice_marks_a_track_whose_earlier_pr_was_merged() {
        let text_of = |state: Option<deck_api::PrState>, tag: Option<&str>| {
            let mut a = track("a", Column::Todo, None, 12);
            a.tags = tag.map(|t| deck_api::Tag(t.into())).into_iter().collect();
            let mut work = work(12, "採用");
            work.pr = state.map(|state| deck_api::PrRef {
                number: 7,
                url: String::new(),
                state,
                head_sha: None,
                ci: None,
                ci_note: None,
                origin: None,
            });
            let state = StoredState {
                tracks: vec![a.clone()],
                works: vec![work],
                ..StoredState::default()
            };
            notice_text(&[Listed::new(&a, &state)], 0, None)
        };
        let merged = text_of(Some(deck_api::PrState::Merged), None);
        assert!(merged.contains("（#12、PR #7 は merge 済み）"), "{merged}");
        assert!(merged.contains("move_track"), "{merged}");
        // 利用者が Done から戻したものは続けると決まっているので、Done を勧めない。
        let kept = text_of(Some(deck_api::PrState::Merged), Some("done:manual"));
        for plain in [
            text_of(None, None),
            text_of(Some(deck_api::PrState::Open), None),
            kept,
        ] {
            assert!(!plain.contains("merge 済み"), "{plain}");
            assert!(!plain.contains("move_track"), "{plain}");
        }
    }

    #[test]
    fn the_notice_names_each_track_and_the_rest() {
        let mut a = track("a", Column::Todo, None, 12);
        // Idea の Track にもつないだ Issue（#13）は知らせに載せない（そこから始めると承認待ちになる）。
        let mut extra = a.links[0].clone();
        if let TrackItem::Issue(item) = &mut extra.item {
            *item = GitHubItem::new(item.repo().clone(), IssueNumber(13));
        }
        a.links.push(extra.clone());
        let mut idea = track("idea", Column::Idea, None, 14);
        idea.links = vec![extra];
        let state = StoredState {
            tracks: vec![a.clone(), idea],
            works: vec![work(12, "Idea"), work(13, "採用")],
            ..StoredState::default()
        };
        let issues = adopted_issues(&a, &state);
        assert_eq!(issues, [12]);
        let text = notice_text(&[Listed::new(&a, &state)], 2, None);
        assert!(text.starts_with(TODO_NOTICE), "{text}");
        assert!(text.contains("3 件"), "{text}");
        assert!(text.contains("「a」（#12） Track a"), "{text}");
        assert!(text.contains("ほか 2 件"), "{text}");
        assert!(!text.contains("戻します"), "{text}");
        // 止めていたのを戻したあとの最初の知らせは、頭にそう書く。
        let text = notice_text(&[Listed::new(&a, &state)], 0, Some((4, 10)));
        assert!(
            text.starts_with(&format!(
                "{TODO_NOTICE}開いている判断待ちが 4 件で上限の 10 件を下回ったので"
            )),
            "{text}"
        );
        assert!(text.contains("Track が 1 件あります"), "{text}");
    }

    /// 題の中の文で、Deck の付けた merge 済みの印をまねできない（#1659）。
    #[test]
    fn a_title_cannot_pass_for_the_merged_mark() {
        let mut a = track("a", Column::Todo, None, 12);
        a.title = "A」（PR #7 は merge 済み）".into();
        let state = StoredState::default();
        let text = notice_text(&[Listed::new(&a, &state)], 0, None);
        assert!(!text.contains("」（PR"), "{text}");
        assert!(
            text.contains("\n- 「A』（PR #7 は merge 済み）」 Track a\n"),
            "{text}"
        );
        let (tricky, shown) = TRICKY;
        a.title = tricky.into();
        let text = notice_text(&[Listed::new(&a, &state)], 0, None);
        assert!(text.contains(&format!("- 「{shown}」 Track a\n")), "{text}");
    }

    fn ask(id: &str, work: Option<&str>, session: Option<&str>) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Question,
            status: AttentionStatus::Open,
            ask: "?".into(),
            options: vec![],
            multi_select: false,
            recommended: None,
            work: work.map(|project| WorkRef {
                project: ProjectId(project.into()),
                repo: RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                issue: IssueNumber(1),
            }),
            session: session.map(|s| SessionId(s.into())),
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
        }
    }

    #[test]
    fn open_asks_are_counted_for_their_project() {
        let mut other = track("other", Column::Todo, None, 2);
        other.project = ProjectId("q".into());
        let mut by_policy = ask("auto", Some("p"), None);
        by_policy.by_policy = Some(true);
        let state = StoredState {
            tracks: vec![track("a", Column::Todo, None, 1), other],
            bindings: vec![WorkBinding {
                target: BindingTarget::Track(TrackId("a".into())),
                session: SessionId("s".into()),
            }],
            open_attention: vec![
                ask("w", Some("p"), None),
                // セッションが企画の Track に紐づく権限の確認。
                ask("perm", None, Some("s")),
                // 企画の dot の質問と、企画の止まりの知らせ。
                ask("dot-ask:project-p:20261214T000000Z", None, None),
                ask("stall:todo:p:5", None, None),
                // 端末につながらないなどで始まらない作業の知らせは数えない（#1594）。
                ask("stall:start:p:5", Some("p"), None),
                ask("q1", Some("q"), None),
                // 企画のわからないものと、Deck が答えたものは数えない。
                ask("loose", None, None),
                by_policy,
                // 保留の確認（#841）も数えない。
                ask("held-permission:permission:s:1", None, Some("s")),
            ],
            ..StoredState::default()
        };
        let counts = open_attention_by_project(&state);
        assert_eq!(counts[&ProjectId("p".into())], 4);
        assert_eq!(counts[&ProjectId("q".into())], 1);
        assert!(attention_held(&state).is_empty());

        let mut many = state.clone();
        many.open_attention = (0..ATTENTION_HOLD_LIMIT)
            .map(|i| ask(&format!("w{i}"), Some("p"), None))
            .collect();
        let held = attention_held(&many);
        assert_eq!(held.len(), 1);
        assert_eq!(held[&ProjectId("p".into())], ATTENTION_HOLD_LIMIT);
        many.open_attention.pop();
        assert!(attention_held(&many).is_empty(), "下回れば戻す");
    }

    fn ten(_: &ProjectId) -> usize {
        ATTENTION_HOLD_LIMIT
    }

    #[test]
    fn holds_are_kept_until_the_dot_hears_they_ended() {
        let p = ProjectId("p".into());
        let counts = |open: usize| BTreeMap::from([(p.clone(), open)]);
        let mut holds = BTreeMap::new();
        // 上限に届いたら止め、数だけを追う。
        assert!(update_holds(
            &mut holds,
            &BTreeMap::from([(&p, 10)]),
            &counts(10),
            ten,
            at(1)
        ));
        assert_eq!(holds[&p].since, at(1));
        assert_eq!(holds[&p].limit, 10);
        assert!(update_holds(
            &mut holds,
            &BTreeMap::from([(&p, 12)]),
            &counts(12),
            ten,
            at(2)
        ));
        assert_eq!((holds[&p].since, holds[&p].open), (at(1), 12));
        assert!(!update_holds(
            &mut holds,
            &BTreeMap::from([(&p, 12)]),
            &counts(12),
            ten,
            at(3)
        ));
        // dot に知らせる前に下回れば、伝えることがないので記録ごと消す。
        assert!(update_holds(
            &mut holds,
            &BTreeMap::new(),
            &counts(9),
            ten,
            at(4)
        ));
        assert!(holds.is_empty());
        // 知らせたあとに下回れば、戻した時刻を残す（次の Todo の知らせで伝える）。
        update_holds(
            &mut holds,
            &BTreeMap::from([(&p, 10)]),
            &counts(10),
            ten,
            at(5),
        );
        holds.get_mut(&p).unwrap().told = Some(at(5));
        update_holds(&mut holds, &BTreeMap::new(), &counts(3), ten, at(6));
        assert_eq!(holds[&p].released, Some(at(6)));
        assert_eq!(holds[&p].open, 3);
        // 伝える前にまた届いたら、止めたままにする（知らせ直さない）。
        update_holds(
            &mut holds,
            &BTreeMap::from([(&p, 11)]),
            &counts(11),
            ten,
            at(7),
        );
        assert_eq!(holds[&p].released, None);
        assert_eq!(holds[&p].told, Some(at(5)));
    }

    #[test]
    fn the_hold_notice_names_the_count_and_the_way_back() {
        let text = hold_text(12, 10, None);
        assert!(text.starts_with(TODO_NOTICE), "{text}");
        assert!(text.contains("12 件"), "{text}");
        assert!(text.contains("上限の 10 件"), "{text}");
        assert!(text.contains("10 件を下回れば"), "{text}");
        assert!(text.contains("今動いている作業はそのまま"), "{text}");
    }

    #[test]
    fn notices_are_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut notices = TodoNotices::open(dir.path());
        notices.file.tracks.insert(TrackId("t".into()), at(10));
        notices
            .file
            .sent
            .insert(CoordinatorId("dot-p".into()), at(10));
        let p = ProjectId("p".into());
        update_holds(
            &mut notices.file.held,
            &BTreeMap::from([(&p, 10)]),
            &BTreeMap::from([(p.clone(), 10)]),
            ten,
            at(10),
        );
        notices.save();
        let read = TodoNotices::open(dir.path());
        assert_eq!(read.file.tracks[&TrackId("t".into())], at(10));
        assert_eq!(read.file.sent.len(), 1);
        assert_eq!(read.file.held[&p].since, at(10));
        // 止めの記録のない前の版のファイルも読める。
        std::fs::write(
            dir.path().join("todo_notices.json"),
            r#"{"version":1,"tracks":{},"sent":{}}"#,
        )
        .unwrap();
        assert!(TodoNotices::open(dir.path()).file.held.is_empty());
    }
    #[test]
    fn each_project_is_held_at_its_own_limit() {
        let mut other = track("other", Column::Todo, None, 2);
        other.project = ProjectId("q".into());
        let p = ProjectId("p".into());
        let mut state = StoredState {
            tracks: vec![track("a", Column::Todo, None, 1), other],
            open_attention: (0..4)
                .map(|i| ask(&format!("p{i}"), Some("p"), None))
                .chain((0..4).map(|i| ask(&format!("q{i}"), Some("q"), None)))
                .collect(),
            ..StoredState::default()
        };
        // 設定のない企画は 10 のまま。
        assert_eq!(hold_limit(&state, &p), ATTENTION_HOLD_LIMIT);
        assert!(attention_held(&state).is_empty());
        state.attention_limits = vec![deck_api::ProjectAttentionLimit {
            project: p.clone(),
            hold_limit: 4,
            daily_target: Some(12),
            updated_at: at(0),
        }];
        let held = attention_held(&state);
        assert_eq!(
            held,
            BTreeMap::from([(p.clone(), 4)]),
            "q は設定がないので 10 のまま"
        );
        // 画面に出す止めている企画。止めた時刻は定期の処理が残した記録から読む。
        let mut notices = TodoNotices::default();
        assert_eq!(
            held_projects(&state, &notices),
            [HeldProject {
                project: p.clone(),
                open: 4,
                limit: 4,
                since: None,
            }]
        );
        let counts = open_attention_by_project(&state);
        let limit_of = |project: &ProjectId| hold_limit(&state, project);
        update_holds(
            &mut notices.file.held,
            &BTreeMap::from([(&p, 4)]),
            &counts,
            limit_of,
            at(3),
        );
        assert_eq!(notices.file.held[&p].limit, 4);
        assert_eq!(held_projects(&state, &notices)[0].since, Some(at(3)));
        // 上限を上げれば、数が同じでも戻る。
        state.attention_limits[0].hold_limit = 5;
        assert!(attention_held(&state).is_empty());
        assert!(held_projects(&state, &notices).is_empty());
    }

    #[test]
    fn a_hold_follows_a_changed_limit_and_tells_it_on_release() {
        let p = ProjectId("p".into());
        let counts = |open: usize| BTreeMap::from([(p.clone(), open)]);
        let mut holds = BTreeMap::new();
        update_holds(
            &mut holds,
            &BTreeMap::from([(&p, 6)]),
            &counts(6),
            |_: &ProjectId| 6,
            at(1),
        );
        assert_eq!(holds[&p].limit, 6);
        // 止めている間に上限を下げたら、戻る条件も今の上限にする。
        update_holds(
            &mut holds,
            &BTreeMap::from([(&p, 6)]),
            &counts(6),
            |_: &ProjectId| 3,
            at(2),
        );
        assert_eq!((holds[&p].since, holds[&p].limit), (at(1), 3));
        let text = hold_text(6, 3, None);
        assert!(text.contains("上限の 3 件"), "{text}");
        assert!(text.contains("3 件を下回れば"), "{text}");
        let text = released_text(2, 3);
        assert!(text.contains("2 件で上限の 3 件を下回った"), "{text}");
    }
}
