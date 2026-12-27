//! Deck が app-server へ送る要求の一覧（#90）。ここにない要求は組み立てられない。
//!
//! `thread/shellCommand`・`process/*`・`fs/*`・`command/exec` は、Codex の sandbox の外で動くので足さない。

#![cfg(unix)]

macro_rules! requests {
    ($($name:ident => $method:literal,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(super) enum Request {
            $($name,)*
        }

        impl Request {
            #[cfg(test)]
            const ALL: &[Self] = &[$(Self::$name,)*];

            pub(super) fn method(self) -> &'static str {
                match self {
                    $(Self::$name => $method,)*
                }
            }
        }
    };
}

requests! {
    Initialize => "initialize",
    AccountRead => "account/read",
    ConfigRead => "config/read",
    RequirementsRead => "configRequirements/read",
    HooksList => "hooks/list",
    ThreadStart => "thread/start",
    ThreadResume => "thread/resume",
    TurnStart => "turn/start",
    TurnInterrupt => "turn/interrupt",
    TerminalsClean => "thread/backgroundTerminals/clean",
    TerminalsList => "thread/backgroundTerminals/list",
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_runs_outside_the_sandbox() {
        for request in Request::ALL {
            let method = request.method();
            let outside = ["process/", "fs/", "command/", "thread/shellCommand"]
                .iter()
                .any(|name| method.starts_with(name));
            assert!(!outside, "{method}");
        }
    }
}
