//! 企画の Active・種類・アイコン。

use deck_api::*;
use deck_store::{IconFormat, IconImage};

use super::{Inner, Service, conflict, internal, invalid, lock, not_found, stored_project};

impl Service {
    /// 外した企画は「使う」にできない（#419）。
    pub fn set_project_active(
        &self,
        id: &ProjectId,
        active: bool,
    ) -> Result<ProjectSummary, ApiError> {
        self.write_project_active(id, active, false)
    }

    /// 画面から足した企画を外す・戻すときの、「使う」の切り替え。
    pub(super) fn record_project_active(
        &self,
        id: &ProjectId,
        active: bool,
    ) -> Result<ProjectSummary, ApiError> {
        self.write_project_active(id, active, true)
    }

    fn write_project_active(
        &self,
        id: &ProjectId,
        active: bool,
        registry: bool,
    ) -> Result<ProjectSummary, ApiError> {
        let mut inner = lock(&self.inner);
        let mut project = stored_project(&inner, id)?;
        // `inner` の中で見る。外す側は印を付けてから `inner` を取るので、「使わない」のあとに「使う」が残らない。
        if active && !registry && self.is_project_removed(id) {
            return Err(conflict(format!(
                "企画「{id}」は外してある。使うには、同じ ID とリポジトリで足し直す"
            )));
        }
        if project.active != active {
            project.active = active;
            self.record_project(&mut inner, &project)?;
        }
        Ok(project)
    }

    /// 種類のタグを置き換える。保存する形（定義の順、基板実装にはハードを足す）にそろえて、
    /// 色も作り直す。
    pub fn set_project_kinds(
        &self,
        id: &ProjectId,
        kinds: &[ProjectKind],
    ) -> Result<ProjectSummary, ApiError> {
        let mut inner = lock(&self.inner);
        let mut project = stored_project(&inner, id)?;
        let before = project.kinds.clone();
        project.set_kinds(kinds);
        if project.kinds != before {
            self.record_project(&mut inner, &project)?;
        }
        Ok(project)
    }

    /// アイコンの版と画像。
    pub fn project_icon(&self, id: &ProjectId) -> Result<(String, IconFormat, Vec<u8>), ApiError> {
        let inner = lock(&self.inner);
        let version = stored_project(&inner, id)?
            .icon_version
            .ok_or_else(|| not_found(format!("{id} のアイコン")))?;
        let (format, bytes) = self
            .icons
            .get(&version)
            .map_err(internal)?
            .ok_or_else(|| not_found(format!("{id} のアイコンの画像")))?;
        Ok((version, format, bytes))
    }

    pub fn set_project_icon(
        &self,
        id: &ProjectId,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<ProjectSummary, ApiError> {
        // 画像の展開は時間がかかるので、ロックを取る前に確かめる。
        let image = IconImage::check(content_type, bytes).map_err(|e| invalid(e.to_string()))?;
        let mut inner = lock(&self.inner);
        let mut project = stored_project(&inner, id)?;
        // 版が同じでも書く（バックアップから復元して画像がないときに、登録し直せるようにする）。
        let missing = !self.icons.contains(image.version());
        self.icons.put(&image).map_err(internal)?;
        let old = project.icon_version.replace(image.version().to_owned());
        if old != project.icon_version {
            self.record_project(&mut inner, &project)?;
            self.discard_icon(&inner, old);
        } else if missing {
            // 画像がなかった企画を知らせて、画面に取り直させる。
            self.record_project(&mut inner, &project)?;
        }
        Ok(project)
    }

    pub fn remove_project_icon(&self, id: &ProjectId) -> Result<ProjectSummary, ApiError> {
        let mut inner = lock(&self.inner);
        let mut project = stored_project(&inner, id)?;
        if let Some(old) = project.icon_version.take() {
            self.record_project(&mut inner, &project)?;
            self.discard_icon(&inner, Some(old));
        }
        Ok(project)
    }

    fn record_project(&self, inner: &mut Inner, project: &ProjectSummary) -> Result<(), ApiError> {
        let event = DeckEvent::ProjectUpdated(project.clone());
        Ok(self.record(inner, self.clock.now(), event)?)
    }

    /// どの企画も使わなくなった版の画像を消す。同じ画像を複数の企画が使うことがある。版の記録は
    /// 済んでいるので、失敗は要求の失敗にしない（ファイルが残っても表示には出ない）。
    fn discard_icon(&self, inner: &Inner, version: Option<String>) {
        let Some(version) = version else {
            return;
        };
        let used = match inner.store.state() {
            Ok(state) => state
                .projects
                .iter()
                .any(|p| p.icon_version.as_ref() == Some(&version)),
            Err(error) => {
                return eprintln!("deck-service: 使わないアイコンを確かめられない: {error}");
            }
        };
        if !used && let Err(error) = self.icons.remove(&version) {
            eprintln!("deck-service: 使わないアイコンを消せない: {error}");
        }
    }
}
