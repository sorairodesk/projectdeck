//! 費用の台帳（`GET /v2/cost-ledger`、#229 の①）。
//!
//! 保存先に残っているターンの終わり（`TurnFinished`）の費用を、そのたびに数える。新しい表は作らない。
//! 企画と Track は今の紐づけで決める（[`deck_api::CostLedger`] の決まり）。
//!
//! - セッションの紐づけから企画を集める。`Project` はその企画、`Work` は作業の企画、`Track` は
//!   Track の企画。企画が1つならその企画、2つ以上なら「いくつもの企画」、なければ「紐づけなし」。
//! - Track の行には、Track にちょうど1つ紐づくセッションだけを入れる。2つ以上の Track に紐づく
//!   セッションは、どれかに寄せると二重に数えるか偏るので、Track の行には入れない。
//! - 実行役は、セッションの役割とモデルの組。保存先にないセッション（消したものなど）は「役割なし」
//!   「モデル不明」に入る。
//! - 画面に出さないセッションの費用も数える（払った額は消えないので）。
//! - Idea の一括の判定（`idea_judgments.rs`）は使い捨ての `claude` でターンの記録がないので、判定の側が
//!   残した費用を足す。企画の行と、実行役の「Idea の判定 / モデル」の行に入る。セッションの数には入れない。
//! - 独立レビュー（`merge_queue/review_costs.rs`、#2832）も同じように、企画の行と、実行役の
//!   「独立レビュー / モデル」の行に足す。費用もトークンも分からない回は数えない。予算の決まりと費用の
//!   見張りが使う台帳（[`Service::work_cost_ledger`]）には入れない。
//! - 看板のカードに出す Track の累計は、下位の [`run_cost`] が数える。

pub(super) mod run_cost;

use std::collections::{BTreeSet, HashMap, HashSet};

use super::idea_judgments::JudgeCost;
use super::merge_queue::review_costs::{self, ReviewCost};
use super::*;

/// 期間を省いたときに、さかのぼる長さ（7日）。
const DEFAULT_PERIOD_SECS: i64 = 7 * 86_400;

/// 「紐づけなし」の行の名前。
const UNBOUND_LABEL: &str = "紐づけなし";
/// 「いくつもの企画」の行の名前。
const SHARED_LABEL: &str = "いくつもの企画";
/// Idea の一括の判定の、実行役の名前。
const IDEA_JUDGE_LABEL: &str = "Idea の判定";
/// 独立レビューの、実行役の名前。
const REVIEW_LABEL: &str = "独立レビュー";

/// 1行ぶんの数え途中。セッションは重ねて数えないように集合で持つ。
#[derive(Default)]
struct Sum {
    tally: CostTally,
    sessions: HashSet<SessionId>,
}

impl Sum {
    fn add(&mut self, session: &SessionId, usage: &Usage) {
        self.add_usage(usage);
        self.sessions.insert(session.clone());
    }

    fn add_usage(&mut self, usage: &Usage) {
        let tally = &mut self.tally;
        tally.cost_micro_usd += micro_usd(usage.cost_usd);
        tally.input_tokens += i64::from(usage.input_tokens);
        tally.output_tokens += i64::from(usage.output_tokens);
        tally.cache_read_tokens += i64::from(usage.cache_read_tokens);
        tally.turns = tally.turns.saturating_add(1);
    }

    fn finish(self) -> CostTally {
        CostTally {
            sessions: u32::try_from(self.sessions.len()).unwrap_or(u32::MAX),
            ..self.tally
        }
    }
}

/// ドルを 100万分の1ドルの整数に直す。負の値や数でない値（壊れた記録）は 0 にする。
pub(super) fn micro_usd(cost_usd: f64) -> i64 {
    if cost_usd.is_finite() && cost_usd > 0.0 {
        // f64 から i64 へは、範囲を超えると端に寄るので、壊れた大きな値でも落ちない。
        (cost_usd * 1_000_000.0).round() as i64
    } else {
        0
    }
}

/// 企画の行のどこに入るか。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ProjectKey {
    One(ProjectId),
    Shared,
    Unbound,
}

/// セッションをどの行に入れるか。ターンごとではなく、セッションごとに一度だけ決める。
struct Place {
    project: ProjectKey,
    track: Option<TrackId>,
    executor: (Option<SessionRole>, Option<String>),
}

fn place(session: &SessionId, state: &StoredState) -> Place {
    let track_project: HashMap<&TrackId, &ProjectId> =
        state.tracks.iter().map(|t| (&t.id, &t.project)).collect();
    let mut projects = BTreeSet::new();
    let mut tracks = BTreeSet::new();
    for binding in state.bindings.iter().filter(|b| &b.session == session) {
        match &binding.target {
            BindingTarget::Project(project) => {
                projects.insert(project.clone());
            }
            BindingTarget::Work(work) => {
                projects.insert(work.project.clone());
            }
            BindingTarget::Track(track) => {
                // しまった Track は今の状態にないので、企画は分からない（Track の行には入る）。
                if let Some(project) = track_project.get(track) {
                    projects.insert((*project).clone());
                }
                tracks.insert(track.clone());
            }
        }
    }
    let project = match projects.len() {
        0 => ProjectKey::Unbound,
        1 => ProjectKey::One(projects.into_iter().next().expect("1つある")),
        _ => ProjectKey::Shared,
    };
    let track = (tracks.len() == 1).then(|| tracks.into_iter().next().expect("1つある"));
    let executor = state
        .sessions
        .iter()
        .find(|s| &s.id == session)
        .map_or((None, None), |s| (s.role, s.model.clone()));
    Place {
        project,
        track,
        executor,
    }
}

fn role_label(role: Option<SessionRole>) -> &'static str {
    match role {
        Some(SessionRole::Work) => "作業",
        Some(SessionRole::Chat) => "会話",
        Some(SessionRole::Coordinator) => "統括 dot",
        None => "役割なし",
    }
}

/// 金額の多い順、同じなら名前の順。
fn sorted(mut rows: Vec<CostLedgerRow>) -> Vec<CostLedgerRow> {
    rows.sort_by(|a, b| {
        b.tally
            .cost_micro_usd
            .cmp(&a.tally.cost_micro_usd)
            .then_with(|| a.label.cmp(&b.label))
    });
    rows
}

/// 台帳を数える。`turns` は期間の中に終わったターン、`judged` は期間の中の Idea の判定の費用、`reviews` は
/// 期間の中の独立レビューの費用。
pub(crate) fn ledger(
    state: &StoredState,
    turns: &[(Timestamp, TurnFinished)],
    judged: &[JudgeCost],
    reviews: &[ReviewCost],
    generated_at: Timestamp,
    since: Timestamp,
    until: Timestamp,
) -> CostLedger {
    let mut places: HashMap<&SessionId, Place> = HashMap::new();
    let mut total = Sum::default();
    let mut by_project: HashMap<ProjectKey, Sum> = HashMap::new();
    let mut by_track: HashMap<TrackId, Sum> = HashMap::new();
    let mut by_executor: HashMap<(Option<SessionRole>, Option<String>), Sum> = HashMap::new();
    for (_, turn) in turns {
        let session = &turn.session;
        let place = places
            .entry(session)
            .or_insert_with(|| place(session, state));
        total.add(session, &turn.usage);
        by_project
            .entry(place.project.clone())
            .or_default()
            .add(session, &turn.usage);
        if let Some(track) = &place.track {
            by_track
                .entry(track.clone())
                .or_default()
                .add(session, &turn.usage);
        }
        by_executor
            .entry(place.executor.clone())
            .or_default()
            .add(session, &turn.usage);
    }
    // ターンの記録がない使い捨ての実行。実行役の行は、何をしたかとモデルで分ける。
    let judged = judged
        .iter()
        .map(|c| (IDEA_JUDGE_LABEL, &c.project, &c.model, c.usage.clone()));
    let reviews = reviews
        .iter()
        .filter_map(|c| Some((REVIEW_LABEL, &c.project, &c.model, c.usage()?)));
    let mut by_disposable: HashMap<(&str, Option<String>), Sum> = HashMap::new();
    for (what, project, model, usage) in judged.chain(reviews) {
        total.add_usage(&usage);
        by_project
            .entry(ProjectKey::One(project.clone()))
            .or_default()
            .add_usage(&usage);
        by_disposable
            .entry((what, model.clone()))
            .or_default()
            .add_usage(&usage);
    }
    let project_name = |id: &ProjectId| {
        state
            .projects
            .iter()
            .find(|p| &p.id == id)
            .map_or_else(|| id.0.clone(), |p| p.name.clone())
    };
    let by_project = by_project
        .into_iter()
        .map(|(key, sum)| {
            let (kind, label, project) = match key {
                ProjectKey::One(id) => (CostLedgerRowKind::Project, project_name(&id), Some(id)),
                ProjectKey::Shared => (CostLedgerRowKind::Shared, SHARED_LABEL.into(), None),
                ProjectKey::Unbound => (CostLedgerRowKind::Unbound, UNBOUND_LABEL.into(), None),
            };
            CostLedgerRow {
                kind,
                label,
                project,
                track: None,
                role: None,
                model: None,
                tally: sum.finish(),
            }
        })
        .collect();
    let by_track = by_track
        .into_iter()
        .map(|(id, sum)| {
            let track = state.tracks.iter().find(|t| t.id == id);
            CostLedgerRow {
                kind: CostLedgerRowKind::Track,
                label: track.map_or_else(|| id.0.clone(), |t| t.title.clone()),
                project: track.map(|t| t.project.clone()),
                track: Some(id),
                role: None,
                model: None,
                tally: sum.finish(),
            }
        })
        .collect();
    let by_executor = by_executor
        .into_iter()
        .map(|((role, model), sum)| CostLedgerRow {
            kind: CostLedgerRowKind::Executor,
            label: format!(
                "{} / {}",
                role_label(role),
                model.as_deref().unwrap_or("モデル不明")
            ),
            project: None,
            track: None,
            role,
            model,
            tally: sum.finish(),
        })
        .chain(
            by_disposable
                .into_iter()
                .map(|((what, model), sum)| CostLedgerRow {
                    kind: CostLedgerRowKind::Executor,
                    label: format!("{what} / {}", model.as_deref().unwrap_or("モデル不明")),
                    project: None,
                    track: None,
                    role: None,
                    model,
                    tally: sum.finish(),
                }),
        )
        .collect();
    CostLedger {
        generated_at,
        since,
        until,
        total: total.finish(),
        by_project: sorted(by_project),
        by_track: sorted(by_track),
        by_executor: sorted(by_executor),
    }
}

impl Service {
    /// `GET /v2/cost-ledger`。期間を省けば直近7日。
    pub fn cost_ledger(&self, query: CostLedgerQuery) -> Result<CostLedger, ApiError> {
        self.ledger_of(query, true)
    }

    /// 独立レビューの費用を入れない台帳。予算の決まりと費用の見張りはこちらを使う（#2832 で台帳に
    /// レビューを足しても、止める・知らせる条件は変えない）。
    pub(super) fn work_cost_ledger(&self, query: CostLedgerQuery) -> Result<CostLedger, ApiError> {
        self.ledger_of(query, false)
    }

    fn ledger_of(
        &self,
        query: CostLedgerQuery,
        with_reviews: bool,
    ) -> Result<CostLedger, ApiError> {
        let now = self.clock.now();
        // 省いたときは、今の秒に終わったターンも入るように、終わりを1秒先にする（終わりは含まない）。
        let until = match query.until {
            Some(until) => until,
            None => Timestamp::from_unix_secs(now.unix_secs() + 1)
                .ok_or_else(|| invalid("台帳の期間の終わりが表せない"))?,
        };
        let since = match query.since {
            Some(since) => since,
            None => Timestamp::from_unix_secs(until.unix_secs() - DEFAULT_PERIOD_SECS)
                .ok_or_else(|| invalid("台帳の期間の始まりが表せない"))?,
        };
        if since >= until {
            return Err(invalid(
                "台帳の期間は、始まり（since）を終わり（until）より前にする",
            ));
        }
        let inner = lock(&self.inner);
        let state = inner.store.state()?;
        let turns = inner.store.finished_turns(since, until)?;
        drop(inner);
        let judged = lock(&self.idea_judgments).costs(since, until);
        let findings = lock(&self.review_findings).path();
        let reviews = match findings.filter(|_| with_reviews) {
            Some(path) => review_costs::between(&review_costs::file_beside(&path), since, until),
            None => Vec::new(),
        };
        Ok(ledger(&state, &turns, &judged, &reviews, now, since, until))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_800_000_000 + secs).unwrap()
    }

    fn turn(session: &str, cost_usd: f64) -> (Timestamp, TurnFinished) {
        (
            at(0),
            TurnFinished {
                session: SessionId(session.into()),
                turn_id: None,
                is_error: false,
                stop_reason: None,
                duration_ms: 1_000,
                usage: Usage {
                    input_tokens: 100,
                    output_tokens: 10,
                    cache_read_tokens: 1_000,
                    cost_usd,
                },
                models: Vec::new(),
            },
        )
    }

    fn bind(session: &str, target: BindingTarget) -> WorkBinding {
        WorkBinding {
            target,
            session: SessionId(session.into()),
        }
    }

    fn project(id: &str, name: &str) -> ProjectSummary {
        let value = serde_json::json!({
            "id": id, "name": name, "column": "in_progress", "active": true,
        });
        serde_json::from_value(value).expect("企画の最小の形")
    }

    fn row<'a>(rows: &'a [CostLedgerRow], label: &str) -> &'a CostLedgerRow {
        rows.iter()
            .find(|r| r.label == label)
            .unwrap_or_else(|| panic!("{label} の行がない: {rows:?}"))
    }

    #[test]
    fn costs_are_split_by_project_track_and_executor_without_counting_twice() {
        let deck = ProjectId("deck".into());
        let other = ProjectId("other".into());
        let track: Track = serde_json::from_value(serde_json::json!({
            "id": "t1", "project": "deck", "title": "worktree のフック", "column": "in_progress",
            "created_at": "2027-01-15T08:00:00Z", "updated_at": "2027-01-15T08:00:00Z",
        }))
        .expect("Track の最小の形");
        let state = StoredState {
            projects: vec![project("deck", "Project Deck"), project("other", "ほか")],
            tracks: vec![track],
            bindings: vec![
                // a: Track 経由で deck。
                bind("a", BindingTarget::Track(TrackId("t1".into()))),
                // b: 企画 deck に直接。
                bind("b", BindingTarget::Project(deck.clone())),
                // c: 2つの企画（統括 dot のような）。
                bind("c", BindingTarget::Project(deck.clone())),
                bind("c", BindingTarget::Project(other)),
            ],
            ..StoredState::default()
        };
        // d は紐づけなし。
        let turns = vec![
            turn("a", 1.0),
            turn("a", 0.5),
            turn("b", 0.25),
            turn("c", 2.0),
            turn("d", 0.125),
        ];
        let ledger = ledger(&state, &turns, &[], &[], at(10), at(-100), at(100));
        assert_eq!(ledger.total.cost_micro_usd, 3_875_000);
        assert_eq!(ledger.total.turns, 5);
        assert_eq!(ledger.total.sessions, 4);
        assert_eq!(ledger.total.input_tokens, 500);

        // 企画の行を足すと合計になる（二重に数えない）。多い順。
        let labels: Vec<_> = ledger.by_project.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["いくつもの企画", "Project Deck", "紐づけなし"]);
        let sum: i64 = ledger
            .by_project
            .iter()
            .map(|r| r.tally.cost_micro_usd)
            .sum();
        assert_eq!(sum, ledger.total.cost_micro_usd);
        let deck_row = row(&ledger.by_project, "Project Deck");
        assert_eq!(deck_row.kind, CostLedgerRowKind::Project);
        assert_eq!(deck_row.project, Some(deck.clone()));
        assert_eq!(deck_row.tally.cost_micro_usd, 1_750_000);
        assert_eq!((deck_row.tally.sessions, deck_row.tally.turns), (2, 3));
        assert_eq!(
            row(&ledger.by_project, "いくつもの企画").kind,
            CostLedgerRowKind::Shared
        );
        assert_eq!(
            row(&ledger.by_project, "紐づけなし").kind,
            CostLedgerRowKind::Unbound
        );

        // Track の行は Track に紐づくセッションだけ。
        assert_eq!(ledger.by_track.len(), 1);
        let track_row = &ledger.by_track[0];
        assert_eq!(track_row.label, "worktree のフック");
        assert_eq!(track_row.project, Some(deck));
        assert_eq!(track_row.tally.cost_micro_usd, 1_500_000);

        // 保存先にないセッションは「役割なし / モデル不明」にまとまる。
        assert_eq!(ledger.by_executor.len(), 1);
        assert_eq!(ledger.by_executor[0].label, "役割なし / モデル不明");
        assert_eq!(ledger.by_executor[0].tally.sessions, 4);
    }

    #[test]
    fn idea_judgments_are_added_to_the_project_and_their_own_executor_row() {
        let state = StoredState {
            projects: vec![project("deck", "Project Deck")],
            bindings: vec![bind("a", BindingTarget::Project(ProjectId("deck".into())))],
            ..StoredState::default()
        };
        let judged = [JudgeCost {
            at: at(0),
            project: ProjectId("deck".into()),
            model: Some("model-a".into()),
            usage: turn("a", 0.5).1.usage,
        }];
        let ledger = ledger(
            &state,
            &[turn("a", 1.0)],
            &judged,
            &[],
            at(10),
            at(-100),
            at(100),
        );
        assert_eq!(ledger.total.cost_micro_usd, 1_500_000);
        assert_eq!((ledger.total.turns, ledger.total.sessions), (2, 1));
        assert_eq!(ledger.by_project.len(), 1);
        assert_eq!(ledger.by_project[0].tally.cost_micro_usd, 1_500_000);
        let judge = row(&ledger.by_executor, "Idea の判定 / model-a");
        assert_eq!(judge.tally.cost_micro_usd, 500_000);
        assert_eq!((judge.role, judge.tally.sessions), (None, 0));
    }

    #[test]
    fn reviews_are_added_to_the_project_and_unknown_ones_are_not_counted() {
        let state = StoredState {
            projects: vec![project("deck", "Project Deck")],
            ..StoredState::default()
        };
        let review = |cost_usd: Option<f64>| ReviewCost {
            v: 1,
            kind: "review".into(),
            at: at(0),
            project: ProjectId("deck".into()),
            repo: "example/deck".into(),
            pr: 7,
            head: "h1".into(),
            reviewer: "claude".into(),
            ok: true,
            model: cost_usd.map(|_| "model-a".into()),
            cost_usd,
            tokens: None,
        };
        let reviews = [review(Some(0.5)), review(None)];
        let ledger = ledger(&state, &[], &[], &reviews, at(10), at(-100), at(100));
        assert_eq!(ledger.total.cost_micro_usd, 500_000);
        assert_eq!((ledger.total.turns, ledger.total.sessions), (1, 0));
        assert_eq!(ledger.by_project[0].tally.cost_micro_usd, 500_000);
        assert_eq!(ledger.by_executor.len(), 1);
        assert_eq!(ledger.by_executor[0].label, "独立レビュー / model-a");
    }

    #[test]
    fn broken_costs_count_as_zero() {
        assert_eq!(micro_usd(f64::NAN), 0);
        assert_eq!(micro_usd(-1.0), 0);
        assert_eq!(micro_usd(0.000_000_4), 0);
        assert_eq!(micro_usd(0.000_000_6), 1);
        assert_eq!(micro_usd(f64::INFINITY), 0);
    }

    #[test]
    fn no_turns_make_an_empty_ledger() {
        let ledger = ledger(&StoredState::default(), &[], &[], &[], at(0), at(-1), at(0));
        assert_eq!(ledger.total, CostTally::default());
        assert!(ledger.by_project.is_empty() && ledger.by_executor.is_empty());
    }
}
