//! 要求が、Deck の画面を開いている人のものかを見分ける。決まりは [`crate::terminal::access`]（#170）と同じで、
//! ここでは見出しから事実を集めるだけにする。
//!
//! Tailscale の利用者で入る形（トークンを打たない）でも、画面だけが付ける見出し
//! （[`deck_api::SCREEN_HEADER`]）と同じオリジンの `Origin` があれば人になる。API のトークンを持つエージェントと、
//! 画面の印のない素の要求は人にならない。印は偽れるので、わざと人を名乗るものは止められない
//! （docs/security.md）。

use axum::http::{HeaderMap, header};
use deck_api::{SCREEN_HEADER, TOKEN_COOKIE};

use super::auth::Authenticated;
use crate::Service;
use crate::auth::cookies;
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

/// 人の要求かを確かめる。`screen` は、その口の画面が付ける [`SCREEN_HEADER`] の値。
pub(super) fn check_person(
    service: &Service,
    headers: &HeaderMap,
    authenticated: Option<&Authenticated>,
    screen: &str,
    ask: Ask,
) -> Result<(), NotPerson> {
    let token = service.api_token();
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let origin = match (origins.next(), origins.next()) {
        (None, _) => Origin::Absent,
        (Some(_), None) if super::origin_allowed(headers) => Origin::Same,
        _ => Origin::Other,
    };
    let mut screens = headers.get_all(SCREEN_HEADER).iter();
    let from_screen = match (screens.next(), screens.next()) {
        (Some(value), None) => value.as_bytes() == screen.as_bytes(),
        _ => false,
    };
    let facts = Facts {
        token_configured: token.is_some(),
        // 画面は Cookie で入るので、この見出しは付けない。中身が違っても、あればトークンの側とみなす。
        bearer: headers.contains_key(header::AUTHORIZATION),
        cookie: token.is_some_and(|token| {
            cookies(headers, TOKEN_COOKIE)
                .filter_map(|value| std::str::from_utf8(value).ok())
                .any(|value| token.matches(value))
        }),
        tailscale: matches!(authenticated, Some(Authenticated::Tailscale(_))),
        screen: from_screen,
        origin,
        ask,
    };
    match actor(&facts) {
        Ok(Actor::Person) => Ok(()),
        Ok(Actor::Token) | Err(Refusal::NotFromScreen) => Err(NotPerson::NotFromScreen),
        Err(Refusal::TokenNotConfigured) => Err(NotPerson::NoToken),
        Err(Refusal::OtherOrigin) => Err(NotPerson::OtherOrigin),
    }
}
