//! ローカルの画面に常に出す native の窓。Web の閲覧窓口と同じ画面（[`DeckApp`]）を、
//! サービスの API を呼ぶだけで動かす。書き込む先も範囲も Web 版と同じで、この窓は何も持たない。
//!
//! 使い方: `deck-window [サービスの根の URL]`（省くと `PROJECT_DECK_URL`、それもなければ `http://127.0.0.1:18765`）

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use deck_api::{IdempotencyKey, Timestamp};
use deck_ui::native::HttpClient;
use deck_ui::ui::{DeckApp, Env, theme};

struct App {
    deck: DeckApp<HttpClient>,
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.deck.ui(ui);
    }
}

fn unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `date +%z`（`+0900`）から、UTC からの差を秒で読む。読めなければ 0。
fn local_offset_secs() -> i64 {
    let parse = |text: &str| -> Option<i64> {
        let text = text.trim();
        let sign = match text.as_bytes().first()? {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let hours: i64 = text.get(1..3)?.parse().ok()?;
        let minutes: i64 = text.get(3..5)?.parse().ok()?;
        Some(sign * (hours * 3600 + minutes * 60))
    };
    Command::new("date")
        .arg("+%z")
        .output()
        .ok()
        .and_then(|o| parse(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(0)
}

fn env() -> Env {
    let count = AtomicU32::new(0);
    Env {
        now: Box::new(|| {
            Timestamp::from_unix_secs(unix_secs()).expect("現在時刻は RFC 3339 の範囲内")
        }),
        utc_offset_secs: local_offset_secs(),
        new_key: Box::new(move || {
            let n = count.fetch_add(1, Ordering::Relaxed) + 1;
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            IdempotencyKey(format!("window-{}-{nanos:x}-{n}", std::process::id()))
        }),
    }
}

/// egui の既定のフォントには日本語がないので、入っていれば Noto Sans CJK（JP）を後ろに足す。
fn install_japanese_font(context: &egui::Context) {
    const PATHS: [&str; 2] = [
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    ];
    let Some(bytes) = PATHS.iter().find_map(|path| std::fs::read(path).ok()) else {
        eprintln!("日本語のフォントが見つからない。文字が表示されない");
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    // ttc の先頭の書体は JP。
    fonts.font_data.insert(
        "japanese".to_owned(),
        Arc::new(egui::FontData::from_owned(bytes)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("japanese".to_owned());
    }
    context.set_fonts(fonts);
}

fn window_icon() -> Arc<egui::viewport::IconData> {
    let bytes = include_bytes!("../../assets/icon.png");
    let image = image::load_from_memory(bytes).expect("window icon PNG");
    let rgba = image.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    Arc::new(egui::viewport::IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result {
    let base = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("PROJECT_DECK_URL").ok())
        .unwrap_or_else(|| "http://127.0.0.1:18765".to_owned());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Project Deck")
            .with_app_id("project-deck")
            .with_icon(window_icon())
            .with_maximized(true),
        ..Default::default()
    };
    eframe::run_native(
        "Project Deck",
        options,
        Box::new(move |cc| {
            install_japanese_font(&cc.egui_ctx);
            theme::install(&cc.egui_ctx);
            let context = cc.egui_ctx.clone();
            let client = HttpClient::new(base, Arc::new(move || context.request_repaint()));
            Ok(Box::new(App {
                deck: DeckApp::new(client, env()),
            }))
        }),
    )
}
