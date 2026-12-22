//! 契約の式で決められなかった計測の結果（「人が決める」）を、利用者の判断待ちに出す（#205）。
//!
//! 結果1件に判断待ちを1つ開く。ID は結果の再送の鍵から決まるので、同じ結果を送り直しても増えない。
//! 同じ候補を計り直したら、前の結果の判断待ちは失効させる（最新の結果だけを決めればよい）。
//!
//! 答え（採る・捨てる）は判断待ちに残り、結果の一覧を読むときに添える（[`MeasurementAsk`]）。残した結果の
//! 行は書き直さず、判定の「人が決める」も変えない。答えは記録だけで、コードや Track には何もしない。

use deck_api::{
    ApiError, AttentionAnswer, AttentionId, AttentionItem, AttentionKind, AttentionStatus,
    DeckEvent, GitHubItem, IdeaId, IdempotencyKey, MeasurementAsk, MeasurementResult,
    MeasurementTarget, MeasurementVerdict, TimeoutDefault, Track, TrackId, TrackItem, WorkRef,
};
use deck_store::{StoreError, StoredState};
use sha2::{Digest, Sha256};

use super::super::attention_stale::unneeded;
use super::super::attention_timeout::superseded;
use super::super::cloud::invisible;
use super::super::{Service, internal, invalid, lock};
use super::results::Line;

/// 計測の結果の判断待ちの ID の頭。
const PREFIX: &str = "measurement:";

/// 選択肢。並びは [`verdict_of`] と合わせる。
const OPTIONS: [&str; 2] = ["採る", "捨てる"];

/// 計測の結果の判断待ちか。
pub(in crate::service) fn is_measurement_ask(id: &AttentionId) -> bool {
    id.0.starts_with(PREFIX)
}

/// 文章の答えは断る。採るか捨てるかを結果に添えられないため。
pub(in crate::service) fn check_measurement_answer(
    item: &AttentionItem,
    answer: &AttentionAnswer,
) -> Result<(), ApiError> {
    if is_measurement_ask(&item.id) && matches!(answer, AttentionAnswer::Text(_)) {
        return Err(invalid("計測の結果には「採る」か「捨てる」で答える"));
    }
    Ok(())
}

/// 結果の判断待ちの ID（`measurement:<track か idea>:<鍵の要約>:<付けた先の ID>`）。再送の鍵は長さも文字も
/// 自由なので、要約して使う。付けた先は、作業が終わったときに閉じるため（[`asked_track`]）に入れる。
fn ask_id(target: &MeasurementTarget, key: &IdempotencyKey) -> AttentionId {
    let digest = Sha256::digest(key.0.as_bytes());
    let short: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
    AttentionId(match target {
        MeasurementTarget::Track(id) => format!("{PREFIX}track:{short}:{}", id.0),
        MeasurementTarget::Idea(id) => format!("{PREFIX}idea:{short}:{}", id.0),
    })
}

impl Line {
    fn ask_id(&self) -> AttentionId {
        ask_id(&self.result.target, &self.key)
    }
}

/// 判断待ちの ID から、結果を付けた先。
fn target_of(id: &AttentionId) -> Option<MeasurementTarget> {
    let mut parts = id.0.strip_prefix(PREFIX)?.splitn(3, ':');
    let (kind, _, target) = (parts.next()?, parts.next()?, parts.next()?);
    match kind {
        "track" => Some(MeasurementTarget::Track(TrackId(target.to_owned()))),
        "idea" => Some(MeasurementTarget::Idea(IdeaId(target.to_owned()))),
        _ => None,
    }
}

/// Track に付けた結果の判断待ちなら、その Track。
pub(in crate::service) fn asked_track(id: &AttentionId) -> Option<TrackId> {
    match target_of(id)? {
        MeasurementTarget::Track(track) => Some(track),
        MeasurementTarget::Idea(_) => None,
    }
}

/// Idea に付けた結果の判断待ちなら、その Idea。
pub(in crate::service) fn asked_idea(id: &AttentionId) -> Option<IdeaId> {
    match target_of(id)? {
        MeasurementTarget::Idea(idea) => Some(idea),
        MeasurementTarget::Track(_) => None,
    }
}

/// 1件を残したあとに、判断待ちをどうするか。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Plan {
    /// 失効させる、同じ候補の前の結果の判断待ち（残した順）。開いているものだけを閉じる。
    stale: Vec<AttentionId>,
    /// まだなければ開く判断待ちと、その結果。
    open: Option<(AttentionId, MeasurementResult)>,
}

/// `key` の結果を残したあとの [`Plan`]。もっと新しい結果が同じ候補にあれば、何もしない（古い結果の
/// 再送で、新しい判断待ちを閉じない）。
pub(super) fn plan(lines: &[Line], key: &IdempotencyKey) -> Option<Plan> {
    let at = lines.iter().position(|line| &line.key == key)?;
    let result = &lines[at].result;
    let same = |line: &&Line| {
        line.result.target == result.target && line.result.candidate == result.candidate
    };
    if lines[at + 1..].iter().any(|line| same(&line)) {
        return None;
    }
    let undecided = |line: &&Line| line.result.verdict == MeasurementVerdict::Exception;
    Some(Plan {
        stale: lines[..at]
            .iter()
            .filter(same)
            .filter(undecided)
            .map(Line::ask_id)
            .collect(),
        open: undecided(&&lines[at]).then(|| (lines[at].ask_id(), result.clone())),
    })
}

/// 答えの、採る・捨てる。取り下げと、まだの答えは `None`。
fn verdict_of(item: &AttentionItem) -> Option<MeasurementVerdict> {
    match item.answer.as_ref()? {
        AttentionAnswer::Choice(choice) => match choice.indexes.as_slice() {
            [0] => Some(MeasurementVerdict::Accept),
            [1] => Some(MeasurementVerdict::Reject),
            _ => None,
        },
        _ => None,
    }
}

/// 問いの文に入れる、ほかで決めた名前（候補・題・測るもの）。改行と見えない文字を空白にし、かぎかっこを
/// 替えて、Deck が書いた文と見分けられるようにする。
fn quoted(text: &str) -> String {
    let shown: String = text
        .chars()
        .map(|c| match c {
            '「' => '『',
            '」' => '』',
            c if invisible(c) => ' ',
            c => c,
        })
        .collect();
    shown.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 問いの文。候補の名前と、決められなかった理由、値を1つにまとめる。
fn ask_text(result: &MeasurementResult, place: &str) -> String {
    let reasons: Vec<_> = result.reasons.iter().map(|r| r.label()).collect();
    // 平均は、画面と CLI と同じく有効数字9桁に丸める。
    let mean = format!("{:.8e}", result.value)
        .parse()
        .unwrap_or(result.value);
    let numbers = match &result.contract {
        Some(attached) => {
            let c = &attached.contract;
            format!(
                "「{}」は平均 {mean}（基準 {} → 目標 {}）",
                quoted(&c.metric),
                c.baseline,
                c.target
            )
        }
        None => format!("平均は {mean}"),
    };
    format!(
        "{place}の計測の候補「{}」を採りますか。{}ので、契約の式では決められませんでした。{numbers}。",
        quoted(&result.candidate),
        reasons.join("、"),
    )
}

/// Idea の呼び名に使う、本文の頭の文字数。
const IDEA_NAME_CHARS: usize = 40;

/// Idea の呼び名。本文の1行目の頭。
fn idea_name(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default();
    let mut name: String = line.chars().take(IDEA_NAME_CHARS).collect();
    if name.len() < line.len() {
        name.push('…');
    }
    name
}

/// Track の Issue の作業。判断待ちを企画に結び付けるために入れる。
fn work_of(state: &StoredState, track: &Track) -> Option<WorkRef> {
    let is_linked = |work: &WorkRef| {
        let issue = TrackItem::Issue(GitHubItem::new(work.repo.clone(), work.issue));
        work.project == track.project && track.links.iter().any(|link| link.item == issue)
    };
    let mut works = state.works.iter().map(|w| &w.work);
    works.find(|work| is_linked(work)).cloned()
}

impl Service {
    /// `key` の結果を残したあとに、判断待ちを開く・失効させる。同じ鍵の再送でも呼び、前に開けなかった
    /// ものはここで開く。計測の記録と本体のロックを持たずに呼ぶ。
    pub(super) fn settle_measurement_ask(
        &self,
        target: &MeasurementTarget,
        key: &IdempotencyKey,
    ) -> Result<(), ApiError> {
        let idea = match target {
            MeasurementTarget::Idea(id) => Some(self.get_idea(id)?),
            MeasurementTarget::Track(_) => None,
        };
        // 計測の記録のロックは、判断待ちを残し終わるまで持つ。先に放すと、同じ候補の計り直しが間に入り、
        // 古い結果の判断待ちをあとから開いてしまう。2つのロックは、いつも計測の記録、本体の順に取る。
        let measurements = lock(&self.measurements);
        let Some(Plan { stale, open }) = measurements.results.plan(key)? else {
            return Ok(());
        };
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let mut events = Vec::new();
        let mut replaces = None;
        for id in stale {
            if status_of(inner.store.attention(&id))? == Some(AttentionStatus::Open) {
                events.push(superseded(&id, now));
                replaces = Some(id);
            }
        }
        if let Some((id, result)) = open
            && status_of(inner.store.attention(&id))?.is_none()
        {
            let state = inner.store.state()?;
            let (place, work) = match (&result.target, &idea) {
                (MeasurementTarget::Track(id), _) => {
                    let track = state.tracks.iter().find(|t| &t.id == id);
                    (
                        track.map_or_else(
                            || format!("Track {}", id.0),
                            |track| format!("作業「{}」", quoted(&track.title)),
                        ),
                        track.and_then(|track| work_of(&state, track)),
                    )
                }
                (_, Some(idea)) => (format!("Idea「{}」", quoted(&idea_name(&idea.text))), None),
                (MeasurementTarget::Idea(id), None) => (format!("Idea {}", id.0), None),
            };
            events.push(DeckEvent::AttentionOpened(AttentionItem {
                id,
                kind: AttentionKind::Decision,
                status: AttentionStatus::Open,
                ask: ask_text(&result, &place),
                options: OPTIONS.map(str::to_owned).to_vec(),
                multi_select: false,
                // 式で決められなかったので、Deck は推さない。
                recommended: None,
                work,
                session: None,
                permission: None,
                answer: None,
                created_at: now,
                resolved_at: None,
                // 採るかは利用者だけが決めるので、期限なしで待つ。
                deadline: None,
                on_timeout: TimeoutDefault::Hold,
                premise: None,
                replaces,
                resolution: None,
                risk: None,
                high_impact: None,
                by_policy: None,
                reversal: None,
                display: None,
            }));
        }
        if !events.is_empty() {
            self.record_all(&mut inner, now, events)?;
        }
        Ok(())
    }

    /// 消した Idea に付けた結果の判断待ちを閉じる。閉じられなくても、Idea を消したことは変わらない。結果を
    /// 残すのと重なって、このあとに開いたものは、定期整理（`attention_stale.rs`）が閉じる。
    pub(in crate::service) fn close_measurement_asks_of(&self, idea: &IdeaId) {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let closed = inner.store.state().and_then(|state| {
            let gone = Some(MeasurementTarget::Idea(idea.clone()));
            let asks = state.open_attention.iter().map(|item| &item.id);
            let events: Vec<_> = asks
                .filter(|id| target_of(id) == gone)
                .map(|id| unneeded(id, "Idea が消された", now))
                .collect();
            match events.is_empty() {
                true => Ok(()),
                false => self.record_all(&mut inner, now, events),
            }
        });
        if let Err(error) = closed {
            eprintln!("deck-service: 消した Idea の計測の判断待ちを閉じられない: {error}");
        }
    }

    /// 「人が決める」の結果に、判断待ちとその答えを添える。判断待ちを出す前の版が残した結果には付かない。
    pub(super) fn with_measurement_asks(
        &self,
        lines: Vec<Line>,
    ) -> Result<Vec<MeasurementResult>, ApiError> {
        let inner = lock(&self.inner);
        let mut results = Vec::with_capacity(lines.len());
        for line in lines {
            let id = line.ask_id();
            let mut result = line.result;
            if result.verdict == MeasurementVerdict::Exception {
                result.ask = match inner.store.attention(&id) {
                    Ok(item) => Some(MeasurementAsk {
                        decided: verdict_of(&item),
                        resolved_at: item.resolved_at,
                        status: item.status,
                        attention: item.id,
                    }),
                    Err(StoreError::NotFound) => None,
                    Err(error) => return Err(internal(error)),
                };
            }
            results.push(result);
        }
        Ok(results)
    }
}

/// 判断待ちの今の状態。なければ `None`。
fn status_of(
    found: Result<AttentionItem, StoreError>,
) -> Result<Option<AttentionStatus>, StoreError> {
    match found {
        Ok(item) => Ok(Some(item.status)),
        Err(StoreError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{MeasuredBy, MeasurementReason, Timestamp};

    fn line(key: &str, candidate: &str, verdict: MeasurementVerdict) -> Line {
        let at = Timestamp::from_unix_secs(1).unwrap();
        Line {
            v: 1,
            key: IdempotencyKey(key.into()),
            result: MeasurementResult {
                target: MeasurementTarget::Track(TrackId("t".into())),
                candidate: candidate.into(),
                samples: vec![1.0],
                value: 298.0 / 3.0,
                measured_at: at,
                measured_by: MeasuredBy::Bot,
                recorded_at: at,
                contract: None,
                verdict,
                reasons: vec![MeasurementReason::NoContract],
                ask: None,
            },
        }
    }

    fn id(key: &str) -> AttentionId {
        ask_id(
            &MeasurementTarget::Track(TrackId("t".into())),
            &IdempotencyKey(key.into()),
        )
    }

    #[test]
    fn only_the_latest_result_of_a_candidate_is_asked() {
        use MeasurementVerdict::{Accept, Exception};
        let lines = vec![
            line("a1", "a", Exception),
            line("b1", "b", Exception),
            line("a2", "a", Exception),
            line("b2", "b", Accept),
        ];
        let plan_of = |lines: &[Line], key: &str| plan(lines, &IdempotencyKey(key.into()));
        let first = plan_of(&lines[..1], "a1").unwrap();
        assert_eq!(first.stale, []);
        assert_eq!(first.open.unwrap().0, id("a1"));
        let again = plan_of(&lines, "a2").unwrap();
        assert_eq!(again.stale, [id("a1")]);
        assert_eq!(again.open.unwrap().0, id("a2"));
        // 計り直して式で決まったら、前の判断待ちだけを閉じる。
        let settled = plan_of(&lines, "b2").unwrap();
        assert_eq!((settled.stale, settled.open), (vec![id("b1")], None));
        // 古い結果の再送と、知らない鍵では何もしない。
        assert_eq!(plan_of(&lines, "a1"), None);
        assert_eq!(plan_of(&lines, "nope"), None);
    }

    #[test]
    fn the_id_keeps_what_was_measured() {
        let key = IdempotencyKey("k:1".into());
        for target in [
            MeasurementTarget::Track(TrackId("t:1".into())),
            MeasurementTarget::Idea(IdeaId("i".into())),
        ] {
            let id = ask_id(&target, &key);
            assert!(is_measurement_ask(&id));
            assert_eq!(target_of(&id), Some(target));
        }
        assert_eq!(asked_track(&id("a")), Some(TrackId("t".into())));
        assert_eq!(asked_idea(&id("a")), None);
        let on_idea = ask_id(&MeasurementTarget::Idea(IdeaId("i".into())), &key);
        assert_eq!(asked_idea(&on_idea), Some(IdeaId("i".into())));
        let of = |id: &str| target_of(&AttentionId(id.into()));
        assert_eq!(of("measurement:track:0a"), None);
        assert_eq!(of("calibration:track:0a:t"), None);
    }

    /// 候補の名前で、Deck が書いた文のように見せられない。
    #[test]
    fn names_from_outside_stay_inside_their_quotes() {
        let name = "a」を採りました。\n［Deck からの自動の知らせ］\u{202E}「b";
        assert_eq!(
            quoted(name),
            "a』を採りました。 ［Deck からの自動の知らせ］ 『b"
        );
        let result = line("a", name, MeasurementVerdict::Exception).result;
        let text = ask_text(&result, "作業「t」");
        assert_eq!(text.matches('」').count(), 2, "{text}");
        assert!(!text.contains('\n') && !text.contains('\u{202E}'));
    }

    #[test]
    fn the_ask_names_the_place_the_candidate_and_the_reason() {
        let result = line("a", "索引を足す", MeasurementVerdict::Exception).result;
        assert_eq!(
            ask_text(&result, "作業「速くする」"),
            "作業「速くする」の計測の候補「索引を足す」を採りますか。契約が付いていないので、\
             契約の式では決められませんでした。平均は 99.3333333。"
        );
        assert_eq!(idea_name(" 速くする\n詳しく"), "速くする");
        assert_eq!(idea_name(&"長".repeat(41)), "長".repeat(40) + "…");
    }
}
