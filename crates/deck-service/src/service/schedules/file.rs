//! `<data_dir>/schedules.json` の形と読み書き（#843）。
//!
//! - 予定は1件ずつ読む。知らない `kind` や段のある件（新しい版が書いたもの）は、元の JSON のまま持って
//!   動かさず、書き戻すときも消さない。知らない欄も残す。
//! - ファイル全体が読めなければ、空で始めて書き込みを断る（空で上書きして、作った予定を消さないため）。
//! - 前の版はこのファイルを読まないので、版を戻しても壊れない。

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use deck_api::{
    AttentionId, HostId, ProjectId, RepoRef, ScheduleCheck, ScheduleOutcome, ScheduleRun,
    ScheduleTrigger, Timestamp, TrackId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::clock::LocalMinute;
use super::events::{Event, Watch};

/// ファイルの名前（データのフォルダの中）。
pub(in crate::service) const SCHEDULES_FILE: &str = "schedules.json";
pub(super) const VERSION: u32 = 1;
/// 予定ごとに残す記録の数。
const RUNS_KEPT: usize = 30;

/// この予定を動かす Deck の場所。写しから作った Deck（試しの Deck など）が、本番と同じコマンドを
/// 勝手に動かさないよう、違う場所なら利用者が認めるまで止める。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Home {
    pub(super) data_dir: String,
    pub(super) host_id: HostId,
}

/// 回の途中の段。**先に保存し、それから行う。**
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Stage {
    /// 確かめのコマンドが動いている。起動し直したら捨てる（`base` は進んでいないので、また来る）。
    Checking,
    /// Track を作る。ここから後は、同じ鍵と中身でやり直す。
    Making,
    /// Track のスレッドに頼みの文を書く。
    Posting,
    /// bot への1通を順番待ちに入れる。AI を二度使わないよう、ここだけはやり直さない。
    Waking,
}

/// 動いている回。`Making` から後は、作るものを丸ごと持ち、利用者が予定を直しても変えない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Current {
    /// 重ならない文字。Track とスレッドを二度作らない鍵のもとにもなる。
    pub(super) run: String,
    pub(super) stage: Stage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) slot: Option<LocalMinute>,
    pub(super) merged: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) check_secs: Option<u32>,
    #[serde(default)]
    pub(super) title: String,
    #[serde(default)]
    pub(super) tag: String,
    #[serde(default)]
    pub(super) post: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) track: Option<TrackId>,
    /// 出来事で動いた回なら、この回で渡す出来事。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) events: Vec<Event>,
    /// bot に頼むなら、その1通。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) wake: Option<Wake>,
}

/// bot への1通。Track の ID が決まる前に作るので、Track のことは送るときに頭に足す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Wake {
    pub(super) text: String,
    /// 話の対象のリポジトリ。bot の一時停止のあとの保護（#773）を、渡すときに確かめるのに使う。
    pub(super) repos: Vec<RepoRef>,
    /// 順番待ちに入れるときの ID。[`Stage::Waking`] と一緒に、入れる前に残す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) message: Option<String>,
}

/// 予定1つ。`base` から下は Deck が書く欄で、`generation` を進めない。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Entry {
    pub(super) id: String,
    pub(super) project: ProjectId,
    pub(super) name: String,
    pub(super) enabled: bool,
    pub(super) trigger: ScheduleTrigger,
    pub(super) title: String,
    #[serde(default)]
    pub(super) body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) repo: Option<RepoRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) check: Option<ScheduleCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) check_changed_at: Option<Timestamp>,
    #[serde(default)]
    pub(super) wake_bot: bool,
    pub(super) generation: u64,
    pub(super) created_at: Timestamp,
    pub(super) updated_at: Timestamp,
    /// 済んだ（見たことにした）最後の回。これより後の回だけが来たとみなす。
    pub(super) base: LocalMinute,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) current: Option<Current>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_track: Option<TrackId>,
    /// 出来事で動く予定が、見たものとためた出来事。`None` なら、次に見たものを「見たこと」にする。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) watch: Option<Watch>,
    /// 続けて失敗した回の数。
    #[serde(default)]
    pub(super) failures: u32,
    /// 失敗が続いていることを知らせる判断待ち。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) alert: Option<AttentionId>,
    /// 古い順の記録。
    #[serde(default)]
    pub(super) runs: Vec<ScheduleRun>,
    /// 新しい版の欄は残す。
    #[serde(flatten)]
    pub(super) extra: Map<String, Value>,
}

impl Entry {
    pub(super) fn log(&mut self, run: ScheduleRun) {
        self.runs.push(run);
        let over = self.runs.len().saturating_sub(RUNS_KEPT);
        self.runs.drain(..over);
    }

    /// `slot` の回が済んでいるか。時計が狂ってあとで直ったときに、済んだ回をやり直さないために見る。
    /// 取り消した回は済んでいない。
    pub(super) fn finished(&self, slot: LocalMinute) -> bool {
        let slot = slot.to_string();
        self.runs.iter().any(|run| {
            run.outcome != ScheduleOutcome::Cancelled && run.slot.as_ref() == Some(&slot)
        })
    }
}

/// 1件。読めないものは元の JSON のまま持つ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Item {
    Known(Box<Entry>),
    Unknown(Value),
}

/// ファイルの中身。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Saved {
    #[serde(default)]
    pub(super) version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) home: Option<Home>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) stopped_projects: Vec<ProjectId>,
    #[serde(default)]
    pub(super) schedules: Vec<Item>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Saved {
    pub(super) fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.schedules.iter().filter_map(|item| match item {
            Item::Known(entry) => Some(&**entry),
            Item::Unknown(_) => None,
        })
    }

    pub(super) fn entries_mut(&mut self) -> impl Iterator<Item = &mut Entry> {
        self.schedules.iter_mut().filter_map(|item| match item {
            Item::Known(entry) => Some(&mut **entry),
            Item::Unknown(_) => None,
        })
    }

    pub(super) fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries().find(|entry| entry.id == id)
    }

    pub(super) fn entry_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries_mut().find(|entry| entry.id == id)
    }

    pub(super) fn stopped(&self, project: &ProjectId) -> bool {
        self.stopped_projects.contains(project)
    }
}

/// 読む。ファイルがなければ空。
pub(super) fn read(path: &Path) -> Result<Saved, String> {
    let shown = path.display();
    let mut saved: Saved = match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|error| {
            format!("予定のファイル {shown} を読めない（手で直してから使う）: {error}")
        })?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved::default(),
        Err(error) => return Err(format!("予定のファイル {shown} を読めない: {error}")),
    };
    // 確かめの途中で止まった回は、来なかったことにする。
    for entry in saved.entries_mut() {
        if entry
            .current
            .as_ref()
            .is_some_and(|run| run.stage == Stage::Checking)
        {
            entry.current = None;
        }
    }
    Ok(saved)
}

/// 書く。コマンドを含むので、持ち主だけが読めるファイルにする。
pub(super) fn write(path: &PathBuf, saved: &Saved) -> Result<(), String> {
    let text = serde_json::to_string_pretty(saved).map_err(|error| error.to_string())?;
    let tmp = path.with_extension("json.tmp");
    let put = || {
        // 前に残った書きかけは、権限が違うかもしれないので作り直す。
        let _ = fs::remove_file(&tmp);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    };
    put().map_err(|error: std::io::Error| {
        format!("予定のファイル {} に書けない: {error}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn text() -> Value {
        serde_json::json!({
            "version": 1,
            "later": {"a": 1},
            "schedules": [
                {
                    "id": "sc1", "project": "p", "name": "毎朝", "enabled": true,
                    "trigger": {"kind": "daily", "time": "09:00"},
                    "title": "見る", "generation": 3,
                    "created_at": "2026-12-24T00:00:00Z", "updated_at": "2026-12-24T00:00:00Z",
                    "base": "2026-12-24T09:00",
                    "current": {"run": "r1", "stage": "checking", "merged": 1},
                    "color": "red",
                },
                {"id": "sc2", "project": "p", "name": "満月", "trigger": {"kind": "moon"}},
                {
                    "id": "sc3", "project": "p", "name": "先の段", "enabled": true,
                    "trigger": {"kind": "daily", "time": "09:00"},
                    "title": "見る", "generation": 3,
                    "created_at": "2026-12-24T00:00:00Z", "updated_at": "2026-12-24T00:00:00Z",
                    "base": "2026-12-24T09:00",
                    "current": {"run": "r1", "stage": "from_the_future", "merged": 1},
                },
            ],
        })
    }

    #[test]
    fn keeps_what_a_newer_version_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SCHEDULES_FILE);
        fs::write(&path, text().to_string()).unwrap();
        let mut saved = read(&path).unwrap();
        assert_eq!(saved.entries().count(), 1);
        assert_eq!(
            saved.entry("sc1").unwrap().current,
            None,
            "確かめの途中は捨てる"
        );
        saved.entry_mut("sc1").unwrap().name = "毎朝2".into();
        write(&path, &saved).unwrap();
        let written: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["later"], text()["later"]);
        assert_eq!(written["schedules"][0]["name"], "毎朝2");
        assert_eq!(written["schedules"][0]["color"], "red");
        for at in [1, 2] {
            assert_eq!(written["schedules"][at], text()["schedules"][at]);
        }
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_broken_file_is_an_error_and_a_missing_one_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SCHEDULES_FILE);
        assert_eq!(read(&path).unwrap(), Saved::default());
        fs::write(&path, "{").unwrap();
        assert!(read(&path).is_err());
    }
}
