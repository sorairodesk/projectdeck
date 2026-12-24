//! 端末のスイッチ。Deck のデータのフォルダのファイルに置く（場所は呼ぶ側が渡す）。
//!
//! 設定（`config.json`）に足さないのは、知らない欄を断る前の版へ戻しにくくなり、切るのに再起動も
//! 要るため。読めないときは、いつも無効の側に倒す。

use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::access::Actor;

/// スイッチのファイル（`<data_dir>` の下）。バックアップには写さない（`deck_store::NOT_COPIED`）。
pub(crate) const TERMINAL_SETTINGS_FILE: &str = "terminal.json";

/// ファイルの形の版。違う版のファイルは読まずに無効にする。
const VERSION: u32 = 1;

/// 今のスイッチ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// 端末を使う。
    pub enabled: bool,
    /// トークンの要求（エージェント）にも使わせる。
    pub agents: bool,
}

impl Settings {
    /// 何も決めていないとき。
    pub const OFF: Settings = Settings {
        enabled: false,
        agents: true,
    };

    /// `actor` に使わせてよいか。
    pub fn allows(self, actor: Actor) -> bool {
        self.enabled && (actor == Actor::Person || self.agents)
    }
}

#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    enabled: bool,
    /// 省いたら使わせる（利用者の決定）。
    #[serde(default = "yes")]
    agents: bool,
}

fn yes() -> bool {
    true
}

/// 読む。ファイルがなければ [`Settings::OFF`]。読めない・形や版が違うときは理由を返すので、呼ぶ側は
/// 無効として扱い、理由を画面に出す。
pub fn load(path: &Path) -> Result<Settings, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Settings::OFF),
        Err(error) => return Err(format!("端末のスイッチを読めない: {error}")),
    };
    let saved: Saved = serde_json::from_str(&text)
        .map_err(|error| format!("端末のスイッチの形が違う: {error}"))?;
    if saved.version != VERSION {
        return Err(format!(
            "端末のスイッチの版が違う（{}。この版が読めるのは {VERSION}）",
            saved.version
        ));
    }
    Ok(Settings {
        enabled: saved.enabled,
        agents: saved.agents,
    })
}

/// 残す。途中で止まっても前の中身が残るように、別の名前で書き終えてから置き換える。
/// 途中の名前は1つなので、同時に2つ呼ばない（呼ぶ側が1つの鍵で囲む）。
pub fn save(path: &Path, settings: Settings) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(&Saved {
        version: VERSION,
        enabled: settings.enabled,
        agents: settings.agents,
    })?;
    let tmp = path.with_extension("json.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_text(text: &str) -> Result<Settings, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TERMINAL_SETTINGS_FILE);
        fs::write(&path, text).unwrap();
        load(&path)
    }

    #[test]
    fn it_is_off_until_someone_turns_it_on() {
        let dir = tempfile::tempdir().unwrap();
        let settings = load(&dir.path().join(TERMINAL_SETTINGS_FILE)).unwrap();
        assert_eq!(settings, Settings::OFF);
        // 入れるだけで、エージェントも使える。
        assert!(settings.agents);
        assert!(!settings.allows(Actor::Person));
        assert!(!settings.allows(Actor::Token));
    }

    #[test]
    fn what_is_saved_is_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TERMINAL_SETTINGS_FILE);
        for (enabled, agents) in [(true, true), (true, false), (false, true), (false, false)] {
            let settings = Settings { enabled, agents };
            save(&path, settings).unwrap();
            assert_eq!(load(&path), Ok(settings));
        }
    }

    #[test]
    fn agents_are_let_in_unless_turned_off() {
        let on = load_text(r#"{"version":1,"enabled":true}"#).unwrap();
        assert!(on.allows(Actor::Person) && on.allows(Actor::Token));
        let people = load_text(r#"{"version":1,"enabled":true,"agents":false}"#).unwrap();
        assert!(people.allows(Actor::Person) && !people.allows(Actor::Token));
        let off = load_text(r#"{"version":1,"enabled":false,"agents":true}"#).unwrap();
        assert!(!off.allows(Actor::Person) && !off.allows(Actor::Token));
    }

    #[test]
    fn unreadable_files_are_errors_not_on() {
        for text in [
            "",
            "{",
            "[]",
            r#"{"enabled":true}"#,
            r#"{"version":1}"#,
            r#"{"version":1,"enabled":"yes"}"#,
            r#"{"version":2,"enabled":true}"#,
        ] {
            assert!(load_text(text).is_err(), "{text}");
        }
        // フォルダは読めない。
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).is_err());
    }

    /// 後の版が欄を足しても、この版で読める。
    #[test]
    fn unknown_fields_are_ignored() {
        let settings = load_text(r#"{"version":1,"enabled":true,"later":5}"#).unwrap();
        assert!(settings.enabled);
    }

    #[test]
    fn a_half_written_save_leaves_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TERMINAL_SETTINGS_FILE);
        let on = Settings {
            enabled: true,
            agents: false,
        };
        save(&path, on).unwrap();
        // 前の回が書きかけで止まった。
        fs::write(path.with_extension("json.tmp"), "{\"ver").unwrap();
        assert_eq!(load(&path), Ok(on));
        save(&path, Settings::OFF).unwrap();
        assert_eq!(load(&path), Ok(Settings::OFF));
        assert!(!path.with_extension("json.tmp").exists());
    }
}
