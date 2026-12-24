//! 役割ごとの既定のモデルと推論の強さ（#407）。会話・Track・企画・ハーネスの指定がないときに使う値を、ここの
//! [`Service::role_now`] だけで決める。順は、画面で保存した値、設定ファイル、組み込みの既定。
//!
//! 保存した値は `<data_dir>/role-models.json` に置く。使うたびに読むので、変えたあとに起動する会話から効き、
//! 動いている会話は変わらない。このファイルを知らない前の版は、設定ファイルの値で動く。
//!
//! 変えられるのは利用者だけで、bot の道具と窓口には出さない（要求の見分けは `http/role_models.rs`）。

use std::collections::BTreeMap;
use std::path::Path;

use deck_api::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::claude_account::write_durable;
use super::{Service, api_error, conflict, invalid, lock};
use crate::check_model;

/// 保存した値のファイル。
pub(super) const ROLE_MODELS_FILE: &str = "role-models.json";

const ROLES: [SessionRole; 3] = [
    SessionRole::Chat,
    SessionRole::Work,
    SessionRole::Coordinator,
];

/// 1つの役割の、今の既定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoleNow {
    pub(crate) model: String,
    /// なければ `--effort` を渡さない。
    pub(crate) effort: Option<Effort>,
    /// `model` は画面で保存した値。
    pub(crate) saved: bool,
}

/// ファイルに保存した、1つの役割の値。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<Effort>,
}

/// ファイルの中身。この版の知らない役割と、読めない値も、書き直すときに消さない。
#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedRoles {
    #[serde(default)]
    roles: BTreeMap<String, Value>,
}

fn key(role: SessionRole) -> &'static str {
    match role {
        SessionRole::Chat => "chat",
        SessionRole::Work => "work",
        SessionRole::Coordinator => "coordinator",
    }
}

impl SavedRoles {
    /// ファイルがなければ空。
    fn read(file: &Path) -> Result<Self, String> {
        let at = |error: &dyn std::fmt::Display| format!("{}: {error}", file.display());
        match std::fs::read_to_string(file) {
            Ok(text) => serde_json::from_str(&text).map_err(|error| at(&error)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(at(&error)),
        }
    }

    /// 項目ごとに読み、読めない項目は使わない（後の版が足した推論の強さで、モデルまで読めなくしない）。
    fn of(&self, role: SessionRole) -> Saved {
        let value = |name| self.roles.get(key(role))?.get(name).cloned();
        Saved {
            model: value("model")
                .and_then(|v| serde_json::from_value::<String>(v).ok())
                .filter(|model| check_model(model).is_ok()),
            effort: value("effort").and_then(|v| serde_json::from_value(v).ok()),
        }
    }
}

impl Service {
    /// `role` の今の既定。保存した値を読めなければ、設定ファイルの値にする（起動は止めない）。
    pub(crate) fn role_now(&self, role: SessionRole) -> RoleNow {
        let saved = SavedRoles::read(&self.role_models_file).unwrap_or_else(|error| {
            eprintln!(
                "deck-service: 画面で保存した既定のモデルを読めないので、設定ファイルの値を使う: {error}"
            );
            SavedRoles::default()
        });
        self.role_from(&saved, role)
    }

    fn role_from(&self, saved: &SavedRoles, role: SessionRole) -> RoleNow {
        let Saved { model, effort } = saved.of(role);
        RoleNow {
            saved: model.is_some(),
            model: model.unwrap_or_else(|| self.models.for_role(role).into()),
            effort,
        }
    }

    /// 起動の記録に、モデルを決めた層を書く。`source` を決めたときから、記録までの間 `runtime` のロックを持って
    /// いるので、保存した値は変わっていない（[`Self::set_role_model`] も取る）。
    pub(super) fn note_model_source(
        &self,
        stamp: &mut LaunchStamp,
        role: SessionRole,
        source: Option<ModelSource>,
    ) {
        stamp.model_source = source;
        stamp.role_model_saved =
            source == Some(ModelSource::RoleDefault) && self.role_now(role).saved;
    }

    /// 役割ごとの今の既定と、どこで決まったか（`GET /v2/role-models`）。
    pub fn role_models(&self, read_only: Option<String>) -> RoleModels {
        let read = SavedRoles::read(&self.role_models_file);
        let unreadable = read.is_err();
        self.shown_roles(&read.unwrap_or_default(), unreadable, read_only)
    }

    fn shown_roles(
        &self,
        saved: &SavedRoles,
        unreadable: bool,
        read_only: Option<String>,
    ) -> RoleModels {
        let shown = |role| {
            let now = self.role_from(saved, role);
            let base_source = if self.models.in_config.contains(&role) {
                RoleModelSource::Config
            } else {
                RoleModelSource::BuiltIn
            };
            RoleModel {
                role,
                source: if now.saved {
                    RoleModelSource::Screen
                } else {
                    base_source
                },
                model: now.model,
                effort: now.effort,
                base_model: self.models.for_role(role).into(),
                base_source,
            }
        };
        RoleModels {
            roles: ROLES.map(shown).into(),
            unreadable,
            read_only,
        }
    }

    /// 1つの役割の保存した値を置き換える。会話は起動せず、動いている会話のモデルも変えない。
    pub fn set_role_model(&self, request: SetRoleModelRequest) -> Result<RoleModels, ApiError> {
        if let Some(model) = &request.model {
            check_model(model).map_err(invalid)?;
        }
        // 起動の途中で値が変わらないようにし、書き込みどうしも重ねない。
        let _writes = lock(&self.runtime);
        let file = &self.role_models_file;
        let mut saved = SavedRoles::read(file).map_err(|error| {
            eprintln!("deck-service: 画面で保存した既定のモデルを読めない: {error}");
            conflict(format!(
                "保存してある既定のファイル（{ROLE_MODELS_FILE}）を読めないので、書き換えない"
            ))
        })?;
        let role = request.role;
        let value = Saved {
            model: request.model,
            effort: request.effort,
        };
        if value == Saved::default() {
            saved.roles.remove(key(role));
        } else {
            let value = serde_json::to_value(&value).expect("文字だけの値は JSON になる");
            saved.roles.insert(key(role).into(), value);
        }
        let failed = |error: String| api_error(ApiErrorKind::Internal, error);
        let text =
            serde_json::to_string_pretty(&saved).map_err(|error| failed(error.to_string()))?;
        write_durable(file, &text).map_err(|error| failed(format!("保存できない: {error}")))?;
        let now = self.role_from(&saved, role);
        eprintln!(
            "deck-service: {} の既定を画面から変えた：モデル {}（{}）、推論の強さ {}",
            key(role),
            now.model,
            if now.saved {
                "画面"
            } else {
                "設定ファイルか組み込み"
            },
            now.effort.map_or("指定なし", Effort::as_str),
        );
        Ok(self.shown_roles(&saved, false, None))
    }
}
