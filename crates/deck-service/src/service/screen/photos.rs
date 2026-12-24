//! bot が残した画面の写真と、それが今の画面のものかを見分ける印（#1225）。
//!
//! - 置き場所は `<data_dir>/screen-photos/<Track>/`。写真（`<時刻>-<幅>.png`）と、そのときの様子
//!   （`<時刻>-<幅>.json`）の組。Track ごと・幅ごとに新しい [`KEPT`] 枚だけを残し、[`OLD`] より前から増えて
//!   いない Track の分は消す。
//! - 印は、画面のファイル（`screen.json` の `files`）の道のりと中身から作る。HEAD や差分では比べない（撮ったあとに
//!   コミットするだけで変わってしまう）。symlink は先の名前だけを見る。submodule と入れ子のリポジトリ、git が
//!   無視しているファイル、UTF-8 でない名前のファイルは見ない。
//! - 写真の中の文字は伏せられない。外へは出さず、Deck の中だけで見せる。

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use deck_api::{PhotoState, PhotoWidth, SessionId, Timestamp, TrackId, TrackPhoto};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::screen::page::{Photo, Width};
use crate::worktree_diff::{self, Opened, Prepared, ReadError};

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
    let patterns = pathspecs(patterns);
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
    let names: BTreeSet<&str> = out
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|name| std::str::from_utf8(name).ok())
        .filter(|name| !name.is_empty())
        .collect();
    let mut seen = false;
    let mut hash = Sha256::new();
    let mut left = READ_MAX;
    for name in names {
        const SLOW: &str =
            "画面のファイルを読むのに時間がかかりすぎる（screen.json の files を絞る）";
        if Instant::now() >= until {
            return Err(SLOW.into());
        }
        let file = root.look(name);
        // 消したものと、同じ名前のフォルダに替えたものは、`git add` するまで一覧に残る。した後と同じになるように
        // 飛ばす。
        let path = worktree.join(name);
        let folder = || fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir());
        if matches!(file, Opened::Missing) || matches!(file, Opened::Other) && folder() {
            continue;
        }
        seen = true;
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        let Opened::File(mut file, _) = file else {
            let link = fs::read_link(&path).unwrap_or_default();
            hash.update([0]);
            hash.update(Sha256::digest(link.as_os_str().as_bytes()));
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
            if Instant::now() >= until {
                return Err(SLOW.into());
            }
            left = left
                .checked_sub(read as u64)
                .ok_or("画面のファイルが大きすぎる（screen.json の files を絞る）")?;
            inner.update(&piece[..read]);
        }
        hash.update([1]);
        hash.update(inner.finalize());
    }
    // 形の書き間違いを、いつも「変わっていない」にしない。
    if !seen {
        return Err("画面のファイルが1つもない（screen.json の files の形を見直す）".into());
    }
    Ok(Stamp {
        head,
        files: Some(hex(&hash.finalize())),
    })
}

/// `worktree` の画面のファイルが、起点（`bases` のうち `HEAD` に一番近いもの）から変わっているか。起点が
/// 分からなければ、変わっていないとみなす。
pub(super) fn changed(
    worktree: &Path,
    bases: &[String],
    patterns: &[String],
    until: Instant,
) -> Result<bool, String> {
    let failed = |error: ReadError| format!("画面の変更を読めない: {}", error.shown);
    let Prepared { git, .. } = worktree_diff::prepare(worktree, until).map_err(failed)?;
    let Some(base) = worktree_diff::pick_base(&git, bases).map_err(failed)? else {
        return Ok(false);
    };
    let patterns = pathspecs(patterns);
    let since = [
        "diff",
        "--name-only",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=dirty",
        &base.merge_base,
        "--",
    ];
    let new = ["ls-files", "--others", "--exclude-standard", "--"];
    for command in [&since[..], &new[..]] {
        let mut arguments = command.to_vec();
        arguments.extend(patterns.iter().map(String::as_str));
        let out = git.run(&arguments).map_err(failed)?;
        if !out.ok() && !out.cut {
            return Err(failed(ReadError::git(out.stderr.trim().to_owned())));
        }
        if !out.stdout.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 画面のファイルの形を、git に渡す形にする。
fn pathspecs(patterns: &[String]) -> Vec<String> {
    patterns
        .iter()
        .map(|pattern| format!(":(top,glob){pattern}"))
        .collect()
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
    /// `files` を作った、画面のファイルの形。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<String>,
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
    tidy(&dir, note.taken_at.unix_secs());
    remove_old(photos, SystemTime::now());
    Ok(())
}

/// `track` の、幅ごとにいちばん新しい写真と、その様子（PC、スマホの順）。
pub(super) fn newest(photos: &Path, track: &TrackId) -> Vec<(PhotoWidth, String, Note)> {
    let dir = folder(photos, track);
    let names: Vec<String> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    let widths = [
        (PhotoWidth::Pc, Width::Pc),
        (PhotoWidth::Phone, Width::Phone),
    ];
    widths
        .into_iter()
        .filter_map(|(shown, width)| {
            let end = format!("-{}", suffix(width));
            names
                .iter()
                .filter_map(|name| {
                    let id = name.strip_suffix(".json")?;
                    id.strip_suffix(&end)?.parse::<i64>().ok()?;
                    let note: Note =
                        serde_json::from_slice(&fs::read(dir.join(name)).ok()?).ok()?;
                    dir.join(format!("{id}.png"))
                        .is_file()
                        .then(|| (shown, id.to_owned(), note))
                })
                .max_by_key(|(_, _, note)| note.taken_at)
        })
        .collect()
}

/// `id` の写真の中身。`id` は要求に書いてあったままのもの。
pub(super) fn read(photos: &Path, track: &TrackId, id: &str) -> io::Result<Vec<u8>> {
    let known = id.split_once('-').is_some_and(|(at, width)| {
        !at.is_empty() && at.bytes().all(|b| b.is_ascii_digit()) && ["pc", "phone"].contains(&width)
    });
    if !known {
        return Err(io::ErrorKind::NotFound.into());
    }
    fs::read(folder(photos, track).join(format!("{id}.png")))
}

/// 写真と比べる、今の様子。
pub(super) struct Now<'a> {
    /// 画面のファイルの形。
    pub patterns: &'a [String],
    /// 「アプリを見る」の worktree の今の様子と、そこで動く作業のセッション。読めなければ、そのわけ。
    pub place: Result<(Stamp, Vec<SessionId>), String>,
}

/// 写真を撮ったときの画面のファイルを、`now` と比べる。
pub(super) fn compare((width, id, note): (PhotoWidth, String, Note), now: &Now<'_>) -> TrackPhoto {
    const UNKNOWN: PhotoState = PhotoState::Unknown;
    let (state, reason) = match &now.place {
        _ if now.patterns.is_empty() => (
            UNKNOWN,
            "どれが画面のファイルかを決めていない。Deck の設定（screen.json の files）で決める",
        ),
        _ if note.patterns != now.patterns => (
            UNKNOWN,
            "撮ったあとに、どれが画面のファイルかの決め方が変わった",
        ),
        Err(why) => (UNKNOWN, why.as_str()),
        Ok((stamp, _)) if stamp.files == note.files => (PhotoState::Current, ""),
        Ok((_, sessions)) if !sessions.contains(&note.session) => (
            UNKNOWN,
            "いま「アプリを見る」で開くものとは別の作業のフォルダで撮った",
        ),
        Ok(_) => (PhotoState::Outdated, ""),
    };
    TrackPhoto {
        id,
        width,
        taken_at: note.taken_at,
        state,
        reason: (!reason.is_empty()).then(|| reason.to_owned()),
    }
}

/// 持ち主だけが読めるファイルとして、途中の形を見せずに書く。
fn write(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.persist(dir.join(name))?;
    Ok(())
}

/// 幅ごとに新しい [`KEPT`] 枚と、その様子だけを残す。`now` は今書いたもの（時計が戻っていても消さない）。
fn tidy(dir: &Path, now: i64) {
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
        taken.sort_unstable_by_key(|at| (*at != now, std::cmp::Reverse(*at)));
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

        // 消す・名前を替えるのも、`git` に伝える前と後で同じ。
        let (a, b) = (root.join("web/src/a.ts"), root.join("web/src/b.ts"));
        fs::write(&b, "b").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "2"]);
        fs::remove_file(&b).unwrap();
        fs::rename(&a, root.join("web/src/c.ts")).unwrap();
        let moved = web();
        assert_ne!(moved, first);
        git(root, &["add", "-A"]);
        assert_eq!(web(), moved);
        git(root, &["commit", "-qm", "3"]);
        assert_eq!(web(), moved);
        fs::rename(root.join("web/src/c.ts"), &a).unwrap();
        // ファイルをフォルダに替えるのも同じ。
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "4"]);
        fs::remove_file(&a).unwrap();
        fs::create_dir(&a).unwrap();
        fs::write(a.join("in.ts"), "").unwrap();
        let folder = web();
        git(root, &["add", "-A"]);
        assert_eq!(web(), folder);
        fs::remove_dir_all(&a).unwrap();
        fs::write(&a, "1").unwrap();

        // 中身・新しいファイル・消すこと・symlink の付け替えでは変わり、戻せば戻る。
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
        for to in ["one", "two"] {
            let _ = fs::remove_file(&b);
            std::os::unix::fs::symlink(to, &b).unwrap();
            changed();
        }
        fs::remove_file(&b).unwrap();
        fs::write(&a, "1").unwrap();
        assert_ne!(web(), first);
        assert_ne!(of(&["web/*.ts"]).files, of(&["web/**"]).files);
        fs::remove_file(root.join("web/a.ts")).unwrap();
        assert_eq!(web(), first);

        // 何にも合わない形は、黙って「変わっていない」にしない。
        let until = Instant::now() + Duration::from_secs(20);
        let error = stamp(root, &["wbe/**".into()], until).unwrap_err();
        assert!(error.contains("1つもない"), "{error}");
        let error = stamp(root, &["web/**".into()], Instant::now()).unwrap_err();
        assert!(error.contains("画面のファイルを読"), "{error}");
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
                patterns: vec!["p".into()],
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
        for at in [97, 98, 99, 100, 101, 102, 103] {
            take("../t", at, Width::Pc);
        }
        let mut want = vec!["1-phone.json".to_owned(), "1-phone.png".to_owned()];
        for at in 99..=103 {
            want.push(format!("{at}-pc.json"));
            want.push(format!("{at}-pc.png"));
        }
        want.sort();
        assert_eq!(names("../t"), want);

        // 時計が戻っていても、今残したものは消さない。
        take("../t", 50, Width::Pc);
        assert!(names("../t").contains(&"50-pc.png".to_owned()));
        assert_eq!(names("../t").len(), want.len());

        take("other", 1, Width::Pc);
        assert_eq!(fs::read_dir(&photos).unwrap().count(), 2);
        remove_old(&photos, SystemTime::now() + OLD / 2);
        assert_eq!(fs::read_dir(&photos).unwrap().count(), 2);
        let old = fs::File::open(folder(&photos, &TrackId("../t".into()))).unwrap();
        old.set_modified(SystemTime::now() - OLD * 2).unwrap();
        take("other", 2, Width::Pc);
        assert_eq!(fs::read_dir(&photos).unwrap().count(), 1);
        assert_eq!(names("other").len(), 4);
    }
}
