//! Markdown の描画。解析は [`crate::markdown`] が行い、ここは部品にするだけ。
//! 入力欄のプレビューも会話の本文も、この `markdown_view` を通す。

use crate::view::small::{click_fn, spawn_local};
use leptos::prelude::*;
use wasm_bindgen_futures::JsFuture;

use crate::client;
use crate::highlight::{self, Tok};
use crate::markdown::{self, Align, Block, Inline, Item};

fn inlines_view(inlines: Vec<Inline>) -> AnyView {
    inlines
        .into_iter()
        .map(inline_view)
        .collect_view()
        .into_any()
}

fn inline_view(inline: Inline) -> AnyView {
    match inline {
        Inline::Text(text) => text.into_any(),
        Inline::Code(code) => view! { <code>{code}</code> }.into_any(),
        Inline::Break => view! { <br /> }.into_any(),
        Inline::Emphasis(children) => view! { <em>{inlines_view(children)}</em> }.into_any(),
        Inline::Strong(children) => view! { <strong>{inlines_view(children)}</strong> }.into_any(),
        Inline::Strike(children) => view! { <del>{inlines_view(children)}</del> }.into_any(),
        Inline::Link { href, children } => view! {
            <a href=href target="_blank" rel="noopener noreferrer">{inlines_view(children)}</a>
        }
        .into_any(),
    }
}

fn align_class(align: Option<&Align>) -> &'static str {
    match align {
        Some(Align::Center) => "md-center",
        Some(Align::Right) => "md-right",
        _ => "",
    }
}

fn heading_view(level: u8, inlines: Vec<Inline>) -> AnyView {
    let body = inlines_view(inlines);
    match level {
        1 => view! { <h1 class="md-heading">{body}</h1> }.into_any(),
        2 => view! { <h2 class="md-heading">{body}</h2> }.into_any(),
        3 => view! { <h3 class="md-heading">{body}</h3> }.into_any(),
        4 => view! { <h4 class="md-heading">{body}</h4> }.into_any(),
        5 => view! { <h5 class="md-heading">{body}</h5> }.into_any(),
        _ => view! { <h6 class="md-heading">{body}</h6> }.into_any(),
    }
}

fn item_view(item: Item) -> AnyView {
    let Item { task, blocks } = item;
    let body = blocks_view(blocks);
    match task {
        Some(done) => view! {
            <li class="md-task">
                <input type="checkbox" disabled prop:checked=done aria-label="タスク" />
                <div>{body}</div>
            </li>
        }
        .into_any(),
        None => view! { <li>{body}</li> }.into_any(),
    }
}

fn code_view(lang: Option<String>, body: String) -> AnyView {
    let class = lang
        .as_deref()
        .map(|lang| format!("language-{lang}"))
        .unwrap_or_default();
    let parts = highlight::highlight(lang.as_deref(), &body)
        .into_iter()
        .map(|(tok, text)| match (tok, tok.class()) {
            (Tok::Plain, _) | (_, None) => text.into_any(),
            (_, Some(class)) => view! { <span class=class>{text}</span> }.into_any(),
        })
        .collect_view();
    view! {
        <div class="md-code-box">
            <CopyButton text=body />
            <pre class="preview md-code"><code class=class>{parts}</code></pre>
        </div>
    }
    .into_any()
}

/// 文をクリップボードへ写す。http で開いた画面（localhost 以外）には `navigator.clipboard` がなく、
/// 呼ぶと例外になるので、あるときだけ使い、ないときは隠した入力欄を選んでコピーの命令で写す。
pub(crate) async fn copy_text(text: &str) -> bool {
    use wasm_bindgen::JsCast as _;
    let Some(window) = web_sys::window() else {
        return false;
    };
    let navigator = window.navigator();
    let has_clipboard = js_sys::Reflect::get(&navigator, &"clipboard".into())
        .is_ok_and(|c| !c.is_undefined() && !c.is_null());
    if has_clipboard {
        return JsFuture::from(navigator.clipboard().write_text(text))
            .await
            .is_ok();
    }
    let Some(document) = window.document() else {
        return false;
    };
    let (Some(body), Ok(field)) = (document.body(), document.create_element("textarea")) else {
        return false;
    };
    let Ok(field) = field.dyn_into::<web_sys::HtmlTextAreaElement>() else {
        return false;
    };
    field.set_value(text);
    let _ = field.set_attribute("style", "position:fixed;top:0;left:0;opacity:0");
    if body.append_child(&field).is_err() {
        return false;
    }
    field.select();
    let copied = document
        .dyn_ref::<web_sys::HtmlDocument>()
        .is_some_and(|d| d.exec_command("copy").unwrap_or(false));
    let _ = body.remove_child(&field);
    copied
}

/// コードの本文をそのままクリップボードへ写す。押したあとしばらく「コピーした」と出す。
/// 写せなかったときは「コピーできません」と出す。
#[component]
fn CopyButton(text: String) -> impl IntoView {
    // 押したあとの表示。`None` は押していない。
    let done = RwSignal::new(None::<bool>);
    // 続けて押したとき、前の押下の待ちが後の表示を早く消さないように、最後の押下だけが戻す。
    let last = StoredValue::new(0_u32);
    let copy = move |_| {
        let text = text.clone();
        let Some(mine) = last.try_update_value(|n| {
            *n = n.wrapping_add(1);
            *n
        }) else {
            return;
        };
        spawn_local(async move {
            let ok = copy_text(&text).await;
            done.try_set(Some(ok));
            client::sleep(1500).await;
            if last.try_get_value() == Some(mine) {
                done.try_set(None);
            }
        });
    };
    view! {
        <button type="button" class="md-copy" aria-label="コードをコピー" on:click=click_fn(copy)>
            {move || match done.get() {
                None => "コピー",
                Some(true) => "コピーした",
                Some(false) => "コピーできません",
            }}
        </button>
    }
}

fn block_view(block: Block) -> AnyView {
    match block {
        Block::Paragraph(inlines) => view! { <p class="md-text">{inlines_view(inlines)}</p> }.into_any(),
        Block::Heading(level, inlines) => heading_view(level, inlines),
        Block::Quote(blocks) => view! { <blockquote class="md-quote">{blocks_view(blocks)}</blockquote> }.into_any(),
        Block::List { start: None, items } => view! {
            <ul class="md-list">{items.into_iter().map(item_view).collect_view()}</ul>
        }
        .into_any(),
        Block::List { start: Some(start), items } => view! {
            <ol class="md-list" start=start.to_string()>{items.into_iter().map(item_view).collect_view()}</ol>
        }
        .into_any(),
        Block::Code { lang, body } => code_view(lang, body),
        Block::Table { align, head, rows } => {
            let head_align = align.clone();
            view! {
                <div class="md-table">
                    <table>
                        <thead>
                            <tr>
                                {head
                                    .into_iter()
                                    .enumerate()
                                    .map(|(at, cell)| view! {
                                        <th class=align_class(head_align.get(at))>{inlines_view(cell)}</th>
                                    })
                                    .collect_view()}
                            </tr>
                        </thead>
                        <tbody>
                            {rows
                                .into_iter()
                                .map(|row| {
                                    let align = align.clone();
                                    view! {
                                        <tr>
                                            {row
                                                .into_iter()
                                                .enumerate()
                                                .map(|(at, cell)| view! {
                                                    <td class=align_class(align.get(at))>{inlines_view(cell)}</td>
                                                })
                                                .collect_view()}
                                        </tr>
                                    }
                                })
                                .collect_view()}
                        </tbody>
                    </table>
                </div>
            }
            .into_any()
        }
        Block::Rule => view! { <hr class="md-rule" /> }.into_any(),
    }
}

fn blocks_view(blocks: Vec<Block>) -> AnyView {
    blocks.into_iter().map(block_view).collect_view().into_any()
}

/// Markdown の本文を描く。
pub fn markdown_view(source: &str) -> impl IntoView + use<> {
    let blocks = blocks_view(markdown::parse(source));
    view! { <div class="markdown">{blocks}</div> }
}
