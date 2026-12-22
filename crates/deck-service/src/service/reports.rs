//! 企画の進捗と、保存済みの節目の報告（動画と画像）の読み出し。
//!
//! 報告の投稿は、スレッドの作成として受け取る（`http.rs` の `post_report`）。

use std::path::PathBuf;
use std::sync::Arc;

use deck_api::*;
use deck_store::StoreError;

use super::{Service, internal, lock, not_found};

mod history;
use crate::media::Format;
use crate::{attention, progress};

impl Service {
    /// 企画の最近の完了、PR、開いている判断待ち、節目の報告（新しい順）。
    pub fn progress(&self, project: &ProjectId) -> Result<ProgressPage, ApiError> {
        let now = self.clock.now();
        let inner = lock(&self.inner);
        let mut state = inner.store.state()?;
        if !state.projects.iter().any(|p| &p.id == project) {
            return Err(not_found(project));
        }
        let hidden = self.hidden_ids(&state);
        state.bindings.retain(|b| !hidden.contains(&b.session));
        state
            .open_attention
            .retain(|a| a.session.as_ref().is_none_or(|id| !hidden.contains(id)));
        state
            .open_attention
            .iter_mut()
            .for_each(attention::decorate);
        self.mark_explained_in(&inner, &mut state.open_attention)?;
        Ok(ProgressPage {
            generated_at: now,
            project: project.clone(),
            items: progress::items(state, project, now),
        })
    }

    /// 投稿を同時に受け取る枠。
    pub(crate) fn upload_slots(&self) -> Arc<tokio::sync::Semaphore> {
        self.reports.uploads()
    }

    fn find_report(&self, id: &ReportId) -> Result<ProgressReport, ApiError> {
        lock(&self.inner)
            .store
            .report(id)
            .map_err(|error| match error {
                StoreError::NotFound => not_found(id),
                other => other.into(),
            })
    }

    /// 本体のファイルと `Content-Type`。
    pub(crate) fn report_media(&self, id: &ReportId) -> Result<(PathBuf, &'static str), ApiError> {
        let report = self.find_report(id)?;
        let format = Format::from_content_type(&report.media.content_type)
            .ok_or_else(|| internal("保存した報告の形式が分からない"))?;
        // パスは保存した ID から作る。
        Ok((
            self.reports.media_path(&report.id, format),
            format.content_type(),
        ))
    }

    pub(crate) fn report_thumbnail(
        &self,
        id: &ReportId,
    ) -> Result<(PathBuf, &'static str), ApiError> {
        let report = self.find_report(id)?;
        Ok((self.reports.thumbnail_path(&report.id), "image/jpeg"))
    }
}
