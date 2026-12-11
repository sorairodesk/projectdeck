//! egui の画面。二層 Deck、Issue と PR の閲覧、判断待ちへの回答の3画面。
//!
//! 画面は [`Model`] を読んで描き、操作は [`Action`] にためて、描き終えてから適用する。

mod attention;
mod deck;
mod icons;
mod markdown;
mod reading;
pub mod theme;
#[rustfmt::skip]
#[allow(dead_code)]
mod tokens;
mod widgets;

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use deck_api::{
    AttentionAnswer, AttentionId, FetchState, IdempotencyKey, ProjectId, SourceKind, Timestamp,
    WorkRef,
};
use egui::{Align, CentralPanel, Frame, Layout, Margin, Panel, RichText, ScrollArea, Ui};

use crate::model::Model;
use crate::{ConnectionState, DeckClient};
use theme::palette;
use tokens::{space, text};
use widgets::{clock, notice, weak};

/// これより狭い画面では、上の帯を2行にする。
const NARROW: f32 = 560.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Deck,
    Reading,
    Attention,
}

/// 回答欄の下書き。判断待ちごとに持つ。
#[derive(Debug, Default)]
pub struct Draft {
    pub choices: BTreeSet<u32>,
    /// 利用者が選択肢を触ったか。触る前は推奨を選んでおく。
    pub touched: bool,
    pub text: String,
    pub text_mode: bool,
}

/// 画面だけの状態（選んでいるもの、下書き）。
#[derive(Debug, Default)]
pub struct ViewState {
    pub view: View,
    pub project: Option<ProjectId>,
    pub work: Option<WorkRef>,
    pub file: usize,
    pub show_done: bool,
    /// 企画の層で、非アクティブの欄を開いているか。
    pub show_inactive: bool,
    /// アイコンを画面に出す形にしたもの。
    pub icons: icons::Textures,
    pub attention: Option<AttentionId>,
    pub drafts: HashMap<AttentionId, Draft>,
}

enum Action {
    Switch(View),
    Refresh,
    SelectProject(ProjectId),
    CloseProject,
    /// 画面に出す企画のアイコン（版）を取る。
    LoadIcon(ProjectId, String),
    Open(WorkRef),
    CloseWork,
    SelectAttention(AttentionId),
    Answer(AttentionId, AttentionAnswer),
    OpenUrl(String),
}

/// 実行環境（native・WASM・テスト）ごとに違うもの。
pub struct Env {
    pub now: Box<dyn Fn() -> Timestamp>,
    /// 時刻を表示する地域の、UTC からの差（秒）。
    pub utc_offset_secs: i64,
    /// 回答の二重送信を防ぐ鍵を作る。呼ぶたびに違う値を返す。
    pub new_key: Box<dyn FnMut() -> IdempotencyKey>,
}

pub struct DeckApp<C> {
    pub client: C,
    pub model: Model,
    pub state: ViewState,
    env: Env,
    /// 画面の上に出す注意書き（見本のデータを表示しているときなど）。
    pub banner: Option<&'static str>,
}

impl<C: DeckClient> DeckApp<C> {
    pub fn new(client: C, env: Env) -> Self {
        Self {
            client,
            model: Model::default(),
            state: ViewState::default(),
            env,
            banner: None,
        }
    }

    /// 1フレーム分を描く。先に [`theme::install`] を1度呼んでおく。
    pub fn ui(&mut self, ui: &mut Ui) {
        let now = (self.env.now)();
        self.model.update(&mut self.client, now);
        // 取り直しの時刻と「何分前」の表示を進める。
        ui.ctx().request_repaint_after(Duration::from_secs(5));

        let p = palette(ui);
        let mut actions = Vec::new();
        Panel::top("top")
            .frame(
                Frame::new()
                    .fill(p.bar)
                    .inner_margin(Margin::symmetric(space::S6 as i8, space::S4 as i8)),
            )
            .show(ui, |ui| self.top_bar(ui, now, &mut actions));
        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(p.bg)
                    .inner_margin(Margin::symmetric(space::S6 as i8, space::S5 as i8)),
            )
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt(("body", self.state.view as u8))
                    .auto_shrink(false)
                    .show(ui, |ui| self.body(ui, now, &mut actions));
            });
        for action in actions {
            self.apply(ui.ctx(), action, now);
        }
    }

    fn top_bar(&mut self, ui: &mut Ui, now: Timestamp, actions: &mut Vec<Action>) {
        let p = palette(ui);
        let title =
            |ui: &mut Ui| ui.label(RichText::new("PROJECT DECK").size(text::SM).color(p.ink));
        let row = |ui: &mut Ui, add: &mut dyn FnMut(&mut Ui)| {
            let size = egui::vec2(ui.available_width(), 30.0);
            ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), add);
        };
        if ui.available_width() >= NARROW {
            ui.horizontal(|ui| {
                title(ui);
                ui.add_space(space::S4);
                self.tabs(ui, actions);
                row(ui, &mut |ui| {
                    self.fetch_status(ui, now, actions);
                    self.connection_status(ui);
                });
            });
        } else {
            // 狭い幅では、タブを2行目に置く。
            ui.horizontal(|ui| {
                title(ui);
                row(ui, &mut |ui| self.fetch_status(ui, now, actions));
            });
            ui.horizontal_wrapped(|ui| self.tabs(ui, actions));
        }
    }

    fn tabs(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let p = palette(ui);
        let waiting = self
            .model
            .snapshot
            .as_ref()
            .map_or(0, |s| s.attention.len());
        for (view, name) in [
            (View::Deck, "Deck".to_owned()),
            (View::Reading, "Issue と PR".to_owned()),
            (
                View::Attention,
                if waiting > 0 {
                    format!("判断待ち {waiting}")
                } else {
                    "判断待ち".to_owned()
                },
            ),
        ] {
            let on = self.state.view == view;
            let button = egui::Button::selectable(
                on,
                RichText::new(name).color(if on { p.on_select } else { p.ink2 }),
            );
            if ui.add(button).clicked() {
                actions.push(Action::Switch(view));
            }
        }
    }

    /// 右から並べる：更新のボタン、取得中の印、GitHub の最終取得時刻。
    fn fetch_status(&self, ui: &mut Ui, now: Timestamp, actions: &mut Vec<Action>) {
        if ui.button("更新").clicked() {
            actions.push(Action::Refresh);
        }
        if self.model.is_fetching() {
            ui.spinner();
        }
        let github = self.model.snapshot.as_ref().and_then(|s| {
            s.sources
                .iter()
                .find(|source| source.source == SourceKind::GitHub)
        });
        match github.and_then(|s| s.last_success_at) {
            Some(at) => weak(
                ui,
                format!("GitHub {} 取得", clock(at, now, self.env.utc_offset_secs)),
            ),
            None => weak(ui, "GitHub 未取得"),
        }
    }

    /// サービスにつながっているか。まだ結果がなければ何も出さない。
    fn connection_status(&self, ui: &mut Ui) {
        let p = palette(ui);
        let (text, color) = match self.model.connection {
            Some(ConnectionState::Offline { .. }) => ("オフライン", p.amber),
            Some(_) => ("接続", p.green),
            None => return,
        };
        ui.label(RichText::new(text).small().color(color));
        widgets::dot(ui, color, 9.0);
    }

    fn body(&mut self, ui: &mut Ui, now: Timestamp, actions: &mut Vec<Action>) {
        let p = palette(ui);
        let offset = self.env.utc_offset_secs;
        if let Some(text) = self.banner {
            weak(ui, text);
        }
        if let Some(ConnectionState::Offline {
            last_fetched_at, ..
        }) = &self.model.connection
        {
            let shown = match last_fetched_at {
                Some(at) => format!(
                    "{} に取得した内容を表示しています。",
                    clock(*at, now, offset)
                ),
                None => "まだ何も取得できていません。".to_owned(),
            };
            notice(
                ui,
                &format!("オフライン：サービスに届きません。{shown}"),
                p.amber,
                p.amber_bg,
            );
        } else if let Some(error) = &self.model.state_error {
            notice(ui, &format!("取得に失敗しました：{error}"), p.red, p.red_bg);
        }
        if let Some(snapshot) = &self.model.snapshot {
            if let Some(count) = snapshot.sources.iter().find_map(|s| s.held_writes) {
                let unsent = match count {
                    0 => String::new(),
                    count => format!("送っていない変更が {count} 件あります。"),
                };
                notice(
                    ui,
                    &format!("GitHub Projects への書き込みは止めてあります。{unsent}"),
                    p.amber,
                    p.amber_bg,
                );
            }
            for source in snapshot
                .sources
                .iter()
                .filter(|s| s.state == FetchState::Failed)
            {
                let name = match source.source {
                    SourceKind::GitHub => "GitHub の取得",
                    SourceKind::ClaudeCode => "Claude Code の取得",
                    SourceKind::GitHubProjects => "GitHub Projects との同期",
                };
                let last = source.last_success_at.map_or_else(
                    || "まだ取得できていません".to_owned(),
                    |at| format!("{} の内容を表示しています", clock(at, now, offset)),
                );
                notice(
                    ui,
                    &format!(
                        "{name}に失敗しました。{last}。{}",
                        source.message.as_deref().unwrap_or_default()
                    ),
                    p.red,
                    p.red_bg,
                );
            }
        }
        if self.model.snapshot.is_none() && self.state.view != View::Reading {
            if self.model.is_fetching() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    weak(ui, "取得中…");
                });
            }
            return;
        }
        match self.state.view {
            View::Deck => {
                if let Some(snapshot) = &self.model.snapshot {
                    deck::show(
                        ui,
                        snapshot,
                        &self.model.icons,
                        &mut self.state,
                        now,
                        actions,
                    );
                }
            }
            View::Reading => {
                reading::show(ui, &self.model, &mut self.state, now, offset, actions);
            }
            View::Attention => attention::show(ui, &self.model, &mut self.state, now, actions),
        }
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action, now: Timestamp) {
        match action {
            Action::Switch(view) => self.state.view = view,
            Action::Refresh => {
                // 手元の表示はすぐ取り直し、GitHub の取得が終わったらもう一度取り直す。
                self.model.refresh(&mut self.client, now);
                self.model.refresh_sources(&mut self.client);
                if self.state.view == View::Reading
                    && let Some(work) = &self.state.work
                {
                    self.model.open_work(&mut self.client, work);
                }
            }
            Action::SelectProject(id) => self.state.project = Some(id),
            Action::CloseProject => self.state.project = None,
            Action::LoadIcon(project, version) => {
                self.model.load_icon(&mut self.client, project, version);
            }
            Action::Open(work) => self.open_work(work),
            Action::CloseWork => self.state.work = None,
            Action::SelectAttention(id) => self.state.attention = Some(id),
            Action::Answer(id, answer) => {
                self.model
                    .answer(&mut self.client, &id, answer, &mut self.env.new_key);
            }
            Action::OpenUrl(url) => {
                // サービスが返した URL をそのまま開かない。GitHub の https だけ開く。
                if url.starts_with("https://github.com/") {
                    ctx.open_url(egui::OpenUrl::new_tab(url));
                }
            }
        }
        ctx.request_repaint();
    }

    pub fn open_work(&mut self, work: WorkRef) {
        self.model.open_work(&mut self.client, &work);
        self.state.view = View::Reading;
        self.state.work = Some(work);
        self.state.file = 0;
    }
}

#[cfg(test)]
mod tests {
    //! 画面を headless で描き、表示される文字を確かめる。

    use egui::{Context, RawInput, Rect, Shape, pos2, vec2};

    use super::*;
    use crate::demo::{DemoClient, reading_work};
    use crate::fake::FakeDeckClient;
    use crate::{ClientError, ClientResponse, StateFetch};

    fn now() -> Timestamp {
        Timestamp::parse_rfc3339("2026-12-01T09:30:00Z").unwrap()
    }

    fn env() -> Env {
        Env {
            now: Box::new(now),
            utc_offset_secs: 0,
            new_key: Box::new(|| IdempotencyKey("k".into())),
        }
    }

    fn collect(shape: &Shape, text: &mut String) {
        match shape {
            Shape::Text(t) => {
                text.push_str(t.galley.text());
                text.push('\n');
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, text)),
            _ => {}
        }
    }

    /// 数フレーム描いて、最後のフレームの文字をまとめて返す。
    fn render<C: DeckClient>(app: &mut DeckApp<C>, width: f32) -> String {
        let context = Context::default();
        theme::install(&context);
        let mut text = String::new();
        for _ in 0..3 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 1600.0))),
                ..Default::default()
            };
            let mut output = context.run_ui(input, |ui| app.ui(ui));
            // 描画しないので、フォントの画像の更新は捨てる。
            output.textures_delta.clear();
            text.clear();
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut text);
            }
        }
        text
    }

    /// 最後のフレームで描いた文字の矩形。
    fn rects<C: DeckClient>(app: &mut DeckApp<C>, width: f32) -> Vec<(String, Rect)> {
        let context = Context::default();
        theme::install(&context);
        let mut found = Vec::new();
        for _ in 0..3 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 760.0))),
                ..Default::default()
            };
            let mut output = context.run_ui(input, |ui| app.ui(ui));
            output.textures_delta.clear();
            found = output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    Shape::Text(t) => Some((
                        t.galley.text().to_owned(),
                        t.galley.rect.translate(t.pos.to_vec2()),
                    )),
                    _ => None,
                })
                .collect();
        }
        found
    }

    #[test]
    fn narrow_top_bar_does_not_overlap_and_buttons_stay_near_the_form() {
        let mut app = demo();
        let found = rects(&mut app, 390.0);
        let top: Vec<_> = found.iter().filter(|(_, r)| r.min.y < 70.0).collect();
        assert!(top.len() >= 5, "{top:?}");
        for (i, (a, ra)) in top.iter().enumerate() {
            assert!(ra.max.x <= 390.0, "{a:?} がはみ出す");
            for (b, rb) in &top[i + 1..] {
                assert!(!ra.intersects(*rb), "{a:?} と {b:?} が重なる");
            }
        }
        app.state.view = View::Attention;
        let found = rects(&mut app, 1240.0);
        let allow = found.iter().find(|(t, _)| t == "許可").unwrap().1;
        assert!(allow.max.y < 380.0, "{allow:?}");
    }

    /// 権限の確認を開き、許可のボタンをポインターで押すか、Tab でフォーカスを移して
    /// Enter と Space を押して、送った回答を返す。
    fn press_allow(keyboard: bool) -> Vec<AttentionAnswer> {
        use egui::{Event, Key, Modifiers, PointerButton};

        let mut client = FakeDeckClient::default();
        client
            .responses
            .push_back(Ok(ClientResponse::State(StateFetch::Changed(Box::new(
                crate::demo::snapshot(now()),
            )))));
        let mut app = DeckApp::new(client, env());
        app.state.view = View::Attention;
        let context = Context::default();
        theme::install(&context);
        let frame = |app: &mut DeckApp<FakeDeckClient>, events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 760.0))),
                events,
                ..Default::default()
            };
            let mut output = context.run_ui(input, |ui| app.ui(ui));
            output.textures_delta.clear();
            output
        };
        let key = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&mut app, vec![]);
        let output = frame(&mut app, vec![]);
        let center = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                Shape::Text(t) if t.galley.text() == "許可" => {
                    Some(t.galley.rect.translate(t.pos.to_vec2()).center())
                }
                _ => None,
            })
            .expect("許可のボタンがある");
        if keyboard {
            let on_allow = || {
                context
                    .memory(|m| m.focused())
                    .and_then(|id| context.read_response(id))
                    .is_some_and(|r| r.rect.contains(center))
            };
            let mut reached = false;
            for _ in 0..20 {
                frame(&mut app, vec![key(Key::Tab)]);
                frame(&mut app, vec![]);
                if on_allow() {
                    reached = true;
                    frame(&mut app, vec![key(Key::Enter)]);
                    frame(&mut app, vec![key(Key::Space)]);
                    frame(&mut app, vec![]);
                    break;
                }
            }
            assert!(reached, "許可にフォーカスが移らず、確かめられていない");
        } else {
            let button = |pressed| Event::PointerButton {
                pos: center,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame(&mut app, vec![Event::PointerMoved(center)]);
            frame(&mut app, vec![button(true)]);
            frame(&mut app, vec![button(false)]);
            frame(&mut app, vec![]);
        }
        app.client
            .sent
            .iter()
            .filter_map(|(_, request)| match request {
                crate::ClientRequest::AnswerAttention { request, .. } => {
                    Some(request.answer.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn allow_is_sent_by_pointer_only_and_never_remembered() {
        assert_eq!(
            press_allow(false),
            vec![AttentionAnswer::Allow(deck_api::AllowAnswer {
                remember: false,
                edited_input: None,
                edited_risk: None,
            })]
        );
        assert_eq!(press_allow(true), vec![]);
        let mut app = demo();
        app.state.view = View::Attention;
        assert!(!render(&mut app, 1240.0).contains("以後も許可"));
    }

    fn demo() -> DeckApp<DemoClient> {
        DeckApp::new(DemoClient::new(now), env())
    }

    #[track_caller]
    fn assert_shows(text: &str, parts: &[&str]) {
        for part in parts {
            assert!(text.contains(part), "{part:?} がない:\n{text}");
        }
    }

    #[test]
    fn deck_shows_columns_cards_and_hides_done() {
        let mut app = demo();
        // 最初は企画の層で、作業は出さない。
        let projects = render(&mut app, 1240.0);
        assert_shows(&projects, &["Projects", "植物観察ログ", "判断待ち"]);
        assert!(!projects.contains("記録に写真を複数枚付ける"));
        app.state.project = Some(ProjectId("plant-log".into()));
        let text = render(&mut app, 1240.0);
        assert_shows(
            &text,
            &[
                "← Projects",
                "植物観察ログ",
                "WIP",
                "記録に写真を複数枚付ける",
                "Claude・回答待ち",
                "Draft #19",
                "判断待ち 3",
            ],
        );
        assert!(!text.contains("観察の記録を保存する"));
        app.state.show_done = true;
        assert_shows(&render(&mut app, 1240.0), &["観察の記録を保存する"]);
        // 狭い幅でも描ける。
        render(&mut app, 390.0);
    }

    #[test]
    fn projects_are_split_into_active_and_collapsed_inactive() {
        let mut app = demo();
        let text = render(&mut app, 1240.0);
        assert_shows(&text, &["Active", "植物観察ログ", "非アクティブ 1"]);
        assert!(!text.contains("WIP"));
        assert!(!text.contains("古い試作"));
        app.state.show_inactive = true;
        assert_shows(&render(&mut app, 1240.0), &["古い試作"]);
        render(&mut app, 390.0);
    }

    #[test]
    fn project_icon_is_fetched_and_replaces_the_initial() {
        let mut snapshot = crate::demo::snapshot(now());
        snapshot.projects.truncate(1);
        snapshot.projects[0].icon_version = Some("v1".into());
        let initial: String = snapshot.projects[0].name.chars().take(1).collect();
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(32, 32)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let mut client = FakeDeckClient::default();
        client
            .responses
            .push_back(Ok(ClientResponse::State(StateFetch::Changed(Box::new(
                snapshot,
            )))));
        let mut app = DeckApp::new(client, env());
        let before = render(&mut app, 900.0);
        assert!(before.lines().any(|line| line == initial), "{before}");
        let icon = app
            .client
            .sent
            .iter()
            .find_map(|(id, request)| {
                matches!(request, crate::ClientRequest::GetProjectIcon { .. }).then_some(*id)
            })
            .expect("アイコンを取る");
        app.client
            .push(icon, Ok(ClientResponse::ProjectIcon(png.into_inner())));
        let after = render(&mut app, 900.0);
        // 頭文字の代わりに画像を出す。
        assert!(!after.lines().any(|line| line == initial), "{after}");
        assert!(app.state.icons.is_loaded("v1"));
    }

    #[test]
    fn reading_shows_issue_and_pr_diff() {
        let mut app = demo();
        app.open_work(reading_work());
        for width in [1240.0, 500.0] {
            assert_shows(
                &render(&mut app, width),
                &[
                    "季節ごとの一覧を追加する",
                    "受入条件",
                    "PR #16",
                    "head 3fa9c21",
                    "src/ui/season.rs",
                    "+pub enum Season {",
                ],
            );
        }
    }

    #[test]
    fn attention_shows_each_kind_and_closes_after_answer() {
        let mut app = demo();
        app.state.view = View::Attention;
        assert_shows(
            &render(&mut app, 1240.0),
            &["権限の確認", "Bash", "許可", "拒否"],
        );
        app.state.attention = Some(AttentionId("att-decision".into()));
        assert_shows(
            &render(&mut app, 1240.0),
            &["推奨", "この案で回答", "文章で答える"],
        );
        app.model.answer(
            &mut app.client,
            &AttentionId("att-decision".into()),
            AttentionAnswer::Choice(deck_api::ChoiceAnswer {
                indexes: vec![0],
                edits: None,
            }),
            || IdempotencyKey("k".into()),
        );
        assert_shows(
            &render(&mut app, 500.0),
            &["回答を送りました", "判断待ち 2"],
        );
    }

    #[test]
    fn shows_loading_offline_and_failures() {
        let mut app = DeckApp::new(FakeDeckClient::default(), env());
        assert_shows(&render(&mut app, 900.0), &["取得中…"]);

        let mut client = FakeDeckClient::default();
        client
            .responses
            .push_back(Err(ClientError::Offline("切断".into())));
        let mut app = DeckApp::new(client, env());
        assert_shows(&render(&mut app, 900.0), &["オフライン"]);

        // tests/fixtures/api/ の見本。取得元の失敗と、省略された権限の確認がある。
        let state =
            serde_json::from_str(include_str!("../../tests/fixtures/api/state_snapshot.json"))
                .unwrap();
        let mut client = FakeDeckClient::default();
        client
            .responses
            .push_back(Ok(ClientResponse::State(StateFetch::Changed(Box::new(
                state,
            )))));
        let mut app = DeckApp::new(client, env());
        assert_shows(
            &render(&mut app, 900.0),
            &["Claude Code の取得に失敗しました"],
        );
        let first = app
            .model
            .snapshot
            .as_ref()
            .map(|s| s.works[0].work.project.clone());
        app.state.project = first;
        assert_shows(&render(&mut app, 900.0), &["段0：Cargo workspace"]);
        app.state.view = View::Attention;
        assert_shows(&render(&mut app, 900.0), &["ここでは許可できません"]);
    }
}
