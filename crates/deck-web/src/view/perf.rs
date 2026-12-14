//! 画面の表示時間を測って送る（`crate::perf` の、ブラウザで動く部分、#243）。
//!
//! 「中身がそろった」は、画面に出ている「読み込み中…」（[`crate::view::parts::Loading`]）の数が 0 に
//! なったことで見る。それを毎フレーム確かめ、0 になったら次の描画のあとで区切る。測っている途中で
//! 画面を移ったら、前の分は捨てる。画面が隠れたら、途中の分は捨てる（裏では描画が止まり、長さが
//! 実際の待ちを表さない）。

use std::cell::{Cell, RefCell};

use deck_api::PerfOp;
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;

use crate::browser;
use crate::client;
use crate::perf::{self, PerfQueue, Ready};

/// 狭い画面（スマホの並び、`style/240-responsive.css` の 759px 以下）の境目。
const NARROW_MAX_PX: f64 = 759.0;

thread_local! {
    /// 画面に出ている「読み込み中…」の数。
    static LOADING: Cell<u32> = const { Cell::new(0) };
    /// 測っている画面の印。画面を移るたびに進め、古い測りを止める。
    static PAGE_RUN: Cell<u64> = const { Cell::new(0) };
    /// 測っている探す語の印。
    static SEARCH_RUN: Cell<u64> = const { Cell::new(0) };
    /// 画面が隠れた回数。測りの途中で変わったら捨てる。
    static HIDDEN: Cell<u64> = const { Cell::new(0) };
    /// 起動を測り始めたか。
    static STARTED: Cell<bool> = const { Cell::new(false) };
    static QUEUE: RefCell<PerfQueue> = RefCell::default();
    /// 時間で送る予約をしたか。
    static FLUSH_PLANNED: Cell<bool> = const { Cell::new(false) };
}

/// ページを読み込み始めてからのミリ秒（`performance.now()`）。
fn now() -> f64 {
    web_sys::window()
        .and_then(|window| window.performance())
        .map_or(0.0, |performance| performance.now())
}

fn narrow() -> bool {
    web_sys::window()
        .and_then(|window| window.inner_width().ok())
        .and_then(|width| width.as_f64())
        .is_some_and(|width| width <= NARROW_MAX_PX)
}

fn next_frame(then: impl FnOnce() + 'static) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let callback = Closure::once_into_js(then);
    let _ = window.request_animation_frame(callback.unchecked_ref());
}

/// 次の描画のあとで呼ぶ（`requestAnimationFrame` の中で `setTimeout(0)`）。
fn after_next_paint(then: impl FnOnce() + 'static) {
    next_frame(move || {
        let Some(window) = web_sys::window() else {
            return;
        };
        let callback = Closure::once_into_js(then);
        let _ = window
            .set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), 0);
    });
}

/// 起動を測り始め、画面が隠れるときに送るようにする。[`crate::view::root::Root`] で1回だけ呼ぶ。
/// 最初の画面は、ページを読み込み始めたとき（0）から測って [`PerfOp::Startup`] にする。
pub fn install() {
    if STARTED.with(|started| started.replace(true)) {
        return;
    }
    browser::watch_hide(|| {
        HIDDEN.with(|hidden| hidden.set(hidden.get() + 1));
        flush();
    });
    let run = PAGE_RUN.with(|run| {
        run.set(run.get() + 1);
        run.get()
    });
    // 子の画面は、このあとで組み立てられる。最初の描画のあとから「読み込み中…」の数を見る。
    next_frame(move || wait_until_ready(run, PerfOp::Startup, 0.0));
}

/// 画面を移った。移る前（行き先の信号を変える前）に呼ぶ。`None`（測らない画面）でも、前の画面の
/// 測りは止める。
pub fn page_opened(op: Option<PerfOp>) {
    let start = now();
    let run = PAGE_RUN.with(|run| {
        run.set(run.get() + 1);
        run.get()
    });
    let Some(op) = op else {
        return;
    };
    // 行き先を変えたあとの描画を待ってから、読み込み中の数を見始める。
    next_frame(move || wait_until_ready(run, op, start));
}

/// 探す語を打った。結果は端末の中で探すので、次の描画のあとで区切る。
pub fn search_typed() {
    let start = now();
    let hidden = HIDDEN.with(Cell::get);
    let run = SEARCH_RUN.with(|run| {
        run.set(run.get() + 1);
        run.get()
    });
    after_next_paint(move || {
        if SEARCH_RUN.with(Cell::get) == run && HIDDEN.with(Cell::get) == hidden {
            record(PerfOp::SearchResults, now() - start);
        }
    });
}

/// 「読み込み中…」を出した。消えたとき（部品が片付くとき）に数を戻す。
pub fn loading_shown() {
    LOADING.with(|count| count.set(count.get() + 1));
    on_cleanup(|| LOADING.with(|count| count.set(count.get().saturating_sub(1))));
}

fn wait_until_ready(run: u64, op: PerfOp, start: f64) {
    let hidden = HIDDEN.with(Cell::get);
    let began = now();
    fn step(run: u64, op: PerfOp, start: f64, began: f64, hidden: u64) {
        if PAGE_RUN.with(Cell::get) != run || HIDDEN.with(Cell::get) != hidden {
            return;
        }
        match perf::ready(LOADING.with(Cell::get), now() - began) {
            Ready::GiveUp => {}
            Ready::Wait => next_frame(move || step(run, op, start, began, hidden)),
            Ready::Settle => after_next_paint(move || {
                if PAGE_RUN.with(Cell::get) != run || HIDDEN.with(Cell::get) != hidden {
                    return;
                }
                // 区切る直前にも確かめる。待つあいだに読み込み中が出ていたら、待ちに戻す。
                if LOADING.with(Cell::get) > 0 {
                    step(run, op, start, began, hidden);
                    return;
                }
                record(op, now() - start);
            }),
        }
    }
    step(run, op, start, began, hidden);
}

fn record(op: PerfOp, ms: f64) {
    let Some(sample) = perf::sample(op, ms, narrow()) else {
        return;
    };
    let full = QUEUE.with(|queue| queue.borrow_mut().push(sample));
    if full {
        flush();
    } else if !FLUSH_PLANNED.with(|planned| planned.replace(true))
        && let Some(window) = web_sys::window()
    {
        let callback = Closure::once_into_js(flush);
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            callback.unchecked_ref(),
            perf::FLUSH_AFTER_MS,
        );
    }
}

/// ためた分を送る。失敗しても戻さない。
fn flush() {
    FLUSH_PLANNED.with(|planned| planned.set(false));
    let samples = QUEUE.with(|queue| queue.borrow_mut().take());
    if samples.is_empty() {
        return;
    }
    leptos::task::spawn_local(async move {
        let _ = client::send_perf(&deck_api::PerfBatch { samples }).await;
    });
}
