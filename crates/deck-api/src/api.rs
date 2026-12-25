//! API のルートとエラー。HTTP の取り決め（型にならないもの）もここに書く。
//!
//! # HTTP の取り決め
//!
//! - 本文は JSON（UTF-8）。クライアントが `Accept-Encoding: gzip` を送れば gzip で返す。
//! - 応答には全体の版番号を [`REV_HEADER`] で付ける。`GET /v2/state` は `ETag: "<rev>"` も付け、
//!   `If-None-Match` が同じなら 304 を返す（[`crate::Rev::etag`]）。
//! - `GET /v2/events` は SSE。`id:` に `rev`、`data:` に [`crate::EventEnvelope`] の JSON を入れる。
//!   記録しない出来事（`MessageDelta` と `Gap`）には `id:` を付けない（`Last-Event-ID` を進めないため）。
//!   再接続は `Last-Event-ID` か `?since=`。サービスは出来事がなくても30秒ごとに SSE のコメント行
//!   （`: keep-alive`）を送る。`?ping=true` なら代わりに15秒ごとに `event: ping`（`data: 1`）を送る
//!   （ブラウザの EventSource はコメント行を出来事にしないため。Web 版が使う）。
//! - 失敗は [`ApiError`] の JSON と [`ApiErrorKind::http_status`] の状態で返す。例外は、本文の
//!   大きさの上限を超えた要求（413）と受けない `Content-Type`（415）で、どちらも `kind` は `invalid`。
//!   上限はルートごとに決め（JSON は既定で 1 MiB、画像・動画は形式ごと）、申告のない本文も受け取り
//!   ながら数えて、超えたところで読むのをやめる。
//! - 書き込みの要求は `idempotency_key` を持ち、同じ鍵の再送は最初の結果を返す。企画の Active・種類のタグ・
//!   アイコンの書き込みは値を置き換えるだけで、同じ要求を何度送っても同じ結果になるので、鍵を持たない。
//! - 報告の投稿と取得だけは本文が JSON ではない（`report.rs`）。UI pick の画像の投稿と取得も
//!   本文が画像そのもの（`ui_pick.rs`）。企画の mod の設定、端末の「開発に使える」の印、企画の端末も
//!   値の置き換えなので、鍵を持たない。Vault の書類の保存は版を確かめ、同じ中身の再送を成功にするので、
//!   鍵を持たない（`vault.rs`）。
//!
//! # 版番号（rev）を上げるとき
//!
//! サービスは、画面に出る値が変わったときに `rev` を1つ上げ、その変化を出来事として記録する。
//!
//! - 上げる：企画・作業・セッション・紐づけ・判断待ち・発言・全体の流れ・取得元の状態の追加と変更。
//!   セッションの `freshness` の値が変わるときも（どちらの向きでも、`unobserved` との行き来も）、
//!   サービスがその時刻に `SessionUpdated` を記録して上げる。
//! - 上げない：`state` も `freshness` も変わらない再観測（`observed.at` だけの更新）。サービスは
//!   保存側で観測の時刻だけを保存する。クライアントに届く `observed.at` は、次にその
//!   セッションの `SessionUpdated` が出るまで古いままでよい（表示の判断は `freshness` で行う）。
//! - [`crate::DeckEvent::MessageDelta`] は `rev` を進めず、その時点の `rev` を入れて送る。記録せず、
//!   `since` での再送もしない（途中経過は、あとから届く発言で置き換わるため）。
//!
//! このため、304 や SSE のコメント行を受けた時刻には、手元の状態がまだ最新だと分かる。クライアントは
//! [`crate::Freshness::for_display`] に渡す時刻（`generated_at`）を、最後にそれを受けた時刻に進めてよい。
//!
//! # 型を増やすときの順序
//!
//! 生成した Swift の型は、知らない enum の値（`kind` や文字列の値）を読むと、その応答全体の読み込みに
//! 失敗する。iPhone のアプリはサービスより古い版が残ることがあるので、既存の enum に値を足すときは、
//! Swift のアプリを先に更新してから、サービスがその値を送り始める。struct に Option の欄を足すのは、
//! 古いアプリが無視するので順序を問わない。Option でない欄（`ProjectSummary::active`）を足すと、
//! 新しいアプリは古いサービスの応答を読めないので、サービスを先に更新し、サービスを戻すときは
//! アプリも戻す。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

/// 全体の版番号を返すヘッダー。
pub const REV_HEADER: &str = "X-Deck-Rev";

/// API のパスの先頭。`/v2` から始める。
pub const API_PREFIX: &str = "/v2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    Get,
    Post,
    Put,
}

/// 区画のルートの enum を宣言する。enum のほかに `ALL`・`method()`・`path()`・`name()` を作る。
/// `Route` への変換は [`lanes!`] が作る。
macro_rules! lane_routes {
    (
        $(#[$emeta:meta])*
        $vis:vis enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident = ($method:ident, $path:literal, $rname:literal) ),+ $(,)?
        }
    ) => {
        $(#[$emeta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        $vis enum $name {
            $( $(#[$vmeta])* $variant, )+
        }

        impl $name {
            /// 宣言の順の全ルート。
            pub const ALL: &'static [$name] = &[ $( $name::$variant, )+ ];

            pub fn method(self) -> $crate::Method {
                match self {
                    $( $name::$variant => $crate::Method::$method, )+
                }
            }

            /// パスのひな形。
            pub fn path(self) -> &'static str {
                match self {
                    $( $name::$variant => $path, )+
                }
            }

            /// ルートの名前（snake_case）。ルート一覧の見本と Swift のクライアントの照合に使う。
            pub fn name(self) -> &'static str {
                match self {
                    $( $name::$variant => $rname, )+
                }
            }
        }
    };
}

/// 区画の一覧から [`Route`] を作る。新しいルートは区画のファイル（`api/<区画>.rs`）にだけ書き、
/// この一覧は区画を足すときだけ変える。
macro_rules! lanes {
    ( $( $variant:ident ( $ty:ident ) = $lane:literal ),+ $(,)? ) => {
        /// API のルート。区画ごとの enum を包む。パスの `{…}` は ID で置き換える。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Route {
            $( $variant($ty), )+
        }

        $(
            impl From<$ty> for Route {
                fn from(route: $ty) -> Route {
                    Route::$variant(route)
                }
            }
        )+

        impl Route {
            /// 全ルート。区画の順で、区画の中は宣言の順。
            pub fn all() -> impl Iterator<Item = Route> {
                std::iter::empty()
                    $( .chain($ty::ALL.iter().copied().map(Route::$variant)) )+
            }

            pub fn method(self) -> Method {
                match self {
                    $( Route::$variant(route) => route.method(), )+
                }
            }

            /// パスのひな形。
            pub fn path(self) -> &'static str {
                match self {
                    $( Route::$variant(route) => route.path(), )+
                }
            }

            /// ルートの名前（snake_case）。
            pub fn name(self) -> &'static str {
                match self {
                    $( Route::$variant(route) => route.name(), )+
                }
            }

            /// ルートの区画の名前。
            pub fn lane(self) -> &'static str {
                match self {
                    $( Route::$variant(_) => $lane, )+
                }
            }
        }
    };
}

mod attention;
mod bot_control;
mod devices;
mod dot;
mod ideas;
mod merge_queue;
mod projects;
mod reports;
mod sessions;
mod settings;
mod state;
mod threads;
mod tracks;
mod ui_pick;
mod vault;

pub use attention::AttentionRoute;
pub use bot_control::BotControlRoute;
pub use devices::DeviceRoute;
pub use dot::DotRoute;
pub use ideas::IdeaRoute;
pub use merge_queue::MergeQueueRoute;
pub use projects::ProjectRoute;
pub use reports::ReportRoute;
pub use sessions::SessionRoute;
pub use settings::SettingsRoute;
pub use state::StateRoute;
pub use threads::ThreadRoute;
pub use tracks::TrackRoute;
pub use ui_pick::UiPickRoute;
pub use vault::VaultRoute;

lanes! {
    State(StateRoute) = "state",
    Sessions(SessionRoute) = "sessions",
    Attention(AttentionRoute) = "attention",
    Dot(DotRoute) = "dot",
    Ideas(IdeaRoute) = "ideas",
    Settings(SettingsRoute) = "settings",
    Reports(ReportRoute) = "reports",
    Projects(ProjectRoute) = "projects",
    Threads(ThreadRoute) = "threads",
    Tracks(TrackRoute) = "tracks",
    UiPick(UiPickRoute) = "ui_pick",
    Devices(DeviceRoute) = "devices",
    MergeQueue(MergeQueueRoute) = "merge_queue",
    Vault(VaultRoute) = "vault",
    BotControl(BotControlRoute) = "bot_control",
}

/// 失敗の種類。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApiErrorKind {
    NotFound,
    /// 取得元からまだ一度も取れていない。
    NotFetched,
    /// 要求の形や値が正しくない。
    Invalid,
    /// 許されない操作（観測しているだけのセッションへの送信など）。
    Forbidden,
    /// 今の状態と食い違う（閉じた判断待ちへの回答など）。
    Conflict,
    /// 取得元（GitHub、Claude Code）が失敗した。
    Upstream,
    /// 保存先の上限に達していて、受け付けられない（報告のファイルの合計など）。
    StorageFull,
    Internal,
}

impl ApiErrorKind {
    pub fn http_status(self) -> u16 {
        match self {
            ApiErrorKind::NotFound => 404,
            ApiErrorKind::NotFetched => 503,
            ApiErrorKind::Invalid => 400,
            ApiErrorKind::Forbidden => 403,
            ApiErrorKind::Conflict => 409,
            ApiErrorKind::Upstream => 502,
            ApiErrorKind::StorageFull => 507,
            ApiErrorKind::Internal => 500,
        }
    }
}

/// 失敗の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApiError {
    pub kind: ApiErrorKind,
    /// 画面に出せる説明。
    pub message: String,
    /// 断られたあとに利用者ができること。画面はこれでボタンを出し分ける（文の中身で見分けない）。
    /// 分からないとき・特にないときは省く。前の版のサービスの応答にもない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<ApiErrorHint>,
    /// 許可の答えや起動を断った理由の名前（[`crate::approval_kinds`]、#90）。`kind` と `hint` より細かい。
    /// ない応答と、知らない名前は、今までどおり `kind` と `hint` で扱う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_kind: Option<String>,
}

/// 失敗のあとにできること（[`ApiError::hint`]）。
///
/// 前の版のクライアント（Swift のアプリ）が読めなくなるので、値は減らさず、足すときはクライアントを先に
/// 合わせる。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApiErrorHint {
    /// このセッションはもう再開できない（作業フォルダが消えた、終わった など）。続けるなら新しい
    /// セッションで始める。
    NewSession,
    /// 今は受け付けられないが、少し待って同じことをすれば通る（前の実行のプロセスがまだ動いている、
    /// チェックポイントへ戻している途中 など）。
    RetryLater,
    /// 戻し方のない戻せない判断（[`crate::AttentionItem::lacks_rollback`]）なので、進める答え（選択肢を
    /// 選ぶこと）は受け付けない（#268③）。取り下げる（dismiss）と、戻し方を付けて聞き直すよう
    /// エージェントに返す。
    RollbackNeeded,
}

impl ApiError {
    /// 種類と説明だけの失敗。
    pub fn new(kind: ApiErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            hint: None,
            approval_kind: None,
        }
    }

    /// `hint` を付けた失敗。
    pub fn with_hint(mut self, hint: ApiErrorHint) -> Self {
        self.hint = Some(hint);
        self
    }

    /// `approval_kind`（[`crate::approval_kinds`]）を付けた失敗。
    pub fn with_approval_kind(mut self, kind: &str) -> Self {
        self.approval_kind = Some(kind.into());
        self
    }

    /// 確認の中身が変わったので、新しいカードを見て答え直してもらう断りか。`hint` が `retry_later` でも、
    /// 同じ答えを自動で送り直さない。409 は判断待ちが閉じているので含めない。
    pub fn asks_fresh_answer(&self) -> bool {
        use crate::approval_kinds::{APPROVAL_VALIDATION_CONFLICT, FINGERPRINT_MISMATCH};
        self.kind != ApiErrorKind::Conflict
            && matches!(
                self.approval_kind.as_deref(),
                Some(APPROVAL_VALIDATION_CONFLICT | FINGERPRINT_MISMATCH)
            )
    }

    /// 文字だけを返す口（CLI・MCP）の文。`approval_kind` があれば、読む側が見分けられるよう後ろに添える。
    pub fn text(&self) -> String {
        match &self.approval_kind {
            Some(kind) => format!("{}（approval_kind: {kind}）", self.message),
            None => self.message.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn only_a_changed_open_approval_asks_for_a_fresh_answer() {
        use crate::approval_kinds::{
            APPROVAL_VALIDATION_CONFLICT, FINGERPRINT_MISMATCH, VALIDATION_UNAVAILABLE,
        };
        let error = |kind| ApiError::new(kind, "だめ");
        let changed =
            error(ApiErrorKind::NotFetched).with_approval_kind(APPROVAL_VALIDATION_CONFLICT);
        assert!(changed.asks_fresh_answer());
        assert_eq!(
            changed.text(),
            "だめ（approval_kind: approval_validation_conflict）"
        );
        let mismatch = error(ApiErrorKind::Invalid).with_approval_kind(FINGERPRINT_MISMATCH);
        assert!(mismatch.asks_fresh_answer());
        // 閉じた判断待ち（409）と、待てば通る断りは含めない
        assert!(
            !error(ApiErrorKind::Conflict)
                .with_approval_kind(APPROVAL_VALIDATION_CONFLICT)
                .asks_fresh_answer()
        );
        assert!(
            !error(ApiErrorKind::NotFetched)
                .with_approval_kind(VALIDATION_UNAVAILABLE)
                .asks_fresh_answer()
        );
        assert!(!error(ApiErrorKind::NotFetched).asks_fresh_answer());
        assert_eq!(error(ApiErrorKind::NotFetched).text(), "だめ");
    }

    #[test]
    fn routes_are_unique_and_versioned() {
        let mut seen = HashSet::new();
        let mut names = HashSet::new();
        for route in Route::all() {
            assert!(route.path().starts_with(API_PREFIX), "{route:?}");
            assert!(
                seen.insert((route.method(), route.path())),
                "{route:?} が重複"
            );
            assert!(names.insert(route.name()), "{route:?} の名前が重複");
        }
    }

    /// `name()` は variant の名前の snake_case と一致する（マクロに書く名前の文字列のずれを見つける）。
    #[test]
    fn route_names_match_variant_names() {
        for route in Route::all() {
            // `Threads(GetThread)` から内側の variant の名前を取り出す。
            let debug = format!("{route:?}");
            let variant = debug
                .split_once('(')
                .and_then(|(_, rest)| rest.strip_suffix(')'))
                .unwrap_or_else(|| panic!("{debug} の形が想定と違う"));
            let mut snake = String::new();
            for (i, c) in variant.chars().enumerate() {
                if c.is_uppercase() {
                    if i > 0 {
                        snake.push('_');
                    }
                    snake.extend(c.to_lowercase());
                } else {
                    snake.push(c);
                }
            }
            assert_eq!(route.name(), snake, "{debug}");
        }
    }

    /// 区画は15。ルートの件数はここに書かない（ルートを足す PR が区画のファイルだけで済むように）。
    #[test]
    fn lane_names_are_unique() {
        let mut lanes = HashSet::new();
        for route in Route::all() {
            lanes.insert(route.lane());
        }
        assert_eq!(lanes.len(), 15);
    }
}
