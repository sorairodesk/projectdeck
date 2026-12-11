//! 会話の入力欄（セッション・dot・スレッドで共通の部品）の、ブラウザなしで試せる決め事。
//!
//! 部品そのもの（`view::composer`）は、押されたキーで送るか、送るボタンを押せるか、欄をどこまで
//! 伸ばすかを、ここの関数に聞いて決める。

use deck_api::{ProjectId, SessionId, ThreadId};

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
    /// スレッド。
    Thread(&'a ThreadId),
}

impl DraftKey<'_> {
    /// 鍵の文字列。会話の種類が違えば、同じ ID でも重ならない。
    pub fn key(&self) -> String {
        match self {
            Self::Session(id) => format!("session:{}", id.0),
            Self::Dot(id) => format!("dot:{}", id.0),
            Self::Thread(id) => format!("thread:{}", id.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
