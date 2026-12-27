//! 企画のアイコンの登録・変更・削除と、AI の提案（#169）。画像の大きさや形の検査はサービスがして、
//! 画面は理由を出す。
//!
//! 提案は「図柄 × 地の色」で届くので、ここで PNG に描く。見本も登録するものも同じ [`draw`] で描き、
//! 登録は手で選んだ画像と同じ口に送る。候補を選ぶまで、今のアイコンは変わらない。

use std::future::Future;

use deck_api::{
    ICON_GRID, IconColor, IconGlyph, IconStroke, IconSuggestion, IconSuggestions, ProjectId,
};
use leptos::prelude::*;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, CanvasRenderingContext2d, Event, HtmlCanvasElement, HtmlInputElement};

use crate::base::ClientError;
use crate::client;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{Memo, Show, change_fn, click_fn, spawn_local};

/// 描く画像の1辺（画素）。サービスの上限（1024）の内側で、大きく出しても粗くならない大きさ。
const SIDE: u32 = 256;
/// 図柄の升目を縮めて置く割合。まわりに余白を取る。
const GLYPH_SCALE: f64 = 0.68;
/// 線の太さ（図柄の升目の単位）。
const STROKE: f64 = 1.7;

/// 操作を1回行う。終わるまで、ほかの操作は押せない。失敗は、画面に出す文で返す。
fn run(
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    call: impl Future<Output = Result<(), String>> + 'static,
) {
    busy.set(true);
    error.set(None);
    spawn_local(async move {
        if let Err(failure) = call.await {
            error.set(Some(failure));
        }
        busy.set(false);
    });
}

fn shown(failure: ClientError) -> String {
    failure.to_string()
}

/// 角の丸い四角を今の道筋に足す。
fn round_rect(ctx: &CanvasRenderingContext2d, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let (right, bottom) = (x + w, y + h);
    ctx.move_to(x + r, y);
    // 半径は正なので、`arc_to` は失敗しない。
    let _ = ctx.arc_to(right, y, right, bottom, r);
    let _ = ctx.arc_to(right, bottom, x, bottom, r);
    let _ = ctx.arc_to(x, bottom, x, y, r);
    let _ = ctx.arc_to(x, y, right, y, r);
    ctx.close_path();
}

fn stroke(ctx: &CanvasRenderingContext2d, stroke: IconStroke) {
    let polyline = |points: &[(f32, f32)]| {
        for (index, &(x, y)) in points.iter().enumerate() {
            if index == 0 {
                ctx.move_to(x.into(), y.into());
            } else {
                ctx.line_to(x.into(), y.into());
            }
        }
    };
    ctx.begin_path();
    match stroke {
        IconStroke::Line(points) => polyline(points),
        IconStroke::Shape(points) => {
            polyline(points);
            ctx.close_path();
        }
        IconStroke::Rect(x, y, w, h, r) => {
            round_rect(ctx, x.into(), y.into(), w.into(), h.into(), r.into());
        }
        IconStroke::Circle(x, y, r) => {
            let _ = ctx.arc(x.into(), y.into(), r.into(), 0.0, std::f64::consts::TAU);
        }
        IconStroke::Arc(x, y, rx, ry, from, to) => {
            let _ = ctx.ellipse(
                x.into(),
                y.into(),
                rx.into(),
                ry.into(),
                0.0,
                f64::from(from).to_radians(),
                f64::from(to).to_radians(),
            );
        }
    }
    ctx.stroke();
}

/// 候補を描いた画布。角は画面の側（`.icon`）が丸めるので、地は端まで塗る。
fn draw(glyph: IconGlyph, color: IconColor) -> Option<HtmlCanvasElement> {
    let document = web_sys::window()?.document()?;
    let canvas: HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
    canvas.set_width(SIDE);
    canvas.set_height(SIDE);
    let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
    let side = f64::from(SIDE);
    ctx.set_fill_style_str(color.hex());
    ctx.fill_rect(0.0, 0.0, side, side);
    // 奥行き：上の端の明るい線と、下の端の影。
    let edge = (side / 40.0).round();
    ctx.set_fill_style_str("rgba(255, 255, 255, 0.22)");
    ctx.fill_rect(0.0, 0.0, side, edge);
    ctx.set_fill_style_str("rgba(0, 0, 0, 0.18)");
    ctx.fill_rect(0.0, side - edge, side, edge);

    let scale = side * GLYPH_SCALE / f64::from(ICON_GRID);
    let margin = side * (1.0 - GLYPH_SCALE) / 2.0;
    ctx.translate(margin, margin).ok()?;
    ctx.scale(scale, scale).ok()?;
    ctx.set_line_cap("round");
    ctx.set_line_join("round");
    ctx.set_line_width(STROKE);
    ctx.set_stroke_style_str(IconColor::INK);
    for &line in glyph.strokes() {
        stroke(&ctx, line);
    }
    Some(canvas)
}

/// 候補を PNG にする。
async fn png(glyph: IconGlyph, color: IconColor) -> Option<Blob> {
    let canvas = draw(glyph, color)?;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let done = Closure::once_into_js(move |blob: wasm_bindgen::JsValue| {
            let _ = resolve.call1(&wasm_bindgen::JsValue::NULL, &blob);
        });
        // 種類を省くと PNG になる。
        let _ = canvas.to_blob(done.unchecked_ref());
    });
    JsFuture::from(promise).await.ok()?.dyn_into().ok()
}

/// 候補の一覧。
#[component]
fn Suggestions(
    found: IconSuggestions,
    busy: RwSignal<bool>,
    choose: Callback<(IconGlyph, IconColor)>,
) -> impl IntoView {
    let items = found
        .items
        .into_iter()
        .map(|item| {
            let IconSuggestion {
                glyph,
                color,
                reason,
            } = item;
            let name = format!("{}・{}", glyph.label(), color.label());
            let src = draw(glyph, color).and_then(|canvas| canvas.to_data_url().ok());
            view! {
                <li class="icon-choice">
                    // 隣に名前を書くので、見本は読み上げない。
                    <img class="icon" src=src alt="" />
                    <div class="icon-choice-text">
                        <strong>{name.clone()}</strong>
                        <p class="hint">{reason}</p>
                    </div>
                    <button
                        type="button"
                        aria-label=format!("「{name}」をアイコンにする")
                        disabled=move || busy.get()
                        on:click=click_fn(move |_| choose.run((glyph, color)))
                    >
                        "これにする"
                    </button>
                </li>
            }
        })
        .collect_view();
    view! {
        <ul class="icon-choices">{items}</ul>
        {(!found.readme)
            .then(|| view! {
                <p class="hint">"README を読めなかったので、名前や種類などの概要だけから選びました。"</p>
            })}
    }
}

#[component]
pub fn IconPanel(
    project: ProjectId,
    has_icon: Memo<bool>,
    /// 初めから開いておく（企画の設定の画面）。
    #[prop(optional)]
    open: bool,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let suggesting = RwSignal::new(false);
    let found = RwSignal::new(None::<IconSuggestions>);
    // 読み上げにも伝える、済んだことの一言。
    let status = RwSignal::new("");

    let upload = {
        let project = project.clone();
        move |ev: Event| {
            let input: HtmlInputElement = event_target(&ev);
            let file = input.files().and_then(|files| files.get(0));
            // 断られたあとに同じファイルを選び直しても `change` が出るように、選択を空に戻す。
            input.set_value("");
            if let Some(file) = file {
                let project = project.clone();
                status.set("");
                run(busy, error, async move {
                    client::set_project_icon(&project, &file)
                        .await
                        .map_err(shown)
                });
            }
        }
    };
    // `Show` の中身は何度も作り直せる形にするので、企画は値として持っておく。
    let project = StoredValue::new(project);
    let remove = move |_| {
        let project = project.get_value();
        status.set("");
        run(busy, error, async move {
            client::remove_project_icon(&project).await.map_err(shown)
        });
    };
    let suggest = move |_| {
        let project = project.get_value();
        suggesting.set(true);
        status.set("候補を選んでいます。1分ほどかかることがあります。");
        run(busy, error, async move {
            let result = client::suggest_icons(&project).await;
            suggesting.set(false);
            status.set("");
            let icons = result.map_err(shown)?;
            status.set("候補が出ました。選ぶまで、今のアイコンは変わりません。");
            found.set(Some(icons));
            Ok(())
        });
    };
    // 候補を閉じると、押したボタンも消える。キーボードの位置を、残るボタンに移す（押せる状態に戻ってから）。
    // 待つ間にほかの欄へ移っていたら奪わない。画面を離れたあとは、ボタンももうない。
    let suggest_button = NodeRef::<leptos::html::Button>::new();
    let refocus = move || {
        request_animation_frame(move || {
            let lost = document()
                .active_element()
                .is_none_or(|element| element.tag_name().eq_ignore_ascii_case("body"));
            if lost && let Some(button) = suggest_button.try_get_untracked().flatten() {
                let _ = button.focus();
            }
        });
    };
    let choose = Callback::new(move |(glyph, color)| {
        let project = project.get_value();
        run(busy, error, async move {
            let image = png(glyph, color)
                .await
                .ok_or("このブラウザでは、アイコンの画像を作れません。")?;
            client::set_project_icon(&project, &image)
                .await
                .map_err(shown)?;
            found.set(None);
            refocus();
            status.set("アイコンを登録しました。");
            Ok(())
        });
    });
    let dismiss = move |_| {
        found.set(None);
        status.set("");
        refocus();
    };

    view! {
        <details class="fold" open=open>
            <summary>"アイコン"</summary>
            <div class="actions">
                <label>
                    {move || if has_icon.get() { "画像を変更 " } else { "画像を登録 " }}
                    <input
                        type="file"
                        accept="image/png,image/jpeg"
                        disabled=move || busy.get()
                        on:change=change_fn(upload)
                    />
                </label>
                <Show when=move || has_icon.get()>
                    <button type="button" disabled=move || busy.get() on:click=click_fn(remove)>
                        "削除"
                    </button>
                </Show>
            </div>
            <p class="hint">"PNG か JPEG の画像"</p>
            <div class="actions">
                <button
                    type="button"
                    node_ref=suggest_button
                    disabled=move || busy.get()
                    on:click=click_fn(suggest)
                >
                    {move || match (suggesting.get(), found.with(Option::is_some)) {
                        (true, _) => "選んでいます…",
                        (false, true) => "ほかの候補を出す",
                        (false, false) => "AI に提案してもらう",
                    }}
                </button>
                <Show when=move || found.with(Option::is_some)>
                    <button type="button" disabled=move || busy.get() on:click=click_fn(dismiss)>
                        "候補を閉じる"
                    </button>
                </Show>
            </div>
            <p class="hint">
                "企画の README と概要を AI が読み、図柄と色の候補を3つまで出します。"
            </p>
            <p class="hint" role="status">{move || status.get()}</p>
            {move || {
                found
                    .get()
                    .map(|found| view! { <Suggestions found=found busy=busy choose=choose /> })
            }}
            {move || error.get().map(|message| view! { <Notice kind=NoticeKind::Error>{message}</Notice> })}
        </details>
    }
}
