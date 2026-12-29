//! Project Deck の Web の画面（Leptos、CSR）。
//!
//! 通信の層（`client`、`sync`）と画面の層（`view`）を分け、純粋な状態と値（`deck`、`cards`）は
//! ブラウザなしで試験できるようにする。書き込むのは deck-service だけで、ここは API を呼ぶだけ。

pub mod activity;
pub mod add_project;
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
pub mod bot_control;
pub mod cache;
pub mod cards;
pub mod chat;
pub mod checkpoint;
pub mod choices;
pub mod claude_accounts;
pub mod claude_usage;
pub mod cloud;
pub mod codex;
pub mod codex_import;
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
pub mod limit_resume;
pub mod markdown;
pub mod mcp_calls;
pub mod mcp_scopes;
pub mod mcp_servers;
pub mod measurement;
pub mod memo_value;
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
pub mod review_head;
pub mod review_scores;
pub mod route;
pub mod row_key;
pub mod run_tally;
pub mod schedules;
pub mod search;
pub mod search_log;
pub mod search_stats;
pub mod snooze;
pub mod sort;
pub mod steps;
pub mod subagents;
pub mod terminal;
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
        // 読めなかったら、間をおいて読めるまで続ける（右の欄には、読めないことを出す場所がない）。
        wasm_bindgen_futures::spawn_local(async {
            let mut failures = 0_u32;
            let started = loop {
                match embed_start().await {
                    Ok(started) => break started,
                    Err(view::lazy_part::PartMissing) => {
                        failures = failures.saturating_add(1);
                        client::sleep(reconnect::retry_delay(failures)).await;
                    }
                }
            };
            if let Err(error) = started {
                web_sys::console::error_1(&error);
            }
        });
    }
    let shared = sync::Shared::new();
    sync::start(shared);
    leptos::mount::mount_to_body(move || leptos::view! { <view::Root shared=shared /> });
}

#[cfg(target_arch = "wasm32")]
view::lazy_part::split_fn! {
    fn embed_start() -> Result<(), wasm_bindgen::JsValue> {
        deck_pick::embed::start()
    }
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

    /// 空白と改行を1つの空白にそろえ、`.track()` の前の改行は詰める。折り返しで見落とさないため。
    fn one_line(text: &str) -> String {
        let words: Vec<&str> = text.split_whitespace().collect();
        words.join(" ").replace(" .track()", ".track()")
    }

    /// `Memo` を返す関数の名前。
    fn memo_functions(text: &str) -> Vec<&str> {
        text.match_indices(") -> Memo<")
            .filter_map(|(at, _)| {
                let name = &text[text[..at].rfind("fn ")? + 3..at];
                name.split(['(', '<']).next()
            })
            .collect()
    }

    /// `memo` で作ったか、`Memo` の型で受けたか、`Memo` を返す関数（`functions`）から受けた名前。
    fn memo_names<'a>(text: &'a str, functions: &[String]) -> Vec<&'a str> {
        let mut marks = vec![
            " = memo(".to_owned(),
            " = Memo::new(".to_owned(),
            ": Memo<".to_owned(),
        ];
        marks.extend(functions.iter().map(|name| format!(" = {name}(")));
        marks
            .iter()
            .flat_map(|mark| text.match_indices(mark.as_str()))
            .map(|(at, _)| name_before(&text[..at]))
            .collect()
    }

    /// `memo` を `.track()` だけで追っている所の名前。`text` は [`one_line`] でそろえたもの。
    fn tracked_memos<'a>(text: &'a str, functions: &[String]) -> Vec<&'a str> {
        let memos = memo_names(text, functions);
        text.match_indices(".track()")
            .map(|(at, _)| name_before(&text[..at]))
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
        let texts: Vec<(PathBuf, String)> = files
            .into_iter()
            .map(|path| {
                let text = one_line(&std::fs::read_to_string(&path).unwrap());
                (path, text)
            })
            .collect();
        let functions: Vec<String> = texts
            .iter()
            .flat_map(|(_, text)| memo_functions(text))
            .map(str::to_owned)
            .collect();
        assert!(!functions.is_empty(), "`Memo` を返す関数を読めていない");
        let mut found = Vec::new();
        for (path, text) in &texts {
            for name in tracked_memos(text, &functions) {
                found.push(format!("{}：{name}", path.display()));
            }
        }
        assert!(
            found.is_empty(),
            "`memo` は `.track()` でなく `follow` で追う（同じファイルの memo と同じ名前の信号なら、名前を替える）：{found:#?}"
        );
    }

    #[test]
    fn a_tracked_memo_is_found_and_a_signal_is_not() {
        let found = |text: &str| -> Vec<String> {
            let text = one_line(text);
            let functions: Vec<String> = memo_functions(&text)
                .iter()
                .map(|f| (*f).to_owned())
                .collect();
            tracked_memos(&text, &functions)
                .iter()
                .map(|name| (*name).to_owned())
                .collect()
        };
        assert_eq!(
            found(
                "let turn = memo(move |_| 1);\nload(move || {\n    turn.track();\n    again.track();\n});"
            ),
            ["turn"]
        );
        // 折り返した形。
        assert_eq!(
            found("let turn =\n    memo(move |_| 1);\nturn\n    .track();"),
            ["turn"]
        );
        // 引数で受けた形と、関数から受けた形。
        assert_eq!(
            found("fn body(night: Memo<Option<u32>>) { night.track(); }"),
            ["night"]
        );
        assert_eq!(
            found(
                "fn waiting(shared: Shared) -> Memo<bool> { memo(f) }\nlet jump = waiting(shared);\njump.track();"
            ),
            ["jump"]
        );
        assert!(
            found("let turn = memo(move |_| 1);\nlet again = RwSignal::new(0);\nfollow(turn);\nagain.track();")
                .is_empty()
        );
    }
}
