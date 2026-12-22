//! 判断待ちをキーボードで回す（#383）ときの、どのキーで何をするかの純粋な決め事。
//!
//! - `↓`・`→` で次、`↑`・`←` で前の判断待ちを開く。端では止まる。
//! - `A` で推す案を選ぶ。押したあとの取り消せる数秒は、画面で押したときと同じ。
//! - `R` で拒否の理由の欄へ移る（送らない）。
//! - `Enter` で元の会話を開く。`Esc` で一覧へ戻る。
//!
//! 入力欄の中、IME の変換中、ほかの修飾キーと一緒のときは何もしない。権限の確認の「許可」にはキーを
//! 割り当てない。次の判断待ちが権限の確認だったときや、理由の欄から移ったときに、誤って許可しないため。

use deck_api::{AttentionId, AttentionItem, Timestamp};

use crate::answer;

/// 画面で読むキーの一覧（キー、すること）。
pub const KEYS: [(&str, &str); 5] = [
    ("↓ →／↑ ←", "次／前の判断待ちを開く"),
    (
        "A",
        "推す案で答える（権限の確認と、戻せない判断では使えません）",
    ),
    ("R", "拒否の理由の欄へ移る（権限の確認）"),
    ("Enter", "元の会話を開く"),
    ("Esc", "一覧へ戻る"),
];

/// 押したときに焦点のあった所。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// 文を書く欄、選ぶ欄、動画など、キーを自分で使うもの。
    Field,
    /// 中がスクロールする枠。矢印はその枠のもの。
    Scroller,
    /// 今開いている判断待ちの行。
    OpenRow,
    /// 開いていない判断待ちの行と、その行に付いたボタン。
    OtherRow,
    /// そのほかのボタンとリンク。`Enter` はそのボタンのもの。
    Control,
    /// どこでもない（文書の地）。
    Blank,
}

/// 押したキー。
#[derive(Debug, Clone, Copy)]
pub struct Stroke<'a> {
    /// `KeyboardEvent.key`。
    pub key: &'a str,
    /// Ctrl・Alt・Shift・Meta のどれかと一緒に押した。
    pub modified: bool,
    /// IME の変換中。
    pub composing: bool,
    /// 押しっぱなしの繰り返し。
    pub repeat: bool,
    pub place: Place,
}

/// キーですること。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Next,
    Prev,
    /// 推す案で答える。答えられるかは [`can_recommend`] が決める。
    Recommend,
    /// 拒否の理由の欄へ。
    DenyReason,
    /// 元の会話を開く。
    Conversation,
    /// 一覧へ戻る。
    List,
}

/// 押したキーですること。何もしない（ブラウザに任せる）なら `None`。
pub fn act(stroke: Stroke) -> Option<Act> {
    if stroke.modified || stroke.composing || stroke.place == Place::Field {
        return None;
    }
    let act = match stroke.key {
        "ArrowDown" | "ArrowRight" | "ArrowUp" | "ArrowLeft" if stroke.place == Place::Scroller => {
            return None;
        }
        "ArrowDown" | "ArrowRight" => Act::Next,
        "ArrowUp" | "ArrowLeft" => Act::Prev,
        // 開いていない行に焦点があるときに、開いている別の1件へ答えたり、その欄へ移ったりしない。
        // Enter は、その行を開く（ボタンの元の動き）。
        "a" | "A" | "r" | "R" | "Enter" if stroke.place == Place::OtherRow => return None,
        // 大文字は CapsLock のとき。Shift と一緒のものは上で外している。
        "a" | "A" => Act::Recommend,
        "r" | "R" => Act::DenyReason,
        "Enter" if stroke.place == Place::Control => return None,
        "Enter" => Act::Conversation,
        "Escape" => Act::List,
        _ => return None,
    };
    // 押しっぱなしで効いてよいのは、判断待ちを移るキーだけ。
    (!stroke.repeat || matches!(act, Act::Next | Act::Prev)).then_some(act)
}

/// `A` で推す案を選んで答えてよいか。次のものには効かない。
///
/// - 権限の確認、推す案のない問い、複数選択と文章で答える問い。
/// - 戻せない判断と、戻せる期限を過ぎた判断。戻し方がなく、選んで進められない判断。
/// - 正式パックの対象（提示版を読んで答える。ライブの推す案は画面に出していない）。
pub fn can_recommend(item: &AttentionItem, now: Timestamp) -> bool {
    item.recommended
        .is_some_and(|index| (index as usize) < item.options.len())
        && answer::answers_in_one_tap(item)
        && answer::shows_live_question(item)
        && !answer::needs_second_press(item, now)
        && !answer::refuses_choice(item)
}

/// 同じ答えを `targets` にも送るときに、`A` で答えてよいか。戻せない判断は、送り先でもキー1つで決めない。
pub fn can_forward(targets: &[AttentionItem], now: Timestamp) -> bool {
    !targets
        .iter()
        .any(|item| answer::needs_second_press(item, now) || answer::refuses_choice(item))
}

/// 次（`forward`）か前の判断待ち。`ids` は一覧の並び、`open` は今開いている（最後に開いていた）1件、
/// `focused` は焦点のある行。
///
/// 焦点のある行から数え、行に焦点がなければ開いている1件から数える。開いていた1件に答えて一覧から
/// 消えたあとは、`last`（消える前にあった位置）から続ける。次は同じ位置に詰まってきた1件（焦点は
/// 開かないままそこへ移っている）、前はその1つ前。一覧の端の先はない（回り込まない）。
pub fn step<'a>(
    ids: &'a [AttentionId],
    open: Option<&AttentionId>,
    focused: Option<&AttentionId>,
    last: usize,
    forward: bool,
) -> Option<&'a AttentionId> {
    let place = |id: Option<&AttentionId>| id.and_then(|id| ids.iter().position(|x| x == id));
    let at = place(open);
    let focus = place(focused);
    let gone = open.is_some() && at.is_none();
    let landed = last.min(ids.len().saturating_sub(1));
    let from = if gone && focus.is_none_or(|focus| focus == landed) {
        None
    } else {
        focus.or(at)
    };
    let index = match (from, forward) {
        (Some(at), true) => at + 1,
        (Some(at), false) => at.checked_sub(1)?,
        (None, true) if gone => last,
        (None, true) => 0,
        (None, false) => last.min(ids.len()).checked_sub(1)?,
    };
    ids.get(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(key: &str, place: Place) -> Stroke<'_> {
        Stroke {
            key,
            modified: false,
            composing: false,
            repeat: false,
            place,
        }
    }

    const ALL: [&str; 9] = [
        "ArrowDown",
        "ArrowRight",
        "ArrowUp",
        "ArrowLeft",
        "a",
        "A",
        "r",
        "Enter",
        "Escape",
    ];

    #[test]
    fn keys_do_what_the_issue_says() {
        let on_blank = |key| act(stroke(key, Place::Blank));
        assert_eq!(on_blank("ArrowDown"), Some(Act::Next));
        assert_eq!(on_blank("ArrowRight"), Some(Act::Next));
        assert_eq!(on_blank("ArrowUp"), Some(Act::Prev));
        assert_eq!(on_blank("ArrowLeft"), Some(Act::Prev));
        assert_eq!(on_blank("a"), Some(Act::Recommend));
        assert_eq!(on_blank("A"), Some(Act::Recommend));
        assert_eq!(on_blank("r"), Some(Act::DenyReason));
        assert_eq!(on_blank("Enter"), Some(Act::Conversation));
        assert_eq!(on_blank("Escape"), Some(Act::List));
        assert_eq!(on_blank("y"), None);
        assert_eq!(on_blank(" "), None);
        assert_eq!(on_blank("Tab"), None);
    }

    #[test]
    fn fields_composition_and_modifiers_are_left_alone() {
        for key in ALL {
            assert_eq!(act(stroke(key, Place::Field)), None, "{key}");
            let mut composing = stroke(key, Place::Blank);
            composing.composing = true;
            assert_eq!(act(composing), None, "{key}");
            let mut modified = stroke(key, Place::Blank);
            modified.modified = true;
            assert_eq!(act(modified), None, "{key}");
        }
    }

    #[test]
    fn enter_belongs_to_the_button_unless_the_row_is_already_open() {
        assert_eq!(act(stroke("Enter", Place::Control)), None);
        assert_eq!(act(stroke("Enter", Place::OtherRow)), None);
        assert_eq!(
            act(stroke("Enter", Place::OpenRow)),
            Some(Act::Conversation)
        );
        // ほかのキーは、ボタンの上でも効く。
        assert_eq!(act(stroke("a", Place::Control)), Some(Act::Recommend));
        assert_eq!(act(stroke("ArrowDown", Place::Control)), Some(Act::Next));
    }

    #[test]
    fn a_focused_row_that_is_not_open_never_answers_the_open_one() {
        for key in ["a", "A", "r", "R"] {
            assert_eq!(act(stroke(key, Place::OtherRow)), None, "{key}");
            assert!(act(stroke(key, Place::OpenRow)).is_some(), "{key}");
        }
        assert_eq!(act(stroke("ArrowDown", Place::OtherRow)), Some(Act::Next));
        assert_eq!(act(stroke("Escape", Place::OtherRow)), Some(Act::List));
    }

    #[test]
    fn a_scrolling_box_keeps_its_arrows() {
        for key in ["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight"] {
            assert_eq!(act(stroke(key, Place::Scroller)), None, "{key}");
        }
        assert_eq!(act(stroke("a", Place::Scroller)), Some(Act::Recommend));
        assert_eq!(act(stroke("Escape", Place::Scroller)), Some(Act::List));
    }

    #[test]
    fn holding_a_key_only_moves() {
        for key in ALL {
            let mut held = stroke(key, Place::Blank);
            held.repeat = true;
            let moves = key.starts_with("Arrow");
            assert_eq!(act(held).is_some(), moves, "{key}");
        }
    }

    fn ids(names: &[&str]) -> Vec<AttentionId> {
        names
            .iter()
            .map(|name| AttentionId((*name).into()))
            .collect()
    }

    #[test]
    fn stepping_stops_at_the_ends() {
        let list = ids(&["a", "b", "c"]);
        let on = |i: usize| Some(&list[i]);
        assert_eq!(step(&list, on(0), on(0), 0, true), on(1));
        assert_eq!(step(&list, on(1), None, 1, false), on(0));
        assert_eq!(step(&list, on(2), on(2), 2, true), None);
        assert_eq!(step(&list, on(0), None, 0, false), None);
        assert_eq!(step(&[], None, None, 0, true), None);
        assert_eq!(step(&[], None, None, 0, false), None);
        // 何も開いていなければ、次は先頭。
        assert_eq!(step(&list, None, None, 2, true), on(0));
    }

    #[test]
    fn stepping_counts_from_the_focused_row() {
        let list = ids(&["a", "b", "c", "d"]);
        let on = |i: usize| Some(&list[i]);
        // a を開いたまま、Tab で c の行へ移っている。
        assert_eq!(step(&list, on(0), on(2), 0, true), on(3));
        assert_eq!(step(&list, on(0), on(2), 0, false), on(1));
        // 右の欄で b を Esc で閉じた（焦点は b の行）。
        assert_eq!(step(&list, None, on(1), 1, true), on(2));
    }

    #[test]
    fn stepping_goes_on_from_where_the_answered_one_was() {
        // b（位置 1）に答えて消え、焦点は同じ位置の c へ移った（開いてはいない）。
        let list = ids(&["a", "c", "d"]);
        let on = |i: usize| Some(&list[i]);
        let gone = AttentionId("b".into());
        for focused in [None, on(1)] {
            assert_eq!(step(&list, Some(&gone), focused, 1, true), on(1));
            assert_eq!(step(&list, Some(&gone), focused, 1, false), on(0));
        }
        // そこから Tab でほかの行へ移っていたら、その行から数える。
        assert_eq!(step(&list, Some(&gone), on(0), 1, true), on(1));
        assert_eq!(step(&list, Some(&gone), on(2), 1, false), on(1));
        // 最後の1件に答えたら次はなく、前は残りの最後（焦点が移っている行）。
        for focused in [None, on(2)] {
            assert_eq!(step(&list, Some(&gone), focused, 3, true), None);
            assert_eq!(step(&list, Some(&gone), focused, 3, false), on(2));
        }
    }

    const NOW: i64 = 1_800_000_000;

    fn item(change: impl FnOnce(&mut serde_json::Value)) -> AttentionItem {
        let mut value = serde_json::json!({
            "id": "att-1",
            "kind": "decision",
            "status": "open",
            "ask": "どちらにするか",
            "options": ["甲", "乙"],
            "multi_select": false,
            "recommended": 1,
            "created_at": now(),
            "display": {
                "kind_label": "判断",
                "title": "どちらにするか",
                "can_remember": false,
                "one_tap": true,
            },
        });
        change(&mut value);
        serde_json::from_value(value).unwrap()
    }

    fn now() -> Timestamp {
        Timestamp::from_unix_secs(NOW).unwrap()
    }

    #[test]
    fn the_recommended_option_answers_an_ordinary_question() {
        assert!(can_recommend(&item(|_| {}), now()));
    }

    #[test]
    fn nothing_is_answered_without_a_recommended_option() {
        let none = item(|v| {
            v.as_object_mut().unwrap().remove("recommended");
        });
        assert!(!can_recommend(&none, now()));
        assert!(!can_recommend(
            &item(|v| v["recommended"] = 5.into()),
            now()
        ));
        assert!(!can_recommend(
            &item(|v| v["options"] = serde_json::json!([])),
            now()
        ));
    }

    #[test]
    fn a_permission_is_never_answered_by_a_key() {
        // 推す案や1タップの印が付いていても効かない。
        assert!(!can_recommend(
            &item(|v| v["kind"] = "permission".into()),
            now()
        ));
    }

    #[test]
    fn a_key_does_not_forward_the_answer_to_a_heavy_choice() {
        let light = item(|_| {});
        let heavy = item(|v| v["risk"] = "irreversible".into());
        assert!(can_forward(&[], now()));
        assert!(can_forward(&[light.clone(), light.clone()], now()));
        assert!(!can_forward(&[light, heavy], now()));
        // 戻せる期限は、押した時刻で見る。
        let at = Timestamp::from_unix_secs(NOW + 60).unwrap();
        let until = serde_json::json!({ "reversibility": "windowed", "until": at, "how": "戻す" });
        let windowed = [item(|v| v["reversal"] = until)];
        assert!(can_forward(&windowed, now()));
        assert!(!can_forward(
            &windowed,
            Timestamp::from_unix_secs(NOW + 61).unwrap()
        ));
    }

    #[test]
    fn heavy_and_multiple_choices_are_not_answered_by_a_key() {
        assert!(!can_recommend(
            &item(|v| v["risk"] = "irreversible".into()),
            now()
        ));
        // 戻し方が書いてあっても、戻せない判断には効かない。
        let how = serde_json::json!({ "reversibility": "irreversible", "how": "訂正を送る" });
        assert!(!can_recommend(&item(|v| v["reversal"] = how), now()));
        let instant = serde_json::json!({ "reversibility": "instant" });
        assert!(can_recommend(&item(|v| v["reversal"] = instant), now()));
        assert!(!can_recommend(
            &item(|v| v["multi_select"] = true.into()),
            now()
        ));
        assert!(!can_recommend(
            &item(|v| v["display"]["one_tap"] = false.into()),
            now()
        ));
        // 正式パックの対象は、提示版を読んで答える。
        assert!(!can_recommend(
            &item(|v| v["display"]["explained"] = true.into()),
            now()
        ));
    }
}
