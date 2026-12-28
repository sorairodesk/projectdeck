//! 候補ごとの計測の結果（#205）。形は [`deck_api::MeasurementResult`]。
//!
//! `measurement-contracts.json` の横の `measurement-results.jsonl` に、1件1行（JSON）で足していく。
//! 残した行は書き直さない。判定は残すときに1度だけ付け、そのとき付いていた契約の写しと一緒に残すので、
//! 契約を変えても外しても、前の結果は変わらない。
//!
//! 使うのは CLI からの読み書きと、画面で欄を開いたとき・書き出すときの読み取りだけで回数が少ないので、
//! 中身は覚えずに毎回ファイルから読む（版の切り替えで2つの版が同時に動いている間に、もう一方が足した
//! 行も見える）。読めない行（書きかけ、新しい版の知らない形）は飛ばして数え、消さない。前の版の Deck は
//! このファイルを読まない。

use std::fs::File;
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use deck_api::{
    ApiError, ApiErrorKind, AttachedMeasurement, IdempotencyKey, MEASUREMENT_CANDIDATE_MAX_CHARS,
    MEASUREMENT_SEEDS_MAX, MeasurementReason, MeasurementResult, MeasurementResultList,
    MeasurementResultsQuery, MeasurementTarget, MeasurementVerdict, RecordMeasurementResultRequest,
    Timestamp, measurement_mean,
};
use serde::{Deserialize, Serialize};

use super::super::{Service, api_error, conflict, internal, invalid, lock};
use super::ask;

/// 保存するファイルの名前（データのフォルダの中）。
pub(super) const MEASUREMENT_RESULTS_FILE: &str = "measurement-results.jsonl";

/// 1行の形の版。欄を足すだけなら上げない。
const VERSION: u32 = 1;

/// 再送の鍵の長さの上限（文字数）。
const KEY_MAX_CHARS: usize = 200;

/// ファイルの大きさの上限（バイト）。超える結果は断る（古い結果を黙って消さない）。CLI が1度に読める
/// 応答（10 MB）より小さくして、残したものは全部一覧にできるようにする。
const MAX_BYTES: usize = 8 << 20;

/// 計った時刻が受け取った時刻より先でも許す幅（秒）。計った機械との時計のずれのぶん。
const CLOCK_SKEW_SECS: i64 = 300;

/// ファイルの1行。
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Line {
    pub(super) v: u32,
    pub(super) key: IdempotencyKey,
    pub(super) result: MeasurementResult,
}

impl Line {
    /// 同じ鍵の再送か（中身も同じか）。計った時刻を省いた要求は、時刻を比べない。
    fn answers(&self, request: &RecordMeasurementResultRequest) -> bool {
        self.result.target == request.target
            && self.result.candidate == request.candidate
            && same_samples(&self.result.samples, &request.samples)
            && self.result.measured_by == request.measured_by
            && request
                .measured_at
                .is_none_or(|at| at == self.result.measured_at)
    }
}

/// 同じ値の並びか。JSON を読み直すと、桁の多い値は最後の1桁がずれることがある（serde_json の既定の
/// 読み方）ので、そのぶんは同じとみなす。
fn same_samples(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| (a - b).abs() <= 1e-12 * a.abs().max(b.abs()))
}

pub(super) struct Results {
    file: PathBuf,
}

impl Results {
    pub(super) fn open(file: PathBuf) -> Self {
        Self { file }
    }

    /// 残した行（残した順）と、読めなかった行の数。
    fn read(&self) -> Result<(Vec<Line>, usize), ApiError> {
        let bytes = match std::fs::read(&self.file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok((Vec::new(), 0)),
            Err(error) => return Err(internal(format!("計測の結果を読めない: {error}"))),
        };
        let mut lines = Vec::new();
        let mut unreadable = 0;
        for text in bytes.split(|b| *b == b'\n').filter(|text| !text.is_empty()) {
            match serde_json::from_slice::<Line>(text) {
                Ok(line) if line.v <= VERSION => lines.push(line),
                _ => unreadable += 1,
            }
        }
        Ok((lines, unreadable))
    }

    /// 残した結果の判断待ちをどうするか（[`super::ask`]）。
    pub(super) fn plan(&self, key: &IdempotencyKey) -> Result<Option<ask::Plan>, ApiError> {
        Ok(ask::plan(&self.read()?.0, key))
    }

    /// 結果を1件足す。同じ鍵の再送には残した結果を返し、同じ鍵で中身が違えば断る。
    fn record(
        &self,
        request: RecordMeasurementResultRequest,
        contract: Option<AttachedMeasurement>,
        now: Timestamp,
    ) -> Result<MeasurementResult, ApiError> {
        let (lines, _) = self.read()?;
        if let Some(line) = lines
            .iter()
            .find(|line| line.key == request.idempotency_key)
        {
            return if line.answers(&request) {
                Ok(line.result.clone())
            } else {
                Err(conflict("この idempotency_key は別の結果で使われている"))
            };
        }
        let measured_at = request.measured_at.unwrap_or(now);
        let (verdict, reasons) = match &contract {
            None => (
                MeasurementVerdict::Exception,
                vec![MeasurementReason::NoContract],
            ),
            Some(attached) if measured_at < attached.fixed_at => (
                MeasurementVerdict::Exception,
                vec![MeasurementReason::BeforeContract],
            ),
            Some(attached) => attached.contract.assess(&request.samples),
        };
        let line = Line {
            v: VERSION,
            key: request.idempotency_key,
            result: MeasurementResult {
                target: request.target,
                candidate: request.candidate,
                value: measurement_mean(&request.samples),
                samples: request.samples,
                measured_at,
                measured_by: request.measured_by,
                recorded_at: now,
                contract,
                verdict,
                reasons,
                ask: None,
            },
        };
        let text = serde_json::to_string(&line).map_err(internal)?;
        let size = std::fs::metadata(&self.file).map_or(0, |meta| meta.len() as usize);
        if size + text.len() > MAX_BYTES {
            return Err(api_error(
                ApiErrorKind::StorageFull,
                format!(
                    "計測の結果は合わせて {} MB までにする（{MEASUREMENT_RESULTS_FILE} をほかへ移すと、また残せる）",
                    MAX_BYTES >> 20
                ),
            ));
        }
        append(&self.file, &text)
            .map_err(|error| internal(format!("計測の結果を残せない: {error}")))?;
        Ok(line.result)
    }
}

/// 1行を足す。前に書きかけで止まって最後の行に改行がなければ、足す行がつながらないように改行を置く。
fn append(path: &Path, line: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = File::options()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    let mut text = String::new();
    let len = file.metadata()?.len();
    if len > 0 {
        let mut last = [0u8; 1];
        file.seek(SeekFrom::Start(len - 1))?;
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            text.push('\n');
        }
    }
    text.push_str(line);
    text.push('\n');
    file.write_all(text.as_bytes())
}

/// 要求を確かめ、候補の名前の前後の空白を落とす。
fn check(
    mut request: RecordMeasurementResultRequest,
    now: Timestamp,
) -> Result<RecordMeasurementResultRequest, ApiError> {
    let key_chars = request.idempotency_key.0.chars().count();
    if key_chars == 0 || key_chars > KEY_MAX_CHARS {
        return Err(invalid(format!(
            "idempotency_key は 1〜{KEY_MAX_CHARS} 文字にする"
        )));
    }
    request.candidate = request.candidate.trim().to_string();
    let chars = request.candidate.chars().count();
    if chars == 0 || chars > MEASUREMENT_CANDIDATE_MAX_CHARS {
        return Err(invalid(format!(
            "候補の名前は 1〜{MEASUREMENT_CANDIDATE_MAX_CHARS} 文字にする"
        )));
    }
    if request.samples.is_empty() || request.samples.len() > MEASUREMENT_SEEDS_MAX as usize {
        return Err(invalid(format!(
            "seed ごとの値は 1〜{MEASUREMENT_SEEDS_MAX} 個にする"
        )));
    }
    // 有限でない平均は JSON に書けず、残した行が読めなくなる。
    if !measurement_mean(&request.samples).is_finite() {
        return Err(invalid("値が大きすぎて平均を出せない"));
    }
    if request
        .measured_at
        .is_some_and(|at| now.secs_until(at) > CLOCK_SKEW_SECS)
    {
        return Err(invalid("計った時刻が今より先になっている"));
    }
    Ok(request)
}

impl Service {
    /// 候補の結果を残し、付いている契約の判定を付ける。ない Idea・Track には残さない。「人が決める」に
    /// なったら、利用者の判断待ちに出す（[`Service::settle_measurement_ask`]）。
    pub fn record_measurement_result(
        &self,
        request: RecordMeasurementResultRequest,
    ) -> Result<MeasurementResult, ApiError> {
        let request = check(request, self.clock.now())?;
        self.check_target(&request.target)?;
        // Idea の契約をまだ写していない Track なら、先に写す。写しに失敗したら、契約なしと取り違えない
        // ように残すのをやめる（契約の数の上限で写さなかった Track は、契約なしとして残す）。
        self.carry_idea_contracts()?;
        let measurements = lock(&self.measurements);
        // 契約のファイルを読めないときも、契約なしと取り違えない。
        measurements.writable()?;
        let contract = measurements
            .items()
            .iter()
            .find(|a| a.target == request.target)
            .cloned();
        // 写した契約の決めた時刻より前にならないように、時刻は写したあとに読む。
        let now = self.clock.now();
        let (target, key) = (request.target.clone(), request.idempotency_key.clone());
        let result = measurements.results.record(request, contract, now)?;
        drop(measurements);
        self.settle_measurement_ask(&target, &key).map_err(|error| {
            // 結果は残っている。同じ鍵で送り直せば、判断待ちだけを開き直す。
            api_error(
                error.kind,
                format!(
                    "結果は残したが、判断待ちに出せなかった（同じ idempotency_key「{}」で送り直すと、もう一度出す）: {}",
                    key.0, error.message
                ),
            )
        })?;
        Ok(result)
    }

    /// 残した結果（残した順）。付けた先で絞れる。
    pub fn measurement_results(
        &self,
        query: &MeasurementResultsQuery,
    ) -> Result<MeasurementResultList, ApiError> {
        let target = match (&query.track, &query.idea) {
            (Some(_), Some(_)) => return Err(invalid("track と idea はどちらか1つにする")),
            (Some(id), None) => Some(MeasurementTarget::Track(id.clone())),
            (None, Some(id)) => Some(MeasurementTarget::Idea(id.clone())),
            (None, None) => None,
        };
        let (mut lines, unreadable) = lock(&self.measurements).results.read()?;
        lines.retain(|line| target.as_ref().is_none_or(|t| &line.result.target == t));
        Ok(MeasurementResultList {
            items: self.with_measurement_asks(lines)?,
            unreadable: u32::try_from(unreadable).unwrap_or(u32::MAX),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{MeasuredBy, TrackId};

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn request(key: &str) -> RecordMeasurementResultRequest {
        RecordMeasurementResultRequest {
            idempotency_key: IdempotencyKey(key.into()),
            target: MeasurementTarget::Track(TrackId("t".into())),
            candidate: "索引を足す".into(),
            samples: vec![98.25, 101.5, 100.25],
            measured_at: None,
            measured_by: MeasuredBy::Bot,
        }
    }

    #[test]
    fn a_torn_line_and_a_newer_line_are_kept_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(MEASUREMENT_RESULTS_FILE);
        let results = Results::open(file.clone());
        results.record(request("a"), None, at(1)).unwrap();
        // 新しい版の行と、改行の前で止まった書きかけの行。
        let newer = "{\"v\":2,\"shape\":\"new\"}\n{\"v\":1,\"key\":\"to";
        let before = std::fs::read_to_string(&file).unwrap() + newer;
        std::fs::write(&file, &before).unwrap();
        results.record(request("b"), None, at(2)).unwrap();
        let (lines, unreadable) = Results::open(file.clone()).read().unwrap();
        assert_eq!((lines.len(), unreadable), (2, 2));
        assert_eq!(lines[1].key.0, "b");
        assert!(
            std::fs::read_to_string(file)
                .unwrap()
                .starts_with(&format!("{before}\n"))
        );
    }

    #[test]
    fn the_same_key_returns_the_first_result() {
        let dir = tempfile::tempdir().unwrap();
        let results = Results::open(dir.path().join(MEASUREMENT_RESULTS_FILE));
        let first = results.record(request("a"), None, at(1)).unwrap();
        assert_eq!(results.record(request("a"), None, at(9)).unwrap(), first);
        // 桁の多い値の再送も、同じ結果とみなす。
        let long = || RecordMeasurementResultRequest {
            samples: vec![99.533_333_333_333_35, 1.0 / 3.0],
            ..request("long")
        };
        results.record(long(), None, at(2)).unwrap();
        results.record(long(), None, at(9)).unwrap();
        let mut other = request("a");
        other.samples = vec![1.0];
        let refused = results.record(other, None, at(9)).unwrap_err();
        assert_eq!(refused.kind, ApiErrorKind::Conflict);
        assert_eq!(results.read().unwrap().0.len(), 2);
    }

    #[test]
    fn a_full_file_refuses_new_results_and_keeps_the_old() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(MEASUREMENT_RESULTS_FILE);
        let results = Results::open(file.clone());
        results.record(request("a"), None, at(1)).unwrap();
        let full = std::fs::read_to_string(&file).unwrap() + &"x".repeat(MAX_BYTES) + "\n";
        std::fs::write(&file, &full).unwrap();
        let refused = results.record(request("b"), None, at(2)).unwrap_err();
        assert_eq!(refused.kind, ApiErrorKind::StorageFull);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), full);
        // 残してある結果の再送には答える。
        assert!(results.record(request("a"), None, at(3)).is_ok());
    }

    #[test]
    fn requests_are_checked() {
        let ok = |edit: &dyn Fn(&mut RecordMeasurementResultRequest)| {
            let mut r = request("a");
            edit(&mut r);
            check(r, at(1_000)).is_ok()
        };
        assert!(ok(&|_| {}));
        assert!(!ok(&|r| r.idempotency_key.0.clear()));
        assert!(!ok(&|r| r.candidate = "  ".into()));
        assert!(!ok(&|r| r.samples.clear()));
        assert!(!ok(&|r| r.samples = vec![1.0; 101]));
        assert!(!ok(&|r| r.samples = vec![f64::MAX; 2]));
        assert!(ok(&|r| r.measured_at = Some(at(1_300))));
        assert!(!ok(&|r| r.measured_at = Some(at(1_301))));
    }
}
