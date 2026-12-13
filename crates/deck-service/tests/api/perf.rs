//! 画面の表示時間の記録（`POST`・`GET /v2/perf`、#243）。

use crate::common::*;

#[tokio::test]
async fn records_samples_and_reports_percentiles_per_op() {
    let h = harness();
    let samples: Vec<PerfSample> = (1..=20)
        .map(|ms| PerfSample {
            op: PerfOp::Thread,
            ms: ms * 10,
            narrow: ms <= 5,
        })
        .chain([PerfSample {
            op: PerfOp::Startup,
            ms: 800,
            narrow: false,
        }])
        .collect();
    let response = h.post(PERF_PATH, &PerfBatch { samples }).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let report: PerfReport = read(h.get(PERF_PATH).await).await;
    assert_eq!(report.days, 7);
    let ops: Vec<PerfOp> = report.ops.iter().map(|stats| stats.op).collect();
    assert_eq!(ops, vec![PerfOp::Startup, PerfOp::Thread]);
    let thread = &report.ops[1];
    assert_eq!(
        (
            thread.count,
            thread.p50_ms,
            thread.p95_ms,
            thread.max_ms,
            thread.narrow
        ),
        (20, 100, 190, 200, 5)
    );

    let report: PerfReport = read(h.get(&format!("{PERF_PATH}?days=99")).await).await;
    assert_eq!(report.days, 30, "日数は30日までにする");
}

#[tokio::test]
async fn refuses_too_many_samples_at_once() {
    let h = harness();
    let samples = vec![
        PerfSample {
            op: PerfOp::Home,
            ms: 1,
            narrow: false,
        };
        PERF_BATCH_MAX + 1
    ];
    let response = h.post(PERF_PATH, &PerfBatch { samples }).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let report: PerfReport = read(h.get(PERF_PATH).await).await;
    assert!(report.ops.is_empty());
}
