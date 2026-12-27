//! 時間をおいて取り直す値（サービスの PC の負荷など）。

use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use deck_api::Timestamp;
use leptos::prelude::*;

use crate::base::ClientError;
use crate::client;
use crate::view::load::{Loaded, load};
use crate::view::small::{Memo, spawn_local};
use crate::view::time::now;

/// 時刻を進め、取り直すかを見る間隔。
const TICK_SECS: u32 = 5;

/// 時間をおいて取り直す値。
pub(super) struct Polled<T: Send + Sync + 'static> {
    pub loaded: Loaded<T>,
    /// 増やすと取り直す。
    pub again: RwSignal<u32>,
    /// 画面の今の時刻。値が古くなったことを出すのに使う。
    pub clock: RwSignal<Timestamp>,
}

impl<T: Send + Sync + 'static> Clone for Polled<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Send + Sync + 'static> Copy for Polled<T> {}

/// `every` 秒ごとに取り直す。前の取得が終わるまでは次を始めない。
/// 通信量を抑えるモードでは、開いたときと `again` を増やしたときだけ取る。
pub(super) fn poll<T, Fut>(
    every: u32,
    saver: Memo<bool>,
    fetch: impl Fn() -> Fut + 'static,
) -> Polled<T>
where
    T: Send + Sync + 'static,
    Fut: Future<Output = Result<T, ClientError>> + 'static,
{
    let again = RwSignal::new(0_u32);
    let clock = RwSignal::new(now());
    let busy = Rc::new(Cell::new(false));
    let loaded = load({
        let busy = Rc::clone(&busy);
        move || {
            again.track();
            let future = fetch();
            let busy = Rc::clone(&busy);
            busy.set(true);
            async move {
                let result = future.await;
                busy.set(false);
                result
            }
        }
    });
    let alive = Arc::new(AtomicBool::new(true));
    on_cleanup({
        let alive = Arc::clone(&alive);
        move || alive.store(false, Ordering::Relaxed)
    });
    spawn_local(async move {
        let mut waited = 0;
        loop {
            client::sleep(TICK_SECS as i32 * 1000).await;
            if !alive.load(Ordering::Relaxed) {
                break;
            }
            clock.set(now());
            if busy.get() {
                waited = 0;
                continue;
            }
            waited += TICK_SECS;
            if waited >= every && !saver.get_untracked() {
                waited = 0;
                again.update(|n| *n += 1);
            }
        }
    });
    Polled {
        loaded,
        again,
        clock,
    }
}
