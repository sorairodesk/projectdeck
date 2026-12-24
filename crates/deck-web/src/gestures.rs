//! 指（とトラックパッド）の操作の一覧と、この端末での入り切り（#264）。ブラウザなしで試せる決め事。
//!
//! どの画面で、どちらへ払うと何が起きるかは [`TABLE`] だけが持つ。看板（`view/works.rs`）と Idea を1枚ずつ
//! 見る画面（`view/idea_swipe.rs`）は、払った向きをここに渡して、返ってきた操作をする。設定の欄
//! （`view/gestures.rs`）も同じ表を並べるので、一覧と動きは食い違わない。
//!
//! 切っても、同じ操作のボタンとキーは残る。保存は端末の中（localStorage）だけで、サービスには送らない。

use crate::cards::{Swipe, swipe_direction};

/// 保存先（localStorage）の名前。
pub const STORAGE_KEY: &str = "deck-web.gestures";

/// スワイプと見なす指の動き（CSS の px）。
pub const SWIPE_PX: f64 = 60.0;

/// 払う操作を受ける画面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// 企画の看板（スマホの幅で、開いている列を移る）。
    Board,
    /// Idea を1枚ずつ見る画面。
    Idea,
}

/// 払うと起きること。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// 右の列へ。
    ColumnForward,
    /// 左の列へ。
    ColumnBack,
    /// Idea を採用する。
    Adopt,
    /// Idea を見送る。
    Decline,
    /// 次のカードへ。
    Next,
    /// 前のカードへ。
    Prev,
}

/// 設定で1つずつ入り切りする単位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    BoardColumn,
    IdeaAdopt,
    IdeaDecline,
    IdeaStep,
}

/// 表の1行。`swipe` は左右を入れ替えていないときの向き。
struct Row {
    place: Place,
    swipe: Swipe,
    act: Act,
    gesture: Gesture,
}

const fn row(place: Place, swipe: Swipe, act: Act, gesture: Gesture) -> Row {
    Row {
        place,
        swipe,
        act,
        gesture,
    }
}

/// 払う向きと操作の対応。払う操作を足すときは、ここに行を足す。
const TABLE: [Row; 6] = [
    row(
        Place::Board,
        Swipe::Left,
        Act::ColumnForward,
        Gesture::BoardColumn,
    ),
    row(
        Place::Board,
        Swipe::Right,
        Act::ColumnBack,
        Gesture::BoardColumn,
    ),
    row(Place::Idea, Swipe::Right, Act::Adopt, Gesture::IdeaAdopt),
    row(Place::Idea, Swipe::Left, Act::Decline, Gesture::IdeaDecline),
    // 上へ払うと次のカード（下から次が来る）。
    row(Place::Idea, Swipe::Up, Act::Next, Gesture::IdeaStep),
    row(Place::Idea, Swipe::Down, Act::Prev, Gesture::IdeaStep),
];

impl Gesture {
    /// 設定の欄に並べる順。
    pub const ALL: [Gesture; 4] = [
        Gesture::BoardColumn,
        Gesture::IdeaAdopt,
        Gesture::IdeaDecline,
        Gesture::IdeaStep,
    ];

    /// 保存する名前。
    pub const fn key(self) -> &'static str {
        match self {
            Gesture::BoardColumn => "board-column",
            Gesture::IdeaAdopt => "idea-adopt",
            Gesture::IdeaDecline => "idea-decline",
            Gesture::IdeaStep => "idea-step",
        }
    }

    /// 設定の欄に出す名前。
    pub const fn label(self) -> &'static str {
        match self {
            Gesture::BoardColumn => "看板（スマホの幅）：前後の列へ移る",
            Gesture::IdeaAdopt => "Idea を1枚ずつ：採用する",
            Gesture::IdeaDecline => "Idea を1枚ずつ：見送る",
            Gesture::IdeaStep => "Idea を1枚ずつ：前・次のカード",
        }
    }
}

/// 切れない指の操作（画面、指の動き）。ほかのやり方がなく、払う操作のように思わず起きることもない。
pub const FIXED: [(&str, &str); 1] = [("画像の注釈：枠と矢印を描く", "描く面をなぞる")];

/// 左右を入れ替えたことの、保存する名前。
const SWAP: &str = "swap-idea";

/// この端末での入り切り。`Default` は全部入れて、左右は入れ替えない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Gestures {
    /// 切ったもの（[`Gesture::ALL`] の順）。
    off: [bool; Gesture::ALL.len()],
    /// Idea の採用と見送りの左右を入れ替えたか。
    pub idea_swapped: bool,
}

impl Gestures {
    pub const fn is_on(&self, gesture: Gesture) -> bool {
        !self.off[gesture as usize]
    }

    pub const fn set(&mut self, gesture: Gesture, on: bool) {
        self.off[gesture as usize] = !on;
    }

    /// 入れ替えを当てた向き。表の向きから画面の向きへも、その逆へも同じ計算になる。
    fn turned(&self, place: Place, swipe: Swipe) -> Swipe {
        match (place, swipe) {
            (Place::Idea, Swipe::Left) if self.idea_swapped => Swipe::Right,
            (Place::Idea, Swipe::Right) if self.idea_swapped => Swipe::Left,
            _ => swipe,
        }
    }

    fn row(&self, place: Place, swipe: Swipe) -> Option<&'static Row> {
        let swipe = self.turned(place, swipe);
        TABLE
            .iter()
            .find(|row| row.place == place && row.swipe == swipe)
    }

    /// `swipe` の側に置いた操作。払う操作を切っていても返す（同じ側の矢印のキーが使う）。
    pub fn assigned(&self, place: Place, swipe: Swipe) -> Option<Act> {
        self.row(place, swipe).map(|row| row.act)
    }

    /// `swipe` の向きに払ったときにする操作。切っていれば `None`。
    pub fn act(&self, place: Place, swipe: Swipe) -> Option<Act> {
        self.row(place, swipe)
            .filter(|row| self.is_on(row.gesture))
            .map(|row| row.act)
    }

    /// 指を押した所から離した所までの動き（px、右と下が正）でする操作。小さい動きはタップなので `None`。
    /// 看板は縦のスクロールの上で受けるので、横の動きだけを見る。
    pub fn swiped(&self, place: Place, dx: f64, dy: f64) -> Option<Act> {
        let dy = match place {
            Place::Board => 0.0,
            Place::Idea => dy,
        };
        self.act(place, swipe_direction(dx, dy, SWIPE_PX)?)
    }

    /// トラックパッドの2本指を横に動かしたときの、Idea の画面の操作。`moved` は横の wheel の `deltaX` を
    /// 足したもの（指を左へ動かすと正）。画面を払う向きに合わせる。
    pub fn trackpad(&self, moved: f64) -> Option<Act> {
        let swipe = if moved > 0.0 {
            Swipe::Left
        } else {
            Swipe::Right
        };
        self.act(Place::Idea, swipe)
    }

    /// 設定の欄に出す、指の動き（「右へ払う」など）。
    pub fn motion(&self, gesture: Gesture) -> &'static str {
        let mut swipes = TABLE
            .iter()
            .filter(|row| row.gesture == gesture)
            .map(|row| self.turned(row.place, row.swipe));
        match (swipes.next(), swipes.next()) {
            (Some(Swipe::Left), None) => "左へ払う",
            (Some(Swipe::Right), None) => "右へ払う",
            (Some(Swipe::Up | Swipe::Down), _) => "上下へ払う",
            _ => "左右へ払う",
        }
    }

    /// 保存する文字列。切ったものと、左右の入れ替えを並べる。
    pub fn to_stored(&self) -> String {
        Gesture::ALL
            .into_iter()
            .filter(|gesture| !self.is_on(*gesture))
            .map(Gesture::key)
            .chain(self.idea_swapped.then_some(SWAP))
            .collect::<Vec<_>>()
            .join(",")
    }

    /// 保存した値（無ければ `None`）から読む。知らない名前は飛ばすので、読めない値は既定になる。
    pub fn from_storage(value: Option<&str>) -> Self {
        let mut read = Self::default();
        for name in value.unwrap_or_default().split(',') {
            if name == SWAP {
                read.idea_swapped = true;
            } else if let Some(gesture) = Gesture::ALL.into_iter().find(|g| g.key() == name) {
                read.set(gesture, false);
            }
        }
        read
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SWIPES: [Swipe; 4] = [Swipe::Left, Swipe::Right, Swipe::Up, Swipe::Down];

    fn off(gesture: Gesture) -> Gestures {
        let mut gestures = Gestures::default();
        gestures.set(gesture, false);
        gestures
    }

    #[test]
    fn 何も変えなければ今までと同じ() {
        let now = Gestures::from_storage(None);
        assert_eq!(now, Gestures::default());
        // 看板：左右だけ、60px から。縦にどれだけ動いても横の動きで決める
        assert_eq!(
            now.swiped(Place::Board, -60.0, 300.0),
            Some(Act::ColumnForward)
        );
        assert_eq!(now.swiped(Place::Board, 60.0, 0.0), Some(Act::ColumnBack));
        assert_eq!(now.swiped(Place::Board, 59.0, 300.0), None);
        // Idea：大きく動いた軸で決める
        assert_eq!(now.swiped(Place::Idea, 60.0, 10.0), Some(Act::Adopt));
        assert_eq!(now.swiped(Place::Idea, -60.0, 10.0), Some(Act::Decline));
        assert_eq!(now.swiped(Place::Idea, 10.0, -60.0), Some(Act::Next));
        assert_eq!(now.swiped(Place::Idea, 10.0, 60.0), Some(Act::Prev));
        assert_eq!(now.swiped(Place::Idea, 59.0, 59.0), None);
        // トラックパッド：指を右へ動かすと deltaX は負
        assert_eq!(now.trackpad(-80.0), Some(Act::Adopt));
        assert_eq!(now.trackpad(80.0), Some(Act::Decline));
    }

    #[test]
    fn 切ったものだけが効かなくなり入れると戻る() {
        for gesture in Gesture::ALL {
            let mut gestures = off(gesture);
            assert!(!gestures.is_on(gesture));
            for row in &TABLE {
                let want = (row.gesture != gesture).then_some(row.act);
                assert_eq!(
                    gestures.act(row.place, row.swipe),
                    want,
                    "{}",
                    gesture.key()
                );
                // 同じ側の矢印のキーは残る
                assert_eq!(gestures.assigned(row.place, row.swipe), Some(row.act));
            }
            gestures.set(gesture, true);
            assert_eq!(gestures, Gestures::default());
        }
    }

    #[test]
    fn 入れ替えると_idea_の左右だけが逆になる() {
        let swapped = Gestures {
            idea_swapped: true,
            ..Gestures::default()
        };
        assert_eq!(swapped.act(Place::Idea, Swipe::Left), Some(Act::Adopt));
        assert_eq!(swapped.act(Place::Idea, Swipe::Right), Some(Act::Decline));
        assert_eq!(swapped.assigned(Place::Idea, Swipe::Left), Some(Act::Adopt));
        assert_eq!(
            swapped.assigned(Place::Idea, Swipe::Right),
            Some(Act::Decline)
        );
        assert_eq!(swapped.act(Place::Idea, Swipe::Up), Some(Act::Next));
        assert_eq!(swapped.act(Place::Idea, Swipe::Down), Some(Act::Prev));
        assert_eq!(
            swapped.act(Place::Board, Swipe::Left),
            Some(Act::ColumnForward)
        );
        assert_eq!(swapped.motion(Gesture::IdeaAdopt), "左へ払う");
        assert_eq!(swapped.motion(Gesture::IdeaDecline), "右へ払う");
        assert_eq!(swapped.trackpad(-80.0), Some(Act::Decline));
        assert_eq!(swapped.trackpad(80.0), Some(Act::Adopt));
        // 切ったものは、入れ替えても操作のほうに付いていく
        let no_decline = Gestures {
            idea_swapped: true,
            ..off(Gesture::IdeaDecline)
        };
        assert_eq!(no_decline.act(Place::Idea, Swipe::Right), None);
        assert_eq!(no_decline.trackpad(-80.0), None);
        assert_eq!(no_decline.act(Place::Idea, Swipe::Left), Some(Act::Adopt));
    }

    #[test]
    fn 一覧の指の動きは表から出す() {
        let now = Gestures::default();
        assert_eq!(now.motion(Gesture::BoardColumn), "左右へ払う");
        assert_eq!(now.motion(Gesture::IdeaAdopt), "右へ払う");
        assert_eq!(now.motion(Gesture::IdeaDecline), "左へ払う");
        assert_eq!(now.motion(Gesture::IdeaStep), "上下へ払う");
    }

    #[test]
    fn 同じ画面の同じ向きに操作を2つ置かない() {
        for place in [Place::Board, Place::Idea] {
            for swipe in SWIPES {
                let count = TABLE
                    .iter()
                    .filter(|row| row.place == place && row.swipe == swipe)
                    .count();
                assert!(count <= 1, "{place:?} {swipe:?}");
            }
        }
        // 一覧の順は、切ったものを覚える位置と同じ
        for (at, gesture) in Gesture::ALL.into_iter().enumerate() {
            assert_eq!(gesture as usize, at);
            assert!(TABLE.iter().any(|row| row.gesture == gesture));
        }
    }

    #[test]
    fn 保存した文字列から読み戻せる() {
        // 切る4つと入れ替えの、全部の組
        for bits in 0..32u32 {
            let mut gestures = Gestures {
                idea_swapped: bits & 16 != 0,
                ..Gestures::default()
            };
            for (at, gesture) in Gesture::ALL.into_iter().enumerate() {
                gestures.set(gesture, bits & (1 << at) == 0);
            }
            let stored = gestures.to_stored();
            assert_eq!(
                Gestures::from_storage(Some(&stored)),
                gestures,
                "{stored:?}"
            );
        }
        assert_eq!(off(Gesture::IdeaAdopt).to_stored(), "idea-adopt");
    }

    #[test]
    fn 読めない値は既定に戻る() {
        for value in ["", ",", "off", "{\"idea-adopt\":false}", "IDEA-ADOPT", "1"] {
            assert_eq!(
                Gestures::from_storage(Some(value)),
                Gestures::default(),
                "{value:?}"
            );
        }
        // 新しい版が足した名前だけを飛ばし、知っているものは残す
        assert_eq!(
            Gestures::from_storage(Some("later,idea-decline")),
            off(Gesture::IdeaDecline)
        );
    }

    /// 指の動きを受ける所が増えたら、[`TABLE`] か [`FIXED`] に足し忘れていないかをここで気づく。見るのは
    /// 動かしている間・離したとき・wheel を受ける行の数で、押し始めだけを見る所と、伝播を止めるだけの行、
    /// ポインターを乗せたときの印（palette・search の pointermove）は払う操作ではないので数えない。
    #[test]
    fn 指の動きを受ける所は一覧にあるものだけ() {
        let mut found = Vec::new();
        let mut folders = vec![std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/view"
        ))];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                let count = text
                    .lines()
                    .filter(|line| !line.contains("stop_propagation"))
                    .filter(|line| {
                        ["on:", "ev::"].iter().any(|from| {
                            ["touchmove", "touchend", "pointerup", "wheel"]
                                .iter()
                                .any(|event| line.contains(&format!("{from}{event}")))
                        })
                    })
                    .count();
                if count > 0 {
                    let name = path.file_name().unwrap().to_str().unwrap();
                    found.push(format!("{name} {count}"));
                }
            }
        }
        found.sort();
        // Idea の画面は、指（pointerup）とトラックパッド（wheel）の2つ
        assert_eq!(found, ["annotate.rs 1", "idea_swipe.rs 2", "works.rs 1"]);
    }
}
