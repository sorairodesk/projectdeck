//! 企画とセッションのモデルと推論の強さと、企画ごとの判断待ちの上限（#272）。

use deck_api::*;

use super::{Chosen, Service, check_target, invalid, lock, todo_notice};
use crate::{check_model, model_choices};

impl Service {
    /// 役割ごとの既定と、選べるモデルと推論の強さ。
    pub fn agent_defaults(&self) -> AgentDefaults {
        let role = |role| {
            let now = self.role_now(role);
            RoleDefault {
                model: now.model,
                effort: now.effort,
            }
        };
        AgentDefaults {
            chat: role(SessionRole::Chat),
            work: role(SessionRole::Work),
            coordinator: role(SessionRole::Coordinator),
            models: model_choices(),
            efforts: Effort::ALL.to_vec(),
        }
    }

    /// 企画かセッションのモデルと推論の強さを置き換える。保存するだけで、Agent は起動せず、動いている
    /// セッションのモデルも変えない。
    pub fn set_agent_settings(
        &self,
        request: SetAgentSettingsRequest,
    ) -> Result<AgentSettings, ApiError> {
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(SettingsRoute::SetAgentSettings, "", &request);
        let key = request.idempotency_key.clone();
        let (settings, _) = self.once(&key, print, || {
            if let Some(model) = &request.model {
                check_model(model).map_err(invalid)?;
            }
            let inner = lock(&self.inner);
            match &request.target {
                SettingsTarget::Project(id) => {
                    check_target(&inner, &BindingTarget::Project(id.clone()))?
                }
                SettingsTarget::Session(id) => {
                    self.find_session(&inner, id)?;
                }
            }
            let state = inner.store.state()?;
            let current = Chosen::saved(&state.agent_settings, &request.target);
            let settings = AgentSettings {
                target: request.target,
                model: request.model,
                effort: request.effort,
            };
            let unchanged = current.model == settings.model && current.effort == settings.effort;
            let events = match unchanged {
                true => Vec::new(),
                false => vec![DeckEvent::AgentSettingsUpdated(settings.clone())],
            };
            Ok((settings, events))
        })?;
        Ok(settings)
    }

    /// 企画ごとの判断待ちの上限と1日の目安、いま止めている企画（`GET /v2/attention-limits`）。
    pub fn attention_limits(&self) -> Result<AttentionLimits, ApiError> {
        let state = lock(&self.inner).store.state()?;
        Ok(self.attention_limits_of(&state))
    }

    pub(super) fn attention_limits_of(&self, state: &deck_store::StoredState) -> AttentionLimits {
        let held = todo_notice::held_projects(state, &lock(&self.todo_notices));
        AttentionLimits {
            default_hold_limit: DEFAULT_ATTENTION_HOLD_LIMIT,
            limits: state.attention_limits.clone(),
            held,
        }
    }
}
