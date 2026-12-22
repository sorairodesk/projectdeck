//! 計測の契約と候補ごとの結果（`measurement`、#205 の続き）。`GET/PUT /v2/measurement-contracts` と
//! `POST /v2/measurement-contracts/remove` を、ターミナルから見る・付ける・外す。
//!
//! 付けるときは、サービスに送る前に手元でも契約の欠け（[`MeasurementContract::gaps`]）を確かめ、
//! 欠けがあれば送らずに欠けの中身を出す（サービスも同じ確かめで断る）。候補ごとの結果を残す・
//! 一覧にするのは [`results`]。

use deck_api::{
    AcceptRule, AttachedMeasurement, IdeaId, MeasurementContract, MeasurementContractList,
    MeasurementTarget, MetricDirection, RemoveMeasurementContractRequest,
    SetMeasurementContractRequest, TrackId, measurement_paths,
};

use crate::board::endpoint;
use crate::http::{get_json, post_no_content, put_json};
use crate::weekly::short;
use crate::{CliError, Endpoint, args};

mod results;
pub use results::*;

pub const MEASUREMENT_USAGE: &str = "deck-cli measurement list [--json] [--server <URL>]
    Idea と Track に付けた計測の契約を、決めた時刻の古い順に出す。

deck-cli measurement set (--track <Track の ID> | --idea <Idea の ID>) --metric <測るもの>
        --direction higher|lower --baseline <今の値> --target <目標> --noise <誤差の幅>
        --seeds <回数> --held-out <取り置きのデータ> [--forbidden <してはいけないこと>]...
        --rule beats_baseline|reaches_target|both [--json] [--server <URL>]
    契約を付ける（付いていれば置き換え、決めた時刻を新しくする）。欠けがあれば送らずに中身を出す。
    --forbidden は何回でも書ける。

deck-cli measurement remove (--track <Track の ID> | --idea <Idea の ID>) [--server <URL>]
    契約を外す。付いていなければ何もしない。

deck-cli measurement record (--track <Track の ID> | --idea <Idea の ID>) --candidate <候補の名前>
        --value <seed ごとの値>... --by bot|user [--measured-at <計った時刻>] [--key <再送の鍵>]
        [--json] [--server <URL>]
    候補を計った結果を残す。付いている契約に当てて、採る・捨てる・人が決める、のどれかを付ける
    （記録だけで、コードや Track には何もしない）。--value は seed の数だけ書く。--measured-at は
    2026-12-22T15:00:00+09:00 の形で、省けば今。

deck-cli measurement results [--track <Track の ID> | --idea <Idea の ID>] [--json] [--server <URL>]
    残した結果と判定を、残した順に、計ったときの契約と一緒に出す。";

/// `measurement list` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasurementListCommand {
    pub server: Endpoint,
    pub json: bool,
}

/// `measurement set` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasurementSetCommand {
    pub server: Endpoint,
    pub request: SetMeasurementContractRequest,
    pub json: bool,
}

/// `measurement remove` の内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasurementRemoveCommand {
    pub server: Endpoint,
    pub target: MeasurementTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeasurementCommand {
    List(MeasurementListCommand),
    Set(MeasurementSetCommand),
    Remove(MeasurementRemoveCommand),
    Record(MeasurementRecordCommand),
    Results(MeasurementResultsCommand),
}

pub fn parse_measurement(
    args: &[String],
    server: Option<String>,
    new_key: impl FnOnce() -> String,
) -> Result<MeasurementCommand, CliError> {
    let usage = |message: &str| CliError::Usage(format!("{message}\n{MEASUREMENT_USAGE}"));
    let [command, action, rest @ ..] = args else {
        return Err(usage("コマンドがない"));
    };
    if command != "measurement" {
        return Err(usage("知らないコマンド"));
    }
    if matches!(action.as_str(), "record" | "results") {
        return results::parse(action == "record", rest, server, new_key, &usage);
    }
    let (rest, json) = args::take_flag(rest, "--json");
    let mut server = server;
    let mut targets = Vec::new();
    let mut fields = ContractFields::default();
    let mut bad = None;
    let set = action == "set";
    args::split(&rest, false, &usage, |name, value| {
        match name {
            "--server" => server = Some(value),
            "--track" if action != "list" => targets.push(MeasurementTarget::Track(TrackId(value))),
            "--idea" if action != "list" => targets.push(MeasurementTarget::Idea(IdeaId(value))),
            _ if set => {
                if let Err(message) = fields.apply(name, value) {
                    match message {
                        Some(message) => bad = Some(message),
                        None => return false,
                    }
                }
            }
            _ => return false,
        }
        true
    })?;
    if let Some(message) = bad {
        return Err(usage(&message));
    }
    let target = || match targets.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(usage("--track か --idea で付ける先を1つ書く")),
        _ => Err(usage("付ける先は1つにする")),
    };
    let server = endpoint(server);
    match action.as_str() {
        "list" => Ok(MeasurementCommand::List(MeasurementListCommand {
            server,
            json,
        })),
        "set" => {
            let target = target()?;
            let contract = fields.contract().map_err(|m| usage(&m))?;
            let gaps = contract.gaps();
            if !gaps.is_empty() {
                let labels: Vec<&str> = gaps.iter().map(|g| g.label()).collect();
                return Err(usage(&format!(
                    "契約に欠けがあるので送らない: {}",
                    labels.join("、")
                )));
            }
            Ok(MeasurementCommand::Set(MeasurementSetCommand {
                server,
                request: SetMeasurementContractRequest { target, contract },
                json,
            }))
        }
        "remove" if !json => Ok(MeasurementCommand::Remove(MeasurementRemoveCommand {
            server,
            target: target()?,
        })),
        "remove" => Err(usage("remove に --json はない")),
        _ => Err(usage("知らない操作")),
    }
}

/// `set` の指定から集める契約の欄。
#[derive(Debug, Default)]
struct ContractFields {
    metric: Option<String>,
    direction: Option<MetricDirection>,
    baseline: Option<f64>,
    target: Option<f64>,
    noise: Option<f64>,
    seeds: Option<u32>,
    held_out: Option<String>,
    forbidden: Vec<String>,
    rule: Option<AcceptRule>,
}

impl ContractFields {
    /// 指定を1つ受け取る。知らない指定は `Err(None)`、値が読めなければ `Err(Some(理由))`。
    fn apply(&mut self, name: &str, value: String) -> Result<(), Option<String>> {
        let number = |value: &str| {
            value
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| Some(format!("{name} は数にする: {value}")))
        };
        match name {
            "--metric" => self.metric = Some(value),
            "--direction" => {
                self.direction = Some(match value.as_str() {
                    "higher" => MetricDirection::HigherIsBetter,
                    "lower" => MetricDirection::LowerIsBetter,
                    _ => return Err(Some(format!("--direction は higher か lower: {value}"))),
                })
            }
            "--baseline" => self.baseline = Some(number(&value)?),
            "--target" => self.target = Some(number(&value)?),
            "--noise" => self.noise = Some(number(&value)?),
            "--seeds" => {
                self.seeds = Some(
                    value
                        .parse()
                        .map_err(|_| Some(format!("--seeds は 0 以上の整数にする: {value}")))?,
                )
            }
            "--held-out" => self.held_out = Some(value),
            "--forbidden" => self.forbidden.push(value),
            "--rule" => {
                self.rule = Some(match value.as_str() {
                    "beats_baseline" => AcceptRule::BeatsBaseline,
                    "reaches_target" => AcceptRule::ReachesTarget,
                    "both" => AcceptRule::Both,
                    _ => {
                        return Err(Some(format!(
                            "--rule は beats_baseline・reaches_target・both のどれか: {value}"
                        )));
                    }
                })
            }
            _ => return Err(None),
        }
        Ok(())
    }

    /// 欄がそろっていれば契約にする。足りない指定は名前を並べて断る（取り置きのデータは欠けの確かめに
    /// 任せる）。
    fn contract(self) -> Result<MeasurementContract, String> {
        let mut missing = Vec::new();
        let mut need = |present: bool, name: &'static str| {
            if !present {
                missing.push(name);
            }
        };
        need(self.metric.is_some(), "--metric");
        need(self.direction.is_some(), "--direction");
        need(self.baseline.is_some(), "--baseline");
        need(self.target.is_some(), "--target");
        need(self.noise.is_some(), "--noise");
        need(self.seeds.is_some(), "--seeds");
        need(self.rule.is_some(), "--rule");
        let (
            Some(metric),
            Some(direction),
            Some(baseline),
            Some(target),
            Some(noise_floor),
            Some(seeds),
            Some(rule),
        ) = (
            self.metric,
            self.direction,
            self.baseline,
            self.target,
            self.noise,
            self.seeds,
            self.rule,
        )
        else {
            return Err(format!("足りない指定: {}", missing.join(" ")));
        };
        Ok(MeasurementContract {
            metric,
            direction,
            baseline,
            target,
            noise_floor,
            seeds,
            held_out: self.held_out,
            forbidden: self.forbidden,
            rule,
        })
    }
}

pub fn fetch_measurements(server: &Endpoint) -> Result<MeasurementContractList, CliError> {
    get_json(server, measurement_paths::MEASUREMENT_CONTRACTS)
}

pub fn set_measurement(command: &MeasurementSetCommand) -> Result<AttachedMeasurement, CliError> {
    put_json(
        &command.server,
        measurement_paths::MEASUREMENT_CONTRACTS,
        &command.request,
    )
}

pub fn remove_measurement(command: &MeasurementRemoveCommand) -> Result<(), CliError> {
    post_no_content(
        &command.server,
        measurement_paths::MEASUREMENT_CONTRACTS_REMOVE,
        &RemoveMeasurementContractRequest {
            target: command.target.clone(),
        },
    )
}

/// 付ける先の見出し。
pub fn target_text(target: &MeasurementTarget) -> String {
    match target {
        MeasurementTarget::Track(id) => format!("Track {}", id.0),
        MeasurementTarget::Idea(id) => format!("Idea {}", id.0),
    }
}

/// 契約1つの行。見出しの行のあとに、字下げした行を続ける。
pub fn measurement_lines(item: &AttachedMeasurement, offset_secs: i32) -> Vec<String> {
    let c = &item.contract;
    let direction = match c.direction {
        MetricDirection::HigherIsBetter => "大きいほど良い",
        MetricDirection::LowerIsBetter => "小さいほど良い",
    };
    let rule = match c.rule {
        AcceptRule::BeatsBaseline => "基準より誤差の幅を超えて良ければ採る",
        AcceptRule::ReachesTarget => "目標に届けば採る",
        AcceptRule::Both => "基準より誤差の幅を超えて良く、目標にも届けば採る",
    };
    let mut lines = vec![
        format!(
            "{}  {}（{}）  決めた {}",
            target_text(&item.target),
            c.metric,
            direction,
            short(item.fixed_at, offset_secs)
        ),
        format!(
            "  基準 {} → 目標 {}  誤差の幅 {}  seed {} 回",
            c.baseline, c.target, c.noise_floor, c.seeds
        ),
        format!("  {rule}"),
    ];
    if let Some(held_out) = &c.held_out {
        lines.push(format!("  取り置き：{held_out}"));
    }
    for forbidden in &c.forbidden {
        lines.push(format!("  しない：{forbidden}"));
    }
    lines
}

/// 一覧の行。付いていなければ1行で断る。
pub fn measurement_list_lines(list: &MeasurementContractList, offset_secs: i32) -> Vec<String> {
    if list.items.is_empty() {
        return vec!["付けた計測の契約はない".into()];
    }
    list.items
        .iter()
        .flat_map(|item| measurement_lines(item, offset_secs))
        .collect()
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    const SET: &str = "measurement set --track t-1 --metric p95（ms） --direction lower \
        --baseline 120 --target 100 --noise 5 --seeds 3 --held-out 1日分 \
        --forbidden 計測を書き換えない --forbidden 待ちを足さない --rule both";

    #[test]
    fn set_collects_the_contract() {
        let MeasurementCommand::Set(command) =
            parse_measurement(&words(SET), None, String::new).unwrap()
        else {
            panic!("set ではない");
        };
        let request = command.request;
        assert_eq!(
            request.target,
            MeasurementTarget::Track(TrackId("t-1".into()))
        );
        let c = request.contract;
        assert_eq!(c.direction, MetricDirection::LowerIsBetter);
        assert_eq!(
            (c.baseline, c.target, c.noise_floor, c.seeds),
            (120.0, 100.0, 5.0, 3)
        );
        assert_eq!(c.forbidden.len(), 2);
        assert_eq!(c.rule, AcceptRule::Both);
        assert!(!command.json);
    }

    #[test]
    fn set_refuses_gaps_missing_options_and_two_targets() {
        let err = |line: &str| match parse_measurement(&words(line), None, String::new) {
            Err(CliError::Usage(message)) => message,
            other => panic!("{other:?}"),
        };
        // 目標が基準より悪い向き。
        let worse = SET.replace("--target 100", "--target 130");
        assert!(err(&worse).contains("目標が基準より良い向きにない"));
        let no_seeds = SET.replace(" --seeds 3", "");
        assert!(err(&no_seeds).contains("足りない指定: --seeds"));
        let two = SET.replace("--track t-1", "--track t-1 --idea i-1");
        assert!(err(&two).contains("付ける先は1つにする"));
        let bad = SET.replace("--rule both", "--rule maybe");
        assert!(err(&bad).contains("--rule は"));
        assert!(err("measurement list --metric x").contains("知らない指定 --metric"));
        assert!(err("measurement remove").contains("--track か --idea"));
    }

    #[test]
    fn list_and_remove() {
        assert_eq!(
            parse_measurement(&words("measurement list --json"), None, String::new).unwrap(),
            MeasurementCommand::List(MeasurementListCommand {
                server: endpoint(None),
                json: true,
            })
        );
        assert_eq!(
            parse_measurement(&words("measurement remove --idea i-1"), None, String::new).unwrap(),
            MeasurementCommand::Remove(MeasurementRemoveCommand {
                server: endpoint(None),
                target: MeasurementTarget::Idea(IdeaId("i-1".into())),
            })
        );
    }

    #[test]
    fn lines_show_the_contract() {
        let MeasurementCommand::Set(command) =
            parse_measurement(&words(SET), None, String::new).unwrap()
        else {
            panic!("set ではない");
        };
        let item = AttachedMeasurement {
            target: command.request.target,
            contract: command.request.contract,
            fixed_at: Timestamp::from_unix_secs(1_800_000_000).unwrap(),
        };
        let lines = measurement_list_lines(&MeasurementContractList { items: vec![item] }, 0);
        assert!(lines[0].starts_with("Track t-1  p95（ms）（小さいほど良い）"));
        assert_eq!(lines[1], "  基準 120 → 目標 100  誤差の幅 5  seed 3 回");
        assert!(lines.iter().any(|l| l == "  しない：待ちを足さない"));
        assert_eq!(
            measurement_list_lines(&MeasurementContractList::default(), 0),
            vec!["付けた計測の契約はない".to_string()]
        );
    }
}
