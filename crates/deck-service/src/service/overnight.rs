//! おやすみモード（#412）の ON・OFF と、終わる時刻。種類ごとの扱いは `docs/overnight-mode.md`。
//!
//! 状態は `<data_dir>/overnight.json` に残し、サービスを入れ替えても続く。前の版はこのファイルを読まない
//! ので、前の版に戻すとおやすみモードは OFF として動く（利用者に聞く側に倒れる）。ファイルを読み込む
//! 前（試験など）は、メモリの中だけで持つ。

use std::fs;
use std::path::PathBuf;

use deck_api::*;

use super::{Service, invalid, lock};

/// おやすみモードの状態と、残す先のファイル。
#[derive(Debug, Default)]
pub(super) struct Overnight {
    file: Option<PathBuf>,
    mode: OvernightMode,
}

impl Overnight {
    /// 終わる時刻を過ぎた夜を、最後に終わった夜へ移す。移したら `true`。
    fn settle(&mut self, now: Timestamp) -> bool {
        match self.mode.active {
            Some(active) if active.until <= now => {
                self.mode.last = Some(active);
                self.mode.active = None;
                true
            }
            _ => false,
        }
    }

    /// `mode` をファイルに残す。残せたら、メモリの状態も `mode` にする（残せなければ何も変えない）。
    fn store(&mut self, mode: OvernightMode) -> Result<(), String> {
        if let Some(file) = &self.file {
            let text = serde_json::to_string_pretty(&mode).map_err(|e| e.to_string())?;
            // 書きかけのファイルを読まないよう、隣に書いてから置き換える。
            let tmp = file.with_extension("json.tmp");
            fs::write(&tmp, text)
                .and_then(|()| fs::rename(&tmp, file))
                .map_err(|e| {
                    format!("おやすみモードの状態を {} に書けない: {e}", file.display())
                })?;
        }
        self.mode = mode;
        Ok(())
    }
}

impl Service {
    /// おやすみモードの状態を `file` から読み、以後の変更をそこへ残す。ファイルがなければ OFF で始める。
    pub fn load_overnight(&self, file: PathBuf) -> Result<(), String> {
        let mode = match fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str::<OvernightMode>(&text)
                .map_err(|e| format!("おやすみモードの状態 {} を読めない: {e}", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => OvernightMode::default(),
            Err(e) => {
                return Err(format!(
                    "おやすみモードの状態 {} を読めない: {e}",
                    file.display()
                ));
            }
        };
        let mut overnight = lock(&self.overnight);
        overnight.file = Some(file);
        overnight.mode = mode;
        Ok(())
    }

    /// おやすみモードの今の状態。終わる時刻を過ぎていれば、ここで終わった夜にする。ファイルには書かない
    /// （読むだけの起動でも使えるように）。ファイルに残る終わった夜は、読み直したときに同じように片付く。
    pub fn overnight(&self) -> OvernightMode {
        let now = self.clock.now();
        let mut overnight = lock(&self.overnight);
        overnight.settle(now);
        overnight.mode.clone()
    }

    /// 今がおやすみモードの夜の中か。
    pub fn is_overnight(&self) -> bool {
        self.overnight().active.is_some()
    }

    /// おやすみモードを ON・OFF にする。利用者の操作だけで、bot の道具には出さない。
    pub fn set_overnight(&self, request: SetOvernightRequest) -> Result<OvernightMode, ApiError> {
        let now = self.clock.now();
        let mut overnight = lock(&self.overnight);
        overnight.settle(now);
        let mut next = overnight.mode.clone();
        if request.on {
            let until = request
                .until
                .ok_or_else(|| invalid("ON にするときは終わる時刻（until）が要る"))?;
            if until <= now {
                return Err(invalid("終わる時刻（until）は今より後にする"));
            }
            if now.secs_until(until) > MAX_OVERNIGHT_HOURS * 3600 {
                return Err(invalid(format!(
                    "終わる時刻（until）は今から {MAX_OVERNIGHT_HOURS} 時間までにする"
                )));
            }
            let since = next.active.map_or(now, |active| active.since);
            next.active = Some(OvernightSpan { since, until });
        } else {
            if request.until.is_some() {
                return Err(invalid("OFF にするときは終わる時刻（until）を省く"));
            }
            if let Some(active) = next.active.take() {
                // 時計が戻っていても、範囲が逆さにならないようにする。
                let until = if now < active.since {
                    active.since
                } else {
                    now
                };
                next.last = Some(OvernightSpan {
                    since: active.since,
                    until,
                });
            }
        }
        overnight.store(next).map_err(invalid)?;
        Ok(overnight.mode.clone())
    }
}
