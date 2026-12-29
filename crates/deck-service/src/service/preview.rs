//! Track ごとの、作っているアプリのプレビュー（dev server）の API（#102 の2段目）。起動・見張り・停止の
//! 仕組みは [`crate::workspace::preview`]。ここは、Track からどの worktree で動かすかを決め、承認を
//! 確かめ、状態と出力を画面に返せる形にする。
//!
//! - worktree は、Track（か、つないだ Issue）に紐づいた作業用のセッションの作業フォルダ。使えるのは変更
//!   （diff）と同じ、サービスの PC の、Deck の置き場所の中のものだけ（[`Service::work_dir`]）。複数あれば
//!   [`Dirs`] のとおりに選ぶ。
//! - 始める要求はポートが開くのを待たない。
//! - 出力は、伏字にしてから切り詰める（先に切ると、秘密の途中で切れて形で見つけられなくなる）。
//! - Deck を止めるときは、このサービスが始めたものを止める（[`Service::stop_previews`]）。

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::PreviewConfig;
use crate::preview_proxy::{ENTER_PATH, Gate, Grant, TICKET_SECS};
use crate::workspace::preview::{self, End, Readiness, State};

use super::*;

/// 出力の最後を返すために、ファイルの終わりから読む長さ。端末の飾りを外すと短くなるので、返す長さより
/// 長く読む。
const LOG_READ_BYTES: u64 = 128 * 1024;

/// このサービスが始めたプレビュー。
#[derive(Default)]
pub(super) struct Previews {
    /// 始めた worktree。始めるあいだは鍵を持ったままにして、同じ Track の2つの要求が別の worktree で
    /// 始めたり、Deck が止まり始めたあとに始めたりしないようにする。様子を読む要求は取らない。
    started: Mutex<BTreeSet<PathBuf>>,
    /// Track ごとの、最後に始めた worktree。持ったままほかのロックは取らない。
    last: Mutex<HashMap<TrackId, PathBuf>>,
    /// Deck を通して見る入口の設定。なければ見られない。
    proxy: OnceLock<PreviewConfig>,
    /// 入口が待ち受けているか。
    listening: AtomicBool,
    /// 入口の切符と Cookie。
    gate: Gate,
}

/// 入口が中継する先（[`Service::visit_preview`]）。
pub(crate) enum PreviewTarget {
    /// 動いている。dev server のポート。
    Ready(u16),
    Starting,
    Stopped,
}

/// Track の作業の worktree（どれも実体のパス）。
struct Dirs {
    /// 次に始める所：動いているもの、終わっていないセッションのもの、新しいもの、の順。
    start: PathBuf,
    /// 様子と出力を見せる所：動いているもの、最後に始めたもの、なければ `start`。
    view: PathBuf,
    all: Vec<PathBuf>,
    /// どのセッションがどこで動くか（セッションが言うままの作業フォルダと、実体のパス）。
    owners: Vec<(SessionId, String, PathBuf)>,
}

/// ソースを読む worktree（[`Service::preview_source_place`]）。
pub(super) struct SourcePlace {
    /// 実体のパス。
    pub dir: PathBuf,
    /// 同じ場所の、セッションが言うままのパス。
    pub names: Vec<String>,
    pub sessions: Vec<SessionId>,
}

impl Service {
    /// Track のプレビューの様子（[`PREVIEW_PATH`]）。
    pub fn track_preview(&self, track: &TrackId) -> Result<TrackPreview, ApiError> {
        Ok(self.shown(track, &self.preview_dirs(track)?))
    }

    /// Deck を通して見る入口（[`crate::preview_router`]）を使う。1回だけ呼べる。
    pub fn enable_preview_proxy(&self, config: PreviewConfig) -> Result<(), String> {
        self.previews
            .proxy
            .set(config)
            .map_err(|_| "プレビューの入口はもう設定してある".to_string())
    }

    pub(crate) fn preview_proxy(&self) -> Option<&PreviewConfig> {
        self.previews.proxy.get()
    }

    /// `origin` が、作っているアプリを中継する入口のものか。中のページは Deck の外の人が書いた部品も含む
    /// ので、企画の mod に書いてあっても、UI pick の例外（トークンなし、別のオリジンからの書き込み）に
    /// 入れない。
    pub(crate) fn is_preview_origin(&self, origin: &str) -> bool {
        self.preview_proxy()
            .is_some_and(|config| config.may_be_origin(origin))
    }

    /// 入口が待ち受けを始めた・止まった。待ち受けていないあいだは切符を出さない（ほかのプロセスが持つ
    /// ポートへ、切符と Cookie を送らせない）。
    pub fn set_preview_listening(&self, listening: bool) {
        self.previews.listening.store(listening, Ordering::SeqCst);
    }

    pub(crate) fn preview_gate(&self) -> &Gate {
        &self.previews.gate
    }

    /// 入口の切符を作る（[`PREVIEW_OPEN_PATH`]）。`deck_origin` は、Deck を開いているオリジン。
    pub fn open_track_preview(
        &self,
        track: &TrackId,
        deck_origin: &str,
    ) -> Result<PreviewOpening, ApiError> {
        let dirs = self.preview_dirs(track)?;
        let Some(config) = self.preview_proxy() else {
            return Err(conflict(
                "この Deck には、プレビューを見る入口の設定（config.json の preview）がない",
            ));
        };
        if !self.shown(track, &dirs).viewable {
            return Err(conflict(
                "プレビューが動いていないか、入口がまだ待ち受けていない。始めてから開く",
            ));
        }
        let origin = config.origin_for(deck_origin);
        let ticket = self
            .previews
            .gate
            .ticket(Grant {
                worktree: dirs.view,
                deck_origin: deck_origin.to_owned(),
                https: origin.starts_with("https://"),
            })
            .map_err(|error| {
                eprintln!("deck-service: プレビューの切符を作れない: {error}");
                internal("プレビューの切符を作れない")
            })?;
        Ok(PreviewOpening {
            url: format!("{origin}{ENTER_PATH}?ticket={ticket}"),
            expires_secs: TICKET_SECS,
        })
    }

    /// 入口に要求が来た。使っている印を付けて、中継する先を返す。
    pub(crate) fn visit_preview(&self, worktree: &Path) -> PreviewTarget {
        preview::touch(worktree);
        match preview::status(worktree) {
            Some(status) if status.state == State::Ready => PreviewTarget::Ready(status.port),
            Some(status) if status.state == State::Starting => PreviewTarget::Starting,
            _ => PreviewTarget::Stopped,
        }
    }

    /// Track のプレビューを始める（[`PREVIEW_START_PATH`]）。ポートが開くのは待たない（前のものがまだ
    /// 止まりきっていなければ、それが止まるまでの数秒だけ待つ）。
    pub fn start_track_preview(&self, track: &TrackId) -> Result<TrackPreview, ApiError> {
        let mut started = self.preview_starts()?;
        let dir = self.preview_dirs(track)?.start;
        self.start_preview_in(&mut started, &dir)?;
        lock(&self.previews.last).insert(track.clone(), dir);
        Ok(self.shown(track, &self.preview_dirs(track)?))
    }

    /// `worktree`（実体のパス）のプレビューを始める。bot が自分の作業の画面を開くときに使う（#1225）。Track の
    /// ほかの作業のものは選ばない。もう動いていれば今のものを返す。
    pub(super) fn start_worktree_preview(
        &self,
        worktree: &Path,
    ) -> Result<preview::Status, ApiError> {
        let mut started = self.preview_starts()?;
        self.start_preview_in(&mut started, worktree)
    }

    /// 始めてよいときの鍵。始め終わるまで持つ。
    fn preview_starts(&self) -> Result<MutexGuard<'_, BTreeSet<PathBuf>>, ApiError> {
        let started = lock(&self.previews.started);
        // 止めるほう（`stop_previews`）は印を立ててから鍵を取るので、ここを抜けたものは必ず止められる。
        if self.stopping.load(Ordering::SeqCst) || self.draining() {
            return Err(conflict(
                "Deck の版の切り替えか停止の途中なので、プレビューは始めない。終わってからやり直す",
            ));
        }
        Ok(started)
    }

    /// 承認を確かめて始め、Deck を止めるときに止めるものとして覚える。
    fn start_preview_in(
        &self,
        started: &mut BTreeSet<PathBuf>,
        dir: &Path,
    ) -> Result<preview::Status, ApiError> {
        self.ensure_reclaimed(dir)?;
        self.ensure_dir_not_restoring(&dir.to_string_lossy())?;
        match preview::readiness(dir) {
            Readiness::Approved => {}
            Readiness::Missing => {
                return Err(conflict(
                    "作業の worktree の .deck/hooks.json に preview（dev server のコマンド）が書いてない",
                ));
            }
            Readiness::Unreadable(error) => return Err(conflict(crate::redact::redacted(&error))),
            Readiness::Unapproved => {
                return Err(api_error(
                    ApiErrorKind::Forbidden,
                    "プレビューのコマンドの承認が要る。判断待ちに出ている .deck/hooks.json の問いで承認してから始める\
                     （問いが出ていなければ、この作業のセッションを新しく始めると出る）",
                ));
            }
        }
        let status = self
            .start_preview(dir)
            .map_err(|error| conflict(crate::redact::redacted(&error)))?;
        started.insert(dir.to_path_buf());
        Ok(status)
    }

    /// Track のプレビューを止める（[`PREVIEW_STOP_PATH`]）。終わるまで待つ。
    pub fn stop_track_preview(&self, track: &TrackId) -> Result<TrackPreview, ApiError> {
        let dirs = self.preview_dirs(track)?;
        for dir in &dirs.all {
            self.stop_preview(dir);
        }
        Ok(self.shown(track, &dirs))
    }

    /// Track のプレビューを使っている印（[`PREVIEW_TOUCH_PATH`]）。
    pub fn touch_track_preview(&self, track: &TrackId) -> Result<TrackPreview, ApiError> {
        let dirs = self.preview_dirs(track)?;
        preview::touch(&dirs.view);
        Ok(self.shown(track, &dirs))
    }

    /// Track のプレビューの出力の最後（[`PREVIEW_LOG_PATH`]）。
    pub fn track_preview_log(&self, track: &TrackId) -> Result<TrackPreviewLog, ApiError> {
        let dir = self.preview_dirs(track)?.view;
        let (text, truncated) =
            self.preview_output(&dir, PREVIEW_LOG_MAX_BYTES)
                .map_err(|error| {
                    eprintln!("deck-service: プレビューの出力を読めない: {error}");
                    internal("プレビューの出力を読めない")
                })?;
        Ok(TrackPreviewLog {
            track: track.clone(),
            text,
            truncated,
        })
    }

    /// `worktree` のプレビューの出力の、伏せ終えた最後の `max` バイトまでと、前を省いたか。
    pub(super) fn preview_output(
        &self,
        worktree: &Path,
        max: usize,
    ) -> std::io::Result<(String, bool)> {
        let tail = match preview::log_file(worktree, self.mcp_calls.data_dir()) {
            Some(file) => read_tail(&file, LOG_READ_BYTES)?,
            None => None,
        };
        Ok(tail.map_or_else(Default::default, |(text, cut)| {
            let (text, dropped) = shown_log(&text, cut, max);
            (text, cut || dropped)
        }))
    }

    /// このサービスが始めたプレビューをすべて止める（[`Service::shutdown`]）。1つずつ待つと長くなるので、
    /// 並べて止める。
    pub(super) fn stop_previews(&self) {
        let dirs = std::mem::take(&mut *lock(&self.previews.started));
        std::thread::scope(|scope| {
            for dir in &dirs {
                scope.spawn(|| preview::stop_started(dir));
            }
        });
    }

    /// Track のプレビューを動かす worktree。1つもなければ、わけを返す。
    fn preview_dirs(&self, id: &TrackId) -> Result<Dirs, ApiError> {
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
        let mut owners = Vec::new();
        let mut refused = None;
        for session in &sessions {
            match self.work_dir(&session.id, "プレビューを動かせる") {
                Ok((dir, _)) => {
                    let said = session.cwd.clone().unwrap_or_default();
                    owners.push((session.id.clone(), said, dir.clone()));
                    if !dirs.contains(&dir) {
                        dirs.push(dir);
                    }
                }
                Err(error) => {
                    refused.get_or_insert(error);
                }
            }
        }
        // 並べ替えは順を保つので、動いているものだけが前に出る。
        dirs.sort_by_key(|dir| !is_live(dir));
        let Some(start) = dirs.first().cloned() else {
            return Err(refused.unwrap_or_else(|| {
                api_error(
                    ApiErrorKind::NotFound,
                    "この Track の作業の worktree がない（作業を始めると作られる）",
                )
            }));
        };
        let last = lock(&self.previews.last).get(id).cloned();
        let view = last
            .filter(|last| !is_live(&start) && dirs.contains(last))
            .unwrap_or_else(|| start.clone());
        Ok(Dirs {
            start,
            view,
            all: dirs,
            owners,
        })
    }

    /// 選んだ要素のソースを探す worktree。様子を見せているものと同じ。
    pub(super) fn preview_source_place(&self, track: &TrackId) -> Result<SourcePlace, ApiError> {
        let Dirs { view, owners, .. } = self.preview_dirs(track)?;
        let (sessions, names) = owners
            .into_iter()
            .filter(|(_, _, dir)| *dir == view)
            .map(|(session, said, _)| (session, said))
            .unzip();
        Ok(SourcePlace {
            dir: view,
            names,
            sessions,
        })
    }

    /// 今の様子を、画面に返す形にする。承認は、次に始める所のもの。
    fn shown(&self, track: &TrackId, dirs: &Dirs) -> TrackPreview {
        let (state, reason) = match preview::status(&dirs.view).map(|status| status.state) {
            None | Some(State::Ended(End::Stopped)) => (PreviewState::Stopped, None),
            Some(State::Starting) => (PreviewState::Starting, None),
            Some(State::Ready) => (PreviewState::Running, None),
            Some(State::Ended(why @ End::Idle)) => (PreviewState::Stopped, Some(why)),
            Some(State::Ended(why)) => (PreviewState::Failed, Some(why)),
        };
        TrackPreview {
            track: track.clone(),
            state,
            approval: match preview::readiness(&dirs.start) {
                Readiness::Missing => PreviewApproval::Missing,
                Readiness::Unreadable(_) => PreviewApproval::Unreadable,
                Readiness::Unapproved => PreviewApproval::Needed,
                Readiness::Approved => PreviewApproval::Approved,
            },
            reason: reason.map(|why| shown_message(&why.to_string())),
            viewable: matches!(state, PreviewState::Starting | PreviewState::Running)
                && self.previews.listening.load(Ordering::SeqCst),
        }
    }
}

fn is_live(dir: &Path) -> bool {
    preview::status(dir).is_some_and(|status| !matches!(status.state, State::Ended(_)))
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

/// 外した端末の飾りの跡に、伏せ終わるまで置く目印。元の文の NUL も制御文字として外すので、紛れない。
const MARK: char = '\0';

/// 出力（ファイルの前を省いて読んだら `cut`）を画面に返す形にして、最後の `max` バイトまでにする。前を
/// 省いたら `true`。
///
/// 改行で終わっていなければ、最後の語を `…` にする（書いている途中で、秘密の途中までしか届いていないことが
/// ある）。前を省いて読んだときは、秘密の途中から始まりうるので、最初の行と、頭のない秘密鍵の続きを捨てる。
fn shown_log(text: &str, cut: bool, max: usize) -> (String, bool) {
    let mut text = mark_escapes(&notes_on_their_own_lines(text));
    if cut {
        text.drain(..text.find('\n').map_or(text.len(), |at| at + 1));
        text.drain(..headless_key_end(&text));
    }
    if !text.is_empty() && !text.ends_with('\n') {
        let word = text.rfind(char::is_whitespace).map_or(0, |at| {
            at + text[at..].chars().next().map_or(1, char::len_utf8)
        });
        text.truncate(word);
        text.push('…');
    }
    let text = redact_marked(&text);
    if text.len() <= max {
        return (text, false);
    }
    let from = (text.len() - max..=text.len())
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or(text.len());
    // 行の途中からは始めない（1行が長すぎるときは、そのまま途中から）。
    let from = match text[from..].find('\n') {
        Some(at) if from + at + 1 < text.len() => from + at + 1,
        _ => from,
    };
    (text[from..].to_string(), true)
}

/// Deck が足した記録の行（`[deck <時刻> preview] …`、[`crate::workspace::preview`]）が、dev server の
/// 書いている途中の行に割り込んでいたら、その行の前へ出す。割られた行をつなぎ直して、秘密を形で見つけ
/// られるようにする。
fn notes_on_their_own_lines(text: &str) -> String {
    const HEAD: &str = "[deck ";
    let mut out = String::with_capacity(text.len());
    // `out` の中の、今の行の頭。
    let mut line = 0;
    for piece in text.split_inclusive('\n') {
        let note = piece.match_indices(HEAD).map(|(at, _)| at).find(|at| {
            let rest = piece[at + HEAD.len()..].trim_start_matches(|c: char| c.is_ascii_digit());
            rest.starts_with(" preview] ")
        });
        match note {
            Some(at) if out.len() + at > line => {
                out.push_str(&piece[..at]);
                out.insert_str(line, &piece[at..]);
                line += piece.len() - at;
            }
            _ => {
                out.push_str(piece);
                if piece.ends_with('\n') {
                    line = out.len();
                }
            }
        }
    }
    out
}

/// 文が秘密鍵の途中から始まっていれば（頭の行より先に終わりの行があれば）、その終わりの行まで。
fn headless_key_end(text: &str) -> usize {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        at += line.len();
        let line: String = line.chars().filter(|c| *c != MARK).collect();
        if line.contains("PRIVATE KEY-----") {
            return if line.contains("-----END ") && !line.contains("-----BEGIN ") {
                at
            } else {
                0
            };
        }
    }
    0
}

/// 目印の入った文を伏字にして、目印を外す。
///
/// 飾りは文字の間のどこにでも入る。すぐ前の語とくっつけて読むと秘密の頭が分からず（`token` に続く色つきの
/// 秘密）、離して読むと途中に飾りのある秘密が分からないので、離した形とくっつけた形の両方で伏せる。
fn redact_marked(text: &str) -> String {
    if !text.contains(MARK) {
        return crate::redact::redacted(text);
    }
    let mut text = crate::redact::redacted(&redact_after_marks(text));
    // 途中の飾りまでで秘密の形になったものは、飾りの後ろに続きが残る。続きも捨てる。
    let mut at = 0;
    while let Some(found) = text[at..].find(MASK) {
        let start = at + found + MASK.len();
        let Some(end) = text[start..].find(']').map(|end| start + end + 1) else {
            break;
        };
        if text[end..].starts_with(MARK) {
            let rest = text[end..]
                .find(|c: char| c != MARK && !c.is_ascii_alphanumeric() && !"-_.+/=".contains(c))
                .map_or(text.len(), |rest| end + rest);
            text.drain(end..rest);
        }
        at = end;
    }
    text.retain(|c| c != MARK);
    crate::redact::redacted(&text)
}

/// 伏字の頭（[`crate::redact::mask_text`]）。
const MASK: &str = "[伏字: ";

/// 語のすぐ後ろの目印から始まり、途中にも目印がある秘密を伏せる（前とは離し、後ろはつなげて読む）。
fn redact_after_marks(text: &str) -> String {
    /// 秘密の頭があるかを見る長さ（文字数）。
    const LOOK: usize = 512;
    let mut out = String::with_capacity(text.len());
    for word in text.split_inclusive(char::is_whitespace) {
        let mut before = None;
        let hit = word.char_indices().find_map(|(at, c)| {
            let after_word =
                c == MARK && before.is_some_and(|b: char| b.is_alphanumeric() || b == '_');
            before = Some(c);
            let joined = || word[at..].chars().filter(|c| *c != MARK);
            let found = after_word
                && crate::redact::redacted(&joined().take(LOOK).collect::<String>())
                    .starts_with(MASK);
            found.then(|| (at, crate::redact::redacted(&joined().collect::<String>())))
        });
        match hit {
            Some((at, hidden)) => {
                out.push_str(&word[..at]);
                out.push_str(&hidden);
            }
            None => out.push_str(word),
        }
    }
    out
}

/// 端末のエスケープシーケンスと、改行・タブのほかの制御文字を [`MARK`] に替える。行の頭へ戻る印（`\r`）は
/// 改行にする。
fn mark_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        // 1文字の形（C1）も、ESC と2文字目の形にそろえる。
        let kind = match c {
            '\u{1b}' => chars.next_if(|c| (' '..='~').contains(c)),
            '\u{9b}' => Some('['),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => Some(']'),
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
                continue;
            }
            '\n' | '\t' => {
                out.push(c);
                continue;
            }
            c if c.is_control() => None,
            c => {
                out.push(c);
                continue;
            }
        };
        out.push(MARK);
        match kind {
            // CSI（色・カーソル）：引数のあと、終わりの1文字まで。
            Some('[') => {
                while chars.next_if(|c| (' '..='?').contains(c)).is_some() {}
                chars.next_if(|c| ('@'..='~').contains(c));
            }
            // OSC（題・リンク）・DCS など：BEL か ST（ESC と `\`、C1 の ST）まで。閉じていなければ、行の
            // 終わりまで。
            Some(']' | 'P' | 'X' | '^' | '_') => {
                while let Some(c) = chars.next_if(|c| *c != '\n') {
                    if matches!(c, '\u{7}' | '\u{9c}')
                        || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some())
                    {
                        break;
                    }
                }
            }
            // 文字の組の切り替え（`ESC ( B`）など：間の文字のあと、終わりの1文字まで。
            Some(' '..='/') => {
                while chars.next_if(|c| (' '..='/').contains(c)).is_some() {}
                chars.next_if(|c| ('0'..='~').contains(c));
            }
            _ => {}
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

    /// 出力の秘密は伏せる。端末の飾りが前・中・後ろのどこに付いていても、すぐ前に語があっても伏せる。
    #[test]
    fn secrets_are_hidden_whatever_the_terminal_escapes() {
        let token = token();
        let (head, rest) = token.split_at(9);
        for line in [
            format!("key {token}"),
            format!("key \u{1b}[32m{token}\u{1b}[39m"),
            format!("key: \u{1b}(B\u{1b}[m{token}"),
            format!("token\u{1b}[32m{token}"),
            format!("loading\u{1b}[2K\u{1b}[1G{token}"),
            format!("50\u{8}\u{8}{token}"),
            format!("a\u{1b}\u{1b}[32m{token}"),
            format!("a\u{9b}32m{token}"),
            format!("a\u{1b}Pq\u{1b}\\{token}"),
            format!("a\u{1b}]0;title\u{7}{token}"),
            format!("key {head}\u{1b}[1m{rest}"),
            format!("a\0{token}"),
            format!("token\u{1b}[32m{head}\u{1b}[1m{rest}\u{1b}[0m"),
            format!("loading\u{1b}[2K\u{1b}[1G{head}\u{1b}[1m{rest} next"),
            format!(
                "token{}",
                token
                    .chars()
                    .map(|c| format!("\u{1b}[31m{c}"))
                    .collect::<String>()
            ),
        ] {
            let (text, dropped) = shown_log(&format!("{line}\n"), false, 1024);
            assert!(!dropped);
            assert!(text.contains("伏字"), "{line:?}: {text:?}");
            assert!(!text.contains(&rest[..8]), "{line:?}: {text:?}");
            assert!(!text.contains(['\u{1b}', '\0', '\u{8}']), "{text:?}");
        }
    }

    /// 伏せてから切るので、どこで切っても秘密の続きは出ない。
    #[test]
    fn the_log_is_redacted_before_it_is_cut() {
        let token = token();
        let long = format!("{}\nTOKEN={token}\nend\n", "x".repeat(200));
        for max in 1..long.len() {
            let (text, _) = shown_log(&long, false, max);
            assert!(text.len() <= max);
            assert!(!text.contains(&token[token.len() - 8..]), "{max}: {text}");
        }
    }

    /// 前を省いて読んだときは、秘密の途中から始まっていても、続きを出さない。
    #[test]
    fn a_read_from_the_middle_drops_what_it_cannot_judge() {
        let token = token();
        assert_eq!(
            shown_log(&format!("{}\nready\n", &token[8..]), true, 1024).0,
            "ready\n"
        );
        assert_eq!(shown_log(&token[8..], true, 1024).0, "");
        let dashes = "-".repeat(5);
        let key = format!("x\nMIIEowIBAAKC\nAQEA1234\n{dashes}END RSA PRIVATE KEY{dashes}\nok\n");
        assert_eq!(shown_log(&key, true, 1024).0, "ok\n");
        // 頭のある鍵は、伏字にするほうに任せる。
        let whole = format!(
            "x\nbefore\n{dashes}BEGIN PRIVATE KEY{dashes}\nMIIE\n{dashes}END PRIVATE KEY{dashes}\nok\n"
        );
        let text = shown_log(&whole, true, 1024).0;
        assert!(
            text.starts_with("before\n") && text.ends_with("ok\n") && !text.contains("MIIE"),
            "{text}"
        );
    }

    /// 改行で終わっていない最後の語は、書いている途中かもしれないので出さない。
    #[test]
    fn an_unfinished_word_is_not_shown() {
        let half = format!("ready\nTOKEN={}", &token()[..12]);
        assert_eq!(shown_log(&half, false, 1024).0, "ready\n…");
        assert_eq!(shown_log("Press h", false, 1024).0, "Press …");
        assert_eq!(shown_log("half", false, 1024).0, "…");
        assert_eq!(shown_log("ready\n", false, 1024).0, "ready\n");
        assert_eq!(shown_log("", false, 1024).0, "");
    }

    /// 書いている途中の行に Deck の記録が割り込んでも、秘密の途中までや続きを出さない。
    #[test]
    fn a_note_in_the_middle_of_a_line_is_moved_out() {
        let token = token();
        let (head, rest) = token.split_at(12);
        let note = "[deck 17 preview] ポート 10000 が開いた\n";
        let (text, _) = shown_log(&format!("up\nTOKEN={head}{note}{rest}\nok\n"), false, 1024);
        assert!(
            text.starts_with(&format!("up\n{note}TOKEN=[伏字")),
            "{text}"
        );
        assert!(
            text.ends_with("\nok\n") && !text.contains(&rest[..8]),
            "{text}"
        );
        // 続きが来ないまま終わった。
        let (text, _) = shown_log(&format!("up\nTOKEN={head}{note}{note}"), false, 1024);
        assert_eq!(text, format!("up\n{note}{note}…"));
        // 行の頭にある記録は動かさない。
        let plain = format!("{note}a\n{note}");
        assert_eq!(shown_log(&plain, false, 1024).0, plain);
    }

    #[test]
    fn terminal_escapes_are_removed() {
        let shown = |text: &str| shown_log(text, false, 1024).0;
        assert_eq!(
            shown(
                "\u{1b}[1;32mok\u{1b}[0m\r\n10%\r20%\n\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{1b}\\\u{8}\n"
            ),
            "ok\n10%\n20%\nlink\n"
        );
        assert_eq!(shown("a\u{1b}]open\nb\n"), "a\nb\n");
        assert_eq!(shown("a\u{1b}[31\nb\n"), "a\nb\n");
        assert_eq!(shown("a\u{1b}(Bb\u{1b}7c\u{1b}\n"), "abc\n");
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

    /// 1文字ずつ色の付いた長い1行でも、読む長さいっぱいを短い時間で整える。
    #[test]
    fn a_long_line_with_many_escapes_is_shown_quickly() {
        let line = "\u{1b}[31mx".repeat(LOG_READ_BYTES as usize / 6);
        let asked = std::time::Instant::now();
        let (text, _) = shown_log(&format!("{line}\n"), false, 1024);
        eprintln!("{:?}", asked.elapsed());
        assert!(text.len() <= 1024);
        assert!(asked.elapsed() < std::time::Duration::from_secs(10));
    }
}
