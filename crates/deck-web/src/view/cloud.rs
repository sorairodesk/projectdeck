//! 上のメニューの「クラウド接続」。クラウドのエージェント（claude.ai/code）が Deck の MCP
//! （`/mcp-cloud`）を使うためのトークンと、「クラウドで動かす」の印を付けた Track を扱う。
//!
//! サービスの設定に `cloud_mcp` がなければ、見出しとつなぐ方法だけを出す。トークンの値は作り直した直後に一度だけ出す。
//! `cloud_mcp.board` があれば、Muse の掲示板のトークンも扱う。

use deck_api::{StateSnapshot, TrackId};
use leptos::prelude::*;

use crate::client;
use crate::cloud::{CloudReads, board_line, markable, token_line};
use crate::view::load::load;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{For, Show, change_fn, click_fn, spawn_local};
use crate::view::time::{now, utc_offset_secs};

#[component]
pub fn CloudMenu(snapshot: RwSignal<Option<StateSnapshot>>) -> impl IntoView {
    let cloud = load(client::fetch_cloud);
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    // 作り直したトークン。メニューを閉じるまで出す。
    let fresh = RwSignal::new(None::<String>);
    // 作り直した掲示板のトークン。
    let fresh_board = RwSignal::new(None::<String>);
    let picked = RwSignal::new(String::new());

    let reload = move || {
        spawn_local(async move {
            if let Ok(status) = client::fetch_cloud().await {
                cloud.data.set(Some(status));
            }
        });
    };
    let run =
        move |job: std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>>>>| {
            error.set(None);
            busy.set(true);
            spawn_local(async move {
                if let Err(message) = job.await {
                    error.set(Some(message));
                }
                busy.set(false);
                reload();
            });
        };
    let new_token = move |_| {
        run(Box::pin(async move {
            let made = client::new_cloud_token().await.map_err(|e| e.to_string())?;
            fresh.set(Some(made.token));
            Ok(())
        }));
    };
    let revoke = move |_| {
        fresh.set(None);
        run(Box::pin(async move {
            client::revoke_cloud_token()
                .await
                .map_err(|e| e.to_string())
        }));
    };
    let new_board_token = move |_| {
        run(Box::pin(async move {
            let made = client::new_board_token().await.map_err(|e| e.to_string())?;
            fresh_board.set(Some(made.token));
            Ok(())
        }));
    };
    let revoke_board = move |_| {
        fresh_board.set(None);
        run(Box::pin(async move {
            client::revoke_board_token()
                .await
                .map_err(|e| e.to_string())
        }));
    };
    let board_set = move || {
        cloud
            .data
            .with(|s| s.as_ref().is_some_and(|s| s.board_token_set()))
    };
    let set_reads = move |track: TrackId, reads: CloudReads| {
        run(Box::pin(async move {
            client::set_cloud_track(&track, Some(reads))
                .await
                .map_err(|e| e.to_string())
        }));
    };
    let clear = move |track: TrackId| {
        run(Box::pin(async move {
            client::clear_cloud_track(&track)
                .await
                .map_err(|e| e.to_string())
        }));
    };
    let mark = move |_| {
        let id = picked.get_untracked();
        if id.is_empty() {
            return;
        }
        picked.set(String::new());
        run(Box::pin(async move {
            client::set_cloud_track(&TrackId(id), None)
                .await
                .map_err(|e| e.to_string())
        }));
    };
    let choices = move || {
        let cards = snapshot.with(|s| s.as_ref().map(|s| s.tracks.clone()).unwrap_or_default());
        cloud.data.with(|status| {
            status
                .as_ref()
                .map(|s| markable(&cards, s))
                .unwrap_or_default()
        })
    };

    // 切ってあるときも見出しを出し、つなぐ方法を書く。機能がないように見えないようにする（#356）。
    let off = move || {
        cloud.data.with(|s| s.as_ref().is_some_and(|s| !s.enabled)).then(|| {
            view! {
                <section aria-label="クラウド接続" data-ui="cloud-off">
                    <h2>"クラウド接続"</h2>
                    <p class="hint">
                        "切ってあります。サービスの設定（config.json）に cloud_mcp を書くと、クラウドのエージェントが Deck を使えるようになります。"
                    </p>
                </section>
            }
        })
    };

    view! {
        <Show when=move || cloud.data.with(|s| s.as_ref().is_some_and(|s| s.enabled)) fallback=off>
            <section aria-label="クラウド接続">
                <h2>"クラウド接続"</h2>
                <p class="weak">{move || cloud.data.with(|s| s.as_ref().map(|s| token_line(s, now(), utc_offset_secs())))}</p>
                <p class="menu-line">
                    <button type="button" disabled=move || busy.get() on:click=click_fn(new_token)>
                        {move || if cloud.data.with(|s| s.as_ref().and_then(|s| s.token.as_ref()).is_some_and(|t| t.set)) {
                            "作り直す"
                        } else {
                            "トークンを作る"
                        }}
                    </button>
                    <Show when=move || cloud.data.with(|s| s.as_ref().and_then(|s| s.token.as_ref()).is_some_and(|t| t.set))>
                        <button type="button" disabled=move || busy.get() on:click=click_fn(revoke)>"取り消す"</button>
                    </Show>
                </p>
                <Show when=move || cloud.data.with(|s| s.as_ref().and_then(|s| s.token.as_ref()).is_some_and(|t| t.set))>
                    <p class="hint">"作り直すと、前のトークンはすぐ使えなくなる"</p>
                </Show>
                {move || fresh.get().map(|token| view! {
                    <label>
                        <span class="hint">"この値はもう表示しない。クラウド環境の Network secrets（Authorization: Bearer）に貼る"</span>
                        <input type="text" readonly prop:value=token aria-label="新しいトークン" />
                    </label>
                })}
                <For
                    each=move || cloud.data.get().map(|s| s.tracks).unwrap_or_default()
                    key=|entry| (entry.track.clone(), entry.reads, entry.open)
                    children=move |entry| {
                        let reads = entry.reads;
                        let id = entry.track.clone();
                        let title = entry.title.clone().unwrap_or_else(|| entry.track.0.clone());
                        let toggle = move |change: fn(&mut CloudReads, bool)| {
                            let id = id.clone();
                            move |ev| {
                                let mut next = reads;
                                change(&mut next, event_target_checked(&ev));
                                set_reads(id.clone(), next);
                            }
                        };
                        let remove_id = entry.track.clone();
                        view! {
                            <p class="menu-line">
                                <span>{title}</span>
                                {(!entry.open).then(|| view! { <span class="weak">"Done かしまったので読めない"</span> })}
                                <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| clear(remove_id.clone()))>"外す"</button>
                            </p>
                            <label class="check">
                                <input type="checkbox" prop:checked=reads.work
                                    on:change=change_fn(toggle(|r, on| r.work = on)) />
                                "Issue と PR"
                            </label>
                            <label class="check">
                                <input type="checkbox" prop:checked=reads.track_docs
                                    on:change=change_fn(toggle(|r, on| r.track_docs = on)) />
                                "Track の書類"
                            </label>
                            <label class="check">
                                <input type="checkbox" prop:checked=reads.project_docs
                                    on:change=change_fn(toggle(|r, on| r.project_docs = on)) />
                                "企画の書類すべて"
                            </label>
                        }
                    }
                />
                <p class="menu-line">
                    <select
                        aria-label="クラウドで動かす Track"
                        prop:value=move || picked.get()
                        on:change=change_fn(move |ev| picked.set(event_target_value(&ev)))
                    >
                        <option value="">"Track を選ぶ"</option>
                        <For
                            each=choices
                            key=|(id, _)| id.clone()
                            children=|(id, title)| view! { <option value=id.0>{title}</option> }
                        />
                    </select>
                    <button type="button" disabled=move || busy.get() || picked.get().is_empty() on:click=click_fn(mark)>"クラウドで動かす"</button>
                </p>
                <p class="hint">"印を付けた Track だけを、クラウドのエージェントが読み書きできる"</p>
                <Show when=move || cloud.data.with(|s| s.as_ref().is_some_and(|s| s.board_enabled()))>
                    <h3>"Muse の掲示板"</h3>
                    <p class="weak">{move || cloud.data.with(|s| s.as_ref().and_then(|s| s.board.as_ref()).map(|b| board_line(b, now(), utc_offset_secs())))}</p>
                    <p class="menu-line">
                        <button type="button" disabled=move || busy.get() on:click=click_fn(new_board_token)>
                            {move || if board_set() { "作り直す" } else { "掲示板のトークンを作る" }}
                        </button>
                        <Show when=board_set>
                            <button type="button" disabled=move || busy.get() on:click=click_fn(revoke_board)>"取り消す"</button>
                        </Show>
                    </p>
                    {move || fresh_board.get().map(|token| view! {
                        <label>
                            <span class="hint">"この値はもう表示しない。Muse のカスタムコネクタ（Authorization: Bearer）に1回だけ入れる"</span>
                            <input type="text" readonly prop:value=token aria-label="新しい掲示板のトークン" />
                        </label>
                    })}
                    <p class="hint">"掲示板のトークンで使えるのは掲示板の Issue の読み書きだけ。Track の道具は使えない"</p>
                </Show>
                {move || error.get().map(|message| view! {
                    <Notice kind=NoticeKind::Error>{format!("クラウド接続の操作に失敗しました：{message}")}</Notice>
                })}
            </section>
        </Show>
    }
}
