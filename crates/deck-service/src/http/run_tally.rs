//! 実績表（`GET /v2/run-tally`、#247 の③）。利用者と MCP の読み取りに使う。[`Route`] には入れないので
//! ここで足す。ほかの API と同じく、Host・トークン・Origin の確かめを通る。
//!
//! 数えるのは service の [`Service::run_outcome_tally`] で、ここは問い合わせと応答を deck-api の型
//! （[`RunTallyQuery`]・[`RunTallyTable`]）とのあいだで写すだけ。

use super::*;
use crate::{RunTally, RunTallyReport, THIN_RUNS, TallyFilter};

// 「件数が少ない」の境は service と deck-api で同じにする。
const _: () = assert!(THIN_RUNS == RUN_TALLY_THIN_RUNS);

pub(super) fn routes() -> Router<Arc<Service>> {
    async fn tally(State(service): State<Arc<Service>>, uri: Uri) -> Response {
        blocking(service, move |s| {
            let query: RunTallyQuery = query(&uri)?;
            let report = s
                .run_outcome_tally(&filter(query))
                .map_err(crate::service::internal)?;
            json(table(report))
        })
        .await
    }

    Router::new().route(RUN_TALLY_PATH, axum::routing::get(tally))
}

fn filter(query: RunTallyQuery) -> TallyFilter {
    TallyFilter {
        project: query.project,
        since: query.since,
        until: query.until,
    }
}

fn table(report: RunTallyReport) -> RunTallyTable {
    RunTallyTable {
        recording: report.recording,
        rows: report.rows.into_iter().map(row).collect(),
    }
}

fn row(tally: RunTally) -> RunTallyRow {
    RunTallyRow {
        kind: tally.kind,
        executor: tally.executor,
        model: tally.model,
        effort: tally.effort,
        runs: tally.runs,
        adopted: tally.adopted,
        reverted: tally.reverted,
        abandoned: tally.abandoned,
        failed: tally.failed,
        median_cost_micro_usd: tally.median_cost_micro_usd,
        median_active_ms: i64::try_from(tally.median_active_ms).unwrap_or(i64::MAX),
        thin: tally.thin,
    }
}
