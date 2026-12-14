//! Idea と Track に付けた計測の契約（#205②）。形は [`deck_api::AttachedMeasurement`]。
//!
//! 手元の1つの JSON ファイル（`measurement-contracts.json`）を正本にする。Idea（Markdown のファイル）と
//! Track（SQLite）のどちらにも付くので、どちらの保存にも入れず、付けた先の ID で引く。書くときは
//! 一時ファイルに書いてから置き換える。読めないファイルは上書きせず、書き込みを断る（壊れたまま
//! 空で上書きすると、付けた契約が消えるため）。

use std::path::{Path, PathBuf};

use deck_api::{
    ApiError, AttachedMeasurement, MEASUREMENT_CONTRACTS_MAX, MeasurementContractList,
    MeasurementTarget, RemoveMeasurementContractRequest, SetMeasurementContractRequest,
};
use serde::{Deserialize, Serialize};

use super::{Service, internal, invalid, lock, not_found};

/// 保存するファイルの名前（データのフォルダの中）。
pub(super) const MEASUREMENT_FILE: &str = "measurement-contracts.json";

/// ファイルの形。版は形を変えるときに上げる。
#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    items: Vec<AttachedMeasurement>,
}

const FILE_VERSION: u32 = 1;

pub(super) struct Measurements {
    file: PathBuf,
    items: Vec<AttachedMeasurement>,
    /// 読めなかった理由。あれば書き込みを断る。
    broken: Option<String>,
}

impl Measurements {
    pub(super) fn open(file: PathBuf) -> Self {
        let (items, broken) = match std::fs::read_to_string(&file) {
            Ok(text) => match serde_json::from_str::<File>(&text) {
                Ok(read) if read.version <= FILE_VERSION => (read.items, None),
                Ok(read) => (
                    Vec::new(),
                    Some(format!("知らない版 {} のファイル", read.version)),
                ),
                Err(error) => (Vec::new(), Some(error.to_string())),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Vec::new(), None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        if let Some(reason) = &broken {
            eprintln!(
                "deck-service: 計測の契約（{}）を読めない: {reason}",
                file.display()
            );
        }
        Self {
            file,
            items,
            broken,
        }
    }

    pub(super) fn items(&self) -> &[AttachedMeasurement] {
        &self.items
    }

    fn set(&mut self, attached: AttachedMeasurement) -> Result<(), ApiError> {
        self.writable()?;
        let mut items = self.items.clone();
        items.retain(|a| a.target != attached.target);
        if items.len() >= MEASUREMENT_CONTRACTS_MAX {
            return Err(invalid(format!(
                "計測の契約は {MEASUREMENT_CONTRACTS_MAX} 件までにする"
            )));
        }
        items.push(attached);
        self.save(items)
    }

    fn remove(&mut self, target: &MeasurementTarget) -> Result<(), ApiError> {
        self.writable()?;
        if !self.items.iter().any(|a| &a.target == target) {
            return Ok(());
        }
        let mut items = self.items.clone();
        items.retain(|a| &a.target != target);
        self.save(items)
    }

    fn writable(&self) -> Result<(), ApiError> {
        match &self.broken {
            None => Ok(()),
            Some(reason) => Err(internal(format!(
                "計測の契約のファイルを読めないので書き換えない（{reason}）"
            ))),
        }
    }

    fn save(&mut self, items: Vec<AttachedMeasurement>) -> Result<(), ApiError> {
        let file = File {
            version: FILE_VERSION,
            items,
        };
        let text = serde_json::to_string_pretty(&file).map_err(|e| internal(e.to_string()))?;
        write_atomic(&self.file, &text)
            .map_err(|e| internal(format!("計測の契約を保存できない: {e}")))?;
        self.items = file.items;
        Ok(())
    }
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}

impl Service {
    /// 付けた契約（決めた時刻の古い順）。
    pub fn measurement_contracts(&self) -> MeasurementContractList {
        let mut items = lock(&self.measurements).items().to_vec();
        items.sort_by(|a, b| a.fixed_at.cmp(&b.fixed_at).then(a.target.cmp(&b.target)));
        MeasurementContractList { items }
    }

    /// 契約を付ける（付け直す）。欠けのある契約と、ない Idea・しまった Track には付けない。
    pub fn set_measurement_contract(
        &self,
        request: SetMeasurementContractRequest,
    ) -> Result<AttachedMeasurement, ApiError> {
        let gaps = request.contract.gaps();
        if !gaps.is_empty() {
            let labels: Vec<_> = gaps.iter().map(|g| g.label()).collect();
            return Err(invalid(format!(
                "計測の契約が欠けている: {}",
                labels.join("、")
            )));
        }
        self.check_target(&request.target)?;
        let attached = AttachedMeasurement {
            target: request.target,
            contract: request.contract,
            fixed_at: self.clock.now(),
        };
        lock(&self.measurements).set(attached.clone())?;
        Ok(attached)
    }

    /// 契約を外す。付いていなければ何もしない。
    pub fn remove_measurement_contract(
        &self,
        request: &RemoveMeasurementContractRequest,
    ) -> Result<(), ApiError> {
        lock(&self.measurements).remove(&request.target)
    }

    fn check_target(&self, target: &MeasurementTarget) -> Result<(), ApiError> {
        match target {
            MeasurementTarget::Idea(id) => self.get_idea(id).map(|_| ()),
            MeasurementTarget::Track(id) => {
                let found = lock(&self.inner)
                    .store
                    .state()?
                    .tracks
                    .iter()
                    .any(|t| &t.id == id);
                if found {
                    Ok(())
                } else {
                    Err(not_found(format!("Track {}", id.0)))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{AcceptRule, MeasurementContract, MetricDirection, Timestamp, TrackId};

    fn attached(id: &str, at: i64) -> AttachedMeasurement {
        AttachedMeasurement {
            target: MeasurementTarget::Track(TrackId(id.into())),
            contract: MeasurementContract {
                metric: "ms".into(),
                direction: MetricDirection::LowerIsBetter,
                baseline: 10.0,
                target: 5.0,
                noise_floor: 1.0,
                seeds: 3,
                held_out: Some("取り置き".into()),
                forbidden: vec![],
                rule: AcceptRule::Both,
            },
            fixed_at: Timestamp::from_unix_secs(at).unwrap(),
        }
    }

    #[test]
    fn saves_replaces_and_removes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(MEASUREMENT_FILE);
        let mut m = Measurements::open(file.clone());
        m.set(attached("a", 1)).unwrap();
        m.set(attached("b", 2)).unwrap();
        m.set(attached("a", 3)).unwrap();
        let reopened = Measurements::open(file.clone());
        assert_eq!(reopened.items().len(), 2);
        assert!(reopened.items().iter().any(|a| a.fixed_at.unix_secs() == 3));
        m.remove(&MeasurementTarget::Track(TrackId("b".into())))
            .unwrap();
        assert_eq!(Measurements::open(file).items().len(), 1);
    }

    #[test]
    fn a_broken_file_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(MEASUREMENT_FILE);
        std::fs::write(&file, "{ not json").unwrap();
        let mut m = Measurements::open(file.clone());
        assert!(m.set(attached("a", 1)).is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "{ not json");
    }
}
