//! 企画とセッションのモデルと推論の強さと、企画ごとの判断待ちの上限（#272）。

use deck_api::*;

use super::{Chosen, Service, check_target, invalid, lock, todo_notice};
use crate::{check_model, model_choices};

impl Service {
    /// 役割ごとの既定と、選べるモデルと推論の強さ。推論の強さの既定は置いていないので、どの役割も省く。
    pub fn agent_defaults(&self) -> AgentDefaults {
        let role = |role| RoleDefault {
            model: self.models.for_role(role).into(),
            effort: None,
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

    /// 企画の判断待ちの上限と1日の目安を決める・消す（`POST /v2/attention-limits`）。保存するだけで、
    /// 止め・戻しは次の Todo の知らせの回に今の値で決め直す（戻したら、今と同じく dot に伝える）。
    pub fn set_attention_limit(
        &self,
        request: SetAttentionLimitRequest,
    ) -> Result<AttentionLimits, ApiError> {
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(SettingsRoute::SetAttentionLimit, "", &request);
        let key = request.idempotency_key.clone();
        let (limits, _) = self.once(&key, print, || {
            if request.hold_limit == Some(0) {
                return Err(invalid("判断待ちの上限は 1 以上にする"));
            }
            if request.daily_target == Some(0) {
                return Err(invalid("1日の目安は 1 以上にする（目安をなくすなら省く）"));
            }
            let mut inner = lock(&self.inner);
            check_target(&inner, &BindingTarget::Project(request.project.clone()))?;
            let limit = (!request.clears()).then(|| {
                (
                    request.hold_limit.unwrap_or(DEFAULT_ATTENTION_HOLD_LIMIT),
                    request.daily_target,
                )
            });
            inner
                .store
                .set_attention_limit(&request.project, limit, self.clock.now())?;
            let state = inner.store.state()?;
            Ok((self.attention_limits_of(&state), Vec::new()))
        })?;
        Ok(limits)
    }

    fn attention_limits_of(&self, state: &deck_store::StoredState) -> AttentionLimits {
        let held = todo_notice::held_projects(state, &lock(&self.todo_notices));
        AttentionLimits {
            default_hold_limit: DEFAULT_ATTENTION_HOLD_LIMIT,
            limits: state.attention_limits.clone(),
            held,
        }
    }
}
