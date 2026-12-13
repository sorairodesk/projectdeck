//! 判断待ちのリスクの段階（#152）。設定の段階ごとの扱いが作業用のセッションに渡ること、Deck が
//! 聞かずに答えた権限の確認が記録に残ること、`GET /v2/attention-stats` の数。

use deck_agent::{RiskPolicy, TierAction};

use crate::common::*;

fn harness_with_policy(policy: RiskPolicy) -> Harness {
    let models = DefaultModels {
        work_permission_mode: Some("default".into()),
        risk_policy: policy,
        ..DefaultModels::default()
    };
    let h = harness_with_models(
        MemoryStore::default(),
        None,
        false,
        None,
        Devices::none(),
        GhAccounts::default(),
        models,
    );
    h.service.poll_works().unwrap();
    h
}

/// 作業用のセッションの権限の確認。deck-agent が開くときと同じく、段階を持つ。
fn permission_with(id: &str, session: &SessionId, tool: &str, risk: RiskTier) -> AttentionItem {
    let mut item = permission(id, &session.0);
    if let Some(permission) = item.permission.as_mut() {
        permission.tool_name = tool.into();
    }
    item.ask = format!("{tool} を使ってよいですか");
    item.risk = Some(risk);
    item
}

fn resolved(id: &str, answer: AttentionAnswer, wait: i64) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: AttentionId(format!("a-{id}")),
        status: AttentionStatus::Answered,
        answer: Some(answer),
        resolved_at: at(T0 + wait),
        resolution: None,
    })
}

fn allow() -> AttentionAnswer {
    AttentionAnswer::Allow(AllowAnswer {
        remember: false,
        edited_input: None,
        edited_risk: None,
    })
}

fn deny() -> AttentionAnswer {
    AttentionAnswer::Deny(DenyAnswer {
        message: "やめる".into(),
    })
}

#[tokio::test]
async fn the_default_policy_asks_for_every_tier_as_before() {
    let h = harness();
    h.start(SessionRole::Work, "w").await;
    let spec = h.launched().pop().unwrap();
    assert_eq!(spec.risk_policy, RiskPolicy::default());
    for tier in RiskTier::ALL {
        assert_eq!(spec.risk_policy.action(tier), TierAction::Ask);
    }
}

#[tokio::test]
async fn an_opted_in_policy_reaches_only_work_sessions() {
    let policy = RiskPolicy {
        read: TierAction::Auto,
        reversible_write: TierAction::Ask,
        irreversible: TierAction::Deny,
    };
    let h = harness_with_policy(policy);
    h.start(SessionRole::Work, "w").await;
    h.start(SessionRole::Chat, "c").await;
    let launched = h.launched();
    let of = |role| {
        launched
            .iter()
            .find(|spec| spec.role == role)
            .unwrap()
            .clone()
    };
    assert_eq!(of(SessionRole::Work).risk_policy, policy);
    // 権限のモードの判断はそのまま CLI に渡す（段階の扱いは、CLI が聞いてきた確認にだけ効く）。
    assert_eq!(
        of(SessionRole::Work).permission_mode.as_deref(),
        Some("default")
    );
    assert_eq!(of(SessionRole::Chat).risk_policy, RiskPolicy::default());
}

#[tokio::test]
async fn auto_answers_are_recorded_without_asking_and_counted() {
    let policy = RiskPolicy {
        read: TierAction::Auto,
        ..RiskPolicy::default()
    };
    let h = harness_with_policy(policy);
    let session = h.start(SessionRole::Work, "w").await.session.id;
    let calls = h.runtime.calls().len();

    // deck-agent が段階の設定で答えた確認は、開いた出来事と閉じた出来事が続けて届く。
    let mut auto = permission_with("1", &session, "Read", RiskTier::Read);
    auto.by_policy = Some(true);
    let mut auto_denied = permission_with("2", &session, "Bash", RiskTier::Irreversible);
    auto_denied.by_policy = Some(true);
    h.emit(vec![
        DeckEvent::AttentionOpened(auto),
        resolved("1", allow(), 0),
        DeckEvent::AttentionOpened(auto_denied),
        resolved("2", deny(), 0),
    ]);
    // 利用者が答えるもの。
    h.emit(vec![
        DeckEvent::AttentionOpened(permission_with(
            "3",
            &session,
            "Bash",
            RiskTier::Irreversible,
        )),
        DeckEvent::AttentionOpened(permission_with(
            "4",
            &session,
            "Edit",
            RiskTier::ReversibleWrite,
        )),
    ]);
    h.emit(vec![resolved("3", deny(), 30)]);

    // 自動で答えたものは開いたまま残らず、利用者には聞かない。
    let open = h.state().await.attention;
    assert_eq!(
        open.iter().map(|a| a.id.0.as_str()).collect::<Vec<_>>(),
        ["a-4"]
    );
    assert_eq!(open[0].risk, Some(RiskTier::ReversibleWrite));
    assert_eq!(h.runtime.calls().len(), calls, "runtime には何も頼まない");

    // 閉じた一覧に、段階と自動の印つきで残る。
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    let auto = closed.items.iter().find(|a| a.id.0 == "a-1").unwrap();
    assert_eq!(auto.by_policy, Some(true));
    assert_eq!(auto.risk, Some(RiskTier::Read));
    assert_eq!(
        auto.display.as_ref().unwrap().answer_summary.as_deref(),
        Some("許可（自動・読み取り）")
    );
    let denied = closed.items.iter().find(|a| a.id.0 == "a-2").unwrap();
    assert_eq!(
        denied.display.as_ref().unwrap().answer_summary.as_deref(),
        Some("拒否（自動・元に戻せない・外へ出る操作）")
    );

    // 全体の流れには、段階と道具を書いた1行だけが残る（開いた行は出さない）。
    let page: TimelinePage = read(h.get("/v2/timeline?limit=50").await).await;
    let summaries: Vec<&str> = page.entries.iter().map(|e| e.summary.as_str()).collect();
    assert!(
        summaries.contains(&"自動で許可した: Read（読み取り、risk_policy）"),
        "{summaries:?}"
    );
    assert!(
        summaries.contains(&"自動で拒否した: Bash（元に戻せない・外へ出る操作、risk_policy）"),
        "{summaries:?}"
    );
    assert!(
        !summaries.contains(&"判断待ち: Read を使ってよいですか"),
        "{summaries:?}"
    );
    assert!(summaries.contains(&"判断待ち: Edit を使ってよいですか"));

    // 集計。
    let stats: AttentionStats = read(h.get(ATTENTION_STATS_PATH).await).await;
    assert_eq!(stats.closed_counted, 3);
    let tier = |tier: RiskTier| {
        stats
            .tiers
            .iter()
            .find(|stats| stats.tier == tier)
            .unwrap()
            .clone()
    };
    let read_tier = tier(RiskTier::Read);
    assert_eq!(read_tier.counts.opened, 1);
    assert_eq!(read_tier.counts.auto_approved, 1);
    assert_eq!(read_tier.counts.decisions, 0);
    let irreversible = tier(RiskTier::Irreversible);
    assert_eq!(irreversible.counts.opened, 2);
    assert_eq!(irreversible.counts.auto_denied, 1);
    assert_eq!(irreversible.counts.denied, 1);
    assert_eq!(irreversible.counts.decisions, 1);
    assert_eq!(irreversible.counts.approval_percent, Some(0));
    assert_eq!(irreversible.counts.median_secs, Some(30));
    assert_eq!(irreversible.counts.p90_secs, Some(30));
    assert!(!irreversible.suggest_auto);
    let reversible = tier(RiskTier::ReversibleWrite);
    assert_eq!((reversible.counts.opened, reversible.counts.open), (1, 1));
    let permission = &stats
        .kinds
        .iter()
        .find(|k| k.kind == AttentionKind::Permission)
        .unwrap()
        .counts;
    assert_eq!(permission.opened, 4);
    assert_eq!((permission.auto_approved, permission.auto_denied), (1, 1));
    // 注意の予算：省けば UTC の0時（T0 は 09:30Z）から数える。
    let budget = stats.budget.expect("注意の予算");
    assert_eq!(budget.open, 1);
    assert_eq!(budget.answered_today, 1);
    assert_eq!(budget.day_start, at(T0 - 34_200));
    assert!(budget.oldest_open_at.is_some());
    // 日本の時間帯なら、日本の0時（T0 の 18:30 前）から。
    let stats: AttentionStats = read(
        h.get(&format!("{ATTENTION_STATS_PATH}?utc_offset_secs=32400"))
            .await,
    )
    .await;
    let budget = stats.budget.expect("注意の予算");
    assert_eq!(budget.day_start, at(T0 - 66_600));
    assert_eq!(budget.answered_today, 1);
    // 権限の確認は判断パケットの機械チェックを受けない。
    assert_eq!(stats.packets.checked, 0);
}

#[tokio::test]
async fn stats_suggest_auto_after_twenty_near_unanimous_approvals() {
    let h = harness();
    let session = h.start(SessionRole::Work, "w").await.session.id;
    for n in 0..20 {
        let id = n.to_string();
        let answer = if n == 0 { deny() } else { allow() };
        h.emit(vec![
            DeckEvent::AttentionOpened(permission_with(&id, &session, "Read", RiskTier::Read)),
            resolved(&id, answer, 5),
        ]);
    }
    let stats: AttentionStats = read(h.get(ATTENTION_STATS_PATH).await).await;
    let read_tier = &stats.tiers[0];
    assert_eq!(read_tier.tier, RiskTier::Read);
    assert_eq!(read_tier.counts.decisions, 20);
    assert_eq!(read_tier.counts.approval_percent, Some(95));
    assert!(
        read_tier.suggest_auto,
        "承認率95%以上で20件以上は形骸化の合図"
    );
    // 勧めるだけで、設定は変えない。
    assert!(
        h.launched()
            .iter()
            .all(|spec| spec.risk_policy == RiskPolicy::default())
    );
}

#[tokio::test]
async fn bot_write_approvals_do_not_feed_suggest_auto() {
    let h = harness();
    let session = h.start(SessionRole::Work, "w").await.session.id;
    // bot の書き込みの承認は段階を持つが、`risk_policy` は効かない。何件許可しても段階には数えない。
    for n in 0..25 {
        let mut item = permission_with(
            &n.to_string(),
            &session,
            "mcp__deck__move_track",
            RiskTier::ReversibleWrite,
        );
        item.id = AttentionId(format!("dot-write:{n}"));
        h.emit(vec![
            DeckEvent::AttentionOpened(item),
            DeckEvent::AttentionResolved(AttentionResolved {
                id: AttentionId(format!("dot-write:{n}")),
                status: AttentionStatus::Answered,
                answer: Some(allow()),
                resolved_at: at(T0 + 5),
                resolution: None,
            }),
        ]);
    }
    // 作業用のセッションの確認は1件だけ。
    h.emit(vec![
        DeckEvent::AttentionOpened(permission_with(
            "w1",
            &session,
            "Edit",
            RiskTier::ReversibleWrite,
        )),
        resolved("w1", allow(), 5),
    ]);
    let stats: AttentionStats = read(h.get(ATTENTION_STATS_PATH).await).await;
    let reversible = stats
        .tiers
        .iter()
        .find(|stats| stats.tier == RiskTier::ReversibleWrite)
        .unwrap();
    assert_eq!(reversible.counts.decisions, 1);
    assert!(!reversible.suggest_auto);
    // 種類ごとには入る。
    let permission = &stats
        .kinds
        .iter()
        .find(|k| k.kind == AttentionKind::Permission)
        .unwrap()
        .counts;
    assert_eq!(permission.approved, 26);
}

#[tokio::test]
async fn many_auto_answers_do_not_push_out_human_decisions() {
    let h = harness();
    let session = h.start(SessionRole::Work, "w").await.session.id;
    for n in 0..20 {
        let id = format!("h{n}");
        h.emit(vec![
            DeckEvent::AttentionOpened(permission_with(&id, &session, "Read", RiskTier::Read)),
            resolved(&id, allow(), 5),
        ]);
    }
    // あとから自動の答えが上限より多く届いても、利用者の判断は数える範囲に残る。
    let mut events = Vec::new();
    for n in 0..2100 {
        let id = format!("auto{n}");
        let mut item = permission_with(&id, &session, "Read", RiskTier::Read);
        item.by_policy = Some(true);
        events.push(DeckEvent::AttentionOpened(item));
        events.push(resolved(&id, allow(), 0));
    }
    h.emit(events);
    let stats: AttentionStats = read(h.get(ATTENTION_STATS_PATH).await).await;
    assert_eq!(stats.closed_counted, 20 + 2000);
    let read_tier = &stats.tiers[0];
    assert_eq!(read_tier.counts.decisions, 20);
    assert_eq!(read_tier.counts.auto_approved, 2000);
    assert!(read_tier.suggest_auto);
}
