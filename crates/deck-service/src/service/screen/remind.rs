//! 画面を変えた作業が Preview に進んだとき、今の画面の写真がなければ、その作業のセッションに1回だけ頼む（#1225）。
//! 列を進める所（`tracks/progress.rs`）から呼ぶ。頼めなくても、列は止めない。
//!
//! 頼むのは、bot が起こした、まだ終わっていない作業のセッションだけ（利用者の会話には足さない）。画面のファイルを
//! 決めてある企画で、`preview` を承認してあり、起点から画面のファイルが変わっているときに限る。

use std::time::Instant;

use deck_api::{IdempotencyKey, PhotoState, SendRequest, SessionId, TrackId};

use super::super::{Service, is_ended};
use super::{STAMP_MAX, photos};
use crate::workspace::preview::{Readiness, readiness};

/// 頼む文。同じ鍵で送るので、いつも同じにする。
pub(in crate::service) const ASK_FOR_PHOTOS: &str = "［Deck からの知らせ］この作業は画面のファイルを変えて Preview に進みましたが、PC とスマホの\
                   幅の、今の画面の写真が Deck にそろっていません。直した画面を screen_open で開き、screen_photo の \
                   keep で残してください（PR や Issue には貼らない）。もう残したあとのとき、画面を開く道具がないとき、\
                   開けないとき、まだ直している途中のときは、撮らずにそのままターンを終えてかまいません\
                   （撮れなくても、終わりの報告は failed にしない）。この知らせのために、コードは直さないで\
                   ください。この知らせは1回だけです。";

impl Service {
    /// `track` が Preview に進んだ。写真が要るのになければ頼む。
    pub(in crate::service) fn ask_for_photos(&self, track: &TrackId) {
        let asked = self.photos_wanted(track).and_then(|wanted| {
            let Some(session) = wanted else {
                return Ok(());
            };
            let request = SendRequest {
                text: ASK_FOR_PHOTOS.into(),
                attachments: Vec::new(),
                interrupt: false,
                idempotency_key: IdempotencyKey(format!("screen-photos:{track}:{session}")),
            };
            self.send_pr_notice(&session, &request, &[])
                .map_err(|error| error.message)?
                .then_some(())
                .ok_or_else(|| "bot か作業を止めているか、作業フォルダを使えない".into())
        });
        if let Err(why) = asked {
            eprintln!("deck-service: Track {track} の画面の写真を頼めない: {why}");
        }
    }

    /// 写真を頼む相手。頼まなくてよければ `None`。
    pub(super) fn photos_wanted(&self, track: &TrackId) -> Result<Option<SessionId>, String> {
        let Some(setup) = self.screens.setup.get() else {
            return Ok(None);
        };
        // 「アプリを見る」と同じ worktree の作業（終わっていないもの、新しいものの順）。
        let Ok(place) = self.preview_source_place(track) else {
            return Ok(None);
        };
        let Some(session) = place.sessions.into_iter().next() else {
            return Ok(None);
        };
        let told = |error: deck_api::ApiError| error.message;
        let ended = is_ended(self.owned_session(&session).map_err(told)?.state);
        if ended || !self.started_by_bot(&session).map_err(told)? {
            return Ok(None);
        }
        let (_, patterns) = self.screen_track(&session)?;
        if patterns.is_empty() || !matches!(readiness(&place.dir), Readiness::Approved) {
            return Ok(None);
        }
        let until = Instant::now() + STAMP_MAX;
        let (_, places) = self.work_dir(&session, "写真を頼める").map_err(told)?;
        let bases = self.diff_bases(&session, places);
        if !photos::changed(&place.dir, &bases, &patterns, until)? {
            return Ok(None);
        }
        let stamp = photos::stamp(&place.dir, &patterns, until)?;
        let now = photos::Now {
            patterns: &patterns,
            place: Ok((stamp, vec![session.clone()])),
        };
        let kept = photos::newest(&setup.photos, track)
            .into_iter()
            .map(|one| photos::compare(one, &now))
            .filter(|photo| photo.state == PhotoState::Current);
        // 幅は2つで、幅ごとに1枚まで。
        Ok((kept.count() < 2).then_some(session))
    }
}
