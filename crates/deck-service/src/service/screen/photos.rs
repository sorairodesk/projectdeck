//! bot が残した画面の写真と、それが今の画面のものかを見分ける印（#1225）。
//!
//! - 置き場所は `<data_dir>/screen-photos/<Track>/`。写真（`<時刻>-<幅>.png`）と、そのときの様子
//!   （`<時刻>-<幅>.json`）の組。Track ごと・幅ごとに新しい [`KEPT`] 枚だけを残し、[`OLD`] より前から増えて
//!   いない Track の分は消す。
//! - 印は、画面のファイル（`screen.json` の `files`）の道のりと中身から作る。HEAD や差分では比べない（撮ったあとに
//!   コミットするだけで変わってしまう）。
//! - 写真の中の文字は伏せられない。外へは出さず、Deck の中だけで見せる。

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use deck_api::{SessionId, Timestamp, TrackId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::screen::page::{Photo, Width};
use crate::worktree_diff::{self, Prepared, ReadError};

/// 幅ごとに残す枚数。
const KEPT: usize = 5;
/// 新しい写真が増えないまま、これだけたった Track の分は消す。
const OLD: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// 印を作るために読む、画面のファイルの大きさの合計の上限。
const READ_MAX: u64 = 256 * 1024 * 1024;

/// worktree の、ある時の画面のファイル。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Stamp {
    /// 今のコミット。まだなければ `None`。
    pub head: Option<String>,
    /// 画面のファイルの印。どれが画面のファイルかを決めていなければ `None`。
    pub files: Option<String>,
}

/// `worktree` の今の様子を、`until` までに読む。`patterns` は画面のファイルの形（空なら、決めていない）。
pub(super) fn stamp(worktree: &Path, patterns: &[String], until: Instant) -> Result<Stamp, String> {
    let failed = |error: ReadError| {
        eprintln!(
            "deck-service: 画面のファイルを読めない: {}: {}",
            error.shown, error.detail
        );
        format!("画面のファイルを読めない: {}", error.shown)
    };
    let Prepared { git, root } = worktree_diff::prepare(worktree, until).map_err(failed)?;
    let head = git
        .run(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .map_err(failed)?;
    let head = head
        .ok()
        .then(|| String::from_utf8_lossy(&head.stdout).trim().to_owned());
    if patterns.is_empty() {
        return Ok(Stamp { head, files: None });
    }
    let patterns: Vec<String> = patterns
        .iter()
        .map(|pattern| format!(":(top,glob){pattern}"))
        .collect();
    let mut arguments = vec![
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
        "--",
    ];
    arguments.extend(patterns.iter().map(String::as_str));
    let out = git.run(&arguments).map_err(failed)?;
    if out.cut {
        return Err("画面のファイルが多すぎる（screen.json の files を絞る）".into());
    }
    if !out.ok() {
        let why = format!("git ls-files: {}", out.stderr.trim());
        return Err(failed(ReadError::git(why)));
    }
    // マージの衝突の途中では、同じファイルが段ごとに並ぶ。
    let names: std::collections::BTreeSet<&[u8]> = out
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .collect();
    let mut hash = Sha256::new();
    let mut left = READ_MAX;
    for name in names {
        // 消したもの・symlink・UTF-8 でない名前は、開けないことだけを入れる。
        let file = std::str::from_utf8(name)
            .ok()
            .and_then(|name| root.open_file(name));
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        let Some((mut file, _)) = file else {
            hash.update([0]);
            continue;
        };
        let mut inner = Sha256::new();
        let mut piece = [0; 64 * 1024];
        loop {
            let read = file
                .read(&mut piece)
                .map_err(|error| format!("画面のファイルを読めない: {error}"))?;
            if read == 0 {
                break;
            }
            left = left
                .checked_sub(read as u64)
                .filter(|_| Instant::now() < until)
                .ok_or("画面のファイルが大きすぎる（screen.json の files を絞る）")?;
            inner.update(&piece[..read]);
        }
        hash.update([1]);
        hash.update(inner.finalize());
    }
    Ok(Stamp {
        head,
        files: Some(hex(&hash.finalize())),
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 写真に添えて残すもの。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Note {
    pub track: TrackId,
    pub session: SessionId,
    pub taken_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<String>,
}

/// 写真の名前に付ける幅。
fn suffix(width: Width) -> &'static str {
    match width {
        Width::Pc => "pc",
        Width::Phone => "phone",
    }
}

/// `track` の写真のフォルダ。Track の ID は、どんな文字でも入りうるので、そのままは使わない。
pub(super) fn folder(photos: &Path, track: &TrackId) -> PathBuf {
    photos.join(&hex(&Sha256::digest(track.0.as_bytes()))[..32])
}

/// 写真を残し、古いものを消す。同時には呼ばない。
pub(super) fn keep(photos: &Path, photo: &Photo, note: &Note) -> io::Result<()> {
    super::make_private(photos)?;
    let dir = folder(photos, &note.track);
    super::make_private(&dir)?;
    let name = format!("{}-{}", note.taken_at.unix_secs(), suffix(photo.width));
    // 様子のほうを後に書く。写真だけのものは、書いている途中で落ちた残りとして扱う。
    write(&dir, &format!("{name}.png"), &photo.png)?;
    write(&dir, &format!("{name}.json"), &serde_json::to_vec(note)?)?;
    tidy(&dir);
    remove_old(photos, SystemTime::now());
    Ok(())
}

/// 持ち主だけが読めるファイルとして、途中の形を見せずに書く。
fn write(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.persist(dir.join(name))?;
    Ok(())
}

/// 幅ごとに新しい [`KEPT`] 枚と、その様子だけを残す。
fn tidy(dir: &Path) {
    let names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    let mut stay: Vec<String> = Vec::new();
    for width in [Width::Pc, Width::Phone] {
        let end = format!("-{}.json", suffix(width));
        let mut taken: Vec<i64> = names
            .iter()
            .filter_map(|name| name.strip_suffix(&end)?.parse().ok())
            .collect();
        taken.sort_unstable_by(|a, b| b.cmp(a));
        for at in taken.into_iter().take(KEPT) {
            stay.push(format!("{at}{end}"));
            stay.push(format!("{at}-{}.png", suffix(width)));
        }
    }
    for name in names.iter().filter(|name| !stay.contains(name)) {
        let _ = fs::remove_file(dir.join(name));
    }
}

/// `now` から見て古い Track のフォルダを消す（フォルダの時刻は、中のものが増えるか減ると新しくなる）。
fn remove_old(photos: &Path, now: SystemTime) {
    for entry in fs::read_dir(photos).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age > OLD));
        if old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let done = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    /// 印は、画面のファイルの名前か中身が変わったときだけ変わる。
    #[test]
    fn the_stamp_follows_the_files_of_the_screen() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        fs::create_dir_all(root.join("web/src")).unwrap();
        fs::write(root.join("web/src/a.ts"), "1").unwrap();
        fs::write(root.join(".gitignore"), "web/src/skip\n").unwrap();
        let of = |patterns: &[&str]| {
            let patterns: Vec<String> = patterns.iter().map(|p| (*p).to_owned()).collect();
            stamp(root, &patterns, Instant::now() + Duration::from_secs(20)).unwrap()
        };
        let web = || of(&["web/**"]).files.unwrap();
        // まだコミットがなく、git に入れていないファイルも数える。
        let first = of(&["web/**"]);
        assert_eq!(first.head, None);
        let first = first.files.unwrap();

        // 画面のファイルでないもの・無視しているもの・コミットでは変わらない。
        fs::write(root.join("readme.md"), "x").unwrap();
        fs::write(root.join("web/src/skip"), "x").unwrap();
        assert_eq!(web(), first);
        git(root, &["add", "-A"]);
        assert_eq!(web(), first);
        git(root, &["commit", "-qm", "1"]);
        assert_eq!(web(), first);
        assert!(of(&[]).head.is_some_and(|head| head.len() == 40));
        assert_eq!(of(&[]).files, None);

        // 中身・新しいファイル・消すこと・名前を替えることでは変わり、戻せば戻る。
        let (a, b) = (root.join("web/src/a.ts"), root.join("web/src/b.ts"));
        let mut seen = vec![first.clone()];
        let mut changed = || {
            let now = web();
            assert!(!seen.contains(&now));
            seen.push(now);
        };
        fs::write(&a, "2").unwrap();
        changed();
        fs::write(&b, "").unwrap();
        changed();
        fs::remove_file(&a).unwrap();
        changed();
        fs::remove_file(&b).unwrap();
        fs::write(root.join("web/a.ts"), "1").unwrap();
        changed();
        fs::remove_file(root.join("web/a.ts")).unwrap();
        fs::write(&a, "1").unwrap();
        assert_eq!(web(), first);
        assert_ne!(of(&["web/*.ts"]).files, Some(first));
    }

    /// 幅ごとに新しいものだけが残り、書きかけの残りと、長く増えていない Track の分は消える。
    #[test]
    fn only_new_photos_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        let take = |track: &str, at: i64, width: Width| {
            let photo = Photo {
                png: at.to_string().into_bytes(),
                width,
            };
            let note = Note {
                track: TrackId(track.into()),
                session: SessionId("s".into()),
                taken_at: Timestamp::from_unix_secs(at).unwrap(),
                head: None,
                files: Some("f".into()),
            };
            keep(&photos, &photo, &note).unwrap();
        };
        let names = |track: &str| {
            let dir = folder(&photos, &TrackId(track.into()));
            let mut names: Vec<String> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        take("../t", 1, Width::Phone);
        let left = folder(&photos, &TrackId("../t".into())).join("5-pc.png");
        fs::write(&left, "").unwrap();
        for at in [98, 99, 100, 101, 102, 103, 97] {
            take("../t", at, Width::Pc);
        }
        let mut want = vec!["1-phone.json".to_owned(), "1-phone.png".to_owned()];
        for at in 99..=103 {
            want.push(format!("{at}-pc.json"));
            want.push(format!("{at}-pc.png"));
        }
        want.sort();
        assert_eq!(names("../t"), want);

        take("other", 1, Width::Pc);
        assert_eq!(fs::read_dir(&photos).unwrap().count(), 2);
        remove_old(&photos, SystemTime::now() + OLD / 2);
        assert_eq!(fs::read_dir(&photos).unwrap().count(), 2);
        remove_old(&photos, SystemTime::now() + OLD * 2);
        assert_eq!(fs::read_dir(&photos).unwrap().count(), 0);
    }
}
