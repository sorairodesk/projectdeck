//! 判断待ちの答え方の集計（`GET /v2/attention-stats`、#152）。
//!
//! 保存した判断待ち（開いているものと、閉じたのが新しいものから、Deck が設定で答えたものとそれ以外を
//! それぞれ [`STATS_CLOSED_LIMIT`] 件）から、リスクの段階ごと・種類ごとに、許可・拒否・期限切れ・自動の
//! 件数と、利用者が判断するまでの時間の中央値と90パーセンタイルを、そのたびに数える。新しい表は作らない。
//! 自動の答えを分けて読むので、自動の答えが多くても利用者の判断が数える範囲から押し出されない。
//!
//! 段階ごと（`tiers`）は、`risk_policy` が効く判断待ち（作業用のセッションの権限の確認）だけを数える。
//! bot の書き込みの承認などは種類ごと（`kinds`）にだけ入る。許可の割合が高い段階には `suggest_auto` を
//! 立てる（承認率95%超は形骸化の合図）。設定は変えず、変えるかは利用者が決める。

use super::*;

/// 数える閉じた判断待ちの上限（閉じたのが新しいものから）。Deck が設定で答えたものと、それ以外の
/// それぞれに使う。
pub(crate) const STATS_CLOSED_LIMIT: u32 = 2000;

/// 種類ごとの集計に並べる順。
const KINDS: [AttentionKind; 5] = [
    AttentionKind::Permission,
    AttentionKind::Decision,
    AttentionKind::Question,
    AttentionKind::ReviewRequest,
    AttentionKind::Blocked,
];

/// [`KINDS`] の中の位置。種類が増えたら、ここが漏れなく並べていないと通らない（`KINDS` にも足す）。
fn kind_index(kind: AttentionKind) -> usize {
    match kind {
        AttentionKind::Permission => 0,
        AttentionKind::Decision => 1,
        AttentionKind::Question => 2,
        AttentionKind::ReviewRequest => 3,
        AttentionKind::Blocked => 4,
    }
}

/// 判断待ち1件の閉じ方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Open,
    Approved,
    Denied,
    Expired,
    Superseded,
    Withdrawn,
    AutoApproved,
    AutoDenied,
}

fn outcome(item: &AttentionItem) -> Outcome {
    if item.status == AttentionStatus::Open {
        return Outcome::Open;
    }
    let denied = matches!(
        item.answer,
        Some(AttentionAnswer::Deny(_) | AttentionAnswer::Dismiss(_))
    );
    if item.is_by_policy() {
        return if denied {
            Outcome::AutoDenied
        } else {
            Outcome::AutoApproved
        };
    }
    match item.resolution {
        Some(AttentionResolution::Expired) => return Outcome::Expired,
        Some(AttentionResolution::Superseded) => return Outcome::Superseded,
        None => {}
    }
    match &item.answer {
        None => Outcome::Withdrawn,
        Some(_) if denied => Outcome::Denied,
        Some(_) => Outcome::Approved,
    }
}

/// 1つのまとまり（段階か種類）の件数と、判断までの秒数。
#[derive(Default)]
struct Tally {
    counts: AttentionCounts,
    waits: Vec<u32>,
}

impl Tally {
    fn add(&mut self, item: &AttentionItem) {
        let counts = &mut self.counts;
        counts.opened += 1;
        let outcome = outcome(item);
        match outcome {
            Outcome::Open => counts.open += 1,
            Outcome::Approved => counts.approved += 1,
            Outcome::Denied => counts.denied += 1,
            Outcome::Expired => counts.expired += 1,
            Outcome::Superseded => counts.superseded += 1,
            Outcome::Withdrawn => counts.withdrawn += 1,
            Outcome::AutoApproved => counts.auto_approved += 1,
            Outcome::AutoDenied => counts.auto_denied += 1,
        }
        if matches!(outcome, Outcome::Approved | Outcome::Denied)
            && let Some(resolved_at) = item.resolved_at
        {
            let secs = (resolved_at.unix_secs() - item.created_at.unix_secs()).max(0);
            self.waits.push(u32::try_from(secs).unwrap_or(u32::MAX));
        }
    }

    fn finish(mut self) -> AttentionCounts {
        let mut counts = self.counts;
        counts.decisions = counts.approved + counts.denied;
        if counts.decisions > 0 {
            counts.approval_percent = Some(
                u32::try_from(u64::from(counts.approved) * 100 / u64::from(counts.decisions))
                    .unwrap_or(100),
            );
        }
        self.waits.sort_unstable();
        counts.median_secs = percentile(&self.waits, 50);
        counts.p90_secs = percentile(&self.waits, 90);
        counts
    }
}

/// 並べた値の `percent` パーセンタイル（最も近い順位の値。補間しない）。空なら `None`。
fn percentile(sorted: &[u32], percent: usize) -> Option<u32> {
    if sorted.is_empty() {
        return None;
    }
    // 順位は ceil(percent / 100 × 件数)（1から数える）。
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

/// 開いているものと閉じたものを合わせて数える。`closed_counted` は閉じたものの件数。`in_tiers` は
/// 段階ごとの集計に入れるもの（`risk_policy` が効く判断待ち）。
pub(crate) fn count(
    items: &[AttentionItem],
    in_tiers: impl Fn(&AttentionItem) -> bool,
    closed_counted: u32,
    generated_at: Timestamp,
) -> AttentionStats {
    let mut tiers: Vec<(RiskTier, Tally)> = RiskTier::ALL
        .into_iter()
        .map(|tier| (tier, Tally::default()))
        .collect();
    let mut kinds: Vec<(AttentionKind, Tally)> = KINDS
        .into_iter()
        .map(|kind| (kind, Tally::default()))
        .collect();
    for item in items {
        if let Some(risk) = item.risk
            && in_tiers(item)
            && let Some((_, tally)) = tiers.iter_mut().find(|(tier, _)| *tier == risk)
        {
            tally.add(item);
        }
        kinds[kind_index(item.kind)].1.add(item);
    }
    AttentionStats {
        generated_at,
        closed_counted,
        closed_limit: STATS_CLOSED_LIMIT,
        tiers: tiers
            .into_iter()
            .map(|(tier, tally)| RiskTierStats::new(tier, tally.finish()))
            .collect(),
        kinds: kinds
            .into_iter()
            .map(|(kind, tally)| AttentionKindStats {
                kind,
                counts: tally.finish(),
            })
            .collect(),
    }
}

impl Service {
    /// `GET /v2/attention-stats`。出さないセッションの判断待ちは数えない。
    pub fn attention_stats(&self) -> Result<AttentionStats, ApiError> {
        let inner = lock(&self.inner);
        let state = inner.store.state()?;
        let hidden = self.hidden_ids(&state);
        let human = inner
            .store
            .closed_attention_by_policy(false, STATS_CLOSED_LIMIT)?;
        let auto = inner
            .store
            .closed_attention_by_policy(true, STATS_CLOSED_LIMIT)?;
        drop(inner);
        let closed_counted = u32::try_from(human.len() + auto.len()).unwrap_or(u32::MAX);
        // `risk_policy` が効かない役割（会話用・統括 dot）のセッション。
        let not_work: HashSet<SessionId> = state
            .sessions
            .iter()
            .filter(|s| matches!(s.role, Some(SessionRole::Chat | SessionRole::Coordinator)))
            .map(|s| s.id.clone())
            .collect();
        let mut items = state.open_attention;
        items.extend(human);
        items.extend(auto);
        items.retain(|a| a.session.as_ref().is_none_or(|id| !hidden.contains(id)));
        let in_tiers = |item: &AttentionItem| {
            item.kind == AttentionKind::Permission
                && !dot_writes::is_dot_write(&item.id)
                && item
                    .session
                    .as_ref()
                    .is_none_or(|id| !not_work.contains(id))
        };
        Ok(count(&items, in_tiers, closed_counted, self.clock.now()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn item(kind: AttentionKind, risk: Option<RiskTier>) -> AttentionItem {
        AttentionItem {
            id: AttentionId("a".into()),
            kind,
            status: AttentionStatus::Open,
            ask: "?".into(),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: at(1000),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk,
            by_policy: None,
            display: None,
        }
    }

    fn closed(
        risk: RiskTier,
        status: AttentionStatus,
        answer: Option<AttentionAnswer>,
        wait: i64,
    ) -> AttentionItem {
        let mut item = item(AttentionKind::Permission, Some(risk));
        item.status = status;
        item.answer = answer;
        item.resolved_at = Some(at(1000 + wait));
        item
    }

    fn allow() -> Option<AttentionAnswer> {
        Some(AttentionAnswer::Allow(AllowAnswer {
            remember: false,
            edited_input: None,
            edited_risk: None,
        }))
    }

    fn deny() -> Option<AttentionAnswer> {
        Some(AttentionAnswer::Deny(DenyAnswer {
            message: "no".into(),
        }))
    }

    #[test]
    fn percentile_is_the_nearest_rank() {
        assert_eq!(percentile(&[], 50), None);
        assert_eq!(percentile(&[7], 50), Some(7));
        assert_eq!(percentile(&[7], 90), Some(7));
        let values: Vec<u32> = (1..=10).collect();
        assert_eq!(percentile(&values, 50), Some(5));
        assert_eq!(percentile(&values, 90), Some(9));
        assert_eq!(percentile(&[1, 2, 3], 50), Some(2));
        assert_eq!(percentile(&[1, 2, 3], 90), Some(3));
    }

    #[test]
    fn counts_each_outcome_by_tier_and_kind() {
        let mut items = vec![item(AttentionKind::Permission, Some(RiskTier::Read))];
        for wait in 1..=10 {
            items.push(closed(
                RiskTier::Read,
                AttentionStatus::Answered,
                allow(),
                wait,
            ));
        }
        items.push(closed(
            RiskTier::Irreversible,
            AttentionStatus::Answered,
            deny(),
            100,
        ));
        let mut auto = closed(RiskTier::Read, AttentionStatus::Answered, allow(), 0);
        auto.by_policy = Some(true);
        items.push(auto);
        let mut auto_denied = closed(
            RiskTier::ReversibleWrite,
            AttentionStatus::Answered,
            deny(),
            0,
        );
        auto_denied.by_policy = Some(true);
        items.push(auto_denied);
        let mut expired = closed(
            RiskTier::Irreversible,
            AttentionStatus::Answered,
            deny(),
            600,
        );
        expired.resolution = Some(AttentionResolution::Expired);
        items.push(expired);
        // セッションが終わって Deck が閉じたもの。
        items.push(closed(
            RiskTier::Irreversible,
            AttentionStatus::Dismissed,
            None,
            5,
        ));
        // 段階のない判断待ち（質問）は種類にだけ入る。
        let mut question = item(AttentionKind::Question, None);
        question.status = AttentionStatus::Dismissed;
        question.answer = Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None }));
        question.resolved_at = Some(at(1030));
        items.push(question);
        let mut superseded = item(AttentionKind::Decision, None);
        superseded.status = AttentionStatus::Dismissed;
        superseded.resolution = Some(AttentionResolution::Superseded);
        superseded.resolved_at = Some(at(1001));
        items.push(superseded);

        let stats = count(&items, |_| true, 17, at(5000));
        assert_eq!(stats.closed_counted, 17);
        assert_eq!(stats.closed_limit, STATS_CLOSED_LIMIT);
        let tier = |tier: RiskTier| {
            stats
                .tiers
                .iter()
                .find(|stats| stats.tier == tier)
                .unwrap()
                .clone()
        };
        let read = tier(RiskTier::Read);
        assert_eq!(read.counts.opened, 12);
        assert_eq!(read.counts.open, 1);
        assert_eq!(read.counts.approved, 10);
        assert_eq!(read.counts.auto_approved, 1);
        assert_eq!(read.counts.decisions, 10);
        assert_eq!(read.counts.approval_percent, Some(100));
        assert_eq!(read.counts.median_secs, Some(5));
        assert_eq!(read.counts.p90_secs, Some(9));
        // 判断が20件に届かないので、勧めない。
        assert!(!read.suggest_auto);
        let reversible = tier(RiskTier::ReversibleWrite);
        assert_eq!(reversible.counts.auto_denied, 1);
        assert_eq!(reversible.counts.decisions, 0);
        assert_eq!(reversible.counts.approval_percent, None);
        assert_eq!(reversible.counts.median_secs, None);
        let irreversible = tier(RiskTier::Irreversible);
        assert_eq!(irreversible.counts.denied, 1);
        assert_eq!(irreversible.counts.expired, 1);
        assert_eq!(irreversible.counts.withdrawn, 1);
        assert_eq!(irreversible.counts.decisions, 1);
        assert_eq!(irreversible.counts.approval_percent, Some(0));
        assert_eq!(irreversible.counts.median_secs, Some(100));

        let kind = |kind: AttentionKind| {
            stats
                .kinds
                .iter()
                .find(|stats| stats.kind == kind)
                .unwrap()
                .counts
                .clone()
        };
        assert_eq!(kind(AttentionKind::Permission).opened, 16);
        let question = kind(AttentionKind::Question);
        assert_eq!((question.opened, question.denied), (1, 1));
        assert_eq!(question.median_secs, Some(30));
        assert_eq!(kind(AttentionKind::Decision).superseded, 1);
        assert_eq!(kind(AttentionKind::Blocked), AttentionCounts::default());
    }

    #[test]
    fn kinds_are_listed_once_in_their_order() {
        for (index, kind) in KINDS.into_iter().enumerate() {
            assert_eq!(kind_index(kind), index, "{kind:?}");
        }
    }

    #[test]
    fn items_policy_cannot_affect_stay_out_of_tiers() {
        // bot の書き込みの承認のように `risk_policy` が効かないものは、何件許可しても段階には入らない。
        let mut items = Vec::new();
        for n in 0..30 {
            let mut item = closed(RiskTier::Read, AttentionStatus::Answered, allow(), 3);
            item.id = AttentionId(format!("dot-write:{n}"));
            items.push(item);
        }
        let mut work = closed(RiskTier::Read, AttentionStatus::Answered, allow(), 3);
        work.id = AttentionId("permission:s:1".into());
        items.push(work);
        let stats = count(
            &items,
            |item| !item.id.0.starts_with("dot-write:"),
            31,
            at(5000),
        );
        assert_eq!(stats.tiers[0].counts.decisions, 1);
        assert!(!stats.tiers[0].suggest_auto);
        assert_eq!(stats.kinds[0].kind, AttentionKind::Permission);
        assert_eq!(stats.kinds[0].counts.approved, 31);
    }

    #[test]
    fn suggests_auto_after_enough_approvals_but_never_for_irreversible() {
        let mut items = Vec::new();
        for tier in [RiskTier::Read, RiskTier::Irreversible] {
            for _ in 0..19 {
                items.push(closed(tier, AttentionStatus::Answered, allow(), 3));
            }
            items.push(closed(tier, AttentionStatus::Answered, deny(), 3));
        }
        let stats = count(&items, |_| true, 40, at(5000));
        let read = &stats.tiers[0];
        assert_eq!(read.tier, RiskTier::Read);
        assert_eq!(read.counts.approval_percent, Some(95));
        assert!(read.suggest_auto);
        let irreversible = &stats.tiers[2];
        assert_eq!(irreversible.tier, RiskTier::Irreversible);
        assert_eq!(irreversible.counts.approval_percent, Some(95));
        assert!(!irreversible.suggest_auto);
    }
}
