//! Track ごとの、作っているアプリのプレビュー（dev server）の API（#102 の2段目）。起動・見張り・停止の
//! 仕組みは [`crate::workspace::preview`]。ここは、Track からどの worktree で動かすかを決め、承認を
//! 確かめ、状態と出力を画面に返せる形にする。
//!
//! - worktree は、Track（か、つないだ Issue）に紐づいた作業用のセッションの作業フォルダ。使えるのは変更
//!   （diff）と同じ、サービスの PC の、Deck の置き場所の中のものだけ（[`Service::work_dir`]）。複数あれば、
//!   プレビューが動いているもの、終わっていないセッションのもの、新しいもの、の順に選ぶ。
//! - 始める要求はポートが開くのを待たない。
//! - 出力は、伏字にしてから切り詰める（先に切ると、秘密の途中で切れて形で見つけられなくなる）。
//! - Deck を止めるときは、このサービスが始めたものを止める（[`Service::stop_previews`]）。

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::workspace::preview::{self, End, Readiness, State};

use super::*;

/// 出力の最後を返すために、ファイルの終わりから読む長さ。返す長さより十分に長くして、読み始めの位置に
/// またがる秘密（複数の行の秘密鍵など）が、返す範囲に入らないようにする。
const LOG_READ_BYTES: u64 = 128 * 1024;

/// このサービスが始めたプレビューの worktree。始めるあいだは鍵を持ったままにして、同じ Track の2つの
/// 要求が別の worktree で始めたり、止めている途中に始めたりしないようにする。ほかのロックを持たずに取る。
#[derive(Default)]
pub(super) struct Previews(Mutex<BTreeSet<PathBuf>>);

impl Service {
    /// Track のプレビューの様子（[`PREVIEW_PATH`]）。
    pub fn track_preview(&self, track: &TrackId) -> Result<TrackPreview, ApiError> {
        let dirs = self.preview_dirs(track)?;
        Ok(shown(track, &dirs[0]))
    }

    /// Track のプレビューを始める（[`PREVIEW_START_PATH`]）。ポートが開くのは待たない。
    pub fn start_track_preview(&self, track: &TrackId) -> Result<TrackPreview, ApiError> {
        let mut started = lock(&self.previews.0);
        // 止めるほう（`stop_previews`）は印を立ててから鍵を取るので、ここを抜けたものは必ず止められる。
        if self.stopping.load(Ordering::SeqCst) || self.draining() {
            return Err(conflict(
                "Deck の版の切り替えか停止の途中なので、プレビューは始めない。終わってからやり直す",
            ));
        }
        let dir = self.preview_dirs(track)?.swap_remove(0);
        match preview::readiness(&dir) {
            Readiness::Approved => {}
            Readiness::Missing => {
                return Err(conflict(
                    "作業の worktree の .deck/hooks.json に preview（dev server のコマンド）が書いてない",
                ));
            }
            Readiness::Unreadable(error) => return Err(conflict(error)),
            Readiness::Unapproved => {
                return Err(api_error(
                    ApiErrorKind::Forbidden,
                    "プレビューのコマンドの承認が要る。判断待ちに出ている .deck/hooks.json の問いで承認してから始める\
                     （問いが出ていなければ、この作業のセッションを新しく始めると出る）",
                ));
            }
        }
        self.start_preview(&dir).map_err(conflict)?;
        let now = shown(track, &dir);
        started.insert(dir);
        Ok(now)
    }

    /// Track のプレビューを止める（[`PREVIEW_STOP_PATH`]）。終わるまで待つ。
    pub fn stop_track_preview(&self, track: &TrackId) -> Result<TrackPreview, ApiError> {
        let dirs = self.preview_dirs(track)?;
        for dir in &dirs {
            self.stop_preview(dir);
        }
        Ok(shown(track, &dirs[0]))
    }

    /// Track のプレビューを使っている印（[`PREVIEW_TOUCH_PATH`]）。
    pub fn touch_track_preview(&self, track: &TrackId) -> Result<TrackPreview, ApiError> {
        let dirs = self.preview_dirs(track)?;
        preview::touch(&dirs[0]);
        Ok(shown(track, &dirs[0]))
    }

    /// Track のプレビューの出力の最後（[`PREVIEW_LOG_PATH`]）。
    pub fn track_preview_log(&self, track: &TrackId) -> Result<TrackPreviewLog, ApiError> {
        let dirs = self.preview_dirs(track)?;
        let live = is_live(&dirs[0]);
        let tail = match preview::log_file(&dirs[0], self.mcp_calls.data_dir()) {
            Some(file) => read_tail(&file, LOG_READ_BYTES).map_err(|error| {
                eprintln!("deck-service: {} を読めない: {error}", file.display());
                internal("プレビューの出力を読めない")
            })?,
            None => None,
        };
        let (text, truncated) = tail.map_or_else(Default::default, |(text, cut)| {
            let (text, dropped) = shown_log(&text, live, PREVIEW_LOG_MAX_BYTES);
            (text, cut || dropped)
        });
        Ok(TrackPreviewLog {
            track: track.clone(),
            text,
            truncated,
        })
    }

    /// このサービスが始めたプレビューをすべて止める（[`Service::shutdown`]）。1つずつ待つと長くなるので、
    /// 並べて止める。
    pub(super) fn stop_previews(&self) {
        let dirs = std::mem::take(&mut *lock(&self.previews.0));
        std::thread::scope(|scope| {
            for dir in &dirs {
                scope.spawn(|| preview::stop_started(dir));
            }
        });
    }

    /// Track のプレビューを動かす worktree（実体のパス）。先頭が選んだもの。1つ以上ある。
    fn preview_dirs(&self, id: &TrackId) -> Result<Vec<PathBuf>, ApiError> {
        let mut sessions: Vec<AgentSession> = {
            let inner = lock(&self.inner);
            let state = inner.store.state()?;
            let track = tracks::stored_track(&state, id)?;
            let ids = tracks::track_session_ids(track, &state.bindings);
            state
                .sessions
                .iter()
                .filter(|s| ids.contains(&s.id))
                .filter(|s| s.role == Some(SessionRole::Work))
                .filter(|s| matches!(s.ownership, Ownership::Owned(_)))
                .cloned()
                .collect()
        };
        sessions.sort_by_key(|s| {
            let started = s.started_at.map(|at| at.unix_secs());
            (is_ended(s.state), Reverse(started), s.id.0.clone())
        });
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut refused = None;
        for session in &sessions {
            match self.work_dir(&session.id, "プレビューを動かせる") {
                Ok((dir, _)) if dirs.contains(&dir) => {}
                Ok((dir, _)) => dirs.push(dir),
                Err(error) => {
                    refused.get_or_insert(error);
                }
            }
        }
        // 並べ替えは順を保つので、動いているものだけが前に出る。
        dirs.sort_by_key(|dir| !is_live(dir));
        if dirs.is_empty() {
            return Err(refused.unwrap_or_else(|| {
                api_error(
                    ApiErrorKind::NotFound,
                    "この Track の作業の worktree がない（作業を始めると作られる）",
                )
            }));
        }
        Ok(dirs)
    }
}

fn is_live(dir: &Path) -> bool {
    preview::status(dir).is_some_and(|status| !matches!(status.state, State::Ended(_)))
}

/// worktree `dir` の今の様子を、画面に返す形にする。
fn shown(track: &TrackId, dir: &Path) -> TrackPreview {
    let (state, reason) = match preview::status(dir).map(|status| status.state) {
        None | Some(State::Ended(End::Stopped)) => (PreviewState::Stopped, None),
        Some(State::Starting) => (PreviewState::Starting, None),
        Some(State::Ready) => (PreviewState::Running, None),
        Some(State::Ended(why @ End::Idle)) => (PreviewState::Stopped, Some(why)),
        Some(State::Ended(why)) => (PreviewState::Failed, Some(why)),
    };
    TrackPreview {
        track: track.clone(),
        state,
        approval: match preview::readiness(dir) {
            Readiness::Missing => PreviewApproval::Missing,
            Readiness::Unreadable(_) => PreviewApproval::Unreadable,
            Readiness::Unapproved => PreviewApproval::Needed,
            Readiness::Approved => PreviewApproval::Approved,
        },
        reason: reason.map(|why| shown_message(&why.to_string())),
    }
}

/// ファイルの終わりの `max` バイトと、その前を省いたか。ファイルがなければ `None`。
fn read_tail(file: &Path, max: u64) -> std::io::Result<Option<(String, bool)>> {
    let mut file = match File::open(file) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let start = file.metadata()?.len().saturating_sub(max);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes)?;
    Ok(Some((
        String::from_utf8_lossy(&bytes).into_owned(),
        start > 0,
    )))
}

/// 出力を画面に返す形にして、最後の `max` バイトまでにする。前を省いたら `true`。
///
/// 端末の飾り（色など）は、秘密の頭にくっつくと形で見つけられなくなるので、伏せる前に外す。動いている
/// あいだ（`live`）は、書いている途中の最後の行を出さない（秘密の途中までしか届いていないことがある）。
fn shown_log(text: &str, live: bool, max: usize) -> (String, bool) {
    let mut text = without_escapes(text);
    if live {
        text.truncate(text.rfind('\n').map_or(0, |at| at + 1));
    }
    let text = crate::redact::redacted(&text);
    if text.len() <= max {
        return (text, false);
    }
    let cut = (text.len() - max..=text.len())
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or(text.len());
    // 行の途中からは始めない（1行が長すぎるときは、そのまま途中から）。
    let cut = match text[cut..].find('\n') {
        Some(at) if cut + at + 1 < text.len() => cut + at + 1,
        _ => cut,
    };
    (text[cut..].to_string(), true)
}

/// 端末のエスケープシーケンスと、改行・タブのほかの制御文字を外す。行の頭へ戻る印（`\r`）は改行にする。
fn without_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI（色・カーソル）：終わりの文字（`@`〜`~`）まで。
                Some('[') => {
                    chars.by_ref().find(|c| ('@'..='~').contains(c));
                }
                // OSC（題・リンク）：BEL か ST（ESC と `\`）まで。閉じていなければ、行の終わりまで。
                Some(']') => {
                    while let Some(c) = chars.next_if(|c| *c != '\n') {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token() -> String {
        format!("ghp_{}", "a1B2c3D4e5F6".repeat(3))
    }

    /// 出力の秘密は伏せる。色の印が頭にくっついていても、切り詰める位置にかかっていても伏せる。
    #[test]
    fn the_log_is_redacted_before_it_is_cut() {
        let token = token();
        let (text, cut) = shown_log(&format!("key \u{1b}[32m{token}\u{1b}[39m\n"), false, 1024);
        assert!(!cut);
        assert!(
            text.contains("伏字") && !text.contains(&token[..10]),
            "{text}"
        );
        assert!(!text.contains('\u{1b}'));

        // どこで切っても、秘密の続きは出ない。
        let long = format!("{}\nTOKEN={token}\nend\n", "x".repeat(200));
        for max in 1..long.len() {
            let (text, _) = shown_log(&long, false, max);
            assert!(text.len() <= max);
            assert!(!text.contains(&token[token.len() - 8..]), "{max}: {text}");
        }
    }

    /// 動いているあいだは、書いている途中の行を出さない。終わったら最後まで出す。
    #[test]
    fn an_unfinished_line_waits_while_it_runs() {
        let token = token();
        let half = format!("ready\nTOKEN={}", &token[..12]);
        assert_eq!(shown_log(&half, true, 1024).0, "ready\n");
        assert_eq!(shown_log("half", true, 1024).0, "");
        assert_eq!(shown_log("ready\nbye", false, 1024).0, "ready\nbye");
    }

    #[test]
    fn terminal_escapes_are_removed() {
        assert_eq!(
            without_escapes(
                "\u{1b}[1;32mok\u{1b}[0m\r\n10%\r20%\n\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{1b}\\\u{8}\n"
            ),
            "ok\n10%\n20%\nlink\n"
        );
        assert_eq!(without_escapes("a\u{1b}]open\nb"), "a\nb");
        assert_eq!(without_escapes("a\u{1b}"), "a");
    }

    #[test]
    fn only_the_end_of_a_long_file_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("log");
        assert_eq!(read_tail(&file, 10).unwrap(), None);
        std::fs::write(&file, "0123456789abc").unwrap();
        assert_eq!(
            read_tail(&file, 5).unwrap(),
            Some(("89abc".to_string(), true))
        );
        assert_eq!(
            read_tail(&file, 13).unwrap(),
            Some(("0123456789abc".to_string(), false))
        );
    }
}
