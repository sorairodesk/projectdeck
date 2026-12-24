//! bot が残した、作っているアプリの画面の写真（#1225）。看板の Preview のカードと、「アプリを見る」の画面で見せる。
//! 文は [`crate::preview::photo_text`]。サービスは画面のファイルを読んで比べるので、欄を開いたときだけ読む。

use std::collections::BTreeMap;

use deck_api::{PhotoWidth, TrackId, TrackPhoto, TrackPhotos};
use leptos::prelude::*;

use crate::client;
use crate::preview::{photo_name, photo_text};
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::spawn_local;
use crate::view::time::{now, utc_offset_secs};

/// 読んだ写真の一覧。看板のカードは観測が届くたびに作り直されるので、カードの外に置く。
#[derive(Clone, Copy)]
pub struct PhotosIndex {
    found: RwSignal<BTreeMap<String, Result<TrackPhotos, String>>>,
    /// 欄を開いているカードの Track。
    opened: StoredValue<Vec<String>>,
}

impl PhotosIndex {
    pub fn new() -> Self {
        PhotosIndex {
            found: RwSignal::new(BTreeMap::new()),
            opened: StoredValue::new(Vec::new()),
        }
    }

    /// 読み直す。読めるまでは、前のものを出しておく。
    pub fn read(self, track: TrackId) {
        spawn_local(async move {
            let found = client::fetch_track_photos(&track).await;
            let found = found.map_err(|error| format!("写真を取得できません：{error}"));
            self.found.try_update(|all| all.insert(track.0, found));
        });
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
    view! { <ScreenPhotos index=index track=TrackId(track) in_card=true /> }.into_any()
}

/// 写真を並べて、いつのどの画面のものかを添える。
#[component]
pub fn ScreenPhotos(
    index: PhotosIndex,
    track: TrackId,
    /// カードの欄か。欄は自分で開くものなので、写真のないわけも出す。
    #[prop(optional)]
    in_card: bool,
) -> impl IntoView {
    let key = track.0.clone();
    move || {
        let found = index.found.with(|all| all.get(&key).cloned());
        match found {
            None => in_card
                .then(|| view! { <p class="weak">"読み込み中…"</p> })
                .into_any(),
            Some(Err(error)) => {
                view! { <Notice kind=NoticeKind::Error>{error}</Notice> }.into_any()
            }
            Some(Ok(found)) if !found.enabled => in_card
                .then(|| view! { <p class="weak">"この Deck では、bot に画面を開く道具を渡していません。"</p> })
                .into_any(),
            Some(Ok(found)) if found.photos.is_empty() => {
                view! { <p class="weak">"bot が撮った画面の写真は、まだありません。"</p> }.into_any()
            }
            Some(Ok(found)) => shots(found).into_any(),
        }
    }
}

fn shots(found: TrackPhotos) -> impl IntoView {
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
    let line = |photo: &TrackPhoto| {
        let text = photo_text(photo, now(), utc_offset_secs());
        view! { <li>{text}</li> }
    };
    view! {
        <div class="screen-photos" data-ui="screen-photos">
            <div class="screen-photo-row">{photos.iter().map(picture).collect_view()}</div>
            <ul class="screen-photo-lines">{photos.iter().map(line).collect_view()}</ul>
            <p class="hint">"bot が撮った写真です。最後の確認はアプリで。"</p>
        </div>
    }
}
