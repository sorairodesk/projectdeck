//! 画面全体で1つの「今」。1分ごと（分の変わり目）に進め、相対時刻（`3分前` など）を出す所が読む。
//!
//! カードごとにタイマーを持たせないために、[`install`] で一度だけ作り、[`current`] で読む。

use deck_api::Timestamp;
use leptos::prelude::*;

use crate::browser;
use crate::client;
use crate::pulse;
use crate::view::small::spawn_local;
use crate::view::time::now;

/// 1分ごとに進む今の時刻。
#[derive(Clone, Copy)]
struct Minute(RwSignal<Timestamp>);

/// 次の分の変わり目までのミリ秒。少し遅らせて、変わり目の直前に起きないようにする。
fn until_next_minute(now_ms: f64) -> i32 {
    let into = now_ms.rem_euclid(60_000.0);
    (60_000.0 - into).ceil() as i32 + 50
}

/// 「今」を作り、進め始める。画面ごとの Owner の外（`Root`）で一度だけ呼ぶ。
pub fn install() {
    let minute = RwSignal::new(now());
    provide_context(Minute(minute));
    spawn_local(async move {
        loop {
            client::sleep(until_next_minute(browser::now_ms())).await;
            // 信号が片付いていたら（画面ごと捨てたとき）止める。
            if minute.try_set(now()).is_some() {
                break;
            }
        }
    });
}

/// 1分ごとに進む、この端末の今の時刻。1分ごとに取り直す所にも使う。
pub fn local() -> Signal<Timestamp> {
    match use_context::<Minute>() {
        Some(Minute(minute)) => minute.into(),
        None => Signal::stored(now()),
    }
}

/// 1分ごとに進む今の時刻を、サービスの時計に寄せたもの（`skew` は [`crate::sync::Shared::clock_skew`]）。
/// サービスが記録した時刻（最後の動きなど）と比べる所は、これを使う。[`install`] の前（ないはず）なら、
/// 読んだ時点の時刻で止まった値に寄せる。
pub fn current(skew: RwSignal<i64>) -> Signal<Timestamp> {
    let minute = local();
    Signal::derive(move || pulse::shift(minute.get(), skew.get()))
}

/// 今の時刻（秒まで）を、サービスの時計に寄せたもの。反応しないので、読む所で [`current`] を追う。
pub fn server_now(skew: RwSignal<i64>) -> Timestamp {
    pulse::shift(now(), skew.try_get_untracked().unwrap_or(0))
}
