//! 候補ごとの計測の結果（`measurement record`・`measurement results`）。`GET/POST
//! /v2/measurement-results` を、ターミナルや計測のスクリプトから使う。判定はサービスが付ける。

use deck_api::{
    AttentionStatus, IdeaId, IdempotencyKey, MeasuredBy, MeasurementResult, MeasurementResultList,
    MeasurementTarget, MeasurementVerdict, RecordMeasurementResultRequest, Timestamp, TrackId,
    measurement_paths, percent_encode,
};

use super::{MeasurementCommand, target_text};
use crate::board::endpoint;
use crate::http::{get_json, post_json};
use crate::weekly::short;
use crate::{CliError, Endpoint, args};

/// `measurement record` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasurementRecordCommand {
    pub server: Endpoint,
    pub request: RecordMeasurementResultRequest,
    pub json: bool,
}

/// `measurement results` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasurementResultsCommand {
    pub server: Endpoint,
    /// 省けば全部。
    pub target: Option<MeasurementTarget>,
    pub json: bool,
}

/// `record`（`recording`）か `results` の指定を読む。
pub(super) fn parse(
    recording: bool,
    rest: &[String],
    mut server: Option<String>,
    new_key: impl FnOnce() -> String,
    usage: &impl Fn(&str) -> CliError,
) -> Result<MeasurementCommand, CliError> {
    let (rest, json) = args::take_flag(rest, "--json");
    let mut targets = Vec::new();
    let (mut candidate, mut samples, mut measured_at) = (None, Vec::new(), None);
    let (mut measured_by, mut key, mut bad) = (None, None, None);
    args::split(&rest, false, usage, |name, value| {
        match name {
            "--server" => server = Some(value),
            "--track" => targets.push(MeasurementTarget::Track(TrackId(value))),
            "--idea" => targets.push(MeasurementTarget::Idea(IdeaId(value))),
            "--candidate" if recording => candidate = Some(value),
            "--value" if recording => match value.parse::<f64>() {
                Ok(v) if v.is_finite() => samples.push(v),
                _ => bad = Some(format!("--value は数にする: {value}")),
            },
            "--measured-at" if recording => match Timestamp::parse_rfc3339(&value) {
                Ok(at) => measured_at = Some(at),
                Err(_) => {
                    bad = Some(format!(
                        "--measured-at は 2026-12-22T15:00:00+09:00 の形にする: {value}"
                    ));
                }
            },
            "--by" if recording => match value.as_str() {
                "bot" => measured_by = Some(MeasuredBy::Bot),
                "user" => measured_by = Some(MeasuredBy::User),
                _ => bad = Some(format!("--by は bot か user: {value}")),
            },
            "--key" if recording => key = Some(value),
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    if targets.len() > 1 {
        return Err(usage("付けた先は1つにする"));
    }
    let target = targets.pop();
    let server = endpoint(server);
    if !recording {
        return Ok(MeasurementCommand::Results(MeasurementResultsCommand {
            server,
            target,
            json,
        }));
    }
    let target = target.ok_or_else(|| usage("--track か --idea で契約を付けた先を1つ書く"))?;
    let candidate = candidate.ok_or_else(|| usage("--candidate で候補の名前を書く"))?;
    let measured_by = measured_by.ok_or_else(|| usage("--by で計った人（bot か user）を書く"))?;
    if samples.is_empty() {
        return Err(usage("--value で seed ごとの値を書く"));
    }
    Ok(MeasurementCommand::Record(MeasurementRecordCommand {
        server,
        request: RecordMeasurementResultRequest {
            idempotency_key: IdempotencyKey(key.unwrap_or_else(new_key)),
            target,
            candidate,
            samples,
            measured_at,
            measured_by,
        },
        json,
    }))
}

pub fn record_measurement(
    command: &MeasurementRecordCommand,
) -> Result<MeasurementResult, CliError> {
    post_json(
        &command.server,
        measurement_paths::MEASUREMENT_RESULTS,
        &command.request,
    )
    .map_err(|error| match error {
        // 届いたかもしれないので、同じ鍵で送り直せるようにする。
        CliError::Unreachable(message) => CliError::Unreachable(format!(
            "{message}（同じ結果を送り直すときは --key {} を付ける）",
            command.request.idempotency_key.0
        )),
        other => other,
    })
}

/// 一覧の道のり。
fn results_path(target: Option<&MeasurementTarget>) -> String {
    let path = measurement_paths::MEASUREMENT_RESULTS;
    match target {
        None => path.to_string(),
        Some(MeasurementTarget::Track(id)) => format!("{path}?track={}", percent_encode(&id.0)),
        Some(MeasurementTarget::Idea(id)) => format!("{path}?idea={}", percent_encode(&id.0)),
    }
}

pub fn fetch_measurement_results(
    command: &MeasurementResultsCommand,
) -> Result<MeasurementResultList, CliError> {
    get_json(&command.server, &results_path(command.target.as_ref()))
}

fn verdict_text(verdict: MeasurementVerdict) -> &'static str {
    match verdict {
        MeasurementVerdict::Accept => "採る",
        MeasurementVerdict::Reject => "捨てる",
        MeasurementVerdict::Exception => "人が決める",
    }
}

/// 平均を有効数字9桁に丸めて見せる（99.33333333333331 のような端数を出さない）。
fn shown_mean(value: f64) -> f64 {
    format!("{value:.8e}").parse().unwrap_or(value)
}

/// 結果1つの行。見出しの行のあとに、字下げした行を続ける。
pub fn measurement_result_lines(item: &MeasurementResult, offset_secs: i32) -> Vec<String> {
    let by = match item.measured_by {
        MeasuredBy::Bot => "bot",
        MeasuredBy::User => "人",
    };
    let samples: Vec<String> = item.samples.iter().map(f64::to_string).collect();
    let mut lines = vec![
        format!(
            "{}  {}  候補：{}",
            verdict_text(item.verdict),
            target_text(&item.target),
            item.candidate
        ),
        format!(
            "  平均 {}（{}）  計った {}（{by}）",
            shown_mean(item.value),
            samples.join(" "),
            short(item.measured_at, offset_secs)
        ),
    ];
    lines.push(match &item.contract {
        Some(attached) => {
            let c = &attached.contract;
            format!(
                "  契約 {}：基準 {} → 目標 {}  誤差の幅 {}  seed {} 回  決めた {}",
                c.metric,
                c.baseline,
                c.target,
                c.noise_floor,
                c.seeds,
                short(attached.fixed_at, offset_secs)
            )
        }
        None => "  契約なし".into(),
    });
    if !item.reasons.is_empty() {
        let labels: Vec<&str> = item.reasons.iter().map(|r| r.label()).collect();
        lines.push(format!("  理由：{}", labels.join("、")));
    }
    if let Some(ask) = &item.ask {
        lines.push(match (ask.status, ask.decided) {
            (AttentionStatus::Open, _) => {
                format!("  判断待ち：答えを待っている（{}）", ask.attention.0)
            }
            (_, Some(verdict)) => {
                let at = ask.resolved_at.map(|at| short(at, offset_secs));
                format!(
                    "  利用者の答え：{}  {}",
                    verdict_text(verdict),
                    at.unwrap_or_default()
                )
            }
            (_, None) => "  判断待ち：答えないまま閉じた".into(),
        });
    }
    lines
}

/// 一覧の行。先頭に判定ごとの数を出す。
pub fn measurement_results_lines(list: &MeasurementResultList, offset_secs: i32) -> Vec<String> {
    let count = |verdict| list.items.iter().filter(|r| r.verdict == verdict).count();
    let mut lines = if list.items.is_empty() {
        vec!["残した計測の結果はない".to_string()]
    } else {
        vec![format!(
            "計測の結果 {} 件（採る {}・捨てる {}・人が決める {}）",
            list.items.len(),
            count(MeasurementVerdict::Accept),
            count(MeasurementVerdict::Reject),
            count(MeasurementVerdict::Exception)
        )]
    };
    if list.unreadable > 0 {
        lines.push(format!(
            "読めない行が {} 行ある（飛ばした）",
            list.unreadable
        ));
    }
    lines.extend(
        list.items
            .iter()
            .flat_map(|item| measurement_result_lines(item, offset_secs)),
    );
    lines
}

#[cfg(test)]
mod tests {
    use deck_api::{
        AcceptRule, AttachedMeasurement, AttentionId, MeasurementAsk, MeasurementContract,
        MeasurementReason, MetricDirection,
    };

    use super::super::parse_measurement;
    use super::*;

    fn parse_line(line: &str) -> Result<MeasurementCommand, CliError> {
        let words: Vec<String> = line.split(' ').map(String::from).collect();
        parse_measurement(&words, None, || "k-new".into())
    }

    const RECORD: &str = "measurement record --track t-1 --candidate 索引を足す --value 98 \
        --value -101.5 --by bot";

    #[test]
    fn record_collects_the_result() {
        let MeasurementCommand::Record(command) = parse_line(RECORD).unwrap() else {
            panic!("record ではない");
        };
        let request = command.request;
        assert_eq!(
            request.target,
            MeasurementTarget::Track(TrackId("t-1".into()))
        );
        assert_eq!(request.candidate, "索引を足す");
        assert_eq!(request.samples, vec![98.0, -101.5]);
        assert_eq!(request.measured_by, MeasuredBy::Bot);
        assert_eq!(request.measured_at, None);
        assert_eq!(request.idempotency_key.0, "k-new");

        let full = format!("{RECORD} --measured-at 2026-12-22T15:00:00+09:00 --key k1 --json");
        let MeasurementCommand::Record(command) = parse_line(&full).unwrap() else {
            panic!("record ではない");
        };
        assert!(command.json);
        assert_eq!(command.request.idempotency_key.0, "k1");
        assert_eq!(
            command.request.measured_at.unwrap().to_string(),
            "2026-12-22T06:00:00Z"
        );
    }

    #[test]
    fn record_refuses_missing_and_bad_options() {
        let err = |line: &str| match parse_line(line) {
            Err(CliError::Usage(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(err(&RECORD.replace("--track t-1 ", "")).contains("--track か --idea"));
        assert!(err(&RECORD.replace(" --by bot", "")).contains("--by で"));
        assert!(err(&RECORD.replace("--by bot", "--by me")).contains("--by は bot か user"));
        assert!(err(&RECORD.replace("98", "NaN")).contains("--value は数にする"));
        assert!(err(&format!("{RECORD} --measured-at 昨日")).contains("--measured-at は"));
        assert!(err(&format!("{RECORD} --idea i-1")).contains("付けた先は1つにする"));
        assert!(
            err("measurement record --track t-1 --candidate a --by bot").contains("--value で")
        );
        assert!(
            err("measurement record --track t-1 --value 1 --by bot").contains("--candidate で")
        );
        assert!(err("measurement results --by bot").contains("知らない指定 --by"));
    }

    #[test]
    fn results_can_be_narrowed() {
        let path = |line: &str| match parse_line(line).unwrap() {
            MeasurementCommand::Results(command) => results_path(command.target.as_ref()),
            other => panic!("{other:?}"),
        };
        assert_eq!(path("measurement results"), "/v2/measurement-results");
        assert_eq!(
            path("measurement results --track t-1"),
            "/v2/measurement-results?track=t-1"
        );
        assert_eq!(
            path("measurement results --idea a&b"),
            "/v2/measurement-results?idea=a%26b"
        );
    }

    #[test]
    fn lines_show_the_verdict_and_the_contract_at_that_time() {
        let at = Timestamp::from_unix_secs(1_800_000_000).unwrap();
        let target = MeasurementTarget::Track(TrackId("t-1".into()));
        let rejected = MeasurementResult {
            target: target.clone(),
            candidate: "索引を足す".into(),
            samples: vec![109.0, 110.0, 111.0],
            value: 110.0,
            measured_at: at,
            measured_by: MeasuredBy::Bot,
            recorded_at: at,
            contract: Some(AttachedMeasurement {
                target: target.clone(),
                contract: MeasurementContract {
                    metric: "p95（ms）".into(),
                    direction: MetricDirection::LowerIsBetter,
                    baseline: 120.0,
                    target: 100.0,
                    noise_floor: 5.0,
                    seeds: 3,
                    held_out: Some("1日分".into()),
                    forbidden: vec![],
                    rule: AcceptRule::Both,
                },
                fixed_at: at,
            }),
            verdict: MeasurementVerdict::Reject,
            reasons: vec![MeasurementReason::TargetNotReached],
            ask: None,
        };
        let unclear = MeasurementResult {
            contract: None,
            measured_by: MeasuredBy::User,
            verdict: MeasurementVerdict::Exception,
            reasons: vec![MeasurementReason::NoContract],
            ..rejected.clone()
        };
        let list = MeasurementResultList {
            items: vec![rejected, unclear],
            unreadable: 1,
        };
        let lines = measurement_results_lines(&list, 0);
        assert_eq!(
            lines[0],
            "計測の結果 2 件（採る 0・捨てる 1・人が決める 1）"
        );
        assert_eq!(lines[1], "読めない行が 1 行ある（飛ばした）");
        assert_eq!(lines[2], "捨てる  Track t-1  候補：索引を足す");
        assert!(lines[3].starts_with("  平均 110（109 110 111）  計った "));
        assert!(
            lines[4].starts_with("  契約 p95（ms）：基準 120 → 目標 100  誤差の幅 5  seed 3 回")
        );
        assert_eq!(lines[5], "  理由：目標に届いていない");
        assert!(lines[7].ends_with("（人）"));
        assert_eq!(lines[8], "  契約なし");
        let mut asked = list.items[1].clone();
        asked.ask = Some(MeasurementAsk {
            attention: AttentionId("measurement:1".into()),
            status: AttentionStatus::Open,
            decided: None,
            resolved_at: None,
        });
        let last = |item: &MeasurementResult| measurement_result_lines(item, 0).pop().unwrap();
        assert_eq!(
            last(&asked),
            "  判断待ち：答えを待っている（measurement:1）"
        );
        let ask = asked.ask.as_mut().unwrap();
        ask.status = AttentionStatus::Answered;
        ask.decided = Some(MeasurementVerdict::Accept);
        ask.resolved_at = Some(at);
        assert!(last(&asked).starts_with("  利用者の答え：採る  "));
        assert_eq!(shown_mean(298.0 / 3.0).to_string(), "99.3333333");
        assert_eq!(
            measurement_results_lines(&MeasurementResultList::default(), 0),
            vec!["残した計測の結果はない".to_string()]
        );
    }
}
