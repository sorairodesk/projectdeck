//! bot が残した画面の写真を、今の画面のものかと一緒に返す（#1225）。写真は、残したときと同じ形で手で置く。

use std::path::PathBuf;

use sha2::{Digest, Sha256};

use crate::common::*;
use crate::preview::Place;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `index.html` だけが画面のファイルのときの印（`service/screen/photos.rs` の `stamp`）。
fn stamp(html: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(("index.html".len() as u64).to_le_bytes());
    hash.update("index.html");
    hash.update([1]);
    hash.update(Sha256::digest(html));
    hex(&hash.finalize())
}

struct Kept {
    place: Place,
    data: tempfile::TempDir,
}

impl Kept {
    /// `pattern` は、この企画の画面のファイルの形。
    async fn new(pattern: Option<&str>) -> Self {
        let (place, data) = (Place::new().await, tempfile::tempdir().unwrap());
        let project = card_of(&place.h.state().await, 1).track.project;
        let files = pattern.map(|pattern| (project.0, vec![pattern]));
        let files: std::collections::BTreeMap<_, _> = files.into_iter().collect();
        let settings = serde_json::json!({ "chrome": "/nonexistent/chrome", "files": files });
        std::fs::write(data.path().join("screen.json"), settings.to_string()).unwrap();
        let enabled = place
            .h
            .service
            .enable_screen(data.path(), "http://127.0.0.1:1");
        assert_eq!(enabled, Ok(true));
        Kept { place, data }
    }

    fn folder(&self) -> PathBuf {
        let name = hex(&Sha256::digest(self.place.track.0.as_bytes()));
        self.data.path().join("screen-photos").join(&name[..32])
    }

    fn keep(&self, id: &str, files: Option<&str>) {
        let dir = self.folder();
        std::fs::create_dir_all(&dir).unwrap();
        let at: i64 = id.split_once('-').unwrap().0.parse().unwrap();
        let note = serde_json::json!({
            "track": self.place.track, "session": "s", "taken_at": Timestamp::from_unix_secs(at).unwrap(),
            "files": files,
        });
        std::fs::write(dir.join(format!("{id}.json")), note.to_string()).unwrap();
        std::fs::write(dir.join(format!("{id}.png")), format!("png {id}")).unwrap();
    }

    fn write(&self, html: &str) {
        std::fs::write(self.place.dir.join("index.html"), html).unwrap();
    }

    async fn photos(&self) -> TrackPhotos {
        photos(&self.place).await
    }
}

async fn photos(place: &Place) -> TrackPhotos {
    let path = format!("{TRACK_PHOTOS_PATH}?track={}", place.track.0);
    read(place.h.get(&path).await).await
}

/// 幅ごとに新しい1枚を返し、撮ったあとに画面のファイルが変わったかを添える。
#[tokio::test]
async fn photos_are_shown_with_whether_they_are_of_now() {
    let kept = Kept::new(Some("index.html")).await;
    let none = kept.photos().await;
    assert!(none.enabled && none.photos.is_empty());

    kept.write("一");
    kept.keep("1000-pc", Some(&stamp("一")));
    kept.keep("2000-pc", Some(&stamp("一")));
    kept.keep("1500-phone", Some(&stamp("零")));
    // 書いている途中で落ちた残りと、読めないもの。
    std::fs::write(kept.folder().join("3000-pc.png"), "x").unwrap();
    std::fs::write(kept.folder().join("4000-phone.json"), "x").unwrap();
    let shown = |photos: TrackPhotos| {
        let photos = photos.photos.into_iter();
        let photos = photos.map(|p| (p.id, p.width, p.state, p.reason.is_some()));
        photos.collect::<Vec<_>>()
    };
    let old = (
        "1500-phone".into(),
        PhotoWidth::Phone,
        PhotoState::Outdated,
        false,
    );
    let new = |state| ("2000-pc".into(), PhotoWidth::Pc, state, false);
    let found = kept.photos().await;
    assert_eq!(found.photos[0].taken_at.unix_secs(), 2000);
    assert_eq!(shown(found), [new(PhotoState::Current), old.clone()]);
    kept.write("二");
    assert_eq!(shown(kept.photos().await), [new(PhotoState::Outdated), old]);

    let of = |id: &str| format!("{TRACK_PHOTO_PATH}?track={}&id={id}", kept.place.track.0);
    let response = kept.place.h.get(&of("2000-pc")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(
        response.headers()["cross-origin-resource-policy"],
        "same-origin"
    );
    let body = axum::body::to_bytes(response.into_body(), 1024).await;
    assert_eq!(&body.unwrap()[..], b"png 2000-pc");
    for id in [
        "2001-pc",
        "-pc",
        "2000-tablet",
        "..%2F2000-pc",
        "2000-pc.png",
        "",
    ] {
        error(kept.place.h.get(&of(id)).await, ApiErrorKind::NotFound).await;
    }

    // 作業フォルダを片付けたあとも、写真は見られる。
    std::fs::remove_dir_all(&kept.place.dir).unwrap();
    for photo in kept.photos().await.photos {
        assert_eq!(photo.state, PhotoState::Unknown);
        assert!(photo.reason.unwrap().contains("作業フォルダがない"));
    }
    let missing = format!("{TRACK_PHOTOS_PATH}?track=no-such-track");
    error(kept.place.h.get(&missing).await, ApiErrorKind::NotFound).await;
}

/// どれが画面のファイルかを決めていない企画では、今の画面のものかは分からない。道具を渡さない Deck には写真がない。
#[tokio::test]
async fn photos_that_cannot_be_compared_say_why() {
    let kept = Kept::new(None).await;
    kept.keep("1000-pc", None);
    let found = kept.photos().await;
    assert_eq!(found.photos[0].state, PhotoState::Unknown);
    assert!(
        found.photos[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("決めていない")
    );

    let place = Place::new().await;
    let none = photos(&place).await;
    assert!(!none.enabled && none.photos.is_empty());
    let path = format!("{TRACK_PHOTO_PATH}?track={}&id=1000-pc", place.track.0);
    error(place.h.get(&path).await, ApiErrorKind::NotFound).await;
}
