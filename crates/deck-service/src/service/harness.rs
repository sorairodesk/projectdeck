//! 企画ごとに選ぶハーネス（#296、docs/harness.md）。

use deck_api::*;

use super::{Service, check_target, conflict, invalid, lock, project_of};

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

/// 起動に重ねる、企画が選んだハーネス（今の `current` で読んだもの）。
pub(super) struct HarnessUse {
    /// セッションの記録に残す名前（`<別リポジトリ>/harnesses/<ハーネス>`）と commit。
    pub(super) used: crate::UsedAgentConfig,
    pub(super) harness: crate::LoadedHarness,
}

/// 権限の確認を省く広さの順（狭い順）。知らない値は最も広いとみなす。
fn permission_breadth(mode: &str) -> usize {
    match mode {
        "default" => 0,
        "acceptEdits" => 1,
        "auto" => 2,
        _ => 3,
    }
}

/// 作業の権限のモード。ハーネスは本番の設定（`work_permission_mode`）より緩められず、狭めるときだけ
/// 効く。本番の設定がない（`claude` の既定に任せる）ときは、ハーネスでも変えない。
pub(crate) fn narrower_permission_mode(
    configured: Option<String>,
    harness: Option<&str>,
) -> Option<String> {
    match (configured, harness) {
        (Some(configured), Some(harness))
            if permission_breadth(harness) < permission_breadth(&configured) =>
        {
            Some(harness.to_string())
        }
        (configured, _) => configured,
    }
}

/// ハーネスの作業の追記・プラグイン・権限のモードを `spec` に重ねる。組み込みの指示と、AI の構成の
/// プラグインのあとに足すだけで、何も消さない。モデルと推論の強さは、企画・セッションの設定を先に
/// するので、起動の前に呼ぶ側で決める。
pub(super) fn apply_harness(spec: &mut deck_agent::LaunchSpec, harness: &HarnessUse) {
    apply_work_harness(spec, &harness.harness);
}

/// [`apply_harness`] の中身。回帰の比べ（deck-eval）も、作業セッションと同じ重ね方で使う。
pub fn apply_work_harness(spec: &mut deck_agent::LaunchSpec, loaded: &crate::LoadedHarness) {
    if let Some(append) = &loaded.work_append {
        spec.system_prompt_files.push(append.clone());
    }
    // AI の構成ですでに渡すフォルダ（同じ別リポジトリの同じプラグイン）は重ねない。
    for dir in &loaded.work_plugins {
        if !spec.plugin_dirs.contains(dir) {
            spec.plugin_dirs.push(dir.clone());
        }
    }
    spec.permission_mode = narrower_permission_mode(
        spec.permission_mode.take(),
        loaded.work_permission_mode.as_deref(),
    );
}

impl Service {
    /// 企画が選んだハーネスを、今の `current` で読む。選んでいなければ `None`（組み込みで動く）。選んだ
    /// ものが読めなければ `conflict` で、その企画の作業は始めない（組み込みで黙って動かさない）。
    pub(super) fn project_harness(
        &self,
        project: &ProjectId,
    ) -> Result<Option<HarnessUse>, ApiError> {
        let selected = lock(&self.inner)
            .store
            .project_harnesses()?
            .into_iter()
            .find(|selected| &selected.project == project);
        let Some(selected) = selected else {
            return Ok(None);
        };
        let pick = &selected.harness;
        let loaded = self
            .agent_plugins
            .get()
            .ok_or_else(|| "AI の構成を渡していない".to_string())
            .and_then(|plugins| plugins.load_harness(pick));
        match loaded {
            Ok((used, harness)) => Ok(Some(HarnessUse {
                used: crate::UsedAgentConfig {
                    name: format!(
                        "{}/{}/{}",
                        used.name,
                        crate::harness::HARNESS_DIR,
                        harness.name
                    ),
                    commit: used.commit,
                },
                harness,
            })),
            Err(reason) => Err(conflict(format!(
                "企画 {} が選んだハーネス {}/{} を読めないので、作業を始めない（{reason}）。\
                 ハーネスを直すか、企画のハーネスを組み込みに戻す",
                project.0, pick.repo, pick.name
            ))),
        }
    }

    /// 企画の統括 bot に重ねるハーネスの追記（`coordinator.append`）と、組み込みの指示に書き添える文。
    /// 全体の bot と、別の端末で動く bot には重ねない（ハーネスのフォルダはサービスの PC にある）。
    /// 選んだハーネスが読めないときも bot は止めず（利用者が bot と話して直せるように）、追記なしで
    /// 起動して、そのことを書き添える。書き添える文には別リポジトリの中身とパスを入れない。
    pub(crate) fn coordinator_harness(
        &self,
        project: Option<&ProjectId>,
        remote: bool,
    ) -> (Vec<std::path::PathBuf>, Option<String>) {
        let Some(project) = project else {
            return (Vec::new(), None);
        };
        match self.project_harness(project) {
            Ok(None) => (Vec::new(), None),
            Ok(Some(_)) if remote => (
                Vec::new(),
                Some(
                    "この bot は別の端末で動いているので、企画で選んだハーネスの統括 bot への追記は\
                     重ねていません。"
                        .into(),
                ),
            ),
            Ok(Some(harness)) => (harness.harness.coordinator_append.into_iter().collect(), None),
            Err(_) => (
                Vec::new(),
                Some(
                    "この企画で選んだハーネスが今は読めないので、その追記なしで動いています。\
                     この企画の作業セッションは始まりません。利用者に、画面の「モデルと推論」の\
                     「企画のハーネス」で選び直すか、別リポジトリのハーネスを直すよう伝えてください。"
                        .into(),
                ),
            ),
        }
    }

    /// 紐づけ先（最初のもの）の企画のハーネス。作業用で、サービスの PC で動くものだけ（ハーネスの
    /// フォルダはサービスの PC にある）。
    pub(super) fn work_harness(
        &self,
        role: SessionRole,
        remote: bool,
        targets: &[BindingTarget],
    ) -> Result<Option<HarnessUse>, ApiError> {
        if role != SessionRole::Work {
            return Ok(None);
        }
        let Some(target) = targets.first() else {
            return Ok(None);
        };
        let project = {
            let state = lock(&self.inner).store.state()?;
            project_of(target, &state.tracks).cloned()
        };
        let Some(project) = project else {
            return Ok(None);
        };
        let harness = self.project_harness(&project)?;
        if remote && let Some(harness) = harness {
            eprintln!(
                "deck-service: 別の端末で動く作業セッションには、企画 {} のハーネス {} を重ねない",
                project.0,
                harness.used.short()
            );
            return Ok(None);
        }
        Ok(harness)
    }
}

#[cfg(test)]
mod tests {
    use super::narrower_permission_mode as narrower;
    use super::{HarnessUse, apply_harness};
    use std::path::PathBuf;

    /// AI の構成ですでに渡すプラグインのフォルダは、ハーネスに書いてあっても重ねて渡さない。
    #[test]
    fn a_harness_does_not_pass_a_plugin_dir_twice() {
        let shared = PathBuf::from("/deck/agent-config/s/abc/plugins/dev");
        let extra = PathBuf::from("/deck/agent-config/s/abc/plugins/hackathon");
        let mut spec = super::super::launch_spec(
            deck_api::SessionRole::Work,
            PathBuf::from("/w"),
            deck_agent::StartFrom::New,
            None,
        );
        spec.plugin_dirs = vec![shared.clone()];
        let harness = HarnessUse {
            used: crate::UsedAgentConfig {
                name: "s".into(),
                commit: "abc".into(),
            },
            harness: crate::LoadedHarness {
                work_plugins: vec![shared.clone(), extra.clone(), extra.clone()],
                ..Default::default()
            },
        };
        apply_harness(&mut spec, &harness);
        assert_eq!(spec.plugin_dirs, [shared, extra]);
    }

    #[test]
    fn a_harness_only_narrows_the_configured_permission_mode() {
        let some = |mode: &str| Some(mode.to_string());
        assert_eq!(
            narrower(some("auto"), Some("acceptEdits")),
            some("acceptEdits")
        );
        assert_eq!(narrower(some("auto"), Some("default")), some("default"));
        assert_eq!(
            narrower(some("bypassPermissions"), Some("auto")),
            some("auto")
        );
        assert_eq!(narrower(some("default"), Some("auto")), some("default"));
        assert_eq!(
            narrower(some("acceptEdits"), Some("auto")),
            some("acceptEdits")
        );
        assert_eq!(narrower(some("auto"), Some("auto")), some("auto"));
        assert_eq!(narrower(some("auto"), None), some("auto"));
        assert_eq!(narrower(None, Some("default")), None);
    }
}
