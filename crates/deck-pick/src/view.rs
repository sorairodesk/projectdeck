//! shadow DOM の中の部品。骨組みは固定の HTML で作り、変わる文字は `textContent` で入れる。

use deck_api::{
    ChannelRef, DestinationOption, IdeaIssue, MAX_PICK_ELEMENTS, MAX_UI_NOTE_TEXT_CHARS,
    PageContext, PickedElement,
};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    Element, HtmlElement, HtmlInputElement, HtmlTextAreaElement, Node, ShadowRoot, ShadowRootInit,
    ShadowRootMode,
};

use crate::base;
use crate::dom::{document, window};
use crate::selector;

macro_rules! icon {
    ($size:literal, $box:literal, $body:literal) => {
        concat!(
            "<svg viewBox=\"0 0 ",
            $box,
            " ",
            $box,
            "\" width=\"",
            $size,
            "\" height=\"",
            $size,
            "\" aria-hidden=\"true\">",
            $body,
            "</svg>"
        )
    };
}

const CLOSE_ICON: &str = icon!("14", "16", "<path d=\"M4 4L12 12M12 4L4 12\"/>");

const BAND: &str = "\
<strong>要素を選んでいます</strong>\
<span class=\"up-keys\">\
<span><kbd>クリック</kbd>選んで指示を書く</span>\
<span><kbd>Shift+クリック</kbd>足す（<span data-ref=\"count\"></span>）</span>\
<span><kbd>Esc</kbd>終わる</span>\
</span>\
<span class=\"up-owner\">画面の持ち主 <b data-ref=\"band-owner\"></b></span>";

fn panel_html() -> String {
    let add = icon!("14", "16", "<path d=\"M8 3V13M3 8H13\"/>");
    let image = icon!(
        "22",
        "24",
        "<rect x=\"3.5\" y=\"5\" width=\"17\" height=\"14\" rx=\"2\"/><circle cx=\"9\" cy=\"10\" r=\"1.8\"/><path d=\"M4 17L9.5 12.5L13 15.5L16 13L20 16.5\"/>"
    );
    let send = icon!("14", "16", "<path d=\"M2.5 8H12.5M8.5 4L12.5 8L8.5 12\"/>");
    let camera = icon!(
        "14",
        "16",
        "<path d=\"M2 5.5A1.5 1.5 0 0 1 3.5 4H5L6 2.5H10L11 4H12.5A1.5 1.5 0 0 1 14 5.5V12A1.5 1.5 0 0 1 12.5 13.5H3.5A1.5 1.5 0 0 1 2 12Z\"/><circle cx=\"8\" cy=\"8.5\" r=\"2.5\"/>"
    );
    let copy = icon!(
        "14",
        "16",
        "<rect x=\"5.5\" y=\"5.5\" width=\"8\" height=\"8\" rx=\"1.5\"/><path d=\"M10.5 3.5V3A1.5 1.5 0 0 0 9 1.5H4A1.5 1.5 0 0 0 2.5 3V9A1.5 1.5 0 0 0 4 10.5H4.5\"/>"
    );
    format!(
        "\
<div class=\"up-panel-head\"><h2>修正の指示</h2>\
<button type=\"button\" class=\"up-icon-btn\" data-act=\"close\" aria-label=\"閉じる\">{CLOSE_ICON}</button></div>\
<div class=\"up-panel-body\">\
<div class=\"up-sent\" data-ref=\"sent\" role=\"status\" hidden>\
<p data-ref=\"sent-message\"></p><a class=\"button\" data-ref=\"dot-link\" data-act=\"open-dot\">dot のチャットを開く</a></div>\
<section class=\"up-sec\">\
<div class=\"up-sec-head\"><h3 data-ref=\"items-title\"></h3></div>\
<ul class=\"up-items\" data-ref=\"items\"></ul>\
<button type=\"button\" class=\"up-add\" data-act=\"add\">{add}要素を足す</button>\
<p class=\"up-page\" data-ref=\"add-why\" hidden></p>\
<p class=\"up-page\"><code data-ref=\"page-url\"></code> · 表示領域 <span data-ref=\"viewport\"></span></p>\
</section>\
<section class=\"up-sec\">\
<div class=\"up-sec-head\"><h3 id=\"up-text-title\">指示</h3></div>\
<textarea class=\"draft-text\" rows=\"5\" maxlength=\"{MAX_UI_NOTE_TEXT_CHARS}\" data-ref=\"text\" aria-labelledby=\"up-text-title\"></textarea>\
</section>\
<section class=\"up-sec\">\
<div class=\"up-sec-head\"><h3>画像（任意）</h3></div>\
<div class=\"up-drop\" data-ref=\"drop\">{image}<span><kbd>Ctrl+V</kbd>で貼る、またはここへ落とす。PNG・JPEG、20MB まで</span></div>\
<button type=\"button\" class=\"up-capture\" data-act=\"capture\" data-ref=\"capture\" title=\"このタブを撮って、選んだ要素の周りを切り抜く（ブラウザが許可を聞きます）\" hidden>{camera}<span data-ref=\"capture-label\"></span></button>\
<div class=\"up-image\" data-ref=\"image\" hidden><img data-ref=\"thumb\" alt=\"添える画像\"><span class=\"up-meta\" data-ref=\"image-name\"></span>\
<button type=\"button\" class=\"up-icon-btn\" data-act=\"remove-image\" aria-label=\"画像を外す\">{CLOSE_ICON}</button></div>\
<p class=\"up-note\" data-ref=\"image-error\" role=\"alert\" hidden></p>\
</section>\
<section class=\"up-sec\">\
<div class=\"up-sec-head\"><h3 id=\"up-dest-title\">送り先</h3></div>\
<div class=\"up-sec\" data-ref=\"destinations\" role=\"radiogroup\" aria-labelledby=\"up-dest-title\"></div>\
<p class=\"up-note\" data-ref=\"owner-note\" hidden></p>\
</section>\
</div>\
<p class=\"up-note up-failure\" data-ref=\"failure\" role=\"alert\" hidden></p>\
<div class=\"up-issue\" data-ref=\"issue-row\" hidden>\
<button type=\"button\" data-act=\"issue\" data-ref=\"issue\" title=\"dot を通さずに、企画のリポジトリに Issue を作る\"></button>\
<a data-ref=\"issue-link\" target=\"_blank\" rel=\"noopener noreferrer\" hidden></a>\
<span class=\"up-note\" data-ref=\"issue-error\" role=\"alert\" hidden></span></div>\
<p class=\"up-copied\" data-ref=\"copied\" role=\"status\" hidden></p>\
<div class=\"up-foot\"><span class=\"hint\"><kbd>Ctrl+Enter</kbd>で送る</span>\
<button type=\"button\" data-act=\"cancel\" data-ref=\"cancel\"></button>\
<button type=\"button\" class=\"up-copy\" data-act=\"copy\" data-ref=\"copy\" title=\"dot に送らずに、AI に渡す文をコピーする\">{copy}コピー</button>\
<button type=\"button\" class=\"primary up-send\" data-act=\"send\" data-ref=\"send\"><span data-ref=\"send-label\"></span>{send}</button></div>"
    )
}

/// 欄に出す中身。
pub struct PanelModel<'a> {
    pub items: &'a [PickedElement],
    pub page: Option<&'a PageContext>,
    /// 要素を足せないときの理由。
    pub add_blocked: Option<&'a str>,
    pub image_name: Option<&'a str>,
    pub image_url: Option<&'a str>,
    pub image_error: Option<&'a str>,
    /// 画面を撮るボタン。撮れない画面では `None`、撮っているところは `Some(true)`。
    pub capture: Option<bool>,
    pub destinations: &'a [DestinationOption],
    pub destination: Option<&'a ChannelRef>,
    pub owner_note: Option<String>,
    /// 送れた。文と、開く画面へのリンク。
    pub sent: Option<&'a Sent>,
    pub failure: Option<&'a str>,
    /// コピーした結果の文。
    pub copied: Option<&'a str>,
    /// 保存した指示メモを Issue にする欄。保存した指示メモがなければ出さない。
    pub issue: Option<IssueRow<'a>>,
    pub sending: bool,
}

/// 指示メモを Issue にする欄の中身。
pub enum IssueRow<'a> {
    /// まだ作っていない。`busy` は作っているところ。
    Ready {
        busy: bool,
    },
    Made(&'a IdeaIssue),
    /// 作れなかった。押し直せる。
    Failed(&'a str),
}

/// 送れたときに出すもの。
pub struct Sent {
    pub message: String,
    pub href: String,
    /// リンクの文字。
    pub link: &'static str,
}

/// 枠を描く対象。
pub struct Outline<'a> {
    pub element: &'a Element,
    /// 選んだ順の番号。`None` はカーソルの下の要素。
    pub number: Option<usize>,
}

pub struct View {
    pub root: ShadowRoot,
    pub boxes: HtmlElement,
    pub band: HtmlElement,
    pub panel: HtmlElement,
    pub text: HtmlTextAreaElement,
    /// 描き直すと入力の位置が失われる一覧は、中身が変わったときだけ作り直す。
    items_drawn: String,
    destinations_drawn: String,
}

fn set_hidden(element: &Element, hidden: bool) {
    if hidden {
        let _ = element.set_attribute("hidden", "");
    } else {
        let _ = element.remove_attribute("hidden");
    }
}

fn set_disabled(element: &Element, disabled: bool) {
    if disabled {
        let _ = element.set_attribute("disabled", "");
    } else {
        let _ = element.remove_attribute("disabled");
    }
}

fn node(tag: &str, class: &str, text: Option<&str>) -> Result<Element, JsValue> {
    let element = document().create_element(tag)?;
    if !class.is_empty() {
        element.set_class_name(class);
    }
    if let Some(text) = text {
        element.set_text_content(Some(text));
    }
    Ok(element)
}

/// `child` を `parent` の末尾に足す。
fn add(parent: &Node, child: Element) -> Result<(), JsValue> {
    parent.append_child(&child)?;
    Ok(())
}

fn html_node(tag: &str, class: &str) -> Result<HtmlElement, JsValue> {
    Ok(node(tag, class, None)?.dyn_into()?)
}

impl View {
    pub fn attach(host: &Element, stylesheet: Option<&str>) -> Result<View, JsValue> {
        let root = host.attach_shadow(&ShadowRootInit::new(ShadowRootMode::Open))?;
        if let Some(href) = stylesheet {
            let link = node("link", "", None)?;
            link.set_attribute("rel", "stylesheet")?;
            link.set_attribute("href", href)?;
            root.append_child(&link)?;
        }
        let boxes = html_node("div", "up-boxes")?;
        let band = html_node("div", "up-band")?;
        band.set_attribute("role", "status")?;
        band.set_inner_html(BAND);
        set_hidden(&band, true);
        let panel = html_node("aside", "up-panel")?;
        panel.set_attribute("aria-label", "修正の指示")?;
        panel.set_inner_html(&panel_html());
        set_hidden(&panel, true);
        root.append_child(&boxes)?;
        root.append_child(&band)?;
        root.append_child(&panel)?;
        let text = panel
            .query_selector("textarea")?
            .ok_or_else(|| JsValue::from_str("textarea"))?
            .dyn_into()?;
        Ok(View {
            root,
            boxes,
            band,
            panel,
            text,
            items_drawn: String::new(),
            destinations_drawn: String::new(),
        })
    }

    fn part(&self, name: &str) -> Element {
        let selector = format!("[data-ref=\"{name}\"]");
        self.root
            .query_selector(&selector)
            .ok()
            .flatten()
            .expect("骨組みにある部品")
    }

    fn set_text(&self, name: &str, text: &str) {
        self.part(name).set_text_content(Some(text));
    }

    /// 文があれば出し、なければ隠す。
    fn set_message(&self, name: &str, text: Option<&str>) {
        let element = self.part(name);
        element.set_text_content(text);
        set_hidden(&element, text.is_none());
    }

    pub fn draw_band(&self, picking: bool, count: usize, owner: &str) {
        set_hidden(&self.band, !picking);
        self.set_text(
            "count",
            &format!("{count} 個選択中・最大 {MAX_PICK_ELEMENTS}"),
        );
        self.set_text("band-owner", owner);
    }

    pub fn draw_outlines(&self, outlines: &[Outline<'_>]) -> Result<(), JsValue> {
        self.boxes.set_inner_html("");
        for outline in outlines {
            let element = outline.element;
            if !element.is_connected() {
                continue;
            }
            let rect = element.get_bounding_client_rect();
            let class = match outline.number {
                Some(_) => "up-box up-picked",
                None => "up-box up-hover",
            };
            let frame = html_node("div", class)?;
            let style = frame.style();
            style.set_property("left", &format!("{}px", rect.left()))?;
            style.set_property("top", &format!("{}px", rect.top()))?;
            style.set_property("width", &format!("{}px", rect.width()))?;
            style.set_property("height", &format!("{}px", rect.height()))?;
            if let Some(computed) = window().get_computed_style(element)? {
                style.set_property(
                    "border-radius",
                    &computed.get_property_value("border-radius")?,
                )?;
            }
            match outline.number {
                Some(number) => {
                    add(&frame, node("span", "up-num", Some(&number.to_string()))?)?;
                }
                None => {
                    let levels = crate::dom::levels(element);
                    // 上に名札を置けないほど画面の端にあるときは、下に出す。
                    let class = if rect.top() < 34.0 {
                        "up-tag below"
                    } else {
                        "up-tag"
                    };
                    let tag = node("span", class, Some(&selector::tag_label(&levels)))?;
                    let size = format!("{}×{}", rect.width().floor(), rect.height().floor());
                    add(&tag, node("i", "", Some(&size))?)?;
                    frame.append_child(&tag)?;
                }
            }
            self.boxes.append_child(&frame)?;
        }
        Ok(())
    }

    fn draw_items(&mut self, items: &[PickedElement]) -> Result<(), JsValue> {
        let drawn = serde_json::to_string(items).unwrap_or_default();
        if drawn == self.items_drawn {
            return Ok(());
        }
        let list = self.part("items");
        list.set_inner_html("");
        for (index, element) in items.iter().enumerate() {
            let number = index + 1;
            let item = node("li", "up-item", None)?;
            add(&item, node("span", "up-n", Some(&number.to_string()))?)?;

            let main = node("div", "up-item-main", None)?;
            let chain = node("div", "up-chain", None)?;
            let mut parts = selector::chain_parts(&element.ui_marks);
            if parts.is_empty() {
                parts.push(element.tag.clone());
            }
            for (i, part) in parts.iter().enumerate() {
                if i > 0 {
                    add(&chain, node("span", "", Some(" › "))?)?;
                }
                add(&chain, node("em", "", Some(part))?)?;
            }
            main.append_child(&chain)?;
            let css = node("div", "up-sel", Some(&element.selector))?;
            css.set_attribute("title", &element.selector)?;
            main.append_child(&css)?;
            add(
                &main,
                node("div", "up-meta", Some(&base::element_meta(element)))?,
            )?;
            item.append_child(&main)?;

            let remove = node("button", "up-icon-btn", None)?;
            remove.set_attribute("type", "button")?;
            remove.set_attribute("data-act", "remove")?;
            remove.set_attribute("data-index", &index.to_string())?;
            remove.set_attribute("aria-label", &format!("要素 {number} を外す"))?;
            remove.set_inner_html(CLOSE_ICON);
            item.append_child(&remove)?;
            list.append_child(&item)?;
        }
        self.items_drawn = drawn;
        Ok(())
    }

    fn draw_destinations(
        &mut self,
        options: &[DestinationOption],
        chosen: Option<&ChannelRef>,
        locked: bool,
    ) -> Result<(), JsValue> {
        let drawn = serde_json::to_string(options).unwrap_or_default();
        let list = self.part("destinations");
        if drawn != self.destinations_drawn {
            list.set_inner_html("");
            for (index, option) in options.iter().enumerate() {
                let label = node("label", "up-radio", None)?;
                let input = node("input", "", None)?;
                input.set_attribute("type", "radio")?;
                input.set_attribute("name", "up-destination")?;
                input.set_attribute("data-index", &index.to_string())?;
                label.append_child(&input)?;
                add(&label, node("span", "", Some(&option.label))?)?;
                if let Some(why) = &option.unavailable {
                    add(&label, node("span", "up-why", Some(why))?)?;
                }
                list.append_child(&label)?;
            }
            self.destinations_drawn = drawn;
        }
        let labels = list.children();
        for (index, option) in options.iter().enumerate() {
            let Some(label) = labels.item(index as u32) else {
                continue;
            };
            let on = chosen == Some(&option.channel);
            let off = option.unavailable.is_some();
            label.set_class_name(match (on, off) {
                (true, _) => "up-radio on",
                (_, true) => "up-radio off",
                _ => "up-radio",
            });
            if let Some(input) = label.query_selector("input")? {
                let input: HtmlInputElement = input.dyn_into()?;
                input.set_checked(on);
                input.set_disabled(off || locked);
            }
        }
        Ok(())
    }

    pub fn draw_panel(&mut self, model: &PanelModel<'_>) -> Result<(), JsValue> {
        let sent = model.sent.is_some();
        self.panel
            .set_class_name(if sent { "up-panel sent" } else { "up-panel" });
        set_hidden(&self.part("sent"), !sent);
        if let Some(done) = model.sent {
            self.set_text("sent-message", &done.message);
            self.set_text("dot-link", done.link);
            let link = self.part("dot-link");
            link.set_attribute("href", &done.href)?;
            // 別のオリジンの画面では Deck の画面へ移らず、新しいタブで開く。
            if done.href.starts_with("http") {
                link.set_attribute("target", "_blank")?;
                link.set_attribute("rel", "noopener")?;
            } else {
                link.remove_attribute("target")?;
                link.remove_attribute("rel")?;
            }
        }
        self.set_text(
            "items-title",
            &format!("選んだ要素（{} / {MAX_PICK_ELEMENTS}）", model.items.len()),
        );
        self.draw_items(model.items)?;
        for button in self.query_all("[data-act=\"remove\"]")? {
            set_disabled(&button, model.sending);
        }
        if let Some(add) = self.root.query_selector("[data-act=\"add\"]")? {
            set_disabled(
                &add,
                model.sending
                    || model.add_blocked.is_some()
                    || model.items.len() >= MAX_PICK_ELEMENTS,
            );
        }
        self.set_message("add-why", model.add_blocked);
        if let Some(page) = model.page {
            self.set_text("page-url", &page.url);
            self.set_text(
                "viewport",
                &format!("{}×{}", page.viewport.width, page.viewport.height),
            );
        }
        self.text.set_read_only(model.sending);

        set_hidden(&self.part("drop"), model.image_url.is_some());
        set_hidden(&self.part("image"), model.image_url.is_none());
        let thumb = self.part("thumb");
        match model.image_url {
            Some(url) => thumb.set_attribute("src", url)?,
            None => thumb.remove_attribute("src")?,
        }
        self.set_text("image-name", model.image_name.unwrap_or_default());
        if let Some(remove) = self.root.query_selector("[data-act=\"remove-image\"]")? {
            set_disabled(&remove, model.sending);
        }
        self.set_message("image-error", model.image_error);
        let capture = self.part("capture");
        set_hidden(
            &capture,
            model.capture.is_none() || model.image_url.is_some(),
        );
        set_disabled(&capture, model.sending || model.capture == Some(true));
        self.set_text(
            "capture-label",
            if model.capture == Some(true) {
                "撮っています…"
            } else {
                "画面を撮る"
            },
        );

        self.draw_destinations(model.destinations, model.destination, model.sending)?;
        self.set_message("owner-note", model.owner_note.as_deref());
        self.set_message("failure", model.failure);
        self.draw_issue(model.issue.as_ref(), model.sending)?;
        self.set_copied(model.copied);

        self.set_text("cancel", if sent { "閉じる" } else { "キャンセル" });
        set_disabled(&self.part("cancel"), model.sending);
        if let Some(close) = self.root.query_selector("[data-act=\"close\"]")? {
            set_disabled(&close, model.sending);
        }
        self.set_text(
            "send-label",
            match (model.sending, model.failure.is_some()) {
                (true, _) => "送っています…",
                (false, true) => "送り直す",
                (false, false) => base::send_label(model.destination),
            },
        );
        Ok(())
    }

    fn draw_issue(&self, row: Option<&IssueRow<'_>>, sending: bool) -> Result<(), JsValue> {
        set_hidden(&self.part("issue-row"), row.is_none());
        let Some(row) = row else {
            return Ok(());
        };
        let button = self.part("issue");
        let link = self.part("issue-link");
        let (busy, made, error) = match row {
            IssueRow::Ready { busy } => (*busy, None, None),
            IssueRow::Made(issue) => (false, Some(*issue), None),
            IssueRow::Failed(why) => (false, None, Some(*why)),
        };
        set_hidden(&button, made.is_some());
        set_disabled(&button, busy || sending);
        self.set_text(
            "issue",
            if busy {
                "Issue を作っています…"
            } else {
                "Issue にする"
            },
        );
        match made.filter(|issue| issue.url.starts_with("https://")) {
            Some(issue) => {
                link.set_attribute("href", &issue.url)?;
                self.set_text("issue-link", &format!("Issue #{} を開く", issue.number.0));
                set_hidden(&link, false);
            }
            None => {
                link.remove_attribute("href")?;
                set_hidden(&link, true);
            }
        }
        self.set_message("issue-error", error);
        Ok(())
    }

    /// Issue にする欄を隠す（送れなかった指示メモの中身を変えたとき）。
    pub fn hide_issue(&self) {
        set_hidden(&self.part("issue-row"), true);
    }

    /// 送るボタンとコピーのボタンだけを更新する（指示文を打つたびに呼ぶ）。
    pub fn set_sendable(&self, sendable: bool, copyable: bool) {
        set_disabled(&self.part("send"), !sendable);
        set_disabled(&self.part("copy"), !copyable);
    }

    pub fn set_copied(&self, text: Option<&str>) {
        self.set_message("copied", text);
    }

    fn query_all(&self, selector: &str) -> Result<Vec<Element>, JsValue> {
        let list = self.root.query_selector_all(selector)?;
        Ok((0..list.length())
            .filter_map(|i| list.item(i))
            .filter_map(|n| n.dyn_into().ok())
            .collect())
    }

    pub fn focus(&self, selector: &str) {
        if let Ok(Some(element)) = self.root.query_selector(selector)
            && let Ok(element) = element.dyn_into::<HtmlElement>()
        {
            let _ = element.focus();
        }
    }
}
