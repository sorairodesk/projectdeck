//! 添える画像に注釈を付ける欄（#263）。決め事は [`crate::annotate`]。
//!
//! 入力欄の写真の見本の「注釈」から開く。元の画像の上に枠・矢印・メモを引き、番号ごとに文を書く。
//! 決めると、番号を描き込んだ画像（[`render`]）を作って呼び出し元へ返す。元の画像はそのまま残し、
//! もう一度開くと元の画像と前の注釈から描き直せる。

use leptos::prelude::*;
use wasm_bindgen::{JsCast as _, closure::Closure};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, CanvasRenderingContext2d, HtmlCanvasElement, HtmlImageElement, PointerEvent};

use crate::annotate::{
    MAX_MARKS, MAX_NOTE_CHARS, Mark, Point, Tool, arrow_wings, badge_radius, stroke_width, to_image,
};
use crate::view::small::{change_fn, click_fn, memo};

/// 注釈の色。どんな画面の上でも目立つ赤に、白い縁を付ける。
const MARK_COLOR: &str = "#e5484d";
const HALO_COLOR: &str = "#ffffff";

/// 注釈を付ける欄。`src` は元の画像（ブラウザの中の URL）、`width`・`height` はその画素の大きさ。
#[component]
pub fn AnnotateDialog(
    src: String,
    width: u32,
    height: u32,
    marks: Vec<Mark>,
    /// 決めた注釈（空なら注釈を外す）。
    done: Callback<Vec<Mark>>,
    cancel: Callback<()>,
    /// 番号を描き込んだ画像を上げている途中。
    #[prop(into)]
    busy: Signal<bool>,
    #[prop(into)] error: Signal<Option<String>>,
) -> impl IntoView {
    let marks = RwSignal::new(marks);
    let tool = RwSignal::new(Tool::Frame);
    let drawing = RwSignal::new(None::<Mark>);
    let surface = NodeRef::<leptos::svg::Svg>::new();
    let stroke = stroke_width(width, height);
    let radius = badge_radius(width, height);
    // 文を打つたびに行を作り直すと欄の焦点が外れるので、行は数が変わったときだけ作り直す。
    let count = memo(move |_| marks.with(Vec::len));
    let full = move || count.get_untracked() >= MAX_MARKS;

    let point_of = move |ev: &PointerEvent| -> Option<Point> {
        let svg = surface.get_untracked()?;
        let rect = svg.get_bounding_client_rect();
        to_image(
            f64::from(ev.client_x()) - rect.left(),
            f64::from(ev.client_y()) - rect.top(),
            rect.width(),
            rect.height(),
            width,
            height,
        )
    };
    let on_down = move |ev: PointerEvent| {
        if busy.get_untracked() || full() || (ev.button() != 0 && ev.pointer_type() == "mouse") {
            return;
        }
        let Some(at) = point_of(&ev) else {
            return;
        };
        ev.prevent_default();
        let chosen = tool.get_untracked();
        if chosen == Tool::Note {
            marks.update(|marks| marks.push(Mark::start(Tool::Note, at)));
            focus_last_note();
            return;
        }
        if let Some(svg) = surface.get_untracked() {
            let _ = svg.set_pointer_capture(ev.pointer_id());
        }
        drawing.set(Some(Mark::start(chosen, at)));
    };
    let on_move = move |ev: PointerEvent| {
        if drawing.with_untracked(Option::is_none) {
            return;
        }
        if let Some(at) = point_of(&ev) {
            drawing.update(|mark| {
                if let Some(mark) = mark {
                    mark.to = at;
                }
            });
        }
    };
    let finish = move |_: PointerEvent| {
        let Some(mark) = drawing.try_update(Option::take).flatten() else {
            return;
        };
        if mark.is_drawn() {
            marks.update(|marks| marks.push(mark));
            focus_last_note();
        }
    };

    let esc = window_event_listener(leptos::ev::keydown, move |event: web_sys::KeyboardEvent| {
        if event.key() == "Escape" && !event.is_composing() && !busy.get_untracked() {
            event.prevent_default();
            cancel.run(());
        }
    });
    on_cleanup(move || esc.remove());

    let view_box = format!("0 0 {width} {height}");
    view! {
        <div class="annotate" role="dialog" aria-modal="true" aria-label="画像に注釈を付けています">
            <div class="annotate-tools" role="group" aria-label="描くもの">
                {Tool::ALL
                    .into_iter()
                    .map(|t| view! {
                        <button
                            type="button"
                            class="tab"
                            class:on=move || tool.get() == t
                            aria-pressed=move || (tool.get() == t).to_string()
                            on:click=click_fn(move |_| tool.set(t))
                        >
                            {t.label()}
                        </button>
                    })
                    .collect_view()}
                <button
                    type="button"
                    disabled=move || marks.with(Vec::is_empty) || busy.get()
                    on:click=click_fn(move |_| marks.update(|marks| { marks.pop(); }))
                >
                    "1つ戻す"
                </button>
                <span class="weak annotate-hint">
                    {move || if count.get() >= MAX_MARKS {
                        format!("注釈は {MAX_MARKS} 個までです。")
                    } else {
                        match tool.get() {
                            Tool::Frame => "囲みたい所をなぞって枠を引きます。".to_owned(),
                            Tool::Arrow => "根元から先へなぞって矢印を引きます。".to_owned(),
                            Tool::Note => "メモを付けたい所を押します。".to_owned(),
                        }
                    }}
                </span>
            </div>
            <div class="annotate-stage">
                <img src=src alt="注釈を付ける画像" draggable="false" />
                <svg
                    node_ref=surface
                    class="annotate-surface"
                    viewBox=view_box
                    preserveAspectRatio="none"
                    on:pointerdown=on_down
                    on:pointermove=on_move
                    on:pointerup=finish
                    on:pointercancel=finish
                >
                    {move || marks.with(|marks| {
                        marks
                            .iter()
                            .enumerate()
                            .map(|(i, mark)| mark_shape(i + 1, mark, stroke, radius))
                            .collect_view()
                    })}
                    {move || drawing.get().map(|mark| {
                        let number = marks.with(Vec::len) + 1;
                        mark_shape(number, &mark, stroke, radius)
                    })}
                </svg>
            </div>
            <ol class="annotate-list">
                {move || {
                    (0..count.get())
                        .map(|i| view! { <MarkRow index=i marks=marks busy=busy /> })
                        .collect_view()
                }}
            </ol>
            {move || error.get().map(|m| view! { <p class="notice notice-error" role="alert">{m}</p> })}
            <div class="actions">
                <button type="button" disabled=move || busy.get() on:click=click_fn(move |_| cancel.run(()))>
                    "やめる"
                </button>
                <button
                    type="button"
                    class="primary"
                    disabled=move || busy.get()
                    on:click=click_fn(move |_| done.run(marks.get_untracked()))
                >
                    {move || if busy.get() { "画像を作っています…" } else { "注釈を付けて添える" }}
                </button>
            </div>
        </div>
    }
}

/// 注釈1つの文の欄と、外すボタン。
#[component]
fn MarkRow(index: usize, marks: RwSignal<Vec<Mark>>, busy: Signal<bool>) -> impl IntoView {
    let label = move || {
        marks
            .with(|marks| marks.get(index).map(|m| m.tool.label()))
            .unwrap_or("")
    };
    let text = move || {
        marks
            .with(|marks| marks.get(index).map(|m| m.text.clone()))
            .unwrap_or_default()
    };
    view! {
        <li class="annotate-row">
            <span class="annotate-number">{index + 1}</span>
            <span class="weak">{label}</span>
            <input
                type="text"
                class="annotate-note"
                maxlength=MAX_NOTE_CHARS.to_string()
                placeholder="ここに伝えたいこと（なくてもよい）"
                aria-label=format!("{} 番の文", index + 1)
                prop:value=text
                disabled=move || busy.get()
                on:input=change_fn(move |ev| {
                    let value = event_target_value(&ev);
                    marks.update(|marks| {
                        if let Some(mark) = marks.get_mut(index) {
                            mark.text = value;
                        }
                    });
                })
            />
            <button
                type="button"
                aria-label=format!("{} 番を外す", index + 1)
                disabled=move || busy.get()
                on:click=click_fn(move |_| marks.update(|marks| {
                    if index < marks.len() {
                        marks.remove(index);
                    }
                }))
            >
                "外す"
            </button>
        </li>
    }
}

/// 描き足した注釈の文の欄へ焦点を移す（描いたらすぐ書けるように）。
fn focus_last_note() {
    request_animation_frame(|| {
        let Some(document) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        let Ok(list) = document.query_selector_all(".annotate-row:last-child .annotate-note")
        else {
            return;
        };
        if let Some(input) = list
            .get(0)
            .and_then(|node| node.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = input.focus();
        }
    });
}

/// 欄の上に出す注釈1つ（SVG）。[`render`] の描き方と同じ形にする。
fn mark_shape(number: usize, mark: &Mark, stroke: f64, radius: f64) -> AnyView {
    let halo = stroke * 2.0;
    let shape = match mark.tool {
        Tool::Frame => {
            let (a, b) = mark.frame();
            let (w, h) = (b.x - a.x, b.y - a.y);
            view! {
                <rect x=a.x y=a.y width=w height=h fill="none" stroke=HALO_COLOR stroke-width=halo />
                <rect x=a.x y=a.y width=w height=h fill="none" stroke=MARK_COLOR stroke-width=stroke />
            }
            .into_any()
        }
        Tool::Arrow => {
            let (l, r) = arrow_wings(mark.from, mark.to, stroke);
            let head = format!(
                "{},{} {},{} {},{}",
                l.x, l.y, mark.to.x, mark.to.y, r.x, r.y
            );
            let head2 = head.clone();
            let (f, t) = (mark.from, mark.to);
            view! {
                <line x1=f.x y1=f.y x2=t.x y2=t.y stroke=HALO_COLOR stroke-width=halo stroke-linecap="round" />
                <polyline points=head fill="none" stroke=HALO_COLOR stroke-width=halo stroke-linejoin="round" stroke-linecap="round" />
                <line x1=f.x y1=f.y x2=t.x y2=t.y stroke=MARK_COLOR stroke-width=stroke stroke-linecap="round" />
                <polyline points=head2 fill="none" stroke=MARK_COLOR stroke-width=stroke stroke-linejoin="round" stroke-linecap="round" />
            }
            .into_any()
        }
        Tool::Note => ().into_any(),
    };
    let badge = mark.badge();
    view! {
        <g class="annotate-mark">
            {shape}
            <circle cx=badge.x cy=badge.y r=radius fill=MARK_COLOR stroke=HALO_COLOR stroke-width=stroke * 0.6 />
            <text
                x=badge.x
                y=badge.y
                fill=HALO_COLOR
                font-size=radius * 1.2
                font-weight="700"
                text-anchor="middle"
                dominant-baseline="central"
            >
                {number}
            </text>
        </g>
    }
    .into_any()
}

/// 元の画像に番号つきの注釈を描き込んだ画像を作る。大きさは元と同じ。`jpeg` なら JPEG、でなければ PNG。
pub async fn render(
    src: &str,
    width: u32,
    height: u32,
    marks: &[Mark],
    jpeg: bool,
) -> Option<Blob> {
    let document = web_sys::window()?.document()?;
    let image: HtmlImageElement = document.create_element("img").ok()?.dyn_into().ok()?;
    let loaded = js_sys::Promise::new(&mut |resolve, reject| {
        let ok = Closure::once_into_js(move || {
            let _ = resolve.call0(&wasm_bindgen::JsValue::NULL);
        });
        let failed = Closure::once_into_js(move || {
            let _ = reject.call0(&wasm_bindgen::JsValue::NULL);
        });
        image.set_onload(Some(ok.unchecked_ref()));
        image.set_onerror(Some(failed.unchecked_ref()));
    });
    image.set_src(src);
    JsFuture::from(loaded).await.ok()?;

    let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
    canvas.set_width(width);
    canvas.set_height(height);
    let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
    if jpeg {
        ctx.set_fill_style_str("white");
        ctx.fill_rect(0.0, 0.0, f64::from(width), f64::from(height));
    }
    ctx.draw_image_with_html_image_element_and_dw_and_dh(
        &image,
        0.0,
        0.0,
        f64::from(width),
        f64::from(height),
    )
    .ok()?;
    let stroke = stroke_width(width, height);
    let radius = badge_radius(width, height);
    ctx.set_line_cap("round");
    ctx.set_line_join("round");
    for (index, mark) in marks.iter().enumerate() {
        for (color, line) in [(HALO_COLOR, stroke * 2.0), (MARK_COLOR, stroke)] {
            ctx.set_stroke_style_str(color);
            ctx.set_line_width(line);
            match mark.tool {
                Tool::Frame => {
                    let (a, b) = mark.frame();
                    ctx.stroke_rect(a.x, a.y, b.x - a.x, b.y - a.y);
                }
                Tool::Arrow => {
                    let (l, r) = arrow_wings(mark.from, mark.to, stroke);
                    ctx.begin_path();
                    ctx.move_to(mark.from.x, mark.from.y);
                    ctx.line_to(mark.to.x, mark.to.y);
                    ctx.move_to(l.x, l.y);
                    ctx.line_to(mark.to.x, mark.to.y);
                    ctx.line_to(r.x, r.y);
                    ctx.stroke();
                }
                Tool::Note => {}
            }
        }
        let badge = mark.badge();
        ctx.begin_path();
        let _ = ctx.arc(badge.x, badge.y, radius, 0.0, std::f64::consts::TAU);
        ctx.set_fill_style_str(MARK_COLOR);
        ctx.fill();
        ctx.set_stroke_style_str(HALO_COLOR);
        ctx.set_line_width(stroke * 0.6);
        ctx.stroke();
        ctx.set_fill_style_str(HALO_COLOR);
        ctx.set_font(&format!("700 {}px sans-serif", (radius * 1.2).round()));
        ctx.set_text_align("center");
        ctx.set_text_baseline("middle");
        let _ = ctx.fill_text(&(index + 1).to_string(), badge.x, badge.y);
    }

    let (kind, quality) = if jpeg {
        ("image/jpeg", 0.9)
    } else {
        ("image/png", 1.0)
    };
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let done = Closure::once_into_js(move |blob: wasm_bindgen::JsValue| {
            let _ = resolve.call1(&wasm_bindgen::JsValue::NULL, &blob);
        });
        let _ = canvas.to_blob_with_type_and_encoder_options(
            done.unchecked_ref(),
            kind,
            &wasm_bindgen::JsValue::from_f64(quality),
        );
    });
    JsFuture::from(promise).await.ok()?.dyn_into().ok()
}
