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
//!
//! あわせて、判断パケットの機械チェック（#226、`packets`）で材料が欠けていた割合と、注意の予算（#272、
//! `budget`）：いま開いている数・いちばん古い待ち・今日答えた数を数える。答えたあとに付いた「材料が
//! 足りなかった」の割合と出し手ごとの数（`material`）は、[`super::attention_feedback`] が数える。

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

/// 「今日」を決める時間帯の差の上限（秒）。実在する時間帯は UTC±14時間に収まる。
const UTC_OFFSET_MAX_SECS: i32 = 14 * 3600;

/// `now` を含む日の0時。日の区切りは UTC から `utc_offset_secs` ずらした時間帯で決める（範囲の外は
/// ±14時間に丸める）。
pub(crate) fn day_start(now: Timestamp, utc_offset_secs: i32) -> Timestamp {
    const DAY: i64 = 86_400;
    let offset = i64::from(utc_offset_secs.clamp(-UTC_OFFSET_MAX_SECS, UTC_OFFSET_MAX_SECS));
    let local = now.unix_secs() + offset;
    Timestamp::from_unix_secs(local.div_euclid(DAY) * DAY - offset).unwrap_or(now)
}

/// 注意の予算（#272）。`items` は開いているものと数えた閉じたもの。
pub(crate) fn budget(
    items: &[AttentionItem],
    generated_at: Timestamp,
    day_start: Timestamp,
) -> AttentionBudget {
    let open: Vec<&AttentionItem> = items
        .iter()
        .filter(|item| item.status == AttentionStatus::Open)
        .collect();
    let oldest_open_at = open.iter().map(|item| item.created_at).min();
    let answered_today = items
        .iter()
        .filter(|item| matches!(outcome(item), Outcome::Approved | Outcome::Denied))
        .filter(|item| item.resolved_at.is_some_and(|at| at >= day_start))
        .count();
    AttentionBudget {
        open: u32::try_from(open.len()).unwrap_or(u32::MAX),
        oldest_open_at,
        oldest_wait_secs: oldest_open_at
            .map(|at| u32::try_from(at.secs_until(generated_at).max(0)).unwrap_or(u32::MAX)),
        answered_today: u32::try_from(answered_today).unwrap_or(u32::MAX),
        day_start,
    }
}

/// 判断パケットの機械チェックの集計（#226）。調べる判断待ちだけを数える。
fn packet_stats(items: &[AttentionItem]) -> PacketStats {
    let mut stats = PacketStats {
        gaps: PacketGap::ALL
            .into_iter()
            .map(|gap| PacketGapCount { gap, count: 0 })
            .collect(),
        ..PacketStats::default()
    };
    for item in items
        .iter()
        .filter(|item| crate::attention::packet_checked(item))
    {
        stats.checked += 1;
        let gaps = crate::attention::packet_gaps(item);
        if !gaps.is_empty() {
            stats.incomplete += 1;
        }
        for gap in gaps {
            if let Some(count) = stats.gaps.iter_mut().find(|c| c.gap == gap) {
                count.count += 1;
            }
        }
    }
    if stats.checked > 0 {
        stats.incomplete_percent = Some(
            u32::try_from(u64::from(stats.incomplete) * 100 / u64::from(stats.checked))
                .unwrap_or(100),
        );
    }
    stats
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
        // 保留の確認（#841）の間は、だれも待っていない。
        if matches!(outcome, Outcome::Approved | Outcome::Denied)
            && !is_held_permission(&item.id)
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
        packets: packet_stats(items),
        budget: None,
        material: None,
    }
}

/// 閉じた判断待ち（閉じたのが新しい順に `limit` 件まで読んだもの）が、漏れなくそろっている始まり。
/// 上限に届いていなければ全部あるので `None`。
fn counted_from(closed: &[AttentionItem], limit: u32) -> Option<Timestamp> {
    (closed.len() >= limit as usize)
        .then(|| closed.iter().filter_map(|item| item.resolved_at).min())
        .flatten()
}

impl Service {
    /// `GET /v2/attention-stats`。出さないセッションの判断待ちは数えない。`utc_offset_secs` は注意の
    /// 予算の「今日」を決める時間帯（UTC との差、秒）。
    pub fn attention_stats(&self, utc_offset_secs: i32) -> Result<AttentionStats, ApiError> {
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
        let counted_from = counted_from(&human, STATS_CLOSED_LIMIT);
        let mut items = state.open_attention.clone();
        items.extend(human);
        items.extend(auto);
        items.retain(|a| a.session.as_ref().is_none_or(|id| !hidden.contains(id)));
        // 保留の答えを当てただけのもの（#841）は、設定で Deck が答えたのではない。
        items.retain(|a| !super::held_permission::answered_by_held(a));
        let in_tiers = |item: &AttentionItem| {
            item.kind == AttentionKind::Permission
                && !dot_writes::is_dot_write(&item.id)
                && item
                    .session
                    .as_ref()
                    .is_none_or(|id| !not_work.contains(id))
        };
        let now = self.clock.now();
        let mut stats = count(&items, in_tiers, closed_counted, now);
        stats.budget = Some(budget(&items, now, day_start(now, utc_offset_secs)));
        stats.material = self.count_material(&items, counted_from, &state);
        Ok(stats)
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
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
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

    #[test]
    fn day_start_follows_the_offset() {
        // 2026-12-01T09:30:00Z。
        let now = Timestamp::parse_rfc3339("2026-12-01T09:30:00Z").unwrap();
        let utc = Timestamp::parse_rfc3339("2026-12-01T00:00:00Z").unwrap();
        assert_eq!(day_start(now, 0), utc);
        // 日本（UTC+9）では 18:30 なので、日本の0時（前日の 15:00Z）から。
        let jst = Timestamp::parse_rfc3339("2026-11-30T15:00:00Z").unwrap();
        assert_eq!(day_start(now, 9 * 3600), jst);
        // 西（UTC-10）では前日の 23:30 なので、前日の0時（11-30T10:00Z）から。
        let hst = Timestamp::parse_rfc3339("2026-11-30T10:00:00Z").unwrap();
        assert_eq!(day_start(now, -10 * 3600), hst);
        // 範囲の外は ±14時間に丸める。
        assert_eq!(day_start(now, 100 * 3600), day_start(now, 14 * 3600));
    }

    #[test]
    fn budget_counts_open_oldest_and_answered_today() {
        let mut older = item(AttentionKind::Decision, None);
        older.created_at = at(200);
        let newer = item(AttentionKind::Permission, Some(RiskTier::Read));
        let mut items = vec![older, newer];
        // 今日（2000 から）答えたもの2件、昨日答えたもの1件、今日の自動と期限切れは数えない。
        for (resolved, answer) in [(2100, allow()), (2500, deny()), (1500, allow())] {
            let mut done = closed(RiskTier::Read, AttentionStatus::Answered, answer, 0);
            done.resolved_at = Some(at(resolved));
            items.push(done);
        }
        let mut auto = closed(RiskTier::Read, AttentionStatus::Answered, allow(), 0);
        auto.by_policy = Some(true);
        auto.resolved_at = Some(at(2200));
        items.push(auto);
        let mut expired = closed(RiskTier::Read, AttentionStatus::Answered, deny(), 0);
        expired.resolution = Some(AttentionResolution::Expired);
        expired.resolved_at = Some(at(2300));
        items.push(expired);

        let budget = budget(&items, at(5000), at(2000));
        assert_eq!(budget.open, 2);
        assert_eq!(budget.oldest_open_at, Some(at(200)));
        assert_eq!(budget.oldest_wait_secs, Some(4800));
        assert_eq!(budget.answered_today, 2);
        assert_eq!(budget.day_start, at(2000));

        let empty = super::budget(&[], at(5000), at(2000));
        assert_eq!((empty.open, empty.oldest_open_at), (0, None));
        assert_eq!(empty.oldest_wait_secs, None);
    }

    #[test]
    fn packets_count_incomplete_asks_only() {
        let ask = |id: &str, premise: Option<&str>, recommended: Option<u32>| {
            let mut item = item(AttentionKind::Decision, None);
            item.id = AttentionId(id.into());
            item.options = vec!["A".into(), "B".into()];
            item.premise = premise.map(Into::into);
            item.recommended = recommended;
            item
        };
        let items = vec![
            ask("dot-ask:p:1", Some("x=1"), Some(0)),
            ask("dot-ask:p:2", None, Some(0)),
            ask("cloud-ask:t:3", None, None),
            ask("cloud-ask:t:4", Some("x=1"), Some(1)),
            // Deck が組み立てる判断待ちと権限の確認は数えない。
            ask("dot-go:p:5", None, None),
            item(AttentionKind::Permission, Some(RiskTier::Read)),
        ];
        let stats = count(&items, |_| true, 0, at(5000));
        let packets = stats.packets;
        assert_eq!(packets.checked, 4);
        assert_eq!(packets.incomplete, 2);
        assert_eq!(packets.incomplete_percent, Some(50));
        let gap = |gap: PacketGap| packets.gaps.iter().find(|c| c.gap == gap).unwrap().count;
        assert_eq!(gap(PacketGap::Premise), 2);
        assert_eq!(gap(PacketGap::Recommendation), 1);
        assert_eq!(gap(PacketGap::Options), 0);
        assert_eq!(gap(PacketGap::Deadline), 0);
        assert_eq!(stats.budget, None);

        let none = count(&[], |_| true, 0, at(5000)).packets;
        assert_eq!((none.checked, none.incomplete_percent), (0, None));
        assert_eq!(none.gaps.len(), PacketGap::ALL.len());
    }
}
