//! 部品の状態と、ブラウザのイベント。

use std::cell::RefCell;
use std::rc::Rc;

use deck_api::{
    ChannelRef, CreateUiNoteIssueRequest, DestinationOption, IdeaIssue, IdempotencyKey,
    PageContext, PickImageRef, PickedElement, ProjectId, ResendUiNoteRequest, SessionId, UiNote,
    UiNoteId, UiPick,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    AddEventListenerOptions, ClipboardEvent, DragEvent, Element, Event, EventTarget, KeyboardEvent,
    MouseEvent,
};

use crate::base::{self, SendMemory, SendPlan, SentLink};
use crate::capture;
use crate::dom::{self, document, window};
use crate::net;
use crate::view::{IssueRow, Outline, PanelModel, Sent, View};

/// この属性を持つ要素（と中身）は、選ぶ状態でもそのまま押せる。
const IGNORE: &str = "[data-pick-ignore]";
/// 欄を出している間、`<html>` に付けるクラス。ページは欄の幅だけ中身を左に寄せる。
const WITH_PANEL: &str = "up-with-panel";
/// 選んでいる間、`<html>` に付けるクラス。
const PICKING: &str = "up-picking";

/// 画面の側に知らせる状態。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Status {
    /// この画面で使える（mod が有効な企画の画面である）。
    pub available: bool,
    pub picking: bool,
}

pub struct Options {
    /// shadow DOM を付ける空の要素。帯はこの要素の位置に出る。
    pub host: Element,
    /// shadow DOM の中で読む CSS の URL。
    pub stylesheet: Option<String>,
    /// deck-service の URL。同じオリジンなら空。
    pub base_url: String,
    /// 企画の名前。空を返すと、画面の持ち主はサービスが返す名前（`PickContext.project_name`）で
    /// 出す。企画の一覧を持たない別のオリジンの画面がそうする。
    pub names: Box<dyn Fn(&ProjectId) -> String>,
    /// いま見ている企画。
    pub viewing: Box<dyn Fn() -> Option<ProjectId>>,
    /// 企画の dot のチャットを開くリンク。
    pub dot_href: Box<dyn Fn(&ProjectId) -> String>,
    /// セッションの画面を開くリンク（Track の作業セッションに送ったとき）。
    pub session_href: Box<dyn Fn(&SessionId) -> String>,
    pub on_status: Box<dyn Fn(Status)>,
}

struct Context {
    project: ProjectId,
    project_name: Option<String>,
    destinations: Vec<DestinationOption>,
}

/// 選んだ画面と要素。
struct Draft {
    owner: ProjectId,
    destinations: Vec<DestinationOption>,
    page: PageContext,
    items: Vec<PickedElement>,
    /// `items` と同じ順の、ページの要素。
    elements: Vec<Element>,
}

struct Image {
    file: web_sys::File,
    url: String,
    upload_key: IdempotencyKey,
    uploaded: Option<PickImageRef>,
}

/// 保存した指示メモ。Issue にするボタンの相手。
struct Saved {
    note: UiNoteId,
    key: IdempotencyKey,
    issue: IssueState,
}

enum IssueState {
    Idle,
    Creating,
    Made(IdeaIssue),
    Failed(String),
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = web_sys::Url::revoke_object_url(&self.url);
    }
}

struct App {
    options: Options,
    view: View,
    context: Option<Context>,
    /// context の応答を、最後に頼んだものだけ使うための番号。
    context_seq: u32,
    picking: bool,
    /// 欄から選び直しに来た。Esc で欄に戻る。
    from_panel: bool,
    hover: Option<Element>,
    draft: Option<Draft>,
    image: Option<Image>,
    image_error: Option<&'static str>,
    /// この画面で画面を撮れる（安全な文脈で、ブラウザが画面共有の API を持つ）。
    can_capture: bool,
    capturing: bool,
    destination: Option<ChannelRef>,
    memory: SendMemory,
    sending: bool,
    sent: Option<Sent>,
    failure: Option<String>,
    /// 最後に保存した指示メモ（送れたものも、届かなかったものも）。
    saved: Option<Saved>,
    /// コピーした結果の文。中身を変えたら消す。
    copied: Option<&'static str>,
}

type Shared = Rc<RefCell<App>>;

/// 取り付けた部品。
pub struct Picker(Shared);

impl Picker {
    /// 選ぶ状態に入る。選んでいるときは終える。
    pub fn toggle(&self) {
        toggle(&self.0);
    }

    /// いまの画面で使えるかを、サービスに聞き直す。
    pub fn reload(&self) {
        load_context(&self.0);
    }
}

/// `options.host` に部品を取り付ける。ページを閉じるまで残る。
pub fn mount(options: Options) -> Result<Picker, JsValue> {
    let view = View::attach(&options.host, options.stylesheet.as_deref())?;
    let app = Rc::new(RefCell::new(App {
        options,
        view,
        context: None,
        context_seq: 0,
        picking: false,
        from_panel: false,
        hover: None,
        draft: None,
        image: None,
        image_error: None,
        can_capture: capture::available(),
        capturing: false,
        destination: None,
        memory: SendMemory::default(),
        sending: false,
        sent: None,
        failure: None,
        saved: None,
        copied: None,
    }));
    listen_page(&app)?;
    listen_parts(&app)?;
    load_context(&app);
    Ok(Picker(app))
}

fn listen<E: JsCast + 'static>(
    target: &EventTarget,
    name: &str,
    app: &Shared,
    handler: fn(&Shared, E),
) -> Result<(), JsValue> {
    let app = Rc::clone(app);
    let closure = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
        if let Ok(event) = event.dyn_into::<E>() {
            handler(&app, event);
        }
    });
    let options = AddEventListenerOptions::new();
    // ページの部品より先に受け取る。
    options.set_capture(true);
    target.add_event_listener_with_callback_and_add_event_listener_options(
        name,
        closure.as_ref().unchecked_ref(),
        &options,
    )?;
    closure.forget();
    Ok(())
}

fn listen_page(app: &Shared) -> Result<(), JsValue> {
    let window = window();
    for name in [
        "click",
        "dblclick",
        "auxclick",
        "pointerdown",
        "pointerup",
        "mousedown",
        "mouseup",
        "submit",
    ] {
        listen(&window, name, app, intercept)?;
    }
    listen(&window, "pointermove", app, hover)?;
    listen(&window, "keydown", app, key_down)?;
    listen(&window, "paste", app, paste)?;
    listen(&window, "scroll", app, |app, _: Event| draw_outlines(app))?;
    listen(&window, "resize", app, |app, _: Event| draw_outlines(app))?;
    listen(&window, "hashchange", app, |app, _: Event| {
        if app.borrow().picking {
            cancel_picking(app);
        }
        load_context(app);
        render(app);
    })?;
    Ok(())
}

fn listen_parts(app: &Shared) -> Result<(), JsValue> {
    let (root, panel) = {
        let app = app.borrow();
        (app.view.root.clone(), app.view.panel.clone())
    };
    listen(&root, "click", app, part_click)?;
    listen(&root, "change", app, destination_changed)?;
    listen(&root, "input", app, |app, _: Event| update_sendable(app))?;
    listen(&panel, "dragover", app, |_, event: DragEvent| {
        event.prevent_default();
    })?;
    listen(&panel, "drop", app, |app, event: DragEvent| {
        event.prevent_default();
        if let Some(file) = event
            .data_transfer()
            .and_then(|data| data.files())
            .and_then(|files| files.get(0))
        {
            attach(app, file);
        }
    })?;
    Ok(())
}

fn load_context(app: &Shared) {
    let (base, seq) = {
        let mut app = app.borrow_mut();
        app.context_seq += 1;
        (app.options.base_url.clone(), app.context_seq)
    };
    let url = dom::href();
    let app = Rc::clone(app);
    wasm_bindgen_futures::spawn_local(async move {
        // 聞けないとき（古いサービスを含む）は、ボタンを出さない。
        let context = net::context(&base, &url).await.ok().and_then(|c| {
            Some(Context {
                project: c.project?,
                project_name: c.project_name,
                destinations: c.destinations,
            })
        });
        if app.borrow().context_seq != seq {
            return;
        }
        app.borrow_mut().context = context;
        render(&app);
    });
}

fn toggle(app: &Shared) {
    if app.borrow().picking {
        cancel_picking(app);
    } else {
        start_picking(app);
    }
}

fn start_picking(app: &Shared) {
    {
        let mut app = app.borrow_mut();
        if app.sending || app.context.is_none() {
            return;
        }
        app.sent = None;
        // 別の画面で選んだ要素には足せないので、選び直す（指示文は残す）。
        let url = dom::href();
        if app.draft.as_ref().is_some_and(|d| d.page.url != url) {
            discard(&mut app);
        }
        app.from_panel = app.draft.is_some();
        app.picking = true;
    }
    render(app);
}

fn cancel_picking(app: &Shared) {
    {
        let mut app = app.borrow_mut();
        app.picking = false;
        app.hover = None;
        if !app.from_panel {
            discard(&mut app);
        }
    }
    render(app);
}

/// 選んだ要素と画像を捨てる。指示文は欄に残る。
fn discard(app: &mut App) {
    app.copied = None;
    app.saved = None;
    app.draft = None;
    app.image = None;
    app.image_error = None;
    app.failure = None;
}

fn close(app: &Shared) {
    {
        let mut app = app.borrow_mut();
        if app.sending {
            return;
        }
        app.sent = None;
        discard(&mut app);
    }
    render(app);
}

/// 部品の中と、画面の側が除いた要素のイベントか。
fn is_ignored(app: &App, target: &Element) -> bool {
    *target == app.options.host || target.closest(IGNORE).ok().flatten().is_some()
}

fn target_element(event: &Event) -> Option<Element> {
    event.target()?.dyn_into().ok()
}

/// 選んでいる間は、押してもページは動かさない。押した要素を選ぶ。
fn intercept(app: &Shared, event: Event) {
    let Some(target) = target_element(&event) else {
        return;
    };
    {
        let app = app.borrow();
        if !app.picking || is_ignored(&app, &target) {
            return;
        }
    }
    event.prevent_default();
    event.stop_immediate_propagation();
    // 使えない状態のボタンは click が起きないので、離したときに選ぶ。
    let disabled = target.closest(":disabled").ok().flatten().is_some();
    let chosen = match event.type_().as_str() {
        "click" => !disabled,
        "pointerup" => disabled,
        _ => false,
    };
    if chosen && let Some(event) = event.dyn_ref::<MouseEvent>() {
        select(app, target, event.shift_key());
    }
}

fn select(app: &Shared, target: Element, keep_picking: bool) {
    let Some(target) = dom::target_of(target) else {
        return;
    };
    let band = app.borrow().view.band.clone();
    let picked = dom::describe(&target, Some(&band));
    {
        let mut app = app.borrow_mut();
        if app.draft.is_none() {
            let Some(context) = &app.context else {
                return;
            };
            app.draft = Some(Draft {
                owner: context.project.clone(),
                destinations: context.destinations.clone(),
                page: dom::page_context(),
                items: Vec::new(),
                elements: Vec::new(),
            });
        }
        let chosen = app.destination.clone();
        let mut destination = None;
        if let Some(draft) = &mut app.draft {
            if draft.items.is_empty() {
                draft.page = dom::page_context();
            }
            if base::can_add(&draft.items, &picked.selector) {
                draft.items.push(picked);
                draft.elements.push(target);
                app.failure = None;
                app.copied = None;
            }
        }
        if let Some(draft) = &app.draft {
            destination = base::pick_destination(&draft.destinations, chosen.as_ref());
        }
        app.destination = destination;
        if !keep_picking {
            app.picking = false;
            app.hover = None;
        }
    }
    render(app);
    if !keep_picking {
        app.borrow().view.focus("textarea");
    }
}

fn hover(app: &Shared, event: MouseEvent) {
    let Some(target) = target_element(&event) else {
        return;
    };
    {
        let mut app = app.borrow_mut();
        if !app.picking {
            return;
        }
        let hover = if is_ignored(&app, &target) {
            None
        } else {
            dom::target_of(target)
        };
        if app.hover == hover {
            return;
        }
        app.hover = hover;
    }
    draw_outlines(app);
}

fn key_down(app: &Shared, event: KeyboardEvent) {
    if event.is_composing() {
        return;
    }
    let (picking, in_panel) = {
        let app = app.borrow();
        let in_panel = target_element(&event).is_some_and(|target| target == app.options.host);
        (app.picking, in_panel)
    };
    // Alt+Shift+P：選ぶ状態の出入り。配列の違いに左右されないよう、キーの位置で見る。
    if event.alt_key() && event.shift_key() && event.code() == "KeyP" {
        if picking || app.borrow().context.is_some() {
            event.prevent_default();
            toggle(app);
        }
    } else if picking && event.key() == "Escape" {
        event.prevent_default();
        event.stop_propagation();
        cancel_picking(app);
    } else if !picking
        && in_panel
        && event.key() == "Enter"
        && (event.ctrl_key() || event.meta_key())
    {
        event.prevent_default();
        send(app);
    }
}

fn part_click(app: &Shared, event: MouseEvent) {
    let Some(button) = target_element(&event).and_then(|t| t.closest("[data-act]").ok().flatten())
    else {
        return;
    };
    let index = button
        .get_attribute("data-index")
        .and_then(|i| i.parse::<usize>().ok());
    match button.get_attribute("data-act").as_deref() {
        Some("close" | "cancel") => close(app),
        Some("add") => start_picking(app),
        Some("remove") => {
            if let Some(index) = index {
                remove(app, index);
            }
        }
        Some("remove-image") => {
            {
                let mut app = app.borrow_mut();
                app.image = None;
                app.failure = None;
            }
            render(app);
        }
        Some("send") => send(app),
        Some("copy") => copy(app),
        Some("issue") => make_issue(app),
        Some("capture") => shoot(app),
        // リンクはそのまま開き、欄を閉じる。
        Some("open-dot") => close(app),
        _ => {}
    }
}

fn remove(app: &Shared, index: usize) {
    {
        let mut app = app.borrow_mut();
        if app.sending {
            return;
        }
        app.failure = None;
        app.copied = None;
        if let Some(draft) = &mut app.draft
            && index < draft.items.len()
        {
            draft.items.remove(index);
            draft.elements.remove(index);
        }
    }
    render(app);
    app.borrow().view.focus("textarea");
}

fn destination_changed(app: &Shared, event: Event) {
    let Some(index) = target_element(&event)
        .and_then(|t| t.get_attribute("data-index"))
        .and_then(|i| i.parse::<usize>().ok())
    else {
        return;
    };
    {
        let mut app = app.borrow_mut();
        let channel = app
            .draft
            .as_ref()
            .and_then(|d| d.destinations.get(index))
            .map(|o| o.channel.clone());
        app.destination = channel;
        app.failure = None;
    }
    render(app);
}

fn paste(app: &Shared, event: ClipboardEvent) {
    {
        let app = app.borrow();
        if app.picking || app.draft.is_none() || app.sending {
            return;
        }
    }
    let Some(files) = event.clipboard_data().and_then(|data| data.files()) else {
        return;
    };
    let image = (0..files.length())
        .filter_map(|i| files.get(i))
        .find(|file| file.type_().starts_with("image/"));
    if let Some(file) = image {
        event.prevent_default();
        attach(app, file);
    }
}

fn attach(app: &Shared, file: web_sys::File) {
    {
        let mut app = app.borrow_mut();
        if app.sending || app.draft.is_none() {
            return;
        }
        match base::check_image(&file.type_(), file.size()) {
            Ok(()) => match web_sys::Url::create_object_url_with_blob(&file) {
                Ok(url) => {
                    app.image = Some(Image {
                        file,
                        url,
                        upload_key: dom::new_key(),
                        uploaded: None,
                    });
                    app.image_error = None;
                    app.failure = None;
                }
                Err(_) => app.image_error = Some("画像を読めません。"),
            },
            Err(why) => app.image_error = Some(why),
        }
    }
    render(app);
}

/// このタブを撮り、選んだ要素の周りを切り抜いて添える。ブラウザの許可は押した操作の中で求める。
fn shoot(app: &Shared) {
    let started = {
        let mut app = app.borrow_mut();
        if app.sending || app.capturing || !app.can_capture {
            return;
        }
        let Some(elements) = app.draft.as_ref().map(|d| d.elements.clone()) else {
            return;
        };
        match capture::request() {
            Ok(permission) => {
                app.capturing = true;
                app.image_error = None;
                Some((permission, app.options.host.clone(), elements))
            }
            Err(_) => {
                app.image_error = Some("画面を撮れませんでした。");
                None
            }
        }
    };
    render(app);
    let Some((permission, host, elements)) = started else {
        return;
    };
    let app = Rc::clone(app);
    wasm_bindgen_futures::spawn_local(async move {
        let shot = capture::shoot(permission, &host, &elements).await;
        app.borrow_mut().capturing = false;
        match shot {
            Ok(file) => attach(&app, file),
            Err(why) => {
                app.borrow_mut().image_error = Some(why);
                render(&app);
            }
        }
    });
}

fn sendable(app: &App) -> bool {
    let Some(draft) = &app.draft else {
        return false;
    };
    let reachable = draft
        .destinations
        .iter()
        .any(|o| Some(&o.channel) == app.destination.as_ref() && o.unavailable.is_none());
    !app.sending && reachable && !draft.items.is_empty() && !app.view.text.value().trim().is_empty()
}

/// 指示の文を写せるか。送り先に関わらず、要素と指示文があれば写せる。
fn copyable(app: &App) -> bool {
    !app.sending
        && app.draft.as_ref().is_some_and(|d| !d.items.is_empty())
        && !app.view.text.value().trim().is_empty()
}

fn update_sendable(app: &Shared) {
    let mut app = app.borrow_mut();
    if app.copied.take().is_some() {
        app.view.set_copied(None);
    }
    // 届かなかった指示メモの文を直したら、保存したものとは別の中身になる。
    let stale = app.sent.is_none()
        && app
            .saved
            .as_ref()
            .is_some_and(|saved| matches!(saved.issue, IssueState::Idle | IssueState::Failed(_)));
    if stale {
        app.saved = None;
        app.view.hide_issue();
    }
    app.view.set_sendable(sendable(&app), copyable(&app));
}

/// dot に送らずに、AI に渡す文をクリップボードに入れる（ほかのエージェントなどに貼るため）。
/// 文はサービスが dot に送るものと同じ形で、指示メモは作らない。画像は文に入らないので別に貼る。
fn copy(app: &Shared) {
    let text = {
        let app = app.borrow();
        if !copyable(&app) {
            return;
        }
        let Some(draft) = &app.draft else {
            return;
        };
        let pick = UiPick {
            page: draft.page.clone(),
            elements: draft.items.clone(),
            image: None,
        };
        let mut text = deck_api::ui_note_prompt(app.view.text.value().trim(), &pick, None);
        if app.image.is_some() {
            text += "\n\n（画像 1 枚。別に貼ります）";
        }
        text
    };
    match dom::copy_text(&text) {
        dom::Copy::Done(ok) => copied(app, ok),
        dom::Copy::Waiting(promise) => {
            let app = Rc::clone(app);
            wasm_bindgen_futures::spawn_local(async move {
                let ok = wasm_bindgen_futures::JsFuture::from(promise).await.is_ok()
                    || dom::copy_by_selection(&text);
                copied(&app, ok);
            });
        }
    }
}

fn copied(app: &Shared, ok: bool) {
    {
        let mut app = app.borrow_mut();
        if app.draft.is_none() {
            return;
        }
        app.copied = Some(base::copy_message(ok, app.image.is_some()));
    }
    render(app);
}

/// 送るときに使う値。送っている間に画面が動いても変わらないように写しておく。
struct Outgoing {
    base: String,
    owner: ProjectId,
    text: String,
    page: PageContext,
    items: Vec<PickedElement>,
    destination: ChannelRef,
    image: Option<(web_sys::File, IdempotencyKey, Option<PickImageRef>)>,
}

fn send(app: &Shared) {
    let (outgoing, plan) = {
        let mut app = app.borrow_mut();
        if !sendable(&app) {
            return;
        }
        let (Some(draft), Some(destination)) = (&app.draft, &app.destination) else {
            return;
        };
        let outgoing = Outgoing {
            base: app.options.base_url.clone(),
            owner: draft.owner.clone(),
            text: app.view.text.value().trim().to_owned(),
            page: draft.page.clone(),
            items: draft.items.clone(),
            destination: destination.clone(),
            image: app
                .image
                .as_ref()
                .map(|i| (i.file.clone(), i.upload_key.clone(), i.uploaded.clone())),
        };
        let content = serde_json::to_string(&(
            &outgoing.owner,
            &outgoing.text,
            &outgoing.page,
            &outgoing.items,
            &outgoing.destination,
            outgoing.image.as_ref().map(|(_, key, _)| key),
        ))
        .unwrap_or_default();
        let plan = app.memory.plan(&content, dom::new_key);
        app.sending = true;
        app.failure = None;
        (outgoing, plan)
    };
    render(app);
    let app = Rc::clone(app);
    wasm_bindgen_futures::spawn_local(async move {
        let result = deliver(&app, outgoing, plan).await;
        finish(&app, result);
    });
}

async fn deliver(app: &Shared, outgoing: Outgoing, plan: SendPlan) -> Result<UiNote, String> {
    let key = match plan {
        SendPlan::Resend(note, idempotency_key) => {
            let request = ResendUiNoteRequest { idempotency_key };
            return net::resend_note(&outgoing.base, &note, &request).await;
        }
        SendPlan::Create(key) => key,
    };
    let image = match outgoing.image {
        None => None,
        Some((_, _, Some(uploaded))) => Some(uploaded),
        Some((file, upload_key, None)) => {
            let uploaded =
                net::upload_image(&outgoing.base, &outgoing.owner, &upload_key, &file).await?;
            if let Some(image) = &mut app.borrow_mut().image {
                image.uploaded = Some(uploaded.clone());
            }
            Some(uploaded)
        }
    };
    let request = base::create_request(
        key,
        &outgoing.text,
        outgoing.page,
        outgoing.items,
        image,
        outgoing.destination,
    );
    net::create_note(&outgoing.base, &outgoing.owner, &request).await
}

fn finish(app: &Shared, result: Result<UiNote, String>) {
    {
        let mut app = app.borrow_mut();
        app.sending = false;
        let saved = result.as_ref().ok().map(|note| Saved {
            note: note.id.clone(),
            key: dom::new_key(),
            issue: note
                .issue
                .clone()
                .map_or(IssueState::Idle, IssueState::Made),
        });
        match result {
            Ok(note) => match base::delivery_message(&note) {
                Ok((message, link)) => {
                    let href = match &link {
                        SentLink::Dot(project) => (app.options.dot_href)(project),
                        SentLink::Session(session) => (app.options.session_href)(session),
                    };
                    app.memory.clear();
                    discard(&mut app);
                    app.view.text.set_value("");
                    app.sent = Some(Sent {
                        message: message.to_owned(),
                        href,
                        link: link.label(),
                    });
                    app.saved = saved;
                }
                Err(reason) => {
                    app.memory.saved_but_failed(note.id, dom::new_key());
                    app.failure = Some(reason);
                    app.saved = saved;
                }
            },
            Err(error) => app.failure = Some(format!("送れませんでした：{error}")),
        }
    }
    render(app);
    let app = app.borrow();
    app.view.focus(if app.sent.is_some() {
        "[data-ref=\"dot-link\"]"
    } else {
        "[data-act=\"send\"]"
    });
}

/// 保存した指示メモから、dot を通さずに Issue を作る。作ってあればサービスがそれを返す。
fn make_issue(app: &Shared) {
    let (base, note, key) = {
        let mut app = app.borrow_mut();
        let base = app.options.base_url.clone();
        let Some(saved) = &mut app.saved else {
            return;
        };
        if matches!(saved.issue, IssueState::Creating | IssueState::Made(_)) {
            return;
        }
        saved.issue = IssueState::Creating;
        (base, saved.note.clone(), saved.key.clone())
    };
    render(app);
    let app = Rc::clone(app);
    wasm_bindgen_futures::spawn_local(async move {
        let request = CreateUiNoteIssueRequest {
            idempotency_key: key,
        };
        let result = net::create_issue(&base, &note, &request).await;
        if let Some(saved) = app
            .borrow_mut()
            .saved
            .as_mut()
            .filter(|saved| saved.note == note)
        {
            saved.issue = match result.map(|note| note.issue) {
                Ok(Some(issue)) => IssueState::Made(issue),
                Ok(None) => IssueState::Failed("Issue を作れませんでした。".to_owned()),
                Err(error) => IssueState::Failed(format!("Issue を作れませんでした：{error}")),
            };
        }
        render(&app);
    });
}

fn draw_outlines(app: &Shared) {
    let mut app = app.borrow_mut();
    let app = &mut *app;
    // 画面の更新で要素が作り直されたら、セレクタで探し直す。
    let url = dom::href();
    if let Some(draft) = &mut app.draft
        && draft.page.url == url
    {
        for (element, item) in draft.elements.iter_mut().zip(&draft.items) {
            if !element.is_connected()
                && let Ok(Some(found)) = document().query_selector(&item.selector)
            {
                *element = found;
            }
        }
    }
    let mut outlines: Vec<Outline<'_>> = Vec::new();
    if let Some(draft) = &app.draft
        && draft.page.url == url
    {
        outlines.extend(
            draft
                .elements
                .iter()
                .enumerate()
                .map(|(i, element)| Outline {
                    element,
                    number: Some(i + 1),
                }),
        );
    }
    if app.picking
        && let Some(element) = &app.hover
        && !outlines.iter().any(|o| o.element == element)
    {
        outlines.push(Outline {
            element,
            number: None,
        });
    }
    let _ = app.view.draw_outlines(&outlines);
}

/// 企画の名前。画面の側が知らなければ、サービスが返した持ち主の名前か ID。
fn project_name(app: &App, id: &ProjectId) -> String {
    let name = (app.options.names)(id);
    if !name.is_empty() {
        return name;
    }
    app.context
        .as_ref()
        .filter(|c| &c.project == id)
        .and_then(|c| c.project_name.clone())
        .unwrap_or_else(|| id.0.clone())
}

fn render(app: &Shared) {
    let status = {
        let mut app = app.borrow_mut();
        let app = &mut *app;
        let url = dom::href();
        let picking = app.picking;
        let open = !picking && (app.draft.is_some() || app.sent.is_some());
        if let Some(root) = document().document_element() {
            let classes = root.class_list();
            let _ = classes.toggle_with_force(PICKING, picking);
            let _ = classes.toggle_with_force(WITH_PANEL, open);
        }
        let owner = app
            .draft
            .as_ref()
            .map(|d| &d.owner)
            .or(app.context.as_ref().map(|c| &c.project))
            .cloned();
        let owner_name = owner.as_ref().map(|id| project_name(app, id));
        let count = app.draft.as_ref().map_or(0, |d| d.items.len());
        app.view
            .draw_band(picking, count, owner_name.as_deref().unwrap_or_default());
        if open {
            let viewing = (app.options.viewing)()
                .filter(|id| Some(id) != owner.as_ref())
                .map(|id| project_name(app, &id));
            let draft = app.draft.as_ref();
            let add_blocked = draft.and_then(|d| {
                if d.page.url != url {
                    Some("別の画面に移ったので、要素は足せません。")
                } else if app.context.is_none() {
                    Some("この画面では要素を選べません。")
                } else {
                    None
                }
            });
            let model = PanelModel {
                items: draft.map_or(&[], |d| &d.items),
                page: draft.map(|d| &d.page),
                add_blocked,
                image_name: app.image.as_ref().map(|_| "画像を1枚添えます"),
                image_url: app.image.as_ref().map(|i| i.url.as_str()),
                image_error: app.image_error,
                capture: app.can_capture.then_some(app.capturing),
                destinations: draft.map_or(&[], |d| &d.destinations),
                destination: app.destination.as_ref(),
                owner_note: draft
                    .and(owner_name.as_deref())
                    .and_then(|owner| base::owner_note(viewing.as_deref(), owner)),
                sent: app.sent.as_ref(),
                failure: app.failure.as_deref(),
                copied: app.copied,
                issue: app
                    .saved
                    .as_ref()
                    .filter(|_| app.sent.is_some() || app.failure.is_some())
                    .map(|saved| match &saved.issue {
                        IssueState::Idle => IssueRow::Ready { busy: false },
                        IssueState::Creating => IssueRow::Ready { busy: true },
                        IssueState::Made(issue) => IssueRow::Made(issue),
                        IssueState::Failed(why) => IssueRow::Failed(why),
                    }),
                sending: app.sending,
            };
            let _ = app.view.draw_panel(&model);
        }
        if open {
            let _ = app.view.panel.remove_attribute("hidden");
        } else {
            let _ = app.view.panel.set_attribute("hidden", "");
        }
        app.view.set_sendable(sendable(app), copyable(app));
        Status {
            available: app.context.is_some(),
            picking,
        }
    };
    draw_outlines(app);
    (app.borrow().options.on_status)(status);
}
