//! 要求が、Deck の画面を開いている人のものかを見分ける。決まりは [`crate::terminal::access`]（#170）と同じで、
//! ここでは見出しから事実を集めるだけにする。
//!
//! Tailscale の利用者で入る形（トークンを打たない）でも、画面だけが付ける見出し
//! （[`deck_api::SCREEN_HEADER`]）と同じオリジンの `Origin` があれば人になる。API のトークンを持つエージェントと、
//! 画面の印のない素の要求は人にならない。印は偽れるので、わざと人を名乗るものは止められない
//! （docs/security.md）。

use axum::http::{HeaderMap, header};
use deck_api::SCREEN_HEADER;

use super::auth::Authenticated;
use crate::Service;
use crate::terminal::access::{Actor, Ask, Facts, Origin, Refusal, actor};

/// 人の要求でない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NotPerson {
    /// API のトークンを設定していない Deck。だれでも届くので、人かどうかを決められない。
    NoToken,
    /// 別のオリジンのページから来た。
    OtherOrigin,
    /// トークンか、画面の印のない要求。
    NotFromScreen,
}

/// 要求がだれのものか。画面の見分けは、どの口もここを通す（端末の口は `http/terminals.rs`）。
///
/// `tailscale` は、Tailscale の利用者の見出しで認証を通ったか。`screen` は、その口の画面が付ける
/// [`SCREEN_HEADER`] の値。
pub(super) fn who(
    service: &Service,
    headers: &HeaderMap,
    tailscale: bool,
    screen: &str,
    ask: Ask,
) -> Result<Actor, Refusal> {
    let token = service.api_token();
    let bearer = token.is_some_and(|token| token.allows_bearer(headers));
    // 画面は Cookie で入るので、`Authorization` は付けない。正しいトークンでないものが付いていれば、
    // 人ともトークンともみなさない。
    let plain = !headers.contains_key(header::AUTHORIZATION);
    actor(&Facts {
        token_configured: token.is_some(),
        bearer,
        cookie: plain && token.is_some_and(|token| token.allows_cookie(headers)),
        tailscale: plain && tailscale,
        screen: from_screen(headers, screen),
        origin: origin(headers),
        ask,
    })
}

fn from_screen(headers: &HeaderMap, screen: &str) -> bool {
    let mut screens = headers.get_all(SCREEN_HEADER).iter();
    matches!((screens.next(), screens.next()), (Some(value), None) if value == screen)
}

fn origin(headers: &HeaderMap) -> Origin {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    match (origins.next(), origins.next()) {
        (None, _) => Origin::Absent,
        (Some(_), None) if super::origin_allowed(headers) => Origin::Same,
        _ => Origin::Other,
    }
}

/// 作業を始める要求と会話への発言が、Deck の画面を開いている人のものか（#1455）。違っても受けるが、bot の停止中は
/// 起こさない。
pub(super) fn sessions_person(
    service: &Service,
    headers: &HeaderMap,
    authenticated: Option<&Authenticated>,
) -> bool {
    check_person(
        service,
        headers,
        authenticated,
        deck_api::SESSIONS_SCREEN,
        Ask::Write,
    )
    .is_ok()
}

/// 人の要求かを確かめる。引数は [`who`] と同じ。
pub(super) fn check_person(
    service: &Service,
    headers: &HeaderMap,
    authenticated: Option<&Authenticated>,
    screen: &str,
    ask: Ask,
) -> Result<(), NotPerson> {
    let tailscale = matches!(authenticated, Some(Authenticated::Tailscale(_)));
    match who(service, headers, tailscale, screen, ask) {
        Ok(Actor::Person) => Ok(()),
        Ok(Actor::Token) | Err(Refusal::NotFromScreen) => Err(NotPerson::NotFromScreen),
        Err(Refusal::TokenNotConfigured) => Err(NotPerson::NoToken),
        Err(Refusal::OtherOrigin) => Err(NotPerson::OtherOrigin),
    }
}
