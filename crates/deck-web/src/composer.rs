//! 会話の入力欄（セッション・dot・スレッドで共通の部品）の、ブラウザなしで試せる決め事。
//!
//! 部品そのもの（`view::composer`）は、押されたキーで送るか、送るボタンを押せるか、欄をどこまで
//! 伸ばすかを、ここの関数に聞いて決める。

use std::ops::Range;

use deck_api::{ProjectId, SessionId, ThreadId};

use crate::outbox::{Outbox, Unsent};

/// 漢字の変換中に押されたキーに、ブラウザが付ける `keyCode`。Safari は変換を確定する Enter で
/// `isComposing` を false にして、これだけを付けることがある。
pub const IME_KEY_CODE: u32 = 229;

/// 入力欄で押されたキー1つ。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Keystroke<'a> {
    /// `KeyboardEvent.key`。
    pub key: &'a str,
    pub ctrl: bool,
    /// Mac の Cmd。
    pub meta: bool,
    /// `KeyboardEvent.isComposing`。
    pub composing: bool,
    /// `KeyboardEvent.keyCode`。
    pub key_code: u32,
}

/// 送る操作か。既定は Ctrl+Enter（Mac は Cmd+Enter）で、Enter だけでは改行になる。
/// 変換中の Enter（確定）では送らない。
pub fn is_send_key(stroke: &Keystroke<'_>) -> bool {
    let composing = stroke.composing || stroke.key_code == IME_KEY_CODE;
    stroke.key == "Enter" && (stroke.ctrl || stroke.meta) && !composing
}

/// 入力欄の案内の文。指で触る端末には Ctrl キーがないので、送るキーの案内を送るボタンの案内に替える。
pub fn placeholder_for(placeholder: &str, touch: bool) -> String {
    if touch {
        placeholder.replace("Ctrl+Enter で送信", "送るボタンで送信")
    } else {
        placeholder.to_owned()
    }
}

/// 送るボタンに付ける、送るキーの名前（`aria-keyshortcuts`）。[`is_send_key`] と同じキー。
pub const SEND_SHORTCUTS: &str = "Control+Enter Meta+Enter";

/// 送れるか。文か上げ済みの写真があり、写真を上げている途中でなく、欄が止められていないとき。
/// `blocked` は、書くこともできない（`disabled`）か、書けるがまだ送れないか、のどちらか。
pub fn can_send(text: &str, has_images: bool, uploading: bool, blocked: bool) -> bool {
    !blocked && !uploading && (!text.trim().is_empty() || has_images)
}

/// 送れなかった文を入力欄へ戻す。書きかけの文があれば、その前に空行をはさんで置く。
pub fn put_back(current: &str, back: &str) -> String {
    if current.trim().is_empty() {
        back.to_owned()
    } else {
        format!("{back}\n\n{current}")
    }
}

/// 注意（先に届いているかもしれない）が付いた欄から送った文の控え。欄を空にすると注意は消えるので、その文が
/// 断られて欄へ戻るときや、送っている途中で画面を移るときに、ここを見て付け直す（#2343）。
#[derive(Debug, Clone, Default)]
pub struct Carried(Vec<String>);

impl Carried {
    /// 欄の文 `text` を送った。`maybe_sent` は、そのとき注意が付いていたか。付いていなければ、同じ文の控えは捨てる。
    pub fn sent_from_field(&mut self, text: &str, maybe_sent: bool) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.0.retain(|kept| kept != text);
        if maybe_sent {
            self.0.push(text.to_owned());
        }
    }

    /// 戻す文に、控えた文が段落として入っているか（ほかの文とつないで戻ることがある）。控えは前後の空白を
    /// 落としてあるが、戻る文は欄のままなので、同じ行の前後に空白だけが残るのは同じ文と見る。
    pub fn found_in(&self, back: &str) -> bool {
        self.0.iter().any(|kept| {
            back.match_indices(kept.as_str()).any(|(at, _)| {
                let (before, after) = (&back[..at], &back[at + kept.len()..]);
                before
                    .rsplit('\n')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
                    && after
                        .split('\n')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .is_empty()
            })
        })
    }
}

/// 画面を移って欄が片付くときに下書きとして残す文。まだ送っていない文（`outbox` に残った文。初めて送っている
/// 途中のものは除く）を、書きかけの文 `now` の前に置く。残す文が無ければ `None`（下書きはそのまま）。
/// `maybe_sent` は、書きかけの文に、先に届いているかもしれない文がもう入っているか（#1639）。注意の付いた欄から
/// 送った文（`carried`）は、人が送り直している文なので、送っている途中でも残す（#2343）。
pub fn kept_on_leave(
    now: &str,
    maybe_sent: bool,
    carried: &Carried,
    outbox: &Outbox,
    in_flight: bool,
) -> Option<Unsent> {
    let again = outbox
        .items()
        .first()
        .is_some_and(|head| !head.review && carried.found_in(&head.text));
    outbox.unsent(in_flight && !again).map(|unsent| Unsent {
        maybe_sent: maybe_sent || outbox.maybe_sent() || carried.found_in(&unsent),
        text: put_back(now, &unsent),
    })
}

/// 欄へ文を差し込む場所（[`insert`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertAt {
    /// 欄のカーソルの所。カーソルの位置が分からなければ末尾。
    Cursor,
    /// 欄の先頭。
    Start,
    /// 欄の末尾。
    End,
}

/// 差し込む文の形（[`insert`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertShape {
    /// 行の途中へそのまま入れる（定型文の語句など）。カーソルは入れた文の直後に置く。
    Inline,
    /// ひとかたまりの段落として入れる（引用、表など）。行の途中なら、その行の終わりへずらす。
    /// 前後の文とは空行で分け、カーソルは入れた段落の下の空いた行に置く（続けて書ける）。
    Block,
}

/// 差し込んだあとの欄。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inserted {
    /// 欄の文。
    pub text: String,
    /// カーソルを置く位置（`text` のバイトの位置。文字の切れ目にある）。
    pub caret: usize,
}

/// 欄の文 `current` へ `piece` を差し込む。`caret` は欄のカーソルの位置（バイト、[`byte_index`] で
/// 直したもの）で、[`InsertAt::Cursor`] のときだけ使う。文字の途中を指していたら、その文字の前にする。
pub fn insert(
    current: &str,
    caret: Option<usize>,
    at: InsertAt,
    shape: InsertShape,
    piece: &str,
) -> Inserted {
    let mut pos = match at {
        InsertAt::Start => 0,
        InsertAt::End => current.len(),
        InsertAt::Cursor => caret.map_or(current.len(), |caret| floor_boundary(current, caret)),
    };
    match shape {
        InsertShape::Inline => {
            let mut text = String::with_capacity(current.len() + piece.len());
            text.push_str(&current[..pos]);
            text.push_str(piece);
            text.push_str(&current[pos..]);
            Inserted {
                text,
                caret: pos + piece.len(),
            }
        }
        InsertShape::Block => {
            let piece = piece.trim_start_matches(['\n', '\r']).trim_end();
            if piece.is_empty() {
                return Inserted {
                    text: current.to_owned(),
                    caret: pos,
                };
            }
            // 行の途中なら、その行の終わりへ。
            if pos > 0 && !current[..pos].ends_with('\n') {
                pos = current[pos..].find('\n').map_or(current.len(), |n| pos + n);
            }
            let (before, after) = current.split_at(pos);
            let mut text = String::with_capacity(current.len() + piece.len() + 4);
            text.push_str(before);
            if !before.is_empty() && !before.ends_with("\n\n") {
                text.push_str(if before.ends_with('\n') { "\n" } else { "\n\n" });
            }
            text.push_str(piece);
            text.push_str("\n\n");
            let caret = text.len();
            // 後ろに文が続くなら、カーソルの行のあとにも空行をはさむ。空白だけなら捨てる。
            if !after.trim().is_empty() {
                text.push_str("\n\n");
                text.push_str(after.trim_start_matches(['\n', '\r']));
            }
            Inserted { text, caret }
        }
    }
}

/// 改行を `\n` にそろえる（`\r\n` も、1つだけの `\r` も）。欄（`textarea`）の `value` は改行を
/// `\n` にして返すので、欄へ入れる文もそろえておく（欄の文と手元の文が同じなら、選んだ範囲を
/// そのまま使える）。`caret`（バイト）は、そろえたあとの同じ文字の所へずらす（`\r` と `\n` の
/// 間なら、その改行の前）。
pub fn lf_newlines(text: &str, caret: usize) -> Inserted {
    if !text.contains('\r') {
        return Inserted {
            text: text.to_owned(),
            caret: floor_boundary(text, caret),
        };
    }
    let mut out = String::with_capacity(text.len());
    let mut moved = None;
    for (index, ch) in text.char_indices() {
        if moved.is_none() && index >= caret {
            moved = Some(out.len());
        }
        if ch == '\r' {
            if !text[index + 1..].starts_with('\n') {
                out.push('\n');
            }
        } else {
            out.push(ch);
        }
    }
    let caret = moved.unwrap_or(out.len());
    Inserted { text: out, caret }
}

/// `index` 以下で一番近い、文字の切れ目。
pub(crate) fn floor_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// 欄のカーソルの位置（`selectionStart`、UTF-16 の単位）を、文のバイトの位置にする。
/// 文字の途中（サロゲートの間）を指していたら、その文字の前にする。末尾より先なら末尾。
pub fn byte_index(text: &str, utf16: u32) -> usize {
    let mut units = 0_u32;
    for (index, ch) in text.char_indices() {
        let next = units + ch.len_utf16() as u32;
        if next > utf16 {
            return index;
        }
        units = next;
    }
    text.len()
}

/// 欄で選んでいる範囲（`selectionStart`・`selectionEnd`、UTF-16 の単位）を、文のバイトの範囲にする。
/// 両端は [`byte_index`] で直す（前後が入れ替わっていても、前から後ろの範囲にする）。何も選んで
/// いなければ、カーソルの位置の空の範囲。
pub fn byte_range(text: &str, start: u32, end: u32) -> Range<usize> {
    byte_index(text, start.min(end))..byte_index(text, start.max(end))
}

/// 文のバイトの位置を、欄のカーソルの位置（`setSelectionRange`、UTF-16 の単位）にする。
pub fn utf16_index(text: &str, byte: usize) -> u32 {
    let end = floor_boundary(text, byte);
    text[..end].chars().map(|ch| ch.len_utf16() as u32).sum()
}

/// 入力欄を内容に合わせて伸ばしたときの高さ。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    /// 枠を含めた高さ（px）。
    pub height: f64,
    /// 上限に届いて、欄の中をスクロールさせるか。
    pub scroll: bool,
}

impl Fit {
    /// 欄の `overflow-y`。上限に届いたときだけ欄の中をスクロールさせる。
    pub fn overflow(self) -> &'static str {
        if self.scroll { "auto" } else { "hidden" }
    }
}

/// 中身の高さ（`scrollHeight`、内側の余白を含む）と枠の太さ（上下の合計）から、欄の高さを決める。
/// 上限（`max-height`、枠を含む）を超えるぶんは、欄の中をスクロールさせる。
pub fn fit_height(content: f64, frame: f64, max: Option<f64>) -> Fit {
    let want = content.max(0.0) + frame.max(0.0);
    match max {
        Some(max) if want > max => Fit {
            height: max,
            scroll: true,
        },
        _ => Fit {
            height: want,
            scroll: false,
        },
    }
}

/// 入力欄を最後に測ったときの条件。同じなら測り直さない（1回の入力で、入力のときと描画の前の
/// 2度測らない）。幅が変わって折り返しが変わったとき、上限が変わったときは測り直す。
#[derive(Debug, Clone, PartialEq)]
pub struct Measured {
    /// 欄の文。
    pub text: String,
    /// 枠を含めた幅（`offsetWidth`）。欄の中のスクロールバーが出ても変わらない幅で見る。
    pub width: i32,
    /// 上限（`max-height`）。
    pub max: Option<f64>,
}

impl Measured {
    /// 前に測ったとき（`last`）から変わって、測り直しが要るか。
    pub fn changed_from(&self, last: Option<&Measured>) -> bool {
        last != Some(self)
    }
}

/// 内容に合わせて伸ばすのを、CSS（`field-sizing: content`）に任せられるか。計算済みの値で見る。
/// 対応していないブラウザでは値が空になるので、部品が測って伸ばす。
pub fn sized_by_css(field_sizing: &str) -> bool {
    field_sizing.trim() == "content"
}

/// 計算済みの CSS の長さ（`"240px"`）を px の数にする。`none` などは `None`。
pub fn parse_px(value: &str) -> Option<f64> {
    let number: f64 = value.trim().strip_suffix("px")?.trim().parse().ok()?;
    (number.is_finite() && number > 0.0).then_some(number)
}

/// 書きかけの文を会話ごとに分けて残すときの鍵（下書きの自動保存で使う）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftKey<'a> {
    /// セッションとの会話。
    Session(&'a SessionId),
    /// 企画の dot との会話。
    Dot(&'a ProjectId),
    /// スレッド（Claude に相談する欄）。
    Thread(&'a ThreadId),
    /// スレッドの、返信だけを残す欄。相談の欄とは別に残す。
    ThreadReply(&'a ThreadId),
}

impl DraftKey<'_> {
    /// 鍵の文字列。会話の種類が違えば、同じ ID でも重ならない。
    pub fn key(&self) -> String {
        match self {
            Self::Session(id) => format!("session:{}", id.0),
            Self::Dot(id) => format!("dot:{}", id.0),
            Self::Thread(id) => format!("thread:{}", id.0),
            Self::ThreadReply(id) => format!("thread-reply:{}", id.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_devices_get_the_button_hint_instead_of_the_key() {
        let text = "Claude に送る文（Markdown。Ctrl+Enter で送信）";
        assert_eq!(placeholder_for(text, false), text);
        assert_eq!(
            placeholder_for(text, true),
            "Claude に送る文（Markdown。送るボタンで送信）"
        );
        assert_eq!(
            placeholder_for("bot に書く…（Ctrl+Enter で送信）", true),
            "bot に書く…（送るボタンで送信）"
        );
    }

    fn stroke(key: &str) -> Keystroke<'_> {
        Keystroke {
            key,
            ..Keystroke::default()
        }
    }

    #[test]
    fn sends_on_ctrl_or_cmd_enter_only() {
        let ctrl = Keystroke {
            ctrl: true,
            ..stroke("Enter")
        };
        let cmd = Keystroke {
            meta: true,
            ..stroke("Enter")
        };
        assert!(is_send_key(&ctrl));
        assert!(is_send_key(&cmd));
        // Enter だけは改行。
        assert!(!is_send_key(&stroke("Enter")));
        assert!(!is_send_key(&Keystroke {
            ctrl: true,
            ..stroke("a")
        }));
    }

    #[test]
    fn does_not_send_while_composing() {
        let composing = Keystroke {
            ctrl: true,
            composing: true,
            ..stroke("Enter")
        };
        assert!(!is_send_key(&composing));
        // Safari は確定の Enter で isComposing を落とし、keyCode 229 だけを付けることがある。
        let safari = Keystroke {
            meta: true,
            key_code: IME_KEY_CODE,
            ..stroke("Enter")
        };
        assert!(!is_send_key(&safari));
    }

    #[test]
    fn sends_text_or_images_when_not_blocked() {
        assert!(can_send("こんにちは", false, false, false));
        assert!(can_send("", true, false, false));
        assert!(!can_send(" \n ", false, false, false));
        assert!(!can_send("文", true, true, false));
        assert!(!can_send("文", false, false, true));
        assert!(!can_send("", true, false, true));
    }

    #[test]
    fn puts_back_before_what_is_being_written() {
        assert_eq!(put_back("", "戻す文"), "戻す文");
        assert_eq!(put_back("  \n", "戻す文"), "戻す文");
        assert_eq!(put_back("書きかけ", "戻す文"), "戻す文\n\n書きかけ");
    }

    fn block(current: &str, caret: Option<usize>, at: InsertAt) -> Inserted {
        insert(current, caret, at, InsertShape::Block, "> 引用\n")
    }

    #[test]
    fn inserts_a_block_into_an_empty_field() {
        let done = block("", None, InsertAt::Cursor);
        assert_eq!(done.text, "> 引用\n\n");
        assert_eq!(done.caret, done.text.len());
    }

    #[test]
    fn inserts_a_block_after_what_is_written_with_a_blank_line() {
        let done = block("書きかけ", None, InsertAt::End);
        assert_eq!(done.text, "書きかけ\n\n> 引用\n\n");
        assert_eq!(done.caret, done.text.len());
        // 改行で終わっていれば、空行になるだけ足す。
        assert_eq!(
            block("書きかけ\n", None, InsertAt::End).text,
            "書きかけ\n\n> 引用\n\n"
        );
        assert_eq!(
            block("書きかけ\n\n", None, InsertAt::End).text,
            "書きかけ\n\n> 引用\n\n"
        );
    }

    #[test]
    fn inserts_a_block_at_the_start_and_leaves_a_line_to_write_on() {
        let done = block("書きかけ", None, InsertAt::Start);
        assert_eq!(done.text, "> 引用\n\n\n\n書きかけ");
        // カーソルは引用と書きかけの間の、空いた行。
        assert_eq!(&done.text[..done.caret], "> 引用\n\n");
        assert_eq!(&done.text[done.caret..], "\n\n書きかけ");
    }

    #[test]
    fn moves_a_block_to_the_end_of_the_line_under_the_cursor() {
        let current = "1行目\n2行目\n3行目";
        // 「2行」と「目」の間にカーソル。
        let caret = "1行目\n2行".len();
        let done = block(current, Some(caret), InsertAt::Cursor);
        assert_eq!(done.text, "1行目\n2行目\n\n> 引用\n\n\n\n3行目");
        assert_eq!(&done.text[..done.caret], "1行目\n2行目\n\n> 引用\n\n");
        // 行の頭なら、その行の前に入れる。
        let caret = "1行目\n".len();
        let done = block(current, Some(caret), InsertAt::Cursor);
        assert_eq!(done.text, "1行目\n\n> 引用\n\n\n\n2行目\n3行目");
    }

    #[test]
    fn drops_only_trailing_blank_space_after_a_block() {
        // 引用の後ろが空白だけなら捨てる。
        let done = block("\n  \n", Some(0), InsertAt::Cursor);
        assert_eq!(done.text, "> 引用\n\n");
        // 引用の前の空白は、書いた人のものなので残す。
        let done = block("書きかけ\n\n  \n", None, InsertAt::End);
        assert_eq!(done.text, "書きかけ\n\n  \n\n> 引用\n\n");
    }

    #[test]
    fn stacks_blocks_added_at_the_end() {
        // 右の欄で選んだ要素の引用は、届いた順に末尾へ段落として足す。
        let first = insert("", None, InsertAt::End, InsertShape::Block, "> 1つ目");
        let second = insert(
            &first.text,
            None,
            InsertAt::End,
            InsertShape::Block,
            "> 2つ目",
        );
        assert_eq!(second.text, "> 1つ目\n\n> 2つ目\n\n");
        assert_eq!(second.caret, second.text.len());
        // 位置を指していても、末尾なら末尾へ。
        let done = insert(
            "書きかけ",
            Some(0),
            InsertAt::End,
            InsertShape::Block,
            "> 引用",
        );
        assert_eq!(done.text, "書きかけ\n\n> 引用\n\n");
    }

    #[test]
    fn inserts_inline_at_the_cursor() {
        let done = insert(
            "前後",
            Some("前".len()),
            InsertAt::Cursor,
            InsertShape::Inline,
            "中",
        );
        assert_eq!(done.text, "前中後");
        assert_eq!(done.caret, "前中".len());
        // 文字の途中を指していたら、その文字の前に入れる。
        let done = insert("前後", Some(1), InsertAt::Cursor, InsertShape::Inline, "中");
        assert_eq!(done.text, "中前後");
        // 先より先なら末尾。
        let done = insert("前", Some(99), InsertAt::Cursor, InsertShape::Inline, "後");
        assert_eq!(done.text, "前後");
    }

    #[test]
    fn leaves_the_field_alone_for_an_empty_block() {
        let done = insert("文", None, InsertAt::End, InsertShape::Block, "\n \n");
        assert_eq!(done.text, "文");
        assert_eq!(done.caret, "文".len());
    }

    #[test]
    fn converts_cursor_positions_between_utf16_and_bytes() {
        let text = "aあ😀b";
        // a=1, あ=1, 😀=2 （UTF-16）。
        assert_eq!(byte_index(text, 0), 0);
        assert_eq!(byte_index(text, 1), 1);
        assert_eq!(byte_index(text, 2), 4);
        // サロゲートの間は、その文字の前。
        assert_eq!(byte_index(text, 3), 4);
        assert_eq!(byte_index(text, 4), 8);
        assert_eq!(byte_index(text, 5), 9);
        assert_eq!(byte_index(text, 99), 9);
        for (utf16, byte) in [(0, 0), (1, 1), (2, 4), (4, 8), (5, 9)] {
            assert_eq!(utf16_index(text, byte), utf16);
        }
        assert_eq!(utf16_index(text, 5), 2);
    }

    #[test]
    fn normalizes_line_ends_and_moves_the_caret() {
        let same = |text: &str, caret: usize| {
            let done = lf_newlines(text, caret);
            format!("{}|{}", &done.text[..done.caret], &done.text[done.caret..])
        };
        assert_eq!(same("a\r\nb\r\nc", "a\r\nb\r\n".len()), "a\nb\n|c");
        // \r と \n の間なら、その改行の前。
        assert_eq!(same("a\r\nb", 2), "a|\nb");
        // 1つだけの \r も改行にする。
        assert_eq!(same("a\rb", 3), "a\nb|");
        assert_eq!(same("あ\nい", 99), "あ\nい|");
    }

    #[test]
    fn converts_selections_to_byte_ranges() {
        let text = "aあ😀b";
        assert_eq!(byte_range(text, 1, 4), 1..8);
        // 何も選んでいなければ、カーソルの位置の空の範囲。
        assert_eq!(byte_range(text, 2, 2), 4..4);
        // 前後が入れ替わっていても、前から後ろ。
        assert_eq!(byte_range(text, 4, 1), 1..8);
        // サロゲートの間は、その文字の前。
        assert_eq!(byte_range(text, 3, 99), 4..9);
    }

    #[test]
    fn grows_with_the_content_up_to_the_limit() {
        assert_eq!(
            fit_height(60.0, 2.0, Some(240.0)),
            Fit {
                height: 62.0,
                scroll: false
            }
        );
        assert_eq!(
            fit_height(238.0, 2.0, Some(240.0)),
            Fit {
                height: 240.0,
                scroll: false
            }
        );
        assert_eq!(
            fit_height(500.0, 2.0, Some(240.0)),
            Fit {
                height: 240.0,
                scroll: true
            }
        );
        // 上限がなければ、どこまでも伸ばす。
        assert_eq!(
            fit_height(500.0, 2.0, None),
            Fit {
                height: 502.0,
                scroll: false
            }
        );
    }

    #[test]
    fn scrolls_inside_only_at_the_limit() {
        assert_eq!(fit_height(500.0, 2.0, Some(240.0)).overflow(), "auto");
        assert_eq!(fit_height(60.0, 2.0, Some(240.0)).overflow(), "hidden");
    }

    #[test]
    fn measures_again_only_when_text_width_or_limit_changed() {
        let now = Measured {
            text: "文".into(),
            width: 320,
            max: Some(240.0),
        };
        assert!(now.changed_from(None));
        assert!(!now.changed_from(Some(&now.clone())));
        let wider = Measured {
            width: 400,
            ..now.clone()
        };
        assert!(now.changed_from(Some(&wider)));
        let longer = Measured {
            text: "文を足した".into(),
            ..now.clone()
        };
        assert!(now.changed_from(Some(&longer)));
        let lower = Measured {
            max: Some(180.0),
            ..now.clone()
        };
        assert!(now.changed_from(Some(&lower)));
    }

    #[test]
    fn leaves_sizing_to_css_only_when_supported() {
        assert!(sized_by_css("content"));
        assert!(!sized_by_css("fixed"));
        // 対応していないブラウザでは、計算済みの値が空になる。
        assert!(!sized_by_css(""));
    }

    #[test]
    fn names_the_same_keys_it_sends_on() {
        for name in SEND_SHORTCUTS.split(' ') {
            let (modifier, key) = name.split_once('+').unwrap();
            let stroke = Keystroke {
                ctrl: modifier == "Control",
                meta: modifier == "Meta",
                ..stroke(key)
            };
            assert!(is_send_key(&stroke), "{name}");
        }
    }

    #[test]
    fn reads_pixel_lengths() {
        assert_eq!(parse_px("240px"), Some(240.0));
        assert_eq!(parse_px(" 337.6px "), Some(337.6));
        assert_eq!(parse_px("none"), None);
        assert_eq!(parse_px("0px"), None);
        assert_eq!(parse_px("40vh"), None);
    }

    #[test]
    fn keeps_draft_keys_apart_per_conversation() {
        let session = SessionId("a".into());
        let project = ProjectId("a".into());
        let thread = ThreadId("a".into());
        let keys = [
            DraftKey::Session(&session).key(),
            DraftKey::Dot(&project).key(),
            DraftKey::Thread(&thread).key(),
        ];
        assert_eq!(keys, ["session:a", "dot:a", "thread:a"]);
    }

    #[test]
    fn a_thread_reply_keeps_its_own_draft() {
        let thread = ThreadId("t1".into());
        assert_ne!(
            DraftKey::ThreadReply(&thread).key(),
            DraftKey::Thread(&thread).key()
        );
    }

    #[test]
    fn unsent_replies_stay_as_a_draft_when_leaving_the_page() {
        use crate::base::ClientError;
        use deck_api::IdempotencyKey;
        let mut outbox = Outbox::default();
        outbox.push("一つ目".into(), IdempotencyKey("k1".into()));
        outbox.push("二つ目".into(), IdempotencyKey("k2".into()));
        // つながらずに待っている間に画面を移る。待っている文は、書きかけの文の前に下書きとして残る。
        outbox.settle(&Err::<(), _>(ClientError::Offline("切れた".into())));
        let kept = |now: &str, maybe_sent, outbox: &Outbox| {
            kept_on_leave(now, maybe_sent, &Carried::default(), outbox, true)
                .map(|kept| (kept.text, kept.maybe_sent))
        };
        // 応答を受け取れなかった先頭の文は、先に届いているかもしれないので、印を付けて残す（#1639）。
        assert_eq!(
            kept("書きかけ", false, &outbox),
            Some(("一つ目\n\n二つ目\n\n書きかけ".into(), true))
        );
        // 送り直している途中の先頭も、届かなければ消えるので、印を付けて残す（#2343）。
        outbox.retry();
        assert_eq!(
            kept("", false, &outbox),
            Some(("一つ目\n\n二つ目".into(), true))
        );
        // 初めて送っている途中の先頭は、届いたかもしれないので残さない。
        outbox.sent();
        outbox.push("三つ目".into(), IdempotencyKey("k3".into()));
        assert_eq!(kept("", false, &outbox), Some(("三つ目".into(), false)));
        // 書きかけの文にもう付いていた印は、残す。
        assert_eq!(
            kept("前の文", true, &outbox),
            Some(("三つ目\n\n前の文".into(), true))
        );
        // 送り終えていれば、下書きには触らない。
        let empty = Outbox::default();
        assert_eq!(
            kept_on_leave("書きかけ", true, &Carried::default(), &empty, false),
            None
        );
    }

    #[test]
    fn a_text_sent_from_a_marked_field_keeps_the_mark() {
        use deck_api::IdempotencyKey;
        let mut carried = Carried::default();
        carried.sent_from_field("直して\n", true);
        // 初めて送っている途中でも、人が送り直した文は残す。
        let mut outbox = Outbox::default();
        outbox.push("直して\n".into(), IdempotencyKey("k1".into()));
        let kept = kept_on_leave("", false, &carried, &outbox, true).unwrap();
        assert_eq!((kept.text.as_str(), kept.maybe_sent), ("直して\n", true));
        // ほかの文とつないで戻っても分かる。文の一部が同じだけなら、付けない。
        assert!(carried.found_in("前の文\n\n直して"));
        assert!(!carried.found_in("これも直して"));
        assert!(!carried.found_in("直してほしい"));
        // 文の前後に空白（半角・全角）があっても、戻る文は欄のままなので分かる。
        for sent in ["直して ", "直して\u{3000}", "  直して", "直して \r\n"] {
            let mut carried = Carried::default();
            carried.sent_from_field(sent, true);
            assert!(carried.found_in(sent), "{sent:?}");
            assert!(carried.found_in(&format!("{sent}\n\n次の文")), "{sent:?}");
        }
        // 注意のない欄から同じ文を送ったら、控えは捨てる。
        carried.sent_from_field("直して", false);
        assert!(!carried.found_in("直して"));
    }
}
