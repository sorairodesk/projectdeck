//! 入力欄の「/」で出す技能の一覧（#2431）の、ブラウザなしで試せる決め事。
//!
//! 部品（`view::skill_menu`）は、いつ出すか、何を並べるか、押されたキーをどう扱うか、何を欄へ
//! 入れるかを、ここの関数に聞いて決める。

use deck_api::{SessionSkill, SessionSkillList, SkillListState};

use crate::composer::{IME_KEY_CODE, Inserted, Keystroke};

pub const NOT_YET_NOTE: &str = "技能の一覧はまだありません";
pub const EMPTY_NOTE: &str = "この会話で使える技能はありません";
pub const NO_MATCH_NOTE: &str = "合う技能はありません";
pub const FAILED_NOTE: &str = "技能の一覧を読めませんでした";

/// 欄の文が技能の名前を打っている途中なら、「/」の後ろ。空白か改行が入ったら打ち終わり。
pub fn query_of(text: &str) -> Option<&str> {
    text.strip_prefix('/')
        .filter(|rest| !rest.contains(char::is_whitespace))
}

/// 一覧を出してよいか。空の欄に「/」を打って始めた文だけで出す。戻した下書きや、定型文などで
/// 欄に入った「/」では出さない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Trigger {
    armed: bool,
    /// 最後に打ったあとの欄の文。欄の文がこれと違えば、打つ以外で書き換わっている。
    typed: String,
}

impl Trigger {
    /// 打って欄の文が `before` から `after` になった。ここで打ち始めたら `true`。
    pub fn typed(&mut self, before: &str, after: &str) -> bool {
        let mut started = false;
        if before.is_empty() {
            self.armed = after.starts_with('/');
            started = self.armed;
        } else if self.typed != before || after.is_empty() {
            self.armed = false;
        }
        self.typed = after.to_owned();
        started
    }

    /// 閉じる（Esc、技能を入れた）。欄を空にして打ち直すまで出さない。
    pub fn dismiss(&mut self) {
        self.armed = false;
    }

    /// 欄の文が `text` のときに絞り込む名前。出さないときは `None`。
    pub fn query<'a>(&self, text: &'a str) -> Option<&'a str> {
        query_of(text).filter(|_| self.armed && text == self.typed)
    }
}

/// `query` に合う技能。大文字と小文字は分けず、名前が `query` で始まるものを先に、途中に含むものを
/// 後に並べる。それぞれの中は一覧の順のまま。
pub fn matching<'a>(skills: &'a [SessionSkill], query: &str) -> Vec<&'a SessionSkill> {
    let query = query.to_lowercase();
    let mut head = Vec::new();
    let mut inside = Vec::new();
    for skill in skills {
        let name = skill.name.to_lowercase();
        if name.starts_with(&query) {
            head.push(skill);
        } else if name.contains(&query) {
            inside.push(skill);
        }
    }
    head.append(&mut inside);
    head
}

/// いま一覧の場所に出すもの。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Shown {
    #[default]
    Nothing,
    /// 選べるものがないことを、1行で出す。
    Note(&'static str),
    /// 選べる技能（1件以上）。
    List(Vec<SessionSkill>),
}

impl Shown {
    /// 取れた一覧 `loaded`（まだなら `None`）と、取得に失敗したかから決める。前に取れた一覧が
    /// あれば、取り直しに失敗してもそれを出す。
    pub fn new(query: Option<&str>, loaded: Option<&SessionSkillList>, failed: bool) -> Self {
        let Some(query) = query else {
            return Self::Nothing;
        };
        let Some(list) = loaded else {
            return if failed {
                Self::Note(FAILED_NOTE)
            } else {
                Self::Nothing
            };
        };
        match list.state {
            SkillListState::NotOffered => Self::Nothing,
            SkillListState::NotYet => Self::Note(NOT_YET_NOTE),
            SkillListState::Ready if list.skills.is_empty() => Self::Note(EMPTY_NOTE),
            SkillListState::Ready => {
                let found = matching(&list.skills, query);
                if found.is_empty() {
                    Self::Note(NO_MATCH_NOTE)
                } else {
                    Self::List(found.into_iter().cloned().collect())
                }
            }
        }
    }

    /// 選べる件数。
    pub fn len(&self) -> usize {
        match self {
            Self::List(skills) => skills.len(),
            _ => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 読み上げに渡す1行。
    pub fn status(&self) -> String {
        match self {
            Self::Nothing => String::new(),
            Self::Note(note) => (*note).to_owned(),
            Self::List(skills) => format!(
                "技能 {}件。↑↓で選び、Tab か Enter で入れます。",
                skills.len()
            ),
        }
    }
}

/// 一覧が受け取るキーの操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKey {
    Previous,
    Next,
    Accept,
    Close,
}

/// 押されたキーを一覧が受け取るか。`None` なら、欄の今までの動きに任せる。
///
/// 変換中のキーは受け取らない。修飾キー付き（Ctrl+Enter の送信、Shift+Tab の焦点の移動など。
/// Shift と Alt は `other_modifier`）も受け取らない。選べる候補がなければ、受け取るのは Esc だけ。
pub fn menu_key(stroke: &Keystroke<'_>, other_modifier: bool, shown: &Shown) -> Option<MenuKey> {
    let composing = stroke.composing || stroke.key_code == IME_KEY_CODE;
    if composing || other_modifier || stroke.ctrl || stroke.meta || *shown == Shown::Nothing {
        return None;
    }
    let key = match stroke.key {
        "Escape" => return Some(MenuKey::Close),
        "ArrowUp" => MenuKey::Previous,
        "ArrowDown" => MenuKey::Next,
        "Tab" | "Enter" => MenuKey::Accept,
        _ => return None,
    };
    (!shown.is_empty()).then_some(key)
}

/// ↑↓で選択を1つ動かす。端では反対の端へ回る。
pub fn step(selected: usize, len: usize, down: bool) -> usize {
    if len == 0 {
        return 0;
    }
    let selected = selected.min(len - 1);
    if down {
        (selected + 1) % len
    } else {
        (selected + len - 1) % len
    }
}

/// 技能を入れたあとの欄。後ろに空白を置き、続けて文を書ける。
pub fn completion(name: &str) -> Inserted {
    let text = format!("/{name} ");
    let caret = text.len();
    Inserted { text, caret }
}

/// 選んでいる行が一覧の中に見えるようにする、一覧のスクロールの位置。`top` と `height` は行、
/// `view_top` と `view_height` は一覧の今の位置と高さ。
pub fn scroll_for(top: i32, height: i32, view_top: i32, view_height: i32) -> i32 {
    if top < view_top {
        top
    } else if top + height > view_top + view_height {
        (top + height - view_height).min(top)
    } else {
        view_top
    }
}

#[cfg(test)]
mod tests {
    use deck_api::SessionId;

    use super::*;

    fn skill(name: &str) -> SessionSkill {
        SessionSkill {
            name: name.into(),
            description: String::new(),
        }
    }

    fn list(state: SkillListState, names: &[&str]) -> SessionSkillList {
        SessionSkillList {
            session: SessionId("s".into()),
            state,
            skills: names.iter().map(|name| skill(name)).collect(),
        }
    }

    fn names(skills: &[&SessionSkill]) -> Vec<String> {
        skills.iter().map(|s| s.name.clone()).collect()
    }

    #[test]
    fn query_is_the_name_after_the_leading_slash() {
        assert_eq!(query_of("/"), Some(""));
        assert_eq!(query_of("/rev"), Some("rev"));
        assert_eq!(query_of("/review "), None);
        assert_eq!(query_of("/a\nb"), None);
        assert_eq!(query_of("a /rev"), None);
        assert_eq!(query_of(""), None);
    }

    #[test]
    fn opens_only_when_a_slash_is_typed_into_an_empty_field() {
        let mut trigger = Trigger::default();
        assert!(trigger.typed("", "/"));
        assert!(!trigger.typed("/", "/r"));
        assert_eq!(trigger.query("/r"), Some("r"));

        let mut middle = Trigger::default();
        assert!(!middle.typed("a", "a/"));
        assert_eq!(middle.query("a/"), None);

        // 戻した下書きに打ち足しても出さない。
        let mut restored = Trigger::default();
        assert!(!restored.typed("/re", "/rev"));
        assert_eq!(restored.query("/rev"), None);
    }

    #[test]
    fn reopens_after_a_space_is_deleted_but_not_after_dismiss() {
        let mut trigger = Trigger::default();
        trigger.typed("", "/");
        trigger.typed("/", "/a ");
        assert_eq!(trigger.query("/a "), None);
        trigger.typed("/a ", "/a");
        assert_eq!(trigger.query("/a"), Some("a"));

        trigger.dismiss();
        assert!(!trigger.typed("/a", "/ab"));
        assert_eq!(trigger.query("/ab"), None);
        trigger.typed("/ab", "");
        assert!(trigger.typed("", "/"));
        assert_eq!(trigger.query("/"), Some(""));
    }

    #[test]
    fn a_change_not_typed_closes_the_menu() {
        let mut trigger = Trigger::default();
        trigger.typed("", "/");
        // 送って空にした、戻した文が入ったなど。
        assert_eq!(trigger.query(""), None);
        assert_eq!(trigger.query("/restored"), None);
        assert!(!trigger.typed("/restored", "/restoredx"));
        assert_eq!(trigger.query("/restoredx"), None);
    }

    #[test]
    fn matching_puts_prefix_matches_first_and_ignores_case() {
        let skills = [skill("code-review"), skill("Review"), skill("deploy")];
        assert_eq!(names(&matching(&skills, "rev")), ["Review", "code-review"]);
        assert_eq!(names(&matching(&skills, "")).len(), 3);
        assert!(matching(&skills, "zzz").is_empty());
    }

    #[test]
    fn shows_the_three_states_and_the_empty_results() {
        let not_offered = list(SkillListState::NotOffered, &[]);
        let not_yet = list(SkillListState::NotYet, &[]);
        let empty = list(SkillListState::Ready, &[]);
        let ready = list(SkillListState::Ready, &["review"]);
        let shown = |query, loaded, failed| Shown::new(query, loaded, failed);
        assert_eq!(shown(None, Some(&ready), false), Shown::Nothing);
        assert_eq!(shown(Some(""), None, false), Shown::Nothing);
        assert_eq!(shown(Some(""), None, true), Shown::Note(FAILED_NOTE));
        assert_eq!(shown(Some(""), Some(&not_offered), false), Shown::Nothing);
        assert_eq!(
            shown(Some(""), Some(&not_yet), false),
            Shown::Note(NOT_YET_NOTE)
        );
        assert_eq!(
            shown(Some(""), Some(&empty), false),
            Shown::Note(EMPTY_NOTE)
        );
        assert_eq!(
            shown(Some("x"), Some(&ready), false),
            Shown::Note(NO_MATCH_NOTE)
        );
        assert_eq!(
            shown(Some("re"), Some(&ready), true),
            Shown::List(vec![skill("review")])
        );
    }

    #[test]
    fn keys_are_taken_only_while_the_menu_can_use_them() {
        let listed = Shown::List(vec![skill("review")]);
        let note = Shown::Note(NOT_YET_NOTE);
        let stroke = |key| Keystroke {
            key,
            ..Keystroke::default()
        };
        for (key, action) in [
            ("ArrowUp", MenuKey::Previous),
            ("ArrowDown", MenuKey::Next),
            ("Tab", MenuKey::Accept),
            ("Enter", MenuKey::Accept),
            ("Escape", MenuKey::Close),
        ] {
            assert_eq!(menu_key(&stroke(key), false, &listed), Some(action));
            assert_eq!(menu_key(&stroke(key), false, &Shown::Nothing), None);
            // Shift・Alt 付きと、Ctrl・Cmd 付きは欄に任せる。
            assert_eq!(menu_key(&stroke(key), true, &listed), None);
            let ctrl = Keystroke {
                ctrl: true,
                ..stroke(key)
            };
            assert_eq!(menu_key(&ctrl, false, &listed), None);
            let meta = Keystroke {
                meta: true,
                ..stroke(key)
            };
            assert_eq!(menu_key(&meta, false, &listed), None);
            // 変換中（Safari は keyCode だけで分かる）。
            let composing = Keystroke {
                composing: true,
                ..stroke(key)
            };
            assert_eq!(menu_key(&composing, false, &listed), None);
            let safari = Keystroke {
                key_code: IME_KEY_CODE,
                ..stroke(key)
            };
            assert_eq!(menu_key(&safari, false, &listed), None);
            // 候補がなければ、Esc で閉じるだけ。
            let expected = (key == "Escape").then_some(MenuKey::Close);
            assert_eq!(menu_key(&stroke(key), false, &note), expected);
        }
        assert_eq!(menu_key(&stroke("a"), false, &listed), None);
    }

    #[test]
    fn selection_wraps_around() {
        assert_eq!(step(0, 3, true), 1);
        assert_eq!(step(2, 3, true), 0);
        assert_eq!(step(0, 3, false), 2);
        assert_eq!(step(9, 3, false), 1);
        assert_eq!(step(0, 0, true), 0);
    }

    #[test]
    fn completion_adds_a_space_and_puts_the_caret_at_the_end() {
        let done = completion("review");
        assert_eq!(done.text, "/review ");
        assert_eq!(done.caret, done.text.len());
        assert_eq!(query_of(&done.text), None);
    }

    #[test]
    fn scrolls_only_as_far_as_the_selected_row_needs() {
        assert_eq!(scroll_for(0, 20, 0, 100), 0);
        assert_eq!(scroll_for(40, 20, 60, 100), 40);
        assert_eq!(scroll_for(120, 20, 0, 100), 40);
        // 一覧より高い行は、頭を見せる。
        assert_eq!(scroll_for(50, 150, 0, 100), 50);
    }
}
