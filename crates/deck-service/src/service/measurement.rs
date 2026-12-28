//! Idea と Track に付けた計測の契約（#205②）。形は [`deck_api::AttachedMeasurement`]。
//!
//! 手元の1つの JSON ファイル（`measurement-contracts.json`）を正本にする。Idea（Markdown のファイル）と
//! Track（SQLite）のどちらにも付くので、どちらの保存にも入れず、付けた先の ID で引く。書くときは
//! 一時ファイルに書いてから置き換える。読めないファイルは上書きせず、書き込みを断る（壊れたまま
//! 空で上書きすると、付けた契約が消えるため）。
//!
//! Idea から作った Issue が Track に入ったら、Idea の契約を Track に写す（#205④b、
//! [`Service::carry_idea_contracts`]）。決めた時刻は写した時刻にする（写す前の候補の結果を数えないため）。
//! 写したことはファイルに残し、一度写したら、Idea の契約が変わっても、Track の契約を外しても写し直さない。
//!
//! 候補ごとの結果は別のファイルに残し（[`results`]）、「人が決める」は判断待ちに出す（[`ask`]）。

use std::path::{Path, PathBuf};

use deck_api::{
    ApiError, AttachedMeasurement, IdeaId, MEASUREMENT_CONTRACTS_MAX, MeasurementContractList,
    MeasurementTarget, RemoveMeasurementContractRequest, SetMeasurementContractRequest, TrackId,
    TrackItem,
};
use serde::{Deserialize, Serialize};

use super::{Service, internal, invalid, lock, not_found};

mod ask;
mod results;
pub(super) use ask::{asked_idea, asked_track, check_measurement_answer, is_measurement_ask};

/// 保存するファイルの名前（データのフォルダの中）。
pub(super) const MEASUREMENT_FILE: &str = "measurement-contracts.json";

/// ファイルの形。版は形を変えるときに上げる。項目を足すだけなら、前の版が読めるよう版は上げない
/// （前の版は知らない項目を読み飛ばす）。
#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    items: Vec<AttachedMeasurement>,
    /// Idea の契約を写した Track（#205④b）。写し直さないために残す。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    carried: Vec<Carried>,
}

/// Idea の契約を Track に写したこと。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Carried {
    idea: IdeaId,
    track: TrackId,
}

const FILE_VERSION: u32 = 1;

pub(super) struct Measurements {
    file: PathBuf,
    items: Vec<AttachedMeasurement>,
    carried: Vec<Carried>,
    /// 候補ごとの結果。契約を読んで判定を付けるところから残すまでを、同じロックの中で済ませる。
    results: results::Results,
    /// 読めなかった理由。あれば書き込みを断る。
    broken: Option<String>,
}

impl Measurements {
    pub(super) fn open(file: PathBuf) -> Self {
        let (read, broken) = match std::fs::read_to_string(&file) {
            Ok(text) => match serde_json::from_str::<File>(&text) {
                Ok(read) if read.version <= FILE_VERSION => (read, None),
                Ok(read) => (
                    File::default(),
                    Some(format!("知らない版 {} のファイル", read.version)),
                ),
                Err(error) => (File::default(), Some(error.to_string())),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (File::default(), None),
            Err(error) => (File::default(), Some(error.to_string())),
        };
        if let Some(reason) = &broken {
            eprintln!(
                "deck-service: 計測の契約（{}）を読めない: {reason}",
                file.display()
            );
        }
        Self {
            results: results::Results::open(file.with_file_name(results::MEASUREMENT_RESULTS_FILE)),
            file,
            items: read.items,
            carried: read.carried,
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
        self.save(items, self.carried.clone())
    }

    /// Idea の契約を、まだ写していない Track に写す。Track に契約があれば写さない（写したことだけ残す）。
    /// 何か変えたら保存する。上限を超えるぶんは写さない。
    fn carry(
        &mut self,
        pairs: &[(IdeaId, TrackId)],
        now: deck_api::Timestamp,
    ) -> Result<usize, ApiError> {
        self.writable()?;
        let mut items = self.items.clone();
        let mut carried = self.carried.clone();
        let mut copied = 0;
        for (idea, track) in pairs {
            let done = Carried {
                idea: idea.clone(),
                track: track.clone(),
            };
            if carried.contains(&done) {
                continue;
            }
            let from = MeasurementTarget::Idea(idea.clone());
            let to = MeasurementTarget::Track(track.clone());
            let Some(contract) = items
                .iter()
                .find(|a| a.target == from)
                .map(|a| a.contract.clone())
            else {
                continue;
            };
            if !items.iter().any(|a| a.target == to) {
                if items.len() >= MEASUREMENT_CONTRACTS_MAX {
                    continue;
                }
                items.push(AttachedMeasurement {
                    target: to,
                    contract,
                    fixed_at: now,
                });
                copied += 1;
            }
            carried.push(done);
        }
        if carried.len() != self.carried.len() {
            self.save(items, carried)?;
        }
        Ok(copied)
    }

    fn remove(&mut self, target: &MeasurementTarget) -> Result<(), ApiError> {
        self.writable()?;
        if !self.items.iter().any(|a| &a.target == target) {
            return Ok(());
        }
        let mut items = self.items.clone();
        items.retain(|a| &a.target != target);
        self.save(items, self.carried.clone())
    }

    fn writable(&self) -> Result<(), ApiError> {
        match &self.broken {
            None => Ok(()),
            Some(reason) => Err(internal(format!(
                "計測の契約のファイルを読めないので書き換えない（{reason}）"
            ))),
        }
    }

    fn save(
        &mut self,
        items: Vec<AttachedMeasurement>,
        carried: Vec<Carried>,
    ) -> Result<(), ApiError> {
        let file = File {
            version: FILE_VERSION,
            items,
            carried,
        };
        let text = serde_json::to_string_pretty(&file).map_err(|e| internal(e.to_string()))?;
        write_atomic(&self.file, &text)
            .map_err(|e| internal(format!("計測の契約を保存できない: {e}")))?;
        self.items = file.items;
        self.carried = file.carried;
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
    /// 付けた契約（決めた時刻の古い順）。読む前に、Idea の契約を Track へ写す（写せなくても今の一覧を返す）。
    pub fn measurement_contracts(&self) -> MeasurementContractList {
        if let Err(error) = self.carry_idea_contracts() {
            eprintln!("deck-service: Idea の計測の契約を Track に写せない: {error:?}");
        }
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

    /// 契約の付いた Idea から作った Issue が、しまっていない Track に入っていれば、その Track に Idea の
    /// 契約を写す（#205④b）。写した数を返す。決めた時刻は写した時刻。一度写した組は写し直さない。
    pub(super) fn carry_idea_contracts(&self) -> Result<usize, ApiError> {
        let ideas: Vec<IdeaId> = lock(&self.measurements)
            .items()
            .iter()
            .filter_map(|a| match &a.target {
                MeasurementTarget::Idea(id) => Some(id.clone()),
                MeasurementTarget::Track(_) => None,
            })
            .collect();
        if ideas.is_empty() {
            return Ok(0);
        }
        // Idea から作った Issue（作成先と番号）。消えた Idea、まだ Issue のない Idea は飛ばす。
        let issues: Vec<_> = ideas
            .into_iter()
            .filter_map(|id| {
                let idea = self.get_idea(&id).ok()?;
                Some((id, idea.target?, idea.issue?.number))
            })
            .collect();
        if issues.is_empty() {
            return Ok(0);
        }
        let tracks = lock(&self.inner).store.state()?.tracks;
        let mut pairs = Vec::new();
        for (idea, target, number) in &issues {
            for track in tracks
                .iter()
                .filter(|t| t.archived_at.is_none() && t.project == target.project)
            {
                let linked = track.links.iter().any(|link| match &link.item {
                    TrackItem::Issue(item) => {
                        item.number() == *number
                            && super::dot_writes::same_repo(item.repo(), &target.repo)
                    }
                    _ => false,
                });
                if linked {
                    pairs.push((idea.clone(), track.id.clone()));
                }
            }
        }
        if pairs.is_empty() {
            return Ok(0);
        }
        lock(&self.measurements).carry(&pairs, self.clock.now())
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

    fn idea(id: &str, at: i64) -> AttachedMeasurement {
        AttachedMeasurement {
            target: MeasurementTarget::Idea(IdeaId(id.into())),
            ..attached("x", at)
        }
    }

    /// 写すのは1組に1回。前の版のファイル（写した記録のないもの）も読め、写した記録は残る。
    #[test]
    fn carries_once_and_keeps_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(MEASUREMENT_FILE);
        std::fs::write(
            &file,
            serde_json::json!({"version": 1, "items": [idea("i", 1)]}).to_string(),
        )
        .unwrap();
        let mut m = Measurements::open(file.clone());
        let pair = [(IdeaId("i".into()), TrackId("t".into()))];
        let now = Timestamp::from_unix_secs(50).unwrap();
        assert_eq!(m.carry(&pair, now).unwrap(), 1);
        let copied = m
            .items()
            .iter()
            .find(|a| a.target == MeasurementTarget::Track(TrackId("t".into())))
            .unwrap();
        assert_eq!(copied.fixed_at, now);
        m.remove(&MeasurementTarget::Track(TrackId("t".into())))
            .unwrap();
        let mut reopened = Measurements::open(file);
        assert_eq!(reopened.carry(&pair, now).unwrap(), 0);
        assert_eq!(reopened.items().len(), 1);
    }
}
