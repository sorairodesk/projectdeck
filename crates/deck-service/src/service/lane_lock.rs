//! 区画のロック。同じ区画を触る作業を、同時に1つだけ走らせる。
//!
//! - Track は作業で触る区画（[`Track::lanes`]、企画のリポジトリの区画の表にある名前）を持つ。
//!   統括の dot が `create_track` か `start_track_session` で書く。
//! - 作業を始めた Track（Deck が作業のセッションを紐づけたか、自動で始めた）は、終わるまで自分の区画を
//!   持つ。終わったとは、Track が Done の列に入ったか、しまったこと。PR の merge・close では外さない。
//!   型だけの契約 PR のように途中で1本目の PR を merge しても、実装が続くあいだは区画を持つ（#50）。
//!   Done へは Deck が Issue と PR の状態から動かす（`tracks/done.rs`）。手で Done から出した Track
//!   （`done:manual` の印）は Done の列にないので、また区画を持つ。
//! - 区画はどれも同時に1つの Track だけが持てる。共有の区画（`api`、`store.schema`、`docs`、`ci`）も同じ。
//!   同じ区画を2つの Track が持っているとき（区画を書く前に両方を始めた、など）は、先に作った Track を
//!   持ち主とする。
//! - リファクタの Track（`refactor` のラベル）は、始める前から区画を取っておく（予約）。取っておくのは、
//!   採用されていて自動の開始を待っている間と、作業中・Preview の列にある間（Deck の外で進めている）だけ
//!   （#845）。始めた Track があれば、予約より先に持ち主になる。
//! - dot が作業を始めるとき、区画がほかの Track に持たれていれば始めない。持ち主の Track を前の Track
//!   （[`Track::after`]）にして、自動で始める設定（[`Track::auto_start`]）にする（[`Service::claim_lanes`]）。
//! - 自動で始めるときも、区画が空いているかを確かめる（`track_order.rs` の `pending_starts`）。区画を
//!   待っている前の Track は、Done の列に入れば終わったものとする（PR が merge されていなくても）。
//! - ロックは保存しない。読むたびに Track・紐づけ・作業から計算する。

use std::collections::HashMap;

use deck_api::*;
use deck_store::StoredState;
use serde_json::{Value, json};

use super::{Service, invalid, lock, track_order};

/// 1つの Track に書ける区画の数の上限。
pub(super) const MAX_LANES: usize = 8;

/// 区画の名前の長さの上限（文字）。
const MAX_LANE_CHARS: usize = 40;

/// 区画の名前をそろえる（前後の空白を除き、小文字にし、重なりを除く）。名前に使えるのは英小文字・数字と
/// `_` `.` `-` だけ。
pub(super) fn checked_lanes(lanes: &[String]) -> Result<Vec<String>, ApiError> {
    let mut checked: Vec<String> = Vec::new();
    for lane in lanes {
        let lane = lane.trim().to_ascii_lowercase();
        let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
        if lane.is_empty() || lane.chars().count() > MAX_LANE_CHARS || !lane.chars().all(allowed) {
            return Err(invalid(format!(
                "区画の名前「{lane}」は、英小文字・数字と _ . - の {MAX_LANE_CHARS} 文字までで書く"
            )));
        }
        if !checked.contains(&lane) {
            checked.push(lane);
        }
    }
    if checked.len() > MAX_LANES {
        return Err(invalid(format!("区画は {MAX_LANES} 個まで")));
    }
    Ok(checked)
}

/// Track が区画を手放したか。しまったか、Done の列にある。
pub(super) fn released(track: &Track) -> bool {
    track.archived_at.is_some() || track.column == Column::Done
}

/// 作業を始めたか。自動で始めたか、作業のセッションが紐づいている。一覧から消えたセッションの紐づけも
/// 始めたものとする（ロックを早く外して、同じ区画の作業を重ねないため）。
fn started(track: &Track, state: &StoredState) -> bool {
    let auto = track
        .auto_start
        .as_ref()
        .and_then(|auto| auto.started.as_ref())
        .is_some_and(|started| started.session.is_some());
    auto || state.bindings.iter().any(|binding| {
        matches!(&binding.target, BindingTarget::Track(id) if id == &track.id)
            && state
                .sessions
                .iter()
                .find(|s| s.id == binding.session)
                .is_none_or(|s| s.role == Some(SessionRole::Work))
    })
}

/// リファクタの Issue に付けるラベル。このラベルの Track は、採用されると、始める前から区画を取っておく。
pub(super) const REFACTOR_TAG: &str = "refactor";

/// Issue のラベルで区画を書くときの前置き（`lane:dot` なら区画 `dot`）。
const LANE_TAG_PREFIX: &str = "lane:";

/// リファクタの Track を自動で始めるときの指示。Issue の本文に、区画・理由・決まりが書いてある。
pub(super) const REFACTOR_PROMPT: &str = "この Track の Issue に書いた区画のリファクタをしてください。\
     決まり：動きを変えない。リポジトリの検査（CI と同じもの）が通る。区画の外のファイルは触らない。\
     区画のファイルを分けたり動かしたりしたときは、リポジトリの区画の表（`docs/lanes.md`）の、この区画の行も直してください（この行は区画の外でも直してよい）。";

/// リファクタの Track か。採用されている間は区画を取っておくので、ほかの Track はその区画で待つ。
fn refactor(track: &Track) -> bool {
    track.tags.iter().any(|tag| tag.0 == REFACTOR_TAG)
}

/// Issue のラベル（Track のタグ）に書いた区画。`lane:` で始まるラベルの残りを区画の名前とし、使えない
/// 名前は除く。
pub(super) fn lanes_from_tags(tags: &[Tag]) -> Vec<String> {
    let named: Vec<String> = tags
        .iter()
        .filter_map(|tag| tag.0.strip_prefix(LANE_TAG_PREFIX))
        .filter(|lane| checked_lanes(&[(*lane).to_owned()]).is_ok())
        .map(str::to_owned)
        .take(MAX_LANES)
        .collect();
    checked_lanes(&named).unwrap_or_default()
}

/// 取り込んだ Issue から作る Track の区画と自動の開始。リファクタの Issue（`refactor` と `lane:…` の
/// ラベル）なら、採用されたあと、区画が空きしだい自動で始める。
pub(super) fn from_labels(tags: &[Tag]) -> (Vec<String>, Option<AutoStart>) {
    let lanes = lanes_from_tags(tags);
    let auto_start =
        (!lanes.is_empty() && tags.iter().any(|tag| tag.0 == REFACTOR_TAG)).then(|| AutoStart {
            prompt: Some(REFACTOR_PROMPT.to_owned()),
            started: None,
        });
    (lanes, auto_start)
}

/// Deck がまだ始めていないリファクタの Track が、区画を取っておくか（#845）。
///
/// - 採用されていて、自動の開始を待っている間。始まらない Track が区画をふさがないように、始める条件
///   （`track_order.rs` の `pending_starts`）と同じ採用の判定で見る。
/// - 作業中か Preview の列にある間。Deck の外で進めているので、同じ区画の作業を重ねない。開いた PR では
///   見ない（公開のリポジトリでは、だれの PR でも Issue につながる）。
fn reserving(track: &Track, state: &StoredState) -> bool {
    refactor(track)
        && (outside(track)
            || (track_order::pending_auto(track) && track_order::adopted(track, state)))
}

/// Deck が始めていないリファクタの Track（[`reserving`]）を、外で進めているか。
fn outside(track: &Track) -> bool {
    matches!(track.column, Column::InProgress | Column::Preview)
}

/// `before` が `track` と同じ区画のまだ始めていないリファクタで、`track` の前の Track になっていても待たなくて
/// よいか（#845）。
///
/// - 予約していない（[`reserving`]）もの。予約している間に前の Track にされ、そのあと Idea に戻ったものを
///   待つと、始まらない Track を待ち続ける。
/// - `track` がもう作業を始めているとき。`before` は `track` が区画を手放すまで始まらないので、待つと両方が
///   止まる。外で進めている `before`（[`outside`]）は `track` を待たずに終わるので、待つ。
pub(super) fn passes_reservation(track: &Track, before: &Track, state: &StoredState) -> bool {
    refactor(before)
        && !released(before)
        && before.lanes.iter().any(|lane| track.lanes.contains(lane))
        && !started(before, state)
        && (!reserving(before, state) || (started(track, state) && !outside(before)))
}

/// Track が今、自分の区画を持っているか。作業を始めた Track と、予約しているリファクタの Track。
fn holding(track: &Track, state: &StoredState) -> bool {
    !track.lanes.is_empty()
        && !released(track)
        && (started(track, state) || reserving(track, state))
}

/// 企画と区画ごとの、今の持ち主。
pub(super) type Holders<'a> = HashMap<(&'a ProjectId, &'a str), &'a Track>;

/// 今の持ち主を求める。同じ区画を2つの Track が持っていれば、作業を始めた Track、先に作った Track の順に
/// 持ち主とする。古いリファクタをあとから採用しても、もう動いている作業から区画を取らない（#845）。
pub(super) fn holders(state: &StoredState) -> Holders<'_> {
    let mut holding: Vec<&Track> = state.tracks.iter().filter(|t| holding(t, state)).collect();
    holding.sort_by_cached_key(|t| (!started(t, state), t.created_at, t.id.0.clone()));
    let mut map: Holders<'_> = HashMap::new();
    for track in holding {
        for lane in &track.lanes {
            map.entry((&track.project, lane.as_str())).or_insert(track);
        }
    }
    map
}

/// `track` の区画のうち、ほかの Track が持っているもの（区画の順）。
pub(super) fn blockers(track: &Track, holders: &Holders<'_>) -> Vec<LaneHolder> {
    track
        .lanes
        .iter()
        .filter_map(|lane| {
            let holder = holders.get(&(&track.project, lane.as_str()))?;
            (holder.id != track.id).then(|| LaneHolder {
                lane: lane.clone(),
                track: holder.id.clone(),
                title: holder.title.clone(),
            })
        })
        .collect()
}

/// `track` の作業を始める頼みが、区画がふさがっていて待つことになるか。`lanes` は、頼みに書いた区画（書いていなければ、
/// Track の区画のまま）。
pub(super) fn busy(state: &StoredState, track: &Track, lanes: Option<&[String]>) -> bool {
    let mut asked = track.clone();
    if let Some(lanes) = lanes {
        asked.lanes = lanes.to_vec();
    }
    !blockers(&asked, &holders(state)).is_empty()
}

/// 前の Track `before` が、`track` の区画を手放したか。同じ区画を持ち、Done の列に入ったかしまった。
pub(super) fn frees(before: &Track, track: &Track) -> bool {
    before.lanes.iter().any(|lane| track.lanes.contains(lane)) && released(before)
}

/// カードに出す区画のロックの状態。区画を持たず、待ってもいなければ `None`。
pub(super) fn card_lock(track: &Track, holders: &Holders<'_>) -> Option<LaneLock> {
    if track.lanes.is_empty() || released(track) {
        return None;
    }
    let held: Vec<String> = track
        .lanes
        .iter()
        .filter(|lane| {
            holders
                .get(&(&track.project, lane.as_str()))
                .is_some_and(|holder| holder.id == track.id)
        })
        .cloned()
        .collect();
    let waiting = blockers(track, holders);
    if held.is_empty() && waiting.is_empty() {
        return None;
    }
    Some(LaneLock { held, waiting })
}

impl Service {
    /// dot が作業を始める前に、区画を決める。`lanes` があれば Track の区画を書き換える。区画がほかの
    /// Track に持たれていれば、持ち主を前の Track にし、`prompt` で自動で始める設定にして、待たせた結果を
    /// 返す（作業は始めない）。`approved` は、利用者が1件ずつ許可した頼みか。区画が空いていれば `None` を返す。bot の停止中は断る。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn claim_lanes(
        &self,
        id: &TrackId,
        lanes: Option<&[String]>,
        prompt: &str,
        approved: bool,
    ) -> Result<Option<Value>, ApiError> {
        let mut inner = lock(&self.inner);
        // 停止も `inner` の内側でフェンスを閉じるので、停止が先なら区画も待ちの設定も書かない（#877）。
        if !self.bot_running() {
            return Err(super::bot_control::fenced());
        }
        let state = inner.store.state()?;
        let mut track = state
            .tracks
            .iter()
            .find(|t| &t.id == id && t.archived_at.is_none())
            .cloned()
            .ok_or_else(|| super::not_found(format!("Track {id}")))?;
        let mut changed = false;
        if let Some(lanes) = lanes
            && track.lanes != lanes
        {
            track.lanes = lanes.to_vec();
            changed = true;
        }
        let blockers = blockers(&track, &holders(&state));
        if !blockers.is_empty() {
            for blocker in &blockers {
                if !track.after.contains(&blocker.track)
                    && !track_order::reaches(&state, &blocker.track, &track.id)
                {
                    track.after.push(blocker.track.clone());
                }
            }
            track.auto_start = Some(AutoStart {
                prompt: Some(prompt.to_string()),
                started: None,
            });
            changed = true;
        }
        if changed {
            let now = self.clock.now();
            track.updated_at = now;
            self.record(&mut inner, now, DeckEvent::TrackUpdated(track.clone()))?;
        }
        if blockers.is_empty() {
            return Ok(None);
        }
        // 採用していない Track は、自動の開始も採用されてからになる（#845）。利用者が1件ずつ許可した頼みは、採用を見ない。
        let held = track_order::not_startable(&track, &state).filter(|_| !approved);
        let start = match held {
            None => "この指示で自動で始める".to_owned(),
            Some(held) => format!(
                "この指示を残して待つが、空いただけでは始まらない。{}",
                held.alone()
            ),
        };
        let busy: Vec<String> = blockers
            .iter()
            .map(|b| format!("{}（「{}」）", b.lane, b.title))
            .collect();
        Ok(Some(json!({
            "status": "waiting",
            "track": track.id,
            "lanes": track.lanes,
            "holders": blockers,
            "message": format!(
                "区画 {} がほかの Track で使われているので、まだ始めていない。持っている Track が Done の列に入るかしまわれたら、{start}（モデル・推論の強さ・ホストは企画の設定か既定になる）",
                busy.join("、")
            ),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn track(id: &str, issue: u32, lanes: &[&str], created: i64) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: format!("Track {id}"),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            links: vec![TrackLink {
                item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(issue))),
                origin: LinkOrigin::Auto,
            }],
            created_at: at(created),
            updated_at: at(created),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: lanes.iter().map(|l| (*l).to_string()).collect(),
            model: None,
        }
    }

    fn work(issue: u32, pr: Option<PrState>) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: "W".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            pr: pr.map(|state| PrRef {
                number: issue * 10,
                url: String::new(),
                state,
                head_sha: None,
                ci: None,
                origin: None,
            }),
            updated_at: None,
        }
    }

    fn bound(track: &str, session: &str) -> WorkBinding {
        WorkBinding {
            target: BindingTarget::Track(TrackId(track.into())),
            session: SessionId(session.into()),
        }
    }

    fn state(
        tracks: Vec<Track>,
        works: Vec<WorkSummary>,
        bindings: Vec<WorkBinding>,
    ) -> StoredState {
        StoredState {
            tracks,
            works,
            bindings,
            ..StoredState::default()
        }
    }

    #[test]
    fn lane_names_are_normalized_and_checked() {
        let lanes = checked_lanes(&[
            " Tracks ".into(),
            "api".into(),
            "tracks".into(),
            "store.schema".into(),
        ])
        .unwrap();
        assert_eq!(lanes, ["tracks", "api", "store.schema"]);
        assert!(checked_lanes(&["".into()]).is_err());
        assert!(checked_lanes(&["a b".into()]).is_err());
        let many: Vec<String> = (0..=MAX_LANES).map(|n| format!("l{n}")).collect();
        assert!(checked_lanes(&many).is_err());
    }

    #[test]
    fn a_started_track_holds_its_lanes_until_it_enters_done() {
        let a = track("a", 1, &["tracks", "api"], 0);
        let b = track("b", 2, &["api"], 1);
        // 始めていない Track は持たない。
        let s = state(vec![a.clone(), b.clone()], vec![work(1, None)], vec![]);
        assert!(holders(&s).is_empty());

        // a を始めると、a が tracks と api を持ち、b は api を待つ。
        let s = state(
            vec![a.clone(), b.clone()],
            vec![work(1, Some(PrState::Draft))],
            vec![bound("a", "s1")],
        );
        let h = holders(&s);
        assert_eq!(h.len(), 2);
        let waits = blockers(&b, &h);
        assert_eq!(waits.len(), 1);
        assert_eq!(waits[0].lane, "api");
        assert_eq!(waits[0].track, a.id);
        assert_eq!(
            card_lock(&a, &h),
            Some(LaneLock {
                held: vec!["tracks".into(), "api".into()],
                waiting: vec![],
            })
        );
        assert_eq!(card_lock(&b, &h).unwrap().waiting, waits);

        // 契約 PR のように途中で PR を merge しても、close しても、Track が Done に入るまでは持つ（#50）。
        for pr in [PrState::Merged, PrState::Closed] {
            let s = state(
                vec![a.clone(), b.clone()],
                vec![work(1, Some(pr))],
                vec![bound("a", "s1")],
            );
            assert_eq!(holders(&s).len(), 2, "{pr:?}");
            assert!(!frees(&a, &b), "{pr:?}");
        }

        // Done の列に入るか、しまうと手放す。PR の状態によらない。
        let mut done = a.clone();
        done.column = Column::Done;
        let mut archived = a.clone();
        archived.archived_at = Some(at(9));
        for (ended, pr) in [
            (&done, Some(PrState::Open)),
            (&done, None),
            (&archived, Some(PrState::Draft)),
        ] {
            let s = state(
                vec![ended.clone(), b.clone()],
                vec![work(1, pr)],
                vec![bound("a", "s1")],
            );
            assert!(holders(&s).is_empty());
            assert!(frees(ended, &b));
            assert_eq!(card_lock(ended, &holders(&s)), None);
        }

        // 手で Done から出した Track（`done:manual` の印）は、Done の列にないので、また持つ。
        let mut reopened = done.clone();
        reopened.column = Column::InProgress;
        super::super::tracks::mark_manual_move(Column::Done, &mut reopened);
        assert!(reopened.tags.iter().any(|t| t.0 == "done:manual"));
        let s = state(
            vec![reopened, b.clone()],
            vec![work(1, Some(PrState::Merged))],
            vec![bound("a", "s1")],
        );
        assert_eq!(blockers(&b, &holders(&s))[0].track, a.id);
    }

    #[test]
    fn the_earlier_track_owns_a_lane_both_started_and_chat_sessions_do_not_hold() {
        let a = track("a", 1, &["api"], 5);
        let b = track("b", 2, &["api"], 1);
        let s = state(
            vec![a.clone(), b.clone()],
            vec![],
            vec![bound("a", "s1"), bound("b", "s2")],
        );
        let h = holders(&s);
        assert_eq!(h[&(&b.project, "api")].id, b.id);
        assert_eq!(blockers(&a, &h)[0].track, b.id);

        // 会話のセッションの紐づけは、作業を始めたことにしない。
        let mut chat = state(vec![a.clone()], vec![], vec![bound("a", "chat")]);
        chat.sessions.push(AgentSession {
            id: SessionId("chat".into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Chat),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state: SessionState::Idle,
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
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        });
        assert!(holders(&chat).is_empty());
    }

    #[test]
    fn a_refactor_issue_takes_its_lanes_from_labels_and_reserves_them_before_starting() {
        let tags =
            |names: &[&str]| -> Vec<Tag> { names.iter().map(|n| Tag((*n).into())).collect() };
        assert_eq!(
            lanes_from_tags(&tags(&[
                "lane:Dot",
                "bug",
                "lane:a b",
                "lane:dot",
                "lane:store.schema"
            ])),
            ["dot", "store.schema"]
        );
        // ラベルに区画があっても、リファクタでなければ自動では始めない。
        let (lanes, auto) = from_labels(&tags(&["lane:dot"]));
        assert_eq!(lanes, ["dot"]);
        assert_eq!(auto, None);
        assert_eq!(from_labels(&tags(&["refactor"])), (vec![], None));
        let (lanes, auto) = from_labels(&tags(&["refactor", "lane:dot"]));
        assert_eq!(lanes, ["dot"]);
        let auto = auto.unwrap();
        assert_eq!(auto.prompt.as_deref(), Some(REFACTOR_PROMPT));
        assert_eq!(auto.started, None);

        // a が先に区画 dot を持っていれば、リファクタの r は a を待つ。a より後に作った b は、a が手放した
        // あと、始めていないリファクタの r を待つ。
        let a = track("a", 1, &["dot"], 0);
        let mut r = track("r", 2, &["dot"], 1);
        r.tags = tags(&["refactor", "lane:dot"]);
        (r.lanes, r.auto_start) = from_labels(&r.tags);
        let b = track("b", 3, &["dot"], 2);
        let tracks = vec![a.clone(), r.clone(), b.clone()];
        let s = state(tracks.clone(), vec![work(2, None)], vec![bound("a", "s1")]);
        let h = holders(&s);
        assert_eq!(blockers(&r, &h)[0].track, a.id);
        assert_eq!(blockers(&b, &h)[0].track, a.id);
        // a の PR が merge されただけでは、まだ a が持つ。Done に入ると r が持つ。
        let s = state(
            tracks.clone(),
            vec![work(1, Some(PrState::Merged)), work(2, None)],
            vec![bound("a", "s1")],
        );
        assert_eq!(blockers(&r, &holders(&s))[0].track, a.id);
        let mut a_done = a.clone();
        a_done.column = Column::Done;
        let s = state(
            vec![a_done.clone(), r.clone(), b.clone()],
            vec![work(1, Some(PrState::Merged)), work(2, None)],
            vec![bound("a", "s1")],
        );
        let h = holders(&s);
        assert!(blockers(&r, &h).is_empty(), "r は始められる");
        assert_eq!(blockers(&b, &h)[0].track, r.id);
        assert_eq!(card_lock(&r, &h).unwrap().held, ["dot"]);

        // リファクタの Track も、Done に入ると区画を手放す。
        let mut r_done = r;
        r_done.column = Column::Done;
        let s = state(
            vec![a_done, r_done, b],
            vec![
                work(1, Some(PrState::Merged)),
                work(2, Some(PrState::Merged)),
            ],
            vec![bound("a", "s1")],
        );
        assert!(holders(&s).is_empty());
    }

    /// 古いリファクタをあとから採用しても、もう動いている作業が Done に入るまで、区画の持ち主は変わらない（#845）。
    #[test]
    fn an_older_refactor_adopted_later_waits_for_the_work_that_already_started() {
        let mut r = track("r", 1, &["dot"], 0);
        r.tags = vec![Tag("refactor".into()), Tag("lane:dot".into())];
        (r.lanes, r.auto_start) = from_labels(&r.tags);
        r.column = Column::Idea;
        let mut a = track("a", 2, &["dot"], 1);
        let owner = |r: &Track, a: &Track, bindings: Vec<WorkBinding>| {
            let works = vec![work(1, None), work(2, None)];
            let s = state(vec![r.clone(), a.clone()], works, bindings);
            holders(&s).values().next().map(|t| t.id.0.clone())
        };
        let begun = || vec![bound("a", "s1")];
        assert_eq!(owner(&r, &a, vec![]), None, "Idea の間は取っておかない");
        assert_eq!(owner(&r, &a, begun()).as_deref(), Some("a"));
        r.column = Column::Todo;
        assert_eq!(owner(&r, &a, begun()).as_deref(), Some("a"));
        a.column = Column::Done;
        assert_eq!(owner(&r, &a, begun()).as_deref(), Some("r"));
    }

    /// 停止のあとに届いた開始は、区画も待ちの設定も書かずに断る（#877）。
    #[test]
    fn a_paused_bot_claims_no_lanes() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let mine = track("t1", 1, &[], 0);
        {
            let mut inner = lock(&service.inner);
            let event = DeckEvent::TrackUpdated(mine.clone());
            service.record(&mut inner, at(0), event).unwrap();
        }
        let lanes = ["store".to_string()];
        let claim = || service.claim_lanes(&mine.id, Some(&lanes), "始める", false);
        let saved = || {
            let tracks = lock(&service.inner).store.state().unwrap().tracks;
            tracks.into_iter().find(|t| t.id == mine.id).unwrap().lanes
        };
        service.bot_test_pause_now();
        let refused = claim().unwrap_err().message;
        assert!(refused.starts_with("bot_pause_fenced"), "{refused}");
        assert!(saved().is_empty());
        service.bot_drive().unwrap();
        service.bot_test_command(BotOperation::Resume);
        assert_eq!(claim().unwrap(), None);
        assert_eq!(saved(), lanes);
    }
}
