//! 端末の口に来た要求が、人のものかトークン（エージェント）のものかを見分ける。
//!
//! Tailscale Serve は、本人の login で tailnet に入っているすべての PC の要求に利用者の見出しを付ける。
//! 見出しだけで人とみなすと、別の PC のエージェントがトークンを付け忘れた要求も人になるので、Deck の
//! 画面からの要求だと分かる印も求める。印は偽れるので、わざと人を名乗るものは止められない。

/// 端末を開いた、または触ろうとしているもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Actor {
    /// Deck に認証済みの端末の画面。
    Person,
    /// API のトークン（`Authorization: Bearer`）。
    Token,
}

impl Actor {
    /// `owner` が開いた端末を、見る・打つ・閉じることができるか。一覧に出すかもこれで決める。
    pub fn can_touch(self, owner: Actor) -> bool {
        self == Actor::Person || owner == Actor::Token
    }

    /// スイッチを変える・全部閉じることができるか。
    pub fn can_manage(self) -> bool {
        self == Actor::Person
    }
}

/// 要求の種類。画面の印の形が違う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// 読むだけの要求（`GET`）。同じオリジンだとブラウザは `Origin` を付けない。
    Read,
    /// 書き込み（`POST`・`PUT`）。
    Write,
    /// WebSocket の始まり。画面は見出しを足せないが、ブラウザが必ず `Origin` を付ける。
    Socket,
}

/// `Origin` の見出しと `Host` の比べ。2つ以上あるものと読めないものは [`Origin::Other`] にする。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Absent,
    Same,
    Other,
}

/// 見分けに使う事実。見出しを読んで集めるのは呼ぶ側。
#[derive(Debug, Clone, Copy)]
pub struct Facts {
    /// この Deck にトークンが設定してある。
    pub token_configured: bool,
    /// `Authorization: Bearer` に正しいトークンがある。
    pub bearer: bool,
    /// Cookie に正しいトークンがある。
    pub cookie: bool,
    /// Tailscale の利用者の見出しで認証を通った。
    pub tailscale: bool,
    /// 画面だけが付ける見出し（`X-Deck-Screen: terminal`）がある。
    pub screen: bool,
    pub origin: Origin,
    pub ask: Ask,
}

/// 断るわけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// トークンのない Deck。だれでも届くので、端末は使わせない。
    TokenNotConfigured,
    /// 別のオリジンのページから来た。
    OtherOrigin,
    /// トークンがなく、画面からの要求だとも分からない。
    NotFromScreen,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refusal::TokenNotConfigured => {
                "この Deck には API のトークンがないので、端末は使えない（設定の api_token_file）"
            }
            Refusal::OtherOrigin => "別のオリジンからは端末を使えない",
            Refusal::NotFromScreen => "画面の外から呼ぶときはトークンを付ける",
        })
    }
}

/// 要求が人のものか、トークンのものか。
pub fn actor(facts: &Facts) -> Result<Actor, Refusal> {
    if !facts.token_configured {
        return Err(Refusal::TokenNotConfigured);
    }
    if facts.origin == Origin::Other {
        return Err(Refusal::OtherOrigin);
    }
    // Bearer があれば、ほかの印があってもトークンとして扱う（権限の狭い側に倒す）。
    if facts.bearer {
        return Ok(Actor::Token);
    }
    let from_screen = match facts.ask {
        Ask::Read => facts.screen,
        Ask::Write => facts.screen && facts.origin == Origin::Same,
        Ask::Socket => facts.origin == Origin::Same,
    };
    if (facts.cookie || facts.tailscale) && from_screen {
        Ok(Actor::Person)
    } else {
        Err(Refusal::NotFromScreen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASKS: [Ask; 3] = [Ask::Read, Ask::Write, Ask::Socket];

    /// 何の印もない、トークンを設定した Deck への要求。
    fn bare(ask: Ask) -> Facts {
        Facts {
            token_configured: true,
            bearer: false,
            cookie: false,
            tailscale: false,
            screen: false,
            origin: Origin::Absent,
            ask,
        }
    }

    /// 本物の画面が送る形。
    fn screen(ask: Ask) -> Facts {
        Facts {
            screen: ask != Ask::Socket,
            origin: if ask == Ask::Read {
                Origin::Absent
            } else {
                Origin::Same
            },
            ..bare(ask)
        }
    }

    #[test]
    fn a_screen_with_a_cookie_or_tailscale_is_a_person() {
        for ask in ASKS {
            for (cookie, tailscale) in [(true, false), (false, true), (true, true)] {
                let facts = Facts {
                    cookie,
                    tailscale,
                    ..screen(ask)
                };
                assert_eq!(actor(&facts), Ok(Actor::Person), "{facts:?}");
            }
        }
    }

    /// 読むだけの要求にも、`Origin` が付くことがある。
    #[test]
    fn a_read_may_carry_the_same_origin() {
        let facts = Facts {
            cookie: true,
            origin: Origin::Same,
            ..screen(Ask::Read)
        };
        assert_eq!(actor(&facts), Ok(Actor::Person));
    }

    #[test]
    fn a_bearer_is_always_a_token_even_from_a_screen() {
        for ask in ASKS {
            for base in [bare(ask), screen(ask)] {
                for (cookie, tailscale) in [(false, false), (true, false), (false, true)] {
                    let facts = Facts {
                        bearer: true,
                        cookie,
                        tailscale,
                        ..base
                    };
                    assert_eq!(actor(&facts), Ok(Actor::Token), "{facts:?}");
                }
            }
        }
    }

    /// 別の PC のエージェントがトークンを付け忘れた、素の `curl`。
    #[test]
    fn tailscale_or_a_cookie_without_the_screen_marks_is_refused() {
        for ask in ASKS {
            for (cookie, tailscale) in [(true, false), (false, true)] {
                let facts = Facts {
                    cookie,
                    tailscale,
                    ..bare(ask)
                };
                assert_eq!(actor(&facts), Err(Refusal::NotFromScreen), "{facts:?}");
            }
        }
        // 書き込みは、見出しと Origin のどちらが欠けても断る。
        let write = Facts {
            tailscale: true,
            ..screen(Ask::Write)
        };
        for facts in [
            Facts {
                screen: false,
                ..write
            },
            Facts {
                origin: Origin::Absent,
                ..write
            },
        ] {
            assert_eq!(actor(&facts), Err(Refusal::NotFromScreen), "{facts:?}");
        }
        // WebSocket は、見出しがあっても Origin がなければ断る。
        let socket = Facts {
            tailscale: true,
            screen: true,
            ..bare(Ask::Socket)
        };
        assert_eq!(actor(&socket), Err(Refusal::NotFromScreen));
    }

    #[test]
    fn the_screen_marks_alone_are_refused() {
        for ask in ASKS {
            assert_eq!(actor(&screen(ask)), Err(Refusal::NotFromScreen));
        }
    }

    #[test]
    fn another_origin_is_refused_for_everyone() {
        for ask in ASKS {
            for (bearer, cookie, tailscale) in [
                (true, false, false),
                (false, true, false),
                (false, false, true),
            ] {
                let facts = Facts {
                    bearer,
                    cookie,
                    tailscale,
                    screen: true,
                    origin: Origin::Other,
                    ..bare(ask)
                };
                assert_eq!(actor(&facts), Err(Refusal::OtherOrigin), "{facts:?}");
            }
        }
    }

    #[test]
    fn a_deck_without_a_token_refuses_before_anything_else() {
        for ask in ASKS {
            let facts = Facts {
                token_configured: false,
                bearer: true,
                cookie: true,
                tailscale: true,
                ..screen(ask)
            };
            assert_eq!(actor(&facts), Err(Refusal::TokenNotConfigured));
        }
    }

    #[test]
    fn a_token_touches_only_terminals_opened_by_a_token() {
        assert!(!Actor::Token.can_touch(Actor::Person));
        assert!(Actor::Token.can_touch(Actor::Token));
        assert!(Actor::Person.can_touch(Actor::Person));
        assert!(Actor::Person.can_touch(Actor::Token));
        assert!(Actor::Person.can_manage());
        assert!(!Actor::Token.can_manage());
    }
}
