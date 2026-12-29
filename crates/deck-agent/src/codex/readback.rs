//! 実際に効いている設定を app-server に読み返させ、決めた値と比べる（#90 設計 v2.9l 10.2 の「読み返し」）。
//!
//! 組織から配られる設定は、起動の前の検査では見えない。応答の形は資料から書いたもので、固定した版ではまだ確かめて
//! いないので、知らない形も、欠けた項目も断る。

#![cfg(unix)]

use serde_json::{Value, json};

use super::launch_inputs::{InputDirs, KnownVersion, PermissionProfile, Setting};
use super::requests::Request;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsRead {
    Config,
    /// 管理者が値を縛るもの。
    Requirements,
    Hooks,
}

impl SettingsRead {
    pub(super) const ALL: [Self; 3] = [Self::Config, Self::Requirements, Self::Hooks];

    pub(super) fn request(self, cwd: &str) -> (Request, Value) {
        match self {
            Self::Config => (
                Request::ConfigRead,
                json!({ "includeLayers": false, "cwd": cwd }),
            ),
            Self::Requirements => (Request::RequirementsRead, Value::Null),
            Self::Hooks => (Request::HooksList, json!({ "cwds": [cwd] })),
        }
    }

    /// 断る理由の項目の名前（値は入れない）。使ってよければ `None`。
    pub(super) fn refusal(
        self,
        known: &KnownVersion,
        dirs: Option<&InputDirs>,
        cwd: &str,
        result: &Value,
    ) -> Option<String> {
        match self {
            Self::Config => {
                let config = &result["config"];
                let profile = known.profile();
                config_refusal(known, cwd, config)
                    .or_else(|| permission_refusal(profile?, dirs, config))
            }
            // 縛りの種類は版で増えるので、中身を見分けず、1つでもあれば断る。
            Self::Requirements => match result.get("requirements") {
                Some(Value::Null) => None,
                Some(Value::Object(all)) => {
                    let mut set = all.iter().filter(|(_, value)| !is_unset(Some(value)));
                    set.next().map(|(key, _)| format!("requirements.{key}"))
                }
                _ => Some("requirements".into()),
            },
            Self::Hooks => {
                let empty = |entry: &Value| {
                    entry["hooks"].as_array().is_some_and(Vec::is_empty)
                        && is_unset(entry.get("errors"))
                };
                let list = result["data"].as_array();
                // 頼んだフォルダの答えがなければ、「ない」とは言えない。
                let ok = list.is_some_and(|list| {
                    list.iter().all(empty) && list.iter().any(|entry| entry["cwd"] == cwd)
                });
                (!ok).then(|| "hooks".into())
            }
        }
    }
}

fn config_refusal(known: &KnownVersion, cwd: &str, config: &Value) -> Option<String> {
    let differs = |(key, want): &&(&str, Setting)| {
        let found = key
            .split('.')
            .try_fold(config, |value, name| value.get(name));
        found != Some(&want.json())
    };
    if let Some((key, _)) = known.settings.iter().find(differs) {
        return Some(key.to_string());
    }
    // 版の表に書いていなくても、確認なしで動くプログラムは通さない。
    let mut programs = ["mcp_servers", "plugins", "notify", "hooks"].into_iter();
    if let Some(key) = programs.find(|key| !is_unset(config.get(key))) {
        return Some(key.into());
    }
    // 表にない機能を、組織の設定が有効にしていないか。
    for (name, value) in config["features"].as_object().into_iter().flatten() {
        let key = format!("features.{name}");
        let listed = known.ignored.contains(&key.as_str())
            || known.settings.iter().any(|(set, _)| *set == key);
        if !listed && !matches!(value, Value::Null | Value::Bool(false)) {
            return Some(key);
        }
    }
    let trust = &config["projects"][cwd]["trust_level"];
    (trust != "untrusted").then(|| "projects".into())
}

/// 権限の型が、書いたとおりか。ほかの層が足したもの（書いてよい場所など）があっても断る。
fn permission_refusal(
    profile: &PermissionProfile,
    dirs: Option<&InputDirs>,
    config: &Value,
) -> Option<String> {
    let Some(private) = dirs.and_then(InputDirs::private) else {
        return Some("permissions".into());
    };
    // 古い項目があると、権限の型が使われない。選んだ設定の組（`profile`）も、中に古い項目を持てる。
    let mut old = ["sandbox_mode", "sandbox_workspace_write", "profile"].into_iter();
    if let Some(key) = old.find(|key| !is_unset(config.get(key))) {
        return Some(key.into());
    }
    let mut want = json!({});
    for (key, dir, setting) in profile.settings(private) {
        let mut at = &mut want;
        for name in key.split('.').chain(dir) {
            at = &mut at[name];
        }
        *at = setting.json();
    }
    let mut want = want.as_object().into_iter().flatten();
    let differs = want.find(|(key, want)| without_nulls(&config[key.as_str()]) != **want);
    differs.map(|(key, _)| key.clone())
}

/// 決めていない（`null` の）項目を除いたもの。
fn without_nulls(value: &Value) -> Value {
    match value {
        Value::Object(table) => {
            let set = table.iter().filter(|(_, value)| !value.is_null());
            set.map(|(key, value)| (key.clone(), without_nulls(value)))
                .collect()
        }
        value => value.clone(),
    }
}

/// 何も決めていない。
fn is_unset(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Array(list)) => list.is_empty(),
        Some(Value::Object(table)) => table.is_empty(),
        Some(_) => false,
    }
}
