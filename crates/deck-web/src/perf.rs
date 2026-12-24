//! 画面の表示時間を測って送る（#243 の最初の段）。ブラウザなしで試せる部分。
//!
//! 測るのは、主な操作をしてから、その中身が描かれるまでの時間。
//!
//! - 起動（[`PerfOp::Startup`]）：ページを読み込み始めてから（`performance.timeOrigin`）、最初の画面の
//!   中身が描かれるまで。WASM の読み込みを含む。
//! - 画面を開く（[`op_of`]）：行き先が変わってから、その画面の「読み込み中…」が消えて描かれるまで。
//!   画面ごとの WASM（#520）の読み込みもここに入る。
//! - 探す（[`PerfOp::SearchResults`]）：語を打ってから、結果が描かれるまで。
//!
//! 「描かれるまで」は、中身がそろったあとの次の描画のあと（`requestAnimationFrame` の中で
//! `setTimeout(0)`）で区切る。測った分はためておき、[`FLUSH_AT`] 件たまったとき、[`FLUSH_AFTER_MS`]
//! たったとき、画面が隠れるときに `keepalive` の要求でまとめて送る（ページを閉じる間際でも届くように）。
//! 送るのに失敗した分は捨てる（測るために画面を重くしない）。

use deck_api::{PERF_BATCH_MAX, PERF_MS_MAX, PerfOp, PerfSample};

use crate::route::Page;

/// この件数がたまったら送る。
pub const FLUSH_AT: usize = 20;
/// 最初の1件から、この時間（ミリ秒）がたったら送る。
pub const FLUSH_AFTER_MS: i32 = 60_000;
/// 中身がそろうのを待つ長さの上限（ミリ秒）。超えたら測り損ないとして捨てる。
pub const WAIT_LIMIT_MS: f64 = 30_000.0;

/// 中身がそろうのを待つ1歩の決め。`loading` は出ている「読み込み中…」の数、`waited_ms` は待ち始めてからの長さ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ready {
    /// 待ちすぎた。測り損ないとして捨てる。
    GiveUp,
    /// 読み込み中が残っている。次の描画でもう一度見る。
    Wait,
    /// そろった。次の描画のあとで区切る。
    Settle,
}

/// 読み込み中の数が0より大きいあいだは記録せず、待つ。
pub fn ready(loading: u32, waited_ms: f64) -> Ready {
    if waited_ms > WAIT_LIMIT_MS {
        Ready::GiveUp
    } else if loading > 0 {
        Ready::Wait
    } else {
        Ready::Settle
    }
}

/// 開いた画面の操作。表示の速さの画面（[`Page::Perf`]）は、測る側を見る画面なので測らない（`None`）。
/// 検索の質の画面（[`Page::SearchStats`]）と
/// 企画を足す画面（[`Page::NewProject`]）も測らない（測る操作を足すと api が変わる）。
pub fn op_of(page: &Page) -> Option<PerfOp> {
    let op = match page {
        Page::Home => PerfOp::Home,
        Page::Works(_) => PerfOp::Works,
        Page::Reading => PerfOp::Reading,
        Page::Work(_) => PerfOp::Work,
        Page::Attention => PerfOp::Attention,
        Page::AttentionItem(_) => PerfOp::AttentionItem,
        Page::Models => PerfOp::Models,
        Page::Threads(_) => PerfOp::Threads,
        Page::Thread(_) => PerfOp::Thread,
        Page::Agents => PerfOp::Agents,
        Page::Session(_) => PerfOp::Session,
        Page::Ideas(_) | Page::NewIdea => PerfOp::Ideas,
        Page::Timeline => PerfOp::Timeline,
        Page::ProjectSettings(_) => PerfOp::ProjectSettings,
        Page::Dot(_) => PerfOp::Dot,
        Page::Activity(_) => PerfOp::Activity,
        Page::History(_) => PerfOp::History,
        Page::Load => PerfOp::Load,
        Page::Notifications => PerfOp::Notifications,
        Page::Docs(_, _) => PerfOp::Docs,
        Page::Search => PerfOp::Search,
        Page::QuickReplies => PerfOp::QuickReplies,
        Page::Perf | Page::SearchStats | Page::NewProject => return None,
    };
    Some(op)
}

/// 測った長さ（ミリ秒、小数）を、送る1件にする。負や長すぎるものは捨てる。
pub fn sample(op: PerfOp, ms: f64, narrow: bool) -> Option<PerfSample> {
    if !ms.is_finite() || ms < 0.0 || ms > f64::from(PERF_MS_MAX) {
        return None;
    }
    Some(PerfSample {
        op,
        ms: ms.round() as u32,
        narrow,
    })
}

/// 送る前にためておく分。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PerfQueue {
    samples: Vec<PerfSample>,
}

impl PerfQueue {
    /// 足す。[`FLUSH_AT`] 件たまったら `true`（送りどき）。送れずにたまりすぎた分は古い方から捨てる。
    pub fn push(&mut self, sample: PerfSample) -> bool {
        self.samples.push(sample);
        if self.samples.len() > PERF_BATCH_MAX {
            let extra = self.samples.len() - PERF_BATCH_MAX;
            self.samples.drain(..extra);
        }
        self.samples.len() >= FLUSH_AT
    }

    /// ためた分を取り出す（空にする）。
    pub fn take(&mut self) -> Vec<PerfSample> {
        std::mem::take(&mut self.samples)
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{ProjectId, ThreadId};

    use super::*;

    #[test]
    fn pages_map_to_their_ops() {
        assert_eq!(op_of(&Page::Home), Some(PerfOp::Home));
        assert_eq!(
            op_of(&Page::Thread(ThreadId("t".into()))),
            Some(PerfOp::Thread)
        );
        assert_eq!(op_of(&Page::NewIdea), Some(PerfOp::Ideas));
        assert_eq!(op_of(&Page::Perf), None);
        assert_eq!(op_of(&Page::SearchStats), None);
        assert_eq!(
            op_of(&Page::Ideas(Some(ProjectId("p".into())))),
            Some(PerfOp::Ideas)
        );
        assert_eq!(
            op_of(&Page::Docs(ProjectId("p".into()), None)),
            Some(PerfOp::Docs)
        );
    }

    #[test]
    fn nothing_is_recorded_while_loading_is_shown() {
        assert_eq!(ready(1, 0.0), Ready::Wait);
        assert_eq!(ready(3, 29_000.0), Ready::Wait);
        assert_eq!(ready(0, 100.0), Ready::Settle);
        assert_eq!(ready(0, WAIT_LIMIT_MS + 1.0), Ready::GiveUp);
        assert_eq!(ready(2, WAIT_LIMIT_MS + 1.0), Ready::GiveUp);
    }

    #[test]
    fn samples_are_rounded_and_bounded() {
        assert_eq!(
            sample(PerfOp::Home, 12.6, true),
            Some(PerfSample {
                op: PerfOp::Home,
                ms: 13,
                narrow: true
            })
        );
        assert_eq!(sample(PerfOp::Home, -1.0, false), None);
        assert_eq!(sample(PerfOp::Home, f64::NAN, false), None);
        assert_eq!(
            sample(PerfOp::Home, f64::from(PERF_MS_MAX) + 1.0, false),
            None
        );
    }

    #[test]
    fn queue_asks_to_flush_and_drops_the_oldest_when_full() {
        let mut queue = PerfQueue::default();
        let one = |ms| PerfSample {
            op: PerfOp::Home,
            ms,
            narrow: false,
        };
        for ms in 0..(FLUSH_AT as u32 - 1) {
            assert!(!queue.push(one(ms)));
        }
        assert!(queue.push(one(99)));
        for ms in 0..(PERF_BATCH_MAX as u32) {
            queue.push(one(1000 + ms));
        }
        let taken = queue.take();
        assert_eq!(taken.len(), PERF_BATCH_MAX);
        assert_eq!(taken[0].ms, 1000);
        assert!(queue.is_empty());
    }
}
