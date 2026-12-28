//! 同時に開ける端末の数。PC ごとに数える。

use super::access::Actor;

/// 1台の PC で同時に開ける数。
pub const PER_HOST: usize = 4;
/// そのうち、トークンの要求（エージェント）が開ける数。残りは人のために空けておく。
pub const TOKENS_PER_HOST: usize = 2;

/// もう開けないわけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Full {
    /// その PC の分が埋まっている。
    Host,
    /// その PC の、トークンの分が埋まっている。
    Tokens,
}

impl std::fmt::Display for Full {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Full::Host => write!(f, "この PC で同時に開ける端末は {PER_HOST} つまで"),
            Full::Tokens => write!(
                f,
                "この PC でトークンから同時に開ける端末は {TOKENS_PER_HOST} つまで"
            ),
        }
    }
}

/// `host` に `actor` がもう1つ開けるか。`open` は今開いている端末の、PC と開いたもの（切れているが
/// まだ閉じていないものも入れる）。数えてから起こすまでは、呼ぶ側が1つの鍵で囲む。
pub fn room<'a>(
    open: impl IntoIterator<Item = (&'a str, Actor)>,
    host: &str,
    actor: Actor,
) -> Result<(), Full> {
    let (mut all, mut tokens) = (0, 0);
    for (_, owner) in open.into_iter().filter(|(at, _)| *at == host) {
        all += 1;
        tokens += usize::from(owner == Actor::Token);
    }
    if all >= PER_HOST {
        Err(Full::Host)
    } else if actor == Actor::Token && tokens >= TOKENS_PER_HOST {
        Err(Full::Tokens)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Actor::{Person, Token};
    use super::*;

    #[test]
    fn people_still_have_room_after_tokens_fill_theirs() {
        let mut open = vec![("server", Token), ("server", Token)];
        assert_eq!(room(open.clone(), "server", Token), Err(Full::Tokens));
        for _ in 0..2 {
            assert_eq!(room(open.clone(), "server", Person), Ok(()));
            open.push(("server", Person));
        }
        assert_eq!(room(open.clone(), "server", Person), Err(Full::Host));
        assert_eq!(room(open, "server", Token), Err(Full::Host));
    }

    #[test]
    fn people_can_use_every_place() {
        let open = [("server", Person); PER_HOST - 1];
        assert_eq!(room(open, "server", Person), Ok(()));
        assert_eq!(room(open, "server", Token), Ok(()));
        let open = [("server", Person); PER_HOST];
        assert_eq!(room(open, "server", Person), Err(Full::Host));
        assert_eq!(room(open, "server", Token), Err(Full::Host));
    }

    #[test]
    fn other_hosts_are_not_counted() {
        let open = [("mac", Token), ("mac", Token), ("mac", Person)];
        assert_eq!(room(open, "server", Token), Ok(()));
        assert_eq!(room(open, "mac", Token), Err(Full::Tokens));
        assert_eq!(room([], "server", Token), Ok(()));
    }
}
