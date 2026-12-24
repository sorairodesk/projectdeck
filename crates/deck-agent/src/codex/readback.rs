//! 実際に効いている設定を app-server に読み返させ、決めた値と比べる（#90 設計 v2.9l 10.2 の「読み返し」）。
//!
//! 組織から配られる設定は、起動の前の検査では見えない。応答の形は資料から書いたもので、固定した版ではまだ確かめて
//! いないので、知らない形も、欠けた項目も断る。

#![cfg(unix)]

use serde_json::{Value, json};

use super::launch_inputs::{KnownVersion, Setting};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsRead {
    Config,
    /// 管理者が値を縛るもの。
    Requirements,
    Hooks,
}

impl SettingsRead {
    pub(super) const ALL: [Self; 3] = [Self::Config, Self::Requirements, Self::Hooks];

    pub(super) fn request(self, cwd: &str) -> (&'static str, Value) {
        match self {
            Self::Config => ("config/read", json!({ "includeLayers": false, "cwd": cwd })),
            Self::Requirements => ("configRequirements/read", Value::Null),
            Self::Hooks => ("hooks/list", json!({ "cwds": [cwd] })),
        }
    }

    /// 断る理由の項目の名前（値は入れない）。使ってよければ `None`。
    pub(super) fn refusal(self, known: &KnownVersion, cwd: &str, result: &Value) -> Option<String> {
        match self {
            Self::Config => config_refusal(known, cwd, &result["config"]),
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
        let want = match want {
            Setting::Bool(value) => json!(value),
            Setting::Text(text) => json!(text),
            Setting::EmptyArray => json!([]),
            Setting::EmptyTable => json!({}),
        };
        found != Some(&want)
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

/// 何も決めていない。
fn is_unset(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Array(list)) => list.is_empty(),
        Some(Value::Object(table)) => table.is_empty(),
        Some(_) => false,
    }
}
