//! 取って、信号に入れる。取り直しの途中も、前回の値を残す。

use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;

use leptos::prelude::*;

use crate::base::ClientError;
use crate::client;
use crate::outbox::Pace;
use crate::sync::Shared;
use crate::view::small::{effect, follow, memo, spawn_local};

/// 出来事のたびに取り直す所で、取り直しをまとめる間（ミリ秒）。後ろは「通信量を抑える」のとき。
const PACE_MS: (i32, i32) = (3_000, 10_000);

/// `inputs` が追う値（信号は `track`、`memo` は `follow`）が変わったことを知らせる。最初の変化はすぐ知らせ、
/// 続く変化は `PACE_MS` ごとに1回にまとめる。出来事は、つなぎ直したときなどに何百件も続けて届くことがある。
pub fn paced(shared: Shared, inputs: impl Fn() + 'static) -> RwSignal<u32> {
    fn boxed(shared: Shared, inputs: Box<dyn Fn()>) -> RwSignal<u32> {
        let tick = RwSignal::new(0_u32);
        let pace = StoredValue::new(Pace::default());
        effect(move |ran: Option<()>| {
            inputs();
            if ran.is_none() || pace.try_update_value(Pace::change) != Some(true) {
                return;
            }
            tick.update(|n| *n = n.wrapping_add(1));
            spawn_local(async move {
                loop {
                    let saver = shared.mode.get_untracked().mode.is_saver();
                    client::sleep(if saver { PACE_MS.1 } else { PACE_MS.0 }).await;
                    // 待っている間に画面を離れたら終わる。
                    if pace.try_update_value(Pace::elapsed) != Some(true) {
                        return;
                    }
                    tick.try_update(|n| *n = n.wrapping_add(1));
                }
            });
        });
        tick
    }
    boxed(shared, Box::new(inputs))
}

/// 取った値と、直近の失敗。失敗しても値は消さない。
pub struct Loaded<T: Send + Sync + 'static> {
    pub data: RwSignal<Option<T>>,
    pub error: RwSignal<Option<String>>,
}

impl<T: Send + Sync + 'static> Clone for Loaded<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Send + Sync + 'static> Copy for Loaded<T> {}

/// `fetch` を呼んで値を取る。`fetch` が同期の部分で読んだ信号（出来事の合図など）が変わるたびに取り直す。
/// 取り直しが重なったときは、最後に始めたものの結果だけを使う。
pub fn load<T, Fut>(fetch: impl Fn() -> Fut + 'static) -> Loaded<T>
where
    T: Send + Sync + 'static,
    Fut: Future<Output = Result<T, ClientError>> + 'static,
{
    let loaded = Loaded {
        data: RwSignal::new(None),
        error: RwSignal::new(None),
    };
    let latest = Rc::new(Cell::new(0_u64));
    effect(move |_| {
        let future = fetch();
        let id = latest.get() + 1;
        latest.set(id);
        let latest = Rc::clone(&latest);
        spawn_local(async move {
            let result = future.await;
            if latest.get() != id {
                return;
            }
            match result {
                Ok(value) => {
                    loaded.data.set(Some(value));
                    loaded.error.set(None);
                }
                Err(error) => loaded.error.set(Some(error.to_string())),
            }
        });
    });
    loaded
}

/// [`load`] と同じ。失敗したまま（か、まだ終わっていない）取得は、つながり直したときに取り直す（#925）。
/// 取れているものは取り直さない。
pub fn load_again<T, Fut>(shared: Shared, fetch: impl Fn() -> Fut + 'static) -> Loaded<T>
where
    T: Send + Sync + 'static,
    Fut: Future<Output = Result<T, ClientError>> + 'static,
{
    // 最後に始めた取得の番号と、それが取れたか。
    let last = StoredValue::new((0_u64, false));
    let again = memo(move |before: Option<&u32>| {
        let now = shared.recovered.get();
        match before {
            Some(before) if last.with_value(|(_, landed)| *landed) => *before,
            _ => now,
        }
    });
    load(move || {
        follow(again);
        let id = last.with_value(|(id, _)| id + 1);
        last.set_value((id, false));
        let future = fetch();
        async move {
            let result = future.await;
            let landed = result.is_ok();
            last.try_update_value(|last| {
                if last.0 == id {
                    last.1 = landed;
                }
            });
            result
        }
    })
}
