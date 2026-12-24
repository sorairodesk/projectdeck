//! 作業場所で開くターミナル（#170）の画面に出す文と、押せるものを決める（試せるように画面の部品から分けて
//! おく）。サービスとのやりとりは `terminal/connection.js`、つなぐのは `view/terminal.rs`。

use deck_api::{SessionId, TerminalCloseReason, TerminalList, TerminalOwner, TerminalSummary};

/// 流し直す量の上限。通信量を抑えるときだけ付ける。
pub const SAVER_REPLAY_BYTES: u32 = 32 * 1024;

/// 開いている端末の様子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// 端末の部品を読んでいる。
    Loading,
    Connecting,
    Live,
    /// 切れた。自動でつなぎ直す。
    Waiting,
    /// ほかの画面がつないだ。押すまでつなぎ直さない。
    Taken,
    Closed(Closed),
    /// 端末の部品を読めない。
    Failed(String),
}

/// 閉じたわけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closed {
    Because(TerminalCloseReason, Option<i32>),
    /// 切れている間に閉じて、一覧からも外れた。または、この版が知らないわけ。
    Gone,
}

impl Link {
    /// `terminal/connection.js` の `notify` の値を読む。
    pub fn read(kind: &str, reason: &str, code: Option<i32>) -> Self {
        match kind {
            "live" => Self::Live,
            "waiting" => Self::Waiting,
            "taken" => Self::Taken,
            "closed" => Self::Closed(match close_reason(reason) {
                Some(reason) => Closed::Because(reason, code),
                None => Closed::Gone,
            }),
            _ => Self::Connecting,
        }
    }

    /// 「つなぎ直す」を出すか。
    pub fn can_reconnect(&self) -> bool {
        matches!(self, Self::Taken | Self::Waiting)
    }

    /// 端末がまだあるか（閉じられるか）。
    pub fn is_open(&self) -> bool {
        !matches!(self, Self::Closed(_))
    }

    pub fn text(&self) -> String {
        match self {
            Self::Loading => "ターミナルを読み込んでいます…".into(),
            Self::Connecting => "つないでいます…".into(),
            Self::Live => "つながっています".into(),
            Self::Waiting => "切れました。つなぎ直しています…".into(),
            Self::Taken => "ほかの画面がこのターミナルを開いたので、ここでは切りました。".into(),
            Self::Closed(closed) => closed.text(),
            Self::Failed(why) => format!("ターミナルを開けません：{why}"),
        }
    }
}

impl Closed {
    fn text(&self) -> String {
        match self {
            Self::Because(TerminalCloseReason::Shell, Some(code)) if *code != 0 => {
                format!("シェルが終わりました（終了コード {code}）。")
            }
            Self::Because(reason, _) => closed_text(*reason).into(),
            Self::Gone => "ターミナルは閉じています。".into(),
        }
    }
}

/// JS から来た名前を、API の型にする。知らない名前は `None`。
pub fn close_reason(name: &str) -> Option<TerminalCloseReason> {
    serde_json::from_value(serde_json::Value::String(name.into())).ok()
}

fn closed_text(reason: TerminalCloseReason) -> &'static str {
    match reason {
        TerminalCloseReason::Shell => "シェルが終わりました。",
        TerminalCloseReason::Asked => "閉じました。",
        TerminalCloseReason::AskedAll => "全部閉じる操作で閉じました。",
        TerminalCloseReason::SwitchedOff => "ターミナルのスイッチが切られたので閉じました。",
        TerminalCloseReason::Idle => "しばらく打っていないので閉じました。",
        TerminalCloseReason::Detached => "切れたまま時間がたったので閉じました。",
        TerminalCloseReason::Longest => "開いてから長くたったので閉じました。",
        TerminalCloseReason::ServiceStopped => "Deck の切り替えか停止で閉じました。",
    }
}

/// もうすぐ閉じる知らせ。
pub fn notice_text(reason: &str, seconds: u32) -> String {
    let left = match seconds {
        60.. => format!("{} 分", seconds.div_ceil(60)),
        _ => format!("{seconds} 秒"),
    };
    match close_reason(reason) {
        Some(TerminalCloseReason::Idle) => {
            format!("しばらく打っていないので、あと約 {left}で閉じます。何か打つと残ります。")
        }
        _ => format!("開いてから長くたったので、あと約 {left}で閉じます。"),
    }
}

/// `session` の作業場所の端末。
pub fn of_session<'a>(
    list: &'a TerminalList,
    session: &'a SessionId,
) -> impl Iterator<Item = &'a TerminalSummary> {
    list.terminals.iter().filter(move |t| &t.session == session)
}

/// 新しく開けないわけ。開けるなら `None`。画面のスイッチが切れているときは、スイッチを出すので文にしない。
pub fn refusal(list: &TerminalList) -> Option<String> {
    if !list.available {
        return match list.settings {
            Some(settings) if !settings.enabled => None,
            _ => Some(
                list.reason
                    .clone()
                    .unwrap_or_else(|| "この Deck ではターミナルを使えません。".into()),
            ),
        };
    }
    (list.terminals.len() >= list.limits.per_host as usize).then(|| {
        format!(
            "同時に開けるのは {} つまでです。どれかを閉じると開けます。",
            list.limits.per_host
        )
    })
}

/// 新しく開けるか。
pub fn can_open(list: &TerminalList) -> bool {
    list.available && refusal(list).is_none()
}

pub fn owner_text(owner: TerminalOwner) -> &'static str {
    match owner {
        TerminalOwner::Person => "画面から開いた",
        TerminalOwner::Token => "エージェントが開いた",
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{HostId, TerminalLimits, TerminalSettings, Timestamp};

    use super::*;

    fn terminal(id: &str, session: &str) -> TerminalSummary {
        TerminalSummary {
            id: id.into(),
            owner: TerminalOwner::Person,
            host: HostId("pc".into()),
            session: SessionId(session.into()),
            project: None,
            track: None,
            opened_at: Timestamp::from_unix_secs(0).unwrap(),
            connected: false,
        }
    }

    fn list(enabled: bool, open: usize) -> TerminalList {
        TerminalList {
            available: enabled,
            reason: (!enabled).then(|| "切れている".into()),
            settings: Some(TerminalSettings {
                enabled,
                agents: true,
            }),
            limits: TerminalLimits {
                per_host: 4,
                tokens_per_host: 2,
            },
            terminals: (0..open).map(|n| terminal(&n.to_string(), "a")).collect(),
        }
    }

    #[test]
    fn says_why_it_closed() {
        let read = |reason, code| Link::read("closed", reason, code);
        assert_eq!(read("shell", Some(0)).text(), "シェルが終わりました。");
        assert_eq!(
            read("shell", Some(3)).text(),
            "シェルが終わりました（終了コード 3）。"
        );
        assert_eq!(read("shell", None).text(), "シェルが終わりました。");
        assert!(read("switched_off", None).text().contains("スイッチ"));
        for unknown in ["gone", "", "later"] {
            assert_eq!(read(unknown, None), Link::Closed(Closed::Gone));
        }
    }

    #[test]
    fn every_reason_has_its_own_words() {
        use TerminalCloseReason as R;
        let all = [
            R::Shell,
            R::Asked,
            R::AskedAll,
            R::SwitchedOff,
            R::Idle,
            R::Detached,
            R::Longest,
            R::ServiceStopped,
        ];
        let words: std::collections::BTreeSet<_> = all.map(closed_text).into();
        assert_eq!(words.len(), all.len());
        for reason in all {
            let name = serde_json::to_value(reason).unwrap();
            assert_eq!(close_reason(name.as_str().unwrap()), Some(reason));
        }
    }

    #[test]
    fn offers_to_reconnect_only_when_it_helps() {
        let can = |kind| Link::read(kind, "", None).can_reconnect();
        assert!(can("taken") && can("waiting"));
        assert!(!can("live") && !can("connecting") && !can("closed"));
        assert!(!Link::read("closed", "asked", None).is_open());
        assert!(Link::read("taken", "", None).is_open());
    }

    #[test]
    fn warns_before_closing() {
        assert_eq!(
            notice_text("idle", 120),
            "しばらく打っていないので、あと約 2 分で閉じます。何か打つと残ります。"
        );
        assert_eq!(
            notice_text("longest", 119),
            "開いてから長くたったので、あと約 2 分で閉じます。"
        );
        assert!(notice_text("longest", 30).contains("30 秒"));
    }

    #[test]
    fn says_why_it_cannot_open() {
        assert!(can_open(&list(true, 3)));
        assert!(!can_open(&list(true, 4)));
        assert!(refusal(&list(true, 4)).unwrap().contains("4 つまで"));
        // スイッチが切れているだけなら、文ではなくスイッチを出す。
        assert!(!can_open(&list(false, 0)));
        assert_eq!(refusal(&list(false, 0)), None);
        // トークンのない Deck など、スイッチでは直らないとき。
        let mut unusable = list(false, 0);
        unusable.settings = None;
        assert_eq!(refusal(&unusable).as_deref(), Some("切れている"));
    }

    #[test]
    fn picks_the_terminals_of_the_session() {
        let mut list = list(true, 2);
        list.terminals.push(terminal("x", "b"));
        let ids = |session: &str| {
            of_session(&list, &SessionId(session.into()))
                .map(|t| t.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("b"), ["x"]);
        assert_eq!(ids("a").len(), 2);
        assert!(ids("c").is_empty());
    }
}
