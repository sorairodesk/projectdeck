//! 取って、信号に入れる。取り直しの途中も、前回の値を残す。

use crate::view::small::{effect, spawn_local};
use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;

use leptos::prelude::*;

use crate::base::ClientError;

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
