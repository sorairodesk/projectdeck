//! 企画ごとに選ぶハーネス（#296、docs/harness.md）。

use deck_api::*;

use super::{Service, check_target, invalid, lock};

impl Service {
    /// 今選べるハーネスと、企画ごとの選択。AI の構成を渡していなければ、選べるものはない。
    pub fn harnesses(&self) -> Result<HarnessesResponse, ApiError> {
        let choices = self.harness_choices();
        let selected = lock(&self.inner).store.project_harnesses()?;
        Ok(HarnessesResponse { choices, selected })
    }

    /// 企画のハーネスを選ぶか、組み込みに戻す。保存するだけで、動いているセッションは変えない（次に
    /// 起動するセッションから効く）。選べるのは今の [`HarnessesResponse::choices`] にあるものだけ。
    pub fn set_project_harness(
        &self,
        request: SetProjectHarnessRequest,
    ) -> Result<HarnessesResponse, ApiError> {
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(SettingsRoute::SetProjectHarness, "", &request);
        let key = request.idempotency_key.clone();
        let choices = self.harness_choices();
        let (response, _) = self.once(&key, print, || {
            if let Some(harness) = &request.harness
                && !choices.iter().any(|choice| &choice.harness == harness)
            {
                return Err(invalid(format!(
                    "選べるハーネスにない: {}/{}",
                    harness.repo, harness.name
                )));
            }
            let mut inner = lock(&self.inner);
            check_target(&inner, &BindingTarget::Project(request.project.clone()))?;
            let now = self.clock.now();
            inner
                .store
                .set_project_harness(&request.project, request.harness.as_ref(), now)?;
            let selected = inner.store.project_harnesses()?;
            Ok((
                HarnessesResponse {
                    choices: choices.clone(),
                    selected,
                },
                Vec::new(),
            ))
        })?;
        Ok(response)
    }

    fn harness_choices(&self) -> Vec<HarnessChoice> {
        self.agent_plugins
            .get()
            .map(|plugins| plugins.harness_choices())
            .unwrap_or_default()
    }
}
