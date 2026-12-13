//! 区画のロック。同じ区画を触る作業を、同時に1つだけ走らせる。
//!
//! - Track は作業で触る区画（[`Track::lanes`]、企画のリポジトリの区画の表にある名前）を持つ。
//!   統括の dot が `create_track` か `start_track_session` で書く。
//! - 作業を始めた Track（Deck が作業のセッションを紐づけたか、自動で始めた）は、終わるまで自分の区画を
//!   持つ。終わったとは、PR が merge か close されたこと、PR がなければ Done の列に入ったこと、しまったこと。
//! - 区画はどれも同時に1つの Track だけが持てる。共有の区画（`api`、`store.schema`、`docs`、`ci`）も同じ。
//!   同じ区画を2つの Track が持っているとき（区画を書く前に両方を始めた、など）は、先に作った Track を
//!   持ち主とする。
//! - dot が作業を始めるとき、区画がほかの Track に持たれていれば始めない。持ち主の Track を前の Track
//!   （[`Track::after`]）にして、自動で始める設定（[`Track::auto_start`]）にする（[`Service::claim_lanes`]）。
//! - 自動で始めるときも、区画が空いているかを確かめる（`track_order.rs` の `ready_to_start`）。区画を
//!   待っている前の Track は、PR が close されても終わったものとする（ロックが外れる）。
//! - ロックは保存しない。読むたびに Track・紐づけ・作業から計算する。

use std::collections::HashMap;

use deck_api::*;
use deck_store::StoredState;
use serde_json::{Value, json};

use super::tracks::linked_pr;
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

/// ロックを外すかを決める PR。Track につないだ PR がなければ、Track の Issue の作業の PR。
fn lock_pr<'a>(track: &Track, works: &'a [WorkSummary]) -> Option<&'a PrRef> {
    linked_pr(track, works).or_else(|| {
        let issues: Vec<&GitHubItem> = track
            .links
            .iter()
            .filter_map(|link| match &link.item {
                TrackItem::Issue(item) => Some(item),
                TrackItem::Pr(_) | TrackItem::Doc(_) => None,
            })
            .collect();
        works
            .iter()
            .filter(|w| w.work.project == track.project)
            .filter(|w| issues.contains(&&GitHubItem::new(w.work.repo.clone(), w.work.issue)))
            .filter_map(|w| w.pr.as_ref())
            .max_by_key(|pr| {
                (
                    matches!(pr.state, PrState::Open | PrState::Draft),
                    pr.number,
                )
            })
    })
}

/// Track が区画を手放したか。しまったか、Done の列にあるか、PR が merge か close された。
pub(super) fn released(track: &Track, works: &[WorkSummary]) -> bool {
    track.archived_at.is_some()
        || track.column == Column::Done
        || lock_pr(track, works)
            .is_some_and(|pr| matches!(pr.state, PrState::Merged | PrState::Closed))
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

/// リファクタの Issue に付けるラベル。このラベルの Track は、始める前から区画を取っておく。
pub(super) const REFACTOR_TAG: &str = "refactor";

/// Issue のラベルで区画を書くときの前置き（`lane:dot` なら区画 `dot`）。
const LANE_TAG_PREFIX: &str = "lane:";

/// リファクタの Track を自動で始めるときの指示。Issue の本文に、区画・理由・決まりが書いてある。
pub(super) const REFACTOR_PROMPT: &str = "この Track の Issue に書いた区画のリファクタをしてください。\
     決まり：動きを変えない。リポジトリの検査（CI と同じもの）が通る。区画の外のファイルは触らない。\
     区画のファイルを分けたり動かしたりしたときは、リポジトリの区画の表（`docs/lanes.md`）の、この区画の行も直してください（この行は区画の外でも直してよい）。";

/// リファクタの Track か。区画を取っておくので、ほかの Track はその区画で待つ。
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
/// ラベル）なら、区画が空きしだい自動で始める。
pub(super) fn from_labels(tags: &[Tag]) -> (Vec<String>, Option<AutoStart>) {
    let lanes = lanes_from_tags(tags);
    let auto_start =
        (!lanes.is_empty() && tags.iter().any(|tag| tag.0 == REFACTOR_TAG)).then(|| AutoStart {
            prompt: Some(REFACTOR_PROMPT.to_owned()),
            started: None,
        });
    (lanes, auto_start)
}

/// Track が今、自分の区画を持っているか。作業を始めた Track と、リファクタの Track（始める前から）。
fn holding(track: &Track, state: &StoredState) -> bool {
    !track.lanes.is_empty()
        && (started(track, state) || refactor(track))
        && !released(track, &state.works)
}

/// 企画と区画ごとの、今の持ち主。
pub(super) type Holders<'a> = HashMap<(&'a ProjectId, &'a str), &'a Track>;

/// 今の持ち主を求める。同じ区画を2つの Track が持っていれば、先に作った Track を持ち主とする。
pub(super) fn holders(state: &StoredState) -> Holders<'_> {
    let mut holding: Vec<&Track> = state.tracks.iter().filter(|t| holding(t, state)).collect();
    holding.sort_by(|a, b| (a.created_at, &a.id.0).cmp(&(b.created_at, &b.id.0)));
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

/// 前の Track `before` が、`track` の区画を手放したか。同じ区画を持ち、PR が merge か close された。
pub(super) fn frees(before: &Track, track: &Track, works: &[WorkSummary]) -> bool {
    before.lanes.iter().any(|lane| track.lanes.contains(lane)) && released(before, works)
}

/// カードに出す区画のロックの状態。区画を持たず、待ってもいなければ `None`。
pub(super) fn card_lock(
    track: &Track,
    state: &StoredState,
    holders: &Holders<'_>,
) -> Option<LaneLock> {
    if track.lanes.is_empty() || released(track, &state.works) {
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
    /// 返す（作業は始めない）。区画が空いていれば `None` を返す。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn claim_lanes(
        &self,
        id: &TrackId,
        lanes: Option<&[String]>,
        prompt: &str,
    ) -> Result<Option<Value>, ApiError> {
        let mut inner = lock(&self.inner);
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
                "区画 {} がほかの Track で使われているので、まだ始めていない。持っている Track の PR が merge か close されたら、この指示で自動で始める（モデルと推論の強さは企画の設定か既定になる）",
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
    fn a_started_track_holds_its_lanes_until_the_pr_is_merged_or_closed() {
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
            card_lock(&a, &s, &h),
            Some(LaneLock {
                held: vec!["tracks".into(), "api".into()],
                waiting: vec![],
            })
        );
        assert_eq!(card_lock(&b, &s, &h).unwrap().waiting, waits);

        // PR が merge か close されると、手放す。
        for done in [PrState::Merged, PrState::Closed] {
            let s = state(
                vec![a.clone(), b.clone()],
                vec![work(1, Some(done))],
                vec![bound("a", "s1")],
            );
            assert!(holders(&s).is_empty(), "{done:?}");
            assert!(frees(&a, &b, &s.works));
        }

        // PR のない Track は、Done の列に入るか、しまうと手放す。
        let mut done = a.clone();
        done.column = Column::Done;
        assert!(
            holders(&state(
                vec![done, b.clone()],
                vec![],
                vec![bound("a", "s1")]
            ))
            .is_empty()
        );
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
        let b = track("b", 3, &["dot"], 2);
        let tracks = vec![a.clone(), r.clone(), b.clone()];
        let s = state(tracks.clone(), vec![], vec![bound("a", "s1")]);
        let h = holders(&s);
        assert_eq!(blockers(&r, &h)[0].track, a.id);
        assert_eq!(blockers(&b, &h)[0].track, a.id);
        let s = state(
            tracks.clone(),
            vec![work(1, Some(PrState::Merged))],
            vec![bound("a", "s1")],
        );
        let h = holders(&s);
        assert!(blockers(&r, &h).is_empty(), "r は始められる");
        assert_eq!(blockers(&b, &h)[0].track, r.id);
        assert_eq!(card_lock(&r, &s, &h).unwrap().held, ["dot"]);

        // リファクタの PR が merge されると、区画を手放す。
        let s = state(
            tracks,
            vec![
                work(1, Some(PrState::Merged)),
                work(2, Some(PrState::Merged)),
            ],
            vec![bound("a", "s1")],
        );
        assert!(holders(&s).is_empty());
    }
}
