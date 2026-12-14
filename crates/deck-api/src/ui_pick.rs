//! 画面の UI の要素を選んで修正の指示を出す mod（UI pick）と、企画ごとの mod の設定。
//!
//! 画面の持ち主（その画面のコードを持つ企画）は、deck-service が URL と mod の設定から決める。
//! クライアントは URL を渡すだけにする。
//!
//! # 持ち主の決め方
//!
//! 有効な UI pick の mod のうち、URL に当てはまるものを選ぶ。[`PageMatch::DeckWeb`] はこのサービスが
//! 配る `/web/` の下のすべてに当てはまる。[`PageMatch::Url`] のパスの先頭は区切りの単位で比べる
//! （`/app` は `/app/x` に当てはまり、`/application` には当てはまらない）。複数が当てはまれば、
//! オリジンも指定した `Url` を `DeckWeb` より先にし、`Url` どうしはパスの先頭が長いほうを選ぶ。
//! 同じ条件が重なる設定は、保存のときに `conflict` で断る。mod は既定でどの企画も無効。
//! mod の設定は `StateSnapshot` に入れない。
//!
//! # 指示メモを作る（`POST /v2/projects/{project}/ui-notes`）
//!
//! サービスは指示メモを保存してから送り先へ送り、結果を [`UiNote::delivery`] に残して返す。
//! 送る前の状態は持たない。同じ `idempotency_key` の再送には保存済みの指示メモを返し、送り直さない。
//! 次のものは `invalid`（400）にする。
//!
//! - 要素の数が 1 から [`MAX_PICK_ELEMENTS`] の範囲の外。
//! - 要素の文字が [`MAX_PICK_TEXT_CHARS`] 文字より長い（切るのはクライアントの役目）。
//! - セレクタが [`MAX_PICK_SELECTOR_CHARS`] 文字より、指示文が [`MAX_UI_NOTE_TEXT_CHARS`] 文字より長い。
//! - `page.url` から決めた持ち主が、ルートの `{project}` と違う。
//! - 送り先が `ChannelRef::Project({project})` でも、`{project}` のしまっていない Track の
//!   `ChannelRef::Track` でもない。
//!
//! # 送り先
//!
//! [`PickContext::destinations`] の先頭は企画の dot で、その後に企画のしまっていない Track が続く
//! （送れるものを先にし、それぞれ Track を最近更新した順）。Track へ送る指示メモは、その Track の
//! 作業セッションに届く。相手は、Track に直接、またはつないだ Issue の作業に紐づいた作業用
//! （`SessionRole::Work`）のセッションのうち、Deck が持っている（プロセスが動いているか、止めてあって
//! 次の送信で起こせる）もので、最後の観測が新しいものを、送るたびに選ぶ。1つもなければ
//! [`DestinationOption::unavailable`] に理由を入れ、送ると [`NoteDelivery::Failed`] になる。
//! 新しい作業セッションは起動しない。
//!
//! # 指示メモから Issue を作る（`POST /v2/ui-notes/{note}/issue`）
//!
//! dot を通さずに、指示メモの企画のリポジトリに Issue を1つ作る（送れたかどうかは問わない）。本文は
//! dot に送る文（[`ui_note_prompt`]）と同じで、画像は添えずに Deck に残す。作った Issue は
//! [`UiNote::issue`] に残し、2回目からはそれを返す。作成の応答が失われても、本文の印
//! （`<!-- project-deck-ui-note: {note} -->`）で見つけて引き取る。企画のリポジトリが1つに決まらなければ
//! `invalid`、GitHub に書けなければ `upstream`。
//!
//! # 画像（`POST /v2/projects/{project}/ui-pick-images`）
//!
//! 指示メモより先に送る。本文は画像そのもの（`Content-Type` は [`PICK_IMAGE_CONTENT_TYPES`] のどれか、
//! 大きさは [`crate::MAX_IMAGE_BYTES`] まで。multipart は使わない）。鍵は問い合わせ文字列
//! （[`PickImageUploadQuery`]）に入れ、応答は [`PickImageRef`]。幅と高さはサービスが画像から読む。
//!
//! # 送信元の検査
//!
//! 指示メモはエージェントを動かすので、書き込みのルートでは次を課す。指示メモの作成と送り直しは
//! `Content-Type: application/json` だけ、画像の投稿は画像の型だけを受け付ける。要求に `Origin` が
//! あれば、同じオリジンでなければ `forbidden`（403）にする。別のオリジンを通すのは、ルートの企画
//! （送り直しでは指示メモの企画）の有効な mod にあるオリジンだけで、指示メモの作成と送り直しでは
//! `page.url` のオリジンも `Origin` と同じであることを求める。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{
    ChannelRef, IdeaIssue, IdempotencyKey, PickImageId, ProjectId, ReportMedia, SessionId,
    Timestamp, TurnId, UiNoteId,
};

/// 1つの指示メモで選べる要素の数の上限。
pub const MAX_PICK_ELEMENTS: usize = 8;
/// 要素の文字（[`PickedElement::text`]）の上限（バイトではなく文字の数）。
pub const MAX_PICK_TEXT_CHARS: usize = 200;
/// CSS セレクタ（[`PickedElement::selector`]）の上限（文字の数）。
pub const MAX_PICK_SELECTOR_CHARS: usize = 512;
/// 指示文の上限（文字の数）。
pub const MAX_UI_NOTE_TEXT_CHARS: usize = 4000;
/// 貼れる画像の `Content-Type`。大きさの上限は [`crate::MAX_IMAGE_BYTES`]。
pub const PICK_IMAGE_CONTENT_TYPES: [&str; 2] = ["image/png", "image/jpeg"];

/// 選んだときの画面。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PageContext {
    /// ハッシュまで含めた URL（`http://127.0.0.1:18765/web/#/projects/p1`）。
    pub url: String,
    /// `document.title`。
    pub title: String,
    pub viewport: Viewport,
}

/// 表示領域の大きさ（CSS ピクセル）。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

/// 要素の位置と大きさ。ページの左上が原点の CSS ピクセルで、小数は切り捨てる。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PageRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// `data-ui` と `data-ui-key` の属性の値。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiMark {
    /// 部品の名前（`work-card`）。
    pub name: String,
    /// 部品が表すデータの ID（`owner/repo#123`）。ないこともある。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// 選んだ1つの要素。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PickedElement {
    /// 外側から内側への並び。選んだ要素そのものに印があれば最後に入る。
    pub ui_marks: Vec<UiMark>,
    /// 要素を指す CSS セレクタ。手がかりで、DOM が変わると外れることがある。
    pub selector: String,
    /// 小文字のタグ名（`button`）。
    pub tag: String,
    /// 見えている文字。空白をつめ、[`MAX_PICK_TEXT_CHARS`] 文字で切る。
    pub text: String,
    pub rect: PageRect,
}

/// 貼った画像への参照。本体は `GET /v2/ui-pick-images/{image}` で取る。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PickImageRef {
    pub id: PickImageId,
    /// 種類・バイト数・幅と高さ。`kind` は常に画像。
    pub media: ReportMedia,
}

/// 選んだ結果。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiPick {
    pub page: PageContext,
    /// 1 から [`MAX_PICK_ELEMENTS`] 個。順番は選んだ順で、指示の文の「要素 1」「要素 2」に対応する。
    pub elements: Vec<PickedElement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<PickImageRef>,
}

/// 指示メモ。送れたかどうかに関わらず Deck に残す。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiNote {
    pub id: UiNoteId,
    /// 画面の持ち主の企画。
    pub project: ProjectId,
    /// 利用者が書いた指示（Markdown）。
    pub text: String,
    pub pick: UiPick,
    /// 送り先。`ChannelRef::Project(project)`（企画の dot）か、企画の Track（その作業セッション）。
    pub destination: ChannelRef,
    pub created_at: Timestamp,
    pub delivery: NoteDelivery,
    /// 指示メモから作った Issue（`POST /v2/ui-notes/{note}/issue`）。作っていなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<IdeaIssue>,
}

/// 送った結果。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum NoteDelivery {
    Sent(NoteSent),
    /// 指示メモは残り、送り直せる。
    Failed(NoteFailed),
}
crate::adjacent::adjacent_deserialize!(NoteDelivery, content = "data", {
    "sent" => Sent(NoteSent),
    "failed" => Failed(NoteFailed),
});

/// 送れた。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteSent {
    pub session: SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// 相手が作業中で、受け付けて順番を待っている。
    pub queued: bool,
}

/// 送れなかった。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteFailed {
    /// 画面に出す理由。
    pub error: String,
}

/// 指示メモを作って送る（`POST /v2/projects/{project}/ui-notes`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateUiNoteRequest {
    pub idempotency_key: IdempotencyKey,
    pub text: String,
    pub pick: UiPick,
    pub destination: ChannelRef,
}

/// 送れなかった指示メモを送り直す（`POST /v2/ui-notes/{note}/resend`）。`delivery` が `failed` で
/// ないものは `conflict`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResendUiNoteRequest {
    pub idempotency_key: IdempotencyKey,
}

/// 指示メモから Issue を作る（`POST /v2/ui-notes/{note}/issue`）。dot を通さずに、企画のリポジトリ
/// に Issue を1つ作り、[`UiNote::issue`] に残す。作ってあればそれを返し、もう1つは作らない。
/// 企画のリポジトリが1つに決まらなければ `invalid`。送れたかどうかは問わない。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateUiNoteIssueRequest {
    pub idempotency_key: IdempotencyKey,
}

/// `GET /v2/projects/{project}/ui-notes` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiNotePage {
    pub project: ProjectId,
    /// 新しい順。
    pub notes: Vec<UiNote>,
}

/// 画像の投稿の問い合わせ文字列。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PickImageUploadQuery {
    pub idempotency_key: IdempotencyKey,
}

/// `GET /v2/ui-pick/context` の問い合わせ文字列。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PickContextQuery {
    /// 開いている画面の URL（ハッシュまで）。
    pub url: String,
}

/// この画面で UI pick を使えるか。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PickContext {
    /// 画面の持ち主。mod が有効な企画がなければ省き、画面は選ぶボタンを出さない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    /// 持ち主の企画の名前。別のオリジンの画面は企画の一覧を持たないので、帯にこれを出す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    /// 送り先の候補。先頭が既定。持ち主がなければ空。
    pub destinations: Vec<DestinationOption>,
}

/// 送り先の候補。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DestinationOption {
    pub channel: ChannelRef,
    /// 画面に出す名前（「Project Deck の dot」「Track「余白の調整」の作業セッション」）。
    pub label: String,
    /// 送れない理由。省かれていれば送れる。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

/// 企画ごとの mod の設定。（企画、[`ModConfig`] の種類）ごとに1件。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectMod {
    pub project: ProjectId,
    pub enabled: bool,
    pub config: ModConfig,
    pub updated_at: Timestamp,
}

/// mod の種類と、その設定。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ModConfig {
    UiPick(UiPickConfig),
}
crate::adjacent::adjacent_deserialize!(ModConfig, content = "data", {
    "ui_pick" => UiPick(UiPickConfig),
});

/// UI pick の設定。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UiPickConfig {
    /// この企画が持ち主になる画面。
    pub pages: Vec<PageMatch>,
}

/// 画面の当てはめ方。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum PageMatch {
    /// このサービスが配る deck-web（`/web/`）。ホスト名は問わない。
    DeckWeb,
    /// 別のオリジンの画面。
    Url(UrlPageMatch),
}
crate::adjacent::adjacent_deserialize!(PageMatch, content = "data", {
    "deck_web" => DeckWeb,
    "url" => Url(UrlPageMatch),
});

/// オリジンとパスの先頭で指す画面。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct UrlPageMatch {
    /// `http://127.0.0.1:8000` の形（末尾の `/` は付けない）。
    pub origin: String,
    /// `/` で始まるパスの先頭。
    pub path_prefix: String,
}

/// `GET /v2/projects/{project}/mods` の応答。保存した設定だけを返し、1度も保存していない mod は
/// 入らない（無効と同じ）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectModList {
    pub project: ProjectId,
    pub mods: Vec<ProjectMod>,
}

/// mod の設定を置き換える（`POST /v2/projects/{project}/mods`）。同じ種類の設定があれば置き換える。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetProjectModRequest {
    pub enabled: bool,
    pub config: ModConfig,
}

/// 外の画面から来た値を1行にする。改行で指示の文の見出しや項目に見せかけられないようにする。
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{2028}' | '\u{2029}' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

/// 指示メモを AI に渡す文（Markdown）。サービスが dot に送る文と、deck-pick がコピーしてほかのエージェントなどに
/// 貼る写しは、この関数で作る。`note` が `None`（保存する前の写し）なら、末尾の指示メモの番号を省く。
pub fn ui_note_prompt(text: &str, pick: &UiPick, note: Option<&UiNoteId>) -> String {
    let page = &pick.page;
    let mut out = format!(
        "## 画面の修正の指示（UI pick）\n\n{}\nページ：{} ／ 表示領域：{}×{}\n",
        one_line(&page.url),
        one_line(&page.title),
        page.viewport.width,
        page.viewport.height,
    );
    for (index, element) in pick.elements.iter().enumerate() {
        out += &format!("\n### 要素 {}\n", index + 1);
        if element.ui_marks.is_empty() {
            out += &format!("- タグ：{}\n", one_line(&element.tag));
        } else {
            let marks: Vec<String> = element
                .ui_marks
                .iter()
                .map(|mark| match &mark.key {
                    Some(key) => format!("{}[{}]", one_line(&mark.name), one_line(key)),
                    None => one_line(&mark.name),
                })
                .collect();
            out += &format!("- 部品：{}\n", marks.join(" › "));
        }
        let rect = element.rect;
        out += &format!(
            "- セレクタ：{}\n- 文字：「{}」\n- 位置：x {}, y {}, 幅 {}, 高さ {}\n",
            one_line(&element.selector),
            one_line(&element.text),
            rect.x,
            rect.y,
            rect.width,
            rect.height,
        );
    }
    out += &format!("\n### 指示\n{}\n\n", text.trim_end());
    match (note, pick.image.is_some()) {
        (Some(id), true) => out += &format!("（指示メモ {}。画像 1 枚つき）", id.0),
        (Some(id), false) => out += &format!("（指示メモ {}）", id.0),
        (None, true) => out += "（画像 1 枚つき）",
        (None, false) => out.truncate(out.trim_end().len()),
    }
    out
}
