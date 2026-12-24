//! bot が残した、作っているアプリの画面の写真（#1225）。看板の Preview のカードと、「アプリを見る」の画面で見せる。
//! 文は [`crate::preview::photo_lines`]。サービスは画面のファイルを読んで比べるので、欄を開いたときだけ読む。

use std::collections::BTreeMap;

use deck_api::{PhotoWidth, Timestamp, TrackId, TrackPhoto, TrackPhotos};
use leptos::prelude::*;

use crate::browser;
use crate::cards;
use crate::client;
use crate::preview::{photo_lines, photo_name};
use crate::view::minute;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{effect, spawn_local};
use crate::view::time::{now, utc_offset_secs};

/// 読んだばかりのものを、欄の作り直しのたびには読まない間（秒）。
const FRESH_SECS: i64 = 10;

/// 読んだ写真の一覧。看板のカードは観測が届くたびに作り直されるので、カードの外に置く。
#[derive(Clone, Copy)]
pub struct PhotosIndex {
    found: RwSignal<BTreeMap<String, Found>>,
    /// Track ごとの、最後に頼んだ番号と時刻（この端末の時計）。
    asked: StoredValue<BTreeMap<String, (u32, i64)>>,
    /// 欄を開いているカードの Track。
    opened: StoredValue<Vec<String>>,
}

#[derive(Clone, Default)]
struct Found {
    /// 最後に読めたものと、読めた時刻。
    photos: Option<(TrackPhotos, Timestamp)>,
    /// そのあと読み直せなかったわけ。
    error: Option<String>,
}

impl PhotosIndex {
    pub fn new() -> Self {
        PhotosIndex {
            found: RwSignal::new(BTreeMap::new()),
            asked: StoredValue::new(BTreeMap::new()),
            opened: StoredValue::new(Vec::new()),
        }
    }

    /// 読み直す。読めるまでは、前のものを出しておく。
    fn read(self, track: TrackId) {
        let at = now().unix_secs();
        let turn = self.asked.try_update_value(|asked| {
            let last = asked.entry(track.0.clone()).or_default();
            *last = (last.0 + 1, at);
            last.0
        });
        spawn_local(async move {
            let answer = client::fetch_track_photos(&track).await;
            // 比べるのに時間がかかり、返事の順は入れ替わる。最後に頼んだものだけを見せる。
            let latest = |asked: &BTreeMap<_, (u32, i64)>| asked.get(&track.0).map(|last| last.0);
            if self.asked.try_with_value(latest).flatten() != turn {
                return;
            }
            self.found.try_update(|all| {
                let found = all.entry(track.0).or_default();
                match answer {
                    Ok(photos) => {
                        *found = Found {
                            photos: Some((photos, now())),
                            error: None,
                        }
                    }
                    Err(error) => found.error = Some(format!("写真を取得できません：{error}")),
                }
            });
        });
    }

    /// 読んだばかりでなければ、読み直す。
    fn refresh(self, track: &TrackId) {
        let last = self
            .asked
            .with_value(|asked| asked.get(&track.0).map(|last| last.1));
        // 時計が戻ったときは読む。
        let fresh = last.is_some_and(|at| (0..FRESH_SECS).contains(&(now().unix_secs() - at)));
        if !fresh {
            self.read(track.clone());
        }
    }
}

/// 作業の詳細の「画面の写真」。初めて開いたときに読む。
#[component]
pub fn TrackPhotosPanel(track: String) -> impl IntoView {
    let index = use_context::<PhotosIndex>();
    let key = track.clone();
    let opened = index.is_some_and(|index| index.opened.with_value(|ids| ids.contains(&track)));
    let shown = RwSignal::new(opened);
    let track = StoredValue::new(track);
    let toggle = move |ev: leptos::ev::Event| {
        let open = event_target::<leptos::web_sys::HtmlElement>(&ev).has_attribute("open");
        // `open` を付けて作った欄でも `toggle` が届く。変わっていなければ何もしない。
        if shown.get_untracked() == open {
            return;
        }
        if let Some(index) = index {
            let id = track.get_value();
            index.opened.update_value(|ids| {
                ids.retain(|other| *other != id);
                if open {
                    ids.push(id.clone());
                }
            });
            if open {
                index.read(TrackId(id));
            }
        }
        shown.set(open);
    };
    view! {
        <details class="fold" data-ui="track-photos" data-ui-key=key open=opened on:toggle=toggle>
            <summary>"画面の写真（bot が撮ったもの）"</summary>
            {move || index.filter(|_| shown.get()).map(|index| view! {
                <Suspense fallback=|| view! { <p class="weak">"読み込み中…"</p> }>
                    {Suspend::new(panel_body(index, track.get_value()))}
                </Suspense>
            })}
        </details>
    }
}

/// 欄の中身。看板を開くのに要らないので、WASM を分けるビルドでは別の WASM に置く（#520）。
#[cfg_attr(feature = "split", lazy)]
async fn panel_body(index: PhotosIndex, track: String) -> AnyView {
    view! { <ScreenPhotos index=index track=TrackId(track) shown=true in_card=true /> }.into_any()
}

/// 写真を並べて、いつのどの画面のものかを添える。見えているあいだは、1分ごとに読み直す。
#[component]
pub fn ScreenPhotos(
    index: PhotosIndex,
    track: TrackId,
    #[prop(into)] shown: Signal<bool>,
    /// カードの欄か。欄は自分で開くものなので、写真のないわけも出す。
    #[prop(optional)]
    in_card: bool,
) -> impl IntoView {
    let key = track.0.clone();
    let minute = minute::local();
    // 隠していたタブに戻ったときは、次の分を待たない。
    let returned = RwSignal::new(());
    let seen = window_event_listener(leptos::ev::visibilitychange, move |_| returned.set(()));
    on_cleanup(move || seen.remove());
    effect(move |_| {
        minute.track();
        returned.track();
        if shown.get() && browser::is_visible() {
            index.refresh(&track);
        }
    });
    move || {
        let found = index.found.with(|all| all.get(&key).cloned());
        let Found { photos, error } = found.unwrap_or_default();
        let empty = |text: &'static str| view! { <p class="weak">{text}</p> }.into_any();
        let body = match photos {
            None if in_card && error.is_none() => empty("読み込み中…"),
            None => ().into_any(),
            Some((found, _)) if !found.enabled && in_card => {
                empty("この Deck では、bot に画面を開く道具を渡していません。")
            }
            Some((found, _)) if !found.enabled => ().into_any(),
            Some((found, _)) if found.photos.is_empty() => {
                empty("bot が撮った画面の写真は、まだありません。")
            }
            Some((found, at)) => shots(found, at).into_any(),
        };
        view! {
            {body}
            {error.map(|error| view! { <Notice kind=NoticeKind::Error>{error}</Notice> })}
        }
    }
}

/// `at` に確かめた写真。
fn shots(found: TrackPhotos, at: Timestamp) -> impl IntoView {
    let TrackPhotos { track, photos, .. } = found;
    let picture = |photo: &TrackPhoto| {
        let src = client::track_photo_url(&track, &photo.id);
        let href = src.clone();
        let (class, width, height) = match photo.width {
            PhotoWidth::Pc => ("screen-photo pc", "1280", "800"),
            PhotoWidth::Phone => ("screen-photo phone", "390", "844"),
        };
        let name = photo_name(photo.width);
        view! {
            <a class=class href=href target="_blank" rel="noopener" title="大きく見る">
                <img src=src alt=format!("{name}の画面の写真") width=width height=height loading="lazy" />
            </a>
        }
    };
    let offset = utc_offset_secs();
    let lines = photo_lines(&photos, at, offset);
    let checked = cards::clock(at, at, offset);
    view! {
        <div class="screen-photos" data-ui="screen-photos">
            <div class="screen-photo-row">{photos.iter().map(picture).collect_view()}</div>
            <ul class="screen-photo-lines">
                {lines.into_iter().map(|line| view! { <li>{line}</li> }).collect_view()}
            </ul>
            <p class="hint">{format!("{checked} に確かめました。bot が撮った写真です。最後の確認はアプリで。")}</p>
        </div>
    }
}
