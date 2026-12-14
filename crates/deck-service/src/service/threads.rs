//! 企画のスレッドと投稿、投稿の下書き。
//!
//! 投稿の動画と画像の受け取りと調べ方は、節目の報告と同じ（[`super::reports`]）。ファイルは
//! 記録の前に保存し、記録に失敗したら消す。

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;

use deck_api::*;
use deck_store::StoreError;

use super::thread_chat::title_from;
use super::{
    Inner, Service, api_error, internal, invalid, lock, media_error, media_of, new_id, not_found,
};
use crate::media::{Format, Prepared, Upload};
use crate::redact::redacted;

/// 保存している投稿。
fn stored_post(inner: &Inner, id: &ThreadPostId) -> Result<ThreadPost, ApiError> {
    inner.store.thread_post(id).map_err(|e| match e {
        StoreError::NotFound => not_found(id),
        other => other.into(),
    })
}

impl Service {
    pub(crate) fn list_threads(&self, project: &ProjectId) -> Result<ThreadListPage, ApiError> {
        let state = lock(&self.inner).store.state()?;
        if !state.projects.iter().any(|p| &p.id == project) {
            return Err(not_found(project));
        }
        let threads = state
            .threads
            .into_iter()
            .filter(|t| &t.project == project)
            .collect();
        Ok(ThreadListPage {
            project: project.clone(),
            threads,
        })
    }

    pub(crate) fn get_thread(&self, id: &ThreadId) -> Result<ThreadPage, ApiError> {
        let mut page = lock(&self.inner).store.thread(id).map_err(|e| match e {
            StoreError::NotFound => not_found(id),
            other => other.into(),
        })?;
        // 起点の会話を読めなくても、スレッドは開ける。
        page.origin = page
            .anchor
            .message
            .as_ref()
            .and_then(|at| self.origin_message(at).ok().flatten());
        Ok(page)
    }

    pub(crate) fn create_text_thread(
        &self,
        project: &ProjectId,
        req: &CreateTextThreadRequest,
    ) -> Result<NewThread, ApiError> {
        self.require_project(project)?;
        let print = Self::fingerprint(ThreadRoute::CreateThread, &project.0, req);
        let result = self.once(&req.idempotency_key, print, || {
            let (anchor, origin) = self.checked_anchor(project, req.anchor.as_ref())?;
            let title = match origin {
                Some(origin) if req.title.trim().is_empty() => title_from(&origin),
                _ => redacted(&req.title),
            };
            let now = self.clock.now();
            let random = RandomState::new().hash_one(&req.idempotency_key.0 as &str);
            let thread_id = ThreadId(new_id("th", now, random));
            let first_post = ThreadPost {
                id: ThreadPostId(new_id("tp", now, random)),
                thread: thread_id.clone(),
                pos: 0,
                body: redacted(&req.body),
                author: req.author.clone(),
                media: None,
                draft: None,
                posted_at: now,
            };
            let new_thread = NewThread {
                thread: thread_id,
                project: project.clone(),
                title,
                created_at: now,
                first_post,
                anchor,
            };
            let event = DeckEvent::ThreadCreated(new_thread.clone());
            Ok((new_thread, vec![event]))
        });
        result.map(|(v, _)| v)
    }

    pub(crate) fn begin_thread_media(
        &self,
        project: &ProjectId,
        format: Format,
    ) -> Result<Upload, ApiError> {
        self.require_project(project)?;
        self.reports.begin(format).map_err(media_error)
    }

    pub(crate) fn post_thread_with_media(
        &self,
        project: &ProjectId,
        query: &CreateThreadQuery,
        upload: Upload,
    ) -> Result<NewThread, ApiError> {
        let prepared: Prepared = self.reports.prepare(upload).map_err(media_error)?;
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(ThreadRoute::CreateThread, &project.0, query);
        let mut stored: Option<ThreadPostId> = None;
        let result = self.once(&query.idempotency_key, print, || {
            let now = self.clock.now();
            let random = RandomState::new().hash_one(prepared.digest);
            let thread_id = ThreadId(new_id("th", now, random));
            let post_id = ThreadPostId(new_id("tp", now, random));
            self.store_post_files(&post_id, &prepared)?;
            stored = Some(post_id.clone());
            let first_post = ThreadPost {
                id: post_id,
                thread: thread_id.clone(),
                pos: 0,
                body: redacted(query.body.as_deref().unwrap_or_default()),
                author: query.author.clone(),
                media: Some(media_of(&prepared)),
                draft: None,
                posted_at: now,
            };
            let new_thread = NewThread {
                thread: thread_id,
                project: project.clone(),
                title: redacted(&query.title),
                created_at: now,
                first_post,
                anchor: None,
            };
            let event = DeckEvent::ThreadCreated(new_thread.clone());
            Ok((new_thread, vec![event]))
        });
        if result.is_err() {
            self.discard_unrecorded(stored);
        }
        result.map(|(v, _)| v)
    }

    pub(crate) fn add_text_post(
        &self,
        thread: &ThreadId,
        req: &AddTextPostRequest,
    ) -> Result<ThreadPost, ApiError> {
        // pos は今の投稿の数から決めるので、数えてから記録するまでを、ほかの投稿と重ねない
        // （画像つきの投稿と同じ書き込みのロック）。
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(ThreadRoute::AddThreadPost, &thread.0, req);
        let result = self.once(&req.idempotency_key, print, || {
            let now = self.clock.now();
            let pos = self.get_thread(thread)?.posts.len() as u32;
            let random = RandomState::new().hash_one(&req.idempotency_key.0 as &str);
            let post = ThreadPost {
                id: ThreadPostId(new_id("tp", now, random)),
                thread: thread.clone(),
                pos,
                body: redacted(&req.body),
                author: req.author.clone(),
                media: None,
                draft: None,
                posted_at: now,
            };
            let event = DeckEvent::ThreadPostAdded(post.clone());
            Ok((post, vec![event]))
        });
        result.map(|(v, _)| v)
    }

    pub(crate) fn begin_thread_post_media(
        &self,
        thread: &ThreadId,
        format: Format,
    ) -> Result<Upload, ApiError> {
        let _ = self.get_thread(thread)?;
        self.reports.begin(format).map_err(media_error)
    }

    pub(crate) fn add_post_with_media(
        &self,
        thread: &ThreadId,
        query: &AddThreadPostQuery,
        upload: Upload,
    ) -> Result<ThreadPost, ApiError> {
        let prepared: Prepared = self.reports.prepare(upload).map_err(media_error)?;
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(ThreadRoute::AddThreadPost, &thread.0, query);
        let mut stored: Option<ThreadPostId> = None;
        let result = self.once(&query.idempotency_key, print, || {
            let pos = self.get_thread(thread)?.posts.len() as u32;
            let now = self.clock.now();
            let random = RandomState::new().hash_one(prepared.digest);
            let post_id = ThreadPostId(new_id("tp", now, random));
            self.store_post_files(&post_id, &prepared)?;
            stored = Some(post_id.clone());
            let post = ThreadPost {
                id: post_id,
                thread: thread.clone(),
                pos,
                body: redacted(query.body.as_deref().unwrap_or_default()),
                author: query.author.clone(),
                media: Some(media_of(&prepared)),
                draft: None,
                posted_at: now,
            };
            let event = DeckEvent::ThreadPostAdded(post.clone());
            Ok((post, vec![event]))
        });
        if result.is_err() {
            self.discard_unrecorded(stored);
        }
        result.map(|(v, _)| v)
    }

    /// 投稿のファイルを保存する。途中で失敗したら、書きかけを消す。
    fn store_post_files(&self, id: &ThreadPostId, prepared: &Prepared) -> Result<(), ApiError> {
        if let Err(error) = self.thread_posts.store(id, prepared) {
            self.thread_posts.discard(id);
            return Err(internal(format_args!(
                "スレッド投稿のファイルを保存できない: {error}"
            )));
        }
        Ok(())
    }

    /// 要求が失敗したときに、保存したまま記録されなかった投稿のファイルを消す。記録のあとの配信で
    /// 失敗した場合は、ファイルを残す。
    fn discard_unrecorded(&self, stored: Option<ThreadPostId>) {
        if let Some(id) = stored
            && self
                .get_thread_post(&id)
                .is_err_and(|e| e.kind == ApiErrorKind::NotFound)
        {
            self.thread_posts.discard(&id);
        }
    }

    fn get_thread_post(&self, id: &ThreadPostId) -> Result<ThreadPost, ApiError> {
        stored_post(&lock(&self.inner), id)
    }

    pub(crate) fn update_draft(
        &self,
        post_id: &ThreadPostId,
        req: &UpdateDraftRequest,
    ) -> Result<ThreadPost, ApiError> {
        if req.text.is_empty() {
            return Err(invalid("下書きの文が空"));
        }
        let _writes = lock(&self.runtime);
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let post = stored_post(&inner, post_id)?;
        let updated = ThreadPost {
            draft: Some(PostDraft {
                text: redacted(&req.text),
                state: DraftState::Draft,
                updated_at: now,
            }),
            ..post
        };
        let event = DeckEvent::ThreadPostDraftUpdated(updated.clone());
        self.record(&mut inner, now, event)?;
        Ok(updated)
    }

    pub(crate) fn confirm_draft(
        &self,
        post_id: &ThreadPostId,
        req: &ConfirmDraftRequest,
    ) -> Result<ThreadPost, ApiError> {
        let _writes = lock(&self.runtime);
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let post = stored_post(&inner, post_id)?;
        if post.draft.is_none() {
            return Err(api_error(ApiErrorKind::Conflict, "下書きがない"));
        }
        let current_text = post.draft.as_ref().map(|d| d.text.as_str()).unwrap_or("");
        // 下書きは伏せて保存するので、届いた文も伏せてから比べる。
        if current_text != req.text.as_str() && current_text != redacted(&req.text) {
            return Err(api_error(
                ApiErrorKind::Conflict,
                "下書きの文が今の内容と一致しない",
            ));
        }
        let updated = ThreadPost {
            draft: Some(PostDraft {
                text: redacted(&req.text),
                state: DraftState::Confirmed,
                updated_at: now,
            }),
            ..post
        };
        let event = DeckEvent::ThreadPostDraftUpdated(updated.clone());
        self.record(&mut inner, now, event)?;
        Ok(updated)
    }

    pub(crate) fn thread_post_media(
        &self,
        id: &ThreadPostId,
    ) -> Result<(PathBuf, &'static str), ApiError> {
        let post = self.get_thread_post(id)?;
        let media = post
            .media
            .ok_or_else(|| api_error(ApiErrorKind::NotFound, format!("{id} にメディアがない")))?;
        let format = Format::from_content_type(&media.content_type)
            .ok_or_else(|| internal("保存した投稿の形式が分からない"))?;
        Ok((
            self.thread_posts.media_path(&post.id, format),
            format.content_type(),
        ))
    }

    pub(crate) fn thread_post_thumbnail(
        &self,
        id: &ThreadPostId,
    ) -> Result<(PathBuf, &'static str), ApiError> {
        let post = self.get_thread_post(id)?;
        let _media = post
            .media
            .ok_or_else(|| api_error(ApiErrorKind::NotFound, format!("{id} にメディアがない")))?;
        Ok((self.thread_posts.thumbnail_path(&post.id), "image/jpeg"))
    }
}
