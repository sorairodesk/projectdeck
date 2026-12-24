//! Project Deck の Web の画面（Leptos、CSR）。
//!
//! 通信の層（`client`、`sync`）と画面の層（`view`）を分け、純粋な状態と値（`deck`、`cards`）は
//! ブラウザなしで試験できるようにする。書き込むのは deck-service だけで、ここは API を呼ぶだけ。

pub mod activity;
pub mod agent_list;
pub mod annotate;
pub mod answer;
pub mod attach;
pub mod attention_context;
pub mod attention_keys;
pub mod attention_merge;
pub mod attention_seen;
pub mod base;
pub mod bot_cards;
pub mod cache;
pub mod cards;
pub mod chat;
pub mod checkpoint;
pub mod choices;
pub mod claude_accounts;
pub mod claude_usage;
pub mod cloud;
pub mod composer;
pub mod cost_ledger;
pub mod day_break;
pub mod deck;
pub mod dot;
pub mod draft_store;
pub mod explained;
pub mod external_prs;
pub mod gestures;
pub mod highlight;
pub mod host_load;
pub mod hosts;
pub mod idea_consult;
pub mod idea_draft;
pub mod idea_judgments;
pub mod ideas;
pub mod insert_menu;
pub mod kind;
pub mod markdown;
pub mod mcp_calls;
pub mod mcp_scopes;
pub mod mcp_servers;
pub mod measurement;
pub mod mode;
pub mod models;
pub mod mods;
pub mod notice;
pub mod notifications;
pub mod outbox;
pub mod overnight;
pub mod palette;
pub mod perf;
pub mod perf_budget;
pub mod pin;
pub mod preview;
pub mod preview_inspect;
pub mod pulse;
pub mod quick_reply;
pub mod quote_reply;
pub mod reconnect;
pub mod releases;
pub mod reports;
pub mod review;
pub mod review_scores;
pub mod route;
pub mod row_key;
pub mod run_tally;
pub mod search;
pub mod search_log;
pub mod search_stats;
pub mod snooze;
pub mod sort;
pub mod steps;
pub mod subagents;
pub mod theme;
pub mod threads;
pub mod timeline;
pub mod trace;
pub mod ui_pick;
pub mod unread;
pub mod vault;
pub mod weekly_review;

#[cfg(target_arch = "wasm32")]
mod browser;
#[cfg(target_arch = "wasm32")]
mod client;
#[cfg(target_arch = "wasm32")]
mod share;
#[cfg(target_arch = "wasm32")]
mod sync;
#[cfg(target_arch = "wasm32")]
mod view;

/// ブラウザの入口。`wasm-bindgen` が、読み込みの最後に呼ぶ。
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    // 会話の右の欄に開かれた画面なら、親の画面へ選んだ要素を送る側として動く。
    let embedded = web_sys::window()
        .and_then(|w| w.location().search().ok())
        .is_some_and(|search| deck_pick::quote::is_embedded(&search));
    if embedded {
        // 選んだ要素を送る側の部品は、右の欄に開いたときにしか要らないので、WASM を分けるビルドでは
        // 別の WASM から読む（#520）。
        wasm_bindgen_futures::spawn_local(async {
            if let Err(error) = embed_start().await {
                web_sys::console::error_1(&error);
            }
        });
    }
    let shared = sync::Shared::new();
    sync::start(shared);
    leptos::mount::mount_to_body(move || leptos::view! { <view::Root shared=shared /> });
}

#[cfg(target_arch = "wasm32")]
#[cfg_attr(feature = "split", leptos::prelude::lazy)]
async fn embed_start() -> Result<(), wasm_bindgen::JsValue> {
    deck_pick::embed::start()
}
