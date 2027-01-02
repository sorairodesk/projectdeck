use std::io::Write as _;

use deck_store::fake::MemoryStore;

use super::*;

const REVIEWS: &str = "review-costs.jsonl";

fn at(secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(1_800_000_000 + secs).unwrap()
}

fn item(number: u32) -> GitHubItem {
    let repo = RepoRef {
        owner: "example".into(),
        name: "deck".into(),
    };
    GitHubItem::new(repo, IssueNumber(number))
}

fn track(id: &str, prs: &[u32]) -> Track {
    let mut track: Track = serde_json::from_value(serde_json::json!({
        "id": id, "project": "deck", "title": id, "column": "in_progress",
        "created_at": "2027-01-15T08:00:00Z", "updated_at": "2027-01-15T08:00:00Z",
    }))
    .expect("Track の最小の形");
    track.links = prs
        .iter()
        .map(|number| TrackLink {
            item: TrackItem::Pr(item(*number)),
            origin: LinkOrigin::Auto,
        })
        .collect();
    track
}

fn bind(session: &str, track: &str) -> WorkBinding {
    WorkBinding {
        target: BindingTarget::Track(TrackId(track.into())),
        session: SessionId(session.into()),
    }
}

fn state(tracks: &[Track], bindings: Vec<WorkBinding>) -> StoredState {
    StoredState {
        tracks: tracks.to_vec(),
        bindings,
        ..StoredState::default()
    }
}

fn turn(session: &str, cost_usd: f64, models: &[&str]) -> DeckEvent {
    DeckEvent::TurnFinished(TurnFinished {
        session: SessionId(session.into()),
        turn_id: None,
        is_error: false,
        stop_reason: None,
        duration_ms: 1,
        usage: Usage {
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 0,
            cost_usd,
        },
        models: models.iter().map(ToString::to_string).collect(),
    })
}

fn store(turns: Vec<DeckEvent>) -> MemoryStore {
    let mut store = MemoryStore::default();
    store.commit(at(0), turns).unwrap();
    store
}

fn review_line(pr: u32, head: &str, secs: i64, cost_usd: Option<f64>) -> String {
    let mut line = serde_json::json!({
        "v": 1, "kind": "review", "at": at(secs), "project": "deck", "repo": "example/deck",
        "pr": pr, "head": head, "reviewer": "r", "ok": true, "model": "claude-haiku-5",
    });
    if let Some(cost_usd) = cost_usd {
        line["cost_usd"] = cost_usd.into();
    }
    format!("{line}\n")
}

/// 担当を呼んで判断が返った、`secs` に読み始めた件。
fn review(pr: u32, head: &str, secs: i64) -> PrReview {
    PrReview {
        id: PrReviewId(format!("rv-{pr}-{head}")),
        project: ProjectId("deck".into()),
        pr: item(pr),
        title: "題".into(),
        url: "https://example.com".into(),
        base: "develop".into(),
        head_sha: head.into(),
        state: PrReviewState::Judging,
        review: Some("よい".into()),
        basis: Some(ReviewBasis {
            source: ReviewSource::Ai,
            reviewers: Vec::new(),
            evidence: "e".into(),
        }),
        judgment: None,
        entry: None,
        message: None,
        text_print: None,
        started_at: at(secs),
        updated_at: at(secs),
    }
}

/// `track` のカードに入る値。
fn run(
    memo: &mut RunCostMemo,
    store: &MemoryStore,
    state: &StoredState,
    reviews_file: Option<&Path>,
    track: &Track,
) -> Option<CardRun> {
    let mut run = None;
    let file = reviews_file.map(Path::to_path_buf);
    memo.fill(store, state, file, [(track, &mut run)]).unwrap();
    run
}

#[test]
fn turns_and_reviews_of_every_session_and_pr_are_added_once() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(REVIEWS);
    let lines = [
        review_line(1, "a", 10, Some(0.25)),
        review_line(2, "b", 11, Some(0.5)),
        review_line(9, "z", 12, Some(100.0)),
    ];
    std::fs::write(&file, lines.concat()).unwrap();
    let t1 = track("t1", &[1, 2]);
    let t2 = track("t2", &[9]);
    let mut bindings = vec![bind("a", "t1"), bind("b", "t1"), bind("c", "t2")];
    // 同じ紐づけが重なっても、1回だけ足す。
    bindings.push(bind("a", "t1"));
    let mut state = state(&[t1.clone(), t2], bindings);
    state.pr_reviews = vec![review(1, "a", 10), review(2, "b", 11)];
    let store = store(vec![
        turn("a", 1.0, &["claude-sonnet-5-1", "claude-haiku-5-20270101"]),
        turn("a", 1.0, &["claude-opus-5-1[1m]"]),
        turn("b", 2.0, &["claude-opus-5-1", "claude-sonnet-5-1"]),
        turn("c", 100.0, &["claude-fable-5"]),
    ]);

    let found = run(
        &mut RunCostMemo::default(),
        &store,
        &state,
        Some(&file),
        &t1,
    )
    .unwrap();

    assert_eq!(found.cost_state, CardCostState::Complete);
    assert_eq!(found.cost_micro_usd, Some(4_750_000));
    assert_eq!(found.cost_label, "API換算 $4.75");
    assert!(found.missing.is_empty());
    // レビューのモデルは混ぜない。脇で動いただけのモデルは後ろ。
    assert_eq!(found.models, ["Opus 5.1", "Sonnet 5.1", "Haiku 5"]);
    assert_eq!(found.model_label.as_deref(), Some("Opus 5.1 ほか2"));
}

#[test]
fn a_zero_cost_turn_makes_the_total_partial_or_unknown() {
    let t1 = track("t1", &[]);
    let t2 = track("t2", &[]);
    let t3 = track("t3", &[]);
    let state = state(
        &[t1.clone(), t2.clone(), t3.clone()],
        vec![bind("a", "t1"), bind("b", "t2")],
    );
    let store = store(vec![
        turn("a", 1.0, &[]),
        turn("a", 0.0, &[]),
        turn("b", 0.0, &[]),
    ]);
    let mut memo = RunCostMemo::default();

    let partial = run(&mut memo, &store, &state, None, &t1).unwrap();
    assert_eq!(partial.cost_state, CardCostState::Partial);
    assert_eq!(partial.cost_label, "API換算 $1.00以上");
    assert_eq!(partial.missing, ["作業のターン 1 件は費用が分かりません"]);
    assert_eq!(partial.model_label, None);

    let unknown = run(&mut memo, &store, &state, None, &t2).unwrap();
    assert_eq!(unknown.cost_state, CardCostState::Unknown);
    assert_eq!(unknown.cost_label, "費用不明");
    assert_eq!(unknown.cost_micro_usd, None);

    assert_eq!(run(&mut memo, &store, &state, None, &t3), None);
}

#[test]
fn reviews_without_a_cost_or_a_record_are_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(REVIEWS);
    // PR 2 は数を返さない担当の行。PR 3 は行がない（記録を始める前）。PR 4 は記録を始める前に読んだ
    // head を、あとで読み直した。
    let lines = [
        review_line(2, "b", 100, None),
        review_line(4, "d", 110, Some(0.5)),
    ];
    std::fs::write(&file, lines.concat()).unwrap();
    let t1 = track("t1", &[2, 3, 4]);
    let mut state = state(std::slice::from_ref(&t1), vec![bind("a", "t1")]);
    let mut checked = review(3, "checked", 5);
    checked.basis = Some(ReviewBasis {
        source: ReviewSource::Check,
        reviewers: Vec::new(),
        evidence: "決まった検査".into(),
    });
    let mut reading = review(3, "reading", 120);
    (reading.state, reading.review, reading.basis) = (PrReviewState::Reviewing, None, None);
    state.pr_reviews = vec![
        review(2, "b", 100),
        review(3, "c", 10),
        review(4, "d", 20),
        review(4, "d", 110),
        checked,
        reading,
    ];
    let store = store(vec![turn("a", 1.0, &[])]);

    let found = run(
        &mut RunCostMemo::default(),
        &store,
        &state,
        Some(&file),
        &t1,
    )
    .unwrap();

    assert_eq!(found.cost_state, CardCostState::Partial);
    assert_eq!(found.cost_micro_usd, Some(1_500_000));
    assert_eq!(
        found.missing,
        [
            "独立レビュー 1 回は費用が分かりません",
            "独立レビュー 2 件は費用の記録が残っていません",
        ]
    );
}

#[test]
fn a_session_bound_to_two_tracks_is_added_to_neither() {
    let t1 = track("t1", &[]);
    let mut t2 = track("t2", &[]);
    t2.links = vec![TrackLink {
        item: TrackItem::Issue(item(5)),
        origin: LinkOrigin::Auto,
    }];
    let on_issue = WorkBinding {
        target: BindingTarget::Work(WorkRef {
            project: ProjectId("deck".into()),
            // 大文字で書いた作業も、小文字でつないだ Issue に当たる。
            repo: RepoRef {
                owner: "Example".into(),
                name: "Deck".into(),
            },
            issue: IssueNumber(5),
        }),
        session: SessionId("both".into()),
    };
    let state = state(
        &[t1.clone(), t2.clone()],
        vec![bind("both", "t1"), on_issue, bind("own", "t1")],
    );
    let store = store(vec![turn("both", 5.0, &[]), turn("own", 1.0, &[])]);
    let mut memo = RunCostMemo::default();

    let first = run(&mut memo, &store, &state, None, &t1).unwrap();
    assert_eq!(first.cost_state, CardCostState::Partial);
    assert_eq!(first.cost_micro_usd, Some(1_000_000));
    let second = run(&mut memo, &store, &state, None, &t2).unwrap();
    assert_eq!(second.cost_state, CardCostState::Unknown);
    assert_eq!(
        second.missing,
        ["ほかの Track と共有する作業の費用は足していません"]
    );
}

#[test]
fn only_what_was_added_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(REVIEWS);
    let t1 = track("t1", &[1]);
    let state = state(std::slice::from_ref(&t1), vec![bind("a", "t1")]);
    let mut store = store(vec![turn("a", 1.0, &[])]);
    let mut memo = RunCostMemo::default();
    let mut cost = |store: &MemoryStore| {
        run(&mut memo, store, &state, Some(&file), &t1)
            .unwrap()
            .cost_micro_usd
    };
    assert_eq!(cost(&store), Some(1_000_000));

    // 書きかけの行は、改行が付いてから読む。
    let line = review_line(1, "a", 10, Some(0.25));
    let (head, tail) = line.split_at(20);
    std::fs::write(&file, head).unwrap();
    assert_eq!(cost(&store), Some(1_000_000));
    let mut out = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    out.write_all(tail.as_bytes()).unwrap();
    store.commit(at(20), vec![turn("a", 2.0, &[])]).unwrap();
    assert_eq!(cost(&store), Some(3_250_000));
    assert_eq!(cost(&store), Some(3_250_000));

    // 短いファイルに置き換われば、レビューは初めから読み直す。
    std::fs::write(&file, review_line(1, "a", 10, None)).unwrap();
    assert_eq!(cost(&store), Some(3_000_000));
}

#[test]
fn a_cost_under_a_cent_is_not_shown_as_zero() {
    let label = |state| cost_label(state, 40);
    assert_eq!(label(CardCostState::Complete), "API換算 $0.01未満");
    assert_eq!(
        label(CardCostState::Partial),
        "API換算 $0.01未満（一部は不明）"
    );
}

#[test]
fn a_model_name_of_another_shape_is_kept() {
    assert_eq!(model_name("claude-3-5-sonnet-20241022"), "Sonnet 3.5");
    assert_eq!(model_name("gpt-6-codex"), "gpt-6-codex");
    assert_eq!(model_name("claude-opus-new-one"), "claude-opus-new-one");
}
