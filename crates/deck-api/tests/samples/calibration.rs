//! 判断の答え合わせの集計（#216 の②）の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, at, case, schema};

fn counts(asked: u32, hits: u32, misses: u32, unanswered: u32, open: u32) -> CalibrationCounts {
    CalibrationCounts {
        asked,
        hits,
        misses,
        unanswered,
        open,
    }
}

fn tally(adopted: CalibrationCounts, declined: CalibrationCounts) -> CalibrationTally {
    CalibrationTally {
        adopted,
        declined,
        ..CalibrationTally::default()
    }
    .with_percents()
}

pub fn cases() -> Vec<Case> {
    vec![
        case(
            "calibration_stats_query",
            CalibrationStatsQuery {
                weeks: Some(4),
                project: Some(ProjectId("project-deck".into())),
            },
        ),
        case(
            "calibration_stats",
            CalibrationStats {
                weeks: 2,
                since: at("2026-11-30T03:00:00Z"),
                until: at("2026-12-14T03:00:00Z"),
                project: None,
                total: tally(counts(5, 3, 1, 1, 0), counts(3, 1, 2, 0, 0)),
                by_week: vec![
                    CalibrationWeek {
                        since: at("2026-11-30T03:00:00Z"),
                        until: at("2026-12-07T03:00:00Z"),
                        tally: tally(counts(2, 1, 0, 1, 0), counts(1, 0, 1, 0, 0)),
                    },
                    CalibrationWeek {
                        since: at("2026-12-07T03:00:00Z"),
                        until: at("2026-12-14T03:00:00Z"),
                        tally: tally(counts(3, 2, 1, 0, 0), counts(2, 1, 1, 0, 0)),
                    },
                ],
                by_project: vec![
                    CalibrationProject {
                        project: ProjectId("basketstar".into()),
                        tally: tally(counts(1, 1, 0, 0, 0), CalibrationCounts::default()),
                    },
                    CalibrationProject {
                        project: ProjectId("project-deck".into()),
                        tally: tally(counts(4, 2, 1, 1, 0), counts(3, 1, 2, 0, 0)),
                    },
                ],
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<CalibrationStats>(),
        schema::<CalibrationStatsQuery>(),
    ]
}
