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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// `at` で終わる名前（英数字と `_`）。
    fn name_before(at: &str) -> &str {
        let start = at
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .map_or(0, |i| i + 1);
        &at[start..]
    }

    /// `memo` で作ったか、`Memo` の型で受けた名前。
    fn memo_names(text: &str) -> Vec<&str> {
        [" = memo(", " = Memo::new(", ": Memo<"]
            .iter()
            .flat_map(|mark| text.match_indices(mark))
            .map(|(at, _)| name_before(&text[..at]))
            .collect()
    }

    /// `memo` を `.track()` だけで追っている所の名前。
    fn tracked_memos(text: &str) -> Vec<&str> {
        let memos = memo_names(text);
        text.match_indices(".track()")
            .map(|(at, _)| name_before(text[..at].trim_end()))
            .filter(|name| memos.contains(name))
            .collect()
    }

    fn rust_files(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, found);
            } else if path.extension().is_some_and(|e| e == "rs") {
                found.push(path);
            }
        }
    }

    /// `Memo` は値を読まれるまで計算されず、元の信号とつながらない。`.track()` だけで追うと、ほかに読む所が
    /// ないときに変化が届かず、取り直しが起きない。画面のコードでは `view/small.rs` の `follow` で追う。
    /// 描く部分は native では動かないので、書き方をソースで見る。
    #[test]
    fn memos_are_followed_by_reading_them() {
        let mut files = Vec::new();
        rust_files(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/view"),
            &mut files,
        );
        assert!(files.len() > 50, "画面のソースを読めていない");
        let mut found = Vec::new();
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap();
            for name in tracked_memos(&text) {
                found.push(format!("{}：{name}", path.display()));
            }
        }
        assert!(
            found.is_empty(),
            "`memo` は `.track()` でなく `follow` で追う：{found:#?}"
        );
    }

    #[test]
    fn a_tracked_memo_is_found_and_a_signal_is_not() {
        let made = "let turn = memo(move |_| 1);\nload(move || {\n    turn.track();\n    again.track();\n});";
        assert_eq!(tracked_memos(made), ["turn"]);
        let given = "fn body(night: Memo<Option<u32>>) {\n    night\n        .track();\n}";
        assert_eq!(tracked_memos(given), ["night"]);
        let fine = "let turn = memo(move |_| 1);\nlet again = RwSignal::new(0);\nfollow(turn);\nagain.track();";
        assert!(tracked_memos(fine).is_empty());
    }
}
