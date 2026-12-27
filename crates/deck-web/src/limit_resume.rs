//! 「稼働状況」の「利用枠が切れて止まった会話」（`GET /v2/limit-resume`、#1223）の、行の言葉。どうするかを決めるのは
//! サービスで、ここは言葉にするだけ。ブラウザにも通信にも依存しないので、native の試験で確かめる。

use deck_api::{LimitStopState, LimitStopped, Timestamp, WaitHold};

use crate::chat;

/// 行の題。Track の題、なければ会話の名前。
pub fn title(stop: &LimitStopped) -> String {
    if stop.coordinator.is_some() {
        return "bot の会話".into();
    }
    stop.track_title
        .clone()
        .or_else(|| stop.name.clone())
        .unwrap_or_else(|| "名前のない会話".into())
}

/// これからどうするか。`hold` は、枠が戻っても続けられないわけ（`StateSnapshot::limit_waits`）。`time` は時刻を画面の
/// 形にする。
pub fn state_text(
    stop: &LimitStopped,
    hold: Option<WaitHold>,
    time: impl Fn(Timestamp) -> String,
) -> String {
    let left = |why: &str| format!("自動では続けません（{why}）");
    match stop.state {
        LimitStopState::Waiting => match (hold, stop.back_at) {
            (Some(hold), Some(at)) => {
                format!(
                    "枠は {} ごろに戻ります。{}",
                    time(at),
                    chat::limit_after(hold)
                )
            }
            (Some(hold), None) => chat::limit_after(hold).into(),
            (None, Some(at)) => format!("{} ごろに枠が戻ったら、同じ会話で続けます", time(at)),
            (None, None) => "枠が戻りしだい、同じ会話で続けます".into(),
        },
        LimitStopState::Asked => "続きを頼み、返事を待っています".into(),
        LimitStopState::Expired => left("止まってから24時間を過ぎるため"),
        LimitStopState::GaveUp => left("続きが3回続けて枠切れで止まったため"),
        LimitStopState::Off => left("自動で続ける設定を切にしたため"),
        LimitStopState::NotAdopted => left("採用した Track の作業ではないため"),
        LimitStopState::TrackStopped => match hold {
            Some(hold @ WaitHold::TrackAndBotStopped) => chat::limit_after(hold).into(),
            _ => chat::LIMIT_TRACK_STOPPED.into(),
        },
    }
}

/// 一覧から外すボタンの言葉。続きを頼んだあとは外せない。
pub fn remove_label(state: LimitStopState) -> Option<&'static str> {
    match state {
        LimitStopState::Asked => None,
        // 設定と採用は、枠が戻る前に元に戻せば続けるので、外すと続かなくなると分かる言葉にする。
        LimitStopState::Waiting
        | LimitStopState::TrackStopped
        | LimitStopState::Off
        | LimitStopState::NotAdopted => Some("この会話は続けない"),
        LimitStopState::Expired | LimitStopState::GaveUp => Some("一覧から外す"),
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{CoordinatorId, SessionId};

    use super::*;

    fn stop(state: LimitStopState) -> LimitStopped {
        LimitStopped {
            session: SessionId("s".into()),
            coordinator: None,
            name: Some("名前".into()),
            track: None,
            track_title: None,
            stopped_at: Timestamp::from_unix_secs(0).unwrap(),
            back_at: Timestamp::from_unix_secs(3_600),
            state,
        }
    }

    #[test]
    fn a_row_says_what_happens_next() {
        let time = |at: Timestamp| format!("{}時", at.unix_secs() / 3_600);
        let text = |stop: &LimitStopped| state_text(stop, None, time);
        let waiting = stop(LimitStopState::Waiting);
        assert_eq!(text(&waiting), "1時 ごろに枠が戻ったら、同じ会話で続けます");
        let unknown = LimitStopped {
            back_at: None,
            ..waiting
        };
        assert_eq!(text(&unknown), "枠が戻りしだい、同じ会話で続けます");
        // 枠が戻っても続けられない間は、続けるとは言わない。
        for (hold, why) in [
            (WaitHold::BotStopped, "bot を再開したあと"),
            (WaitHold::RepoProtected, "リポジトリの保護を解いたあと"),
            (WaitHold::TrackStopped, "枠が戻っても続けません"),
        ] {
            let known = state_text(&stop(LimitStopState::Waiting), Some(hold), time);
            assert!(known.starts_with("枠は 1時 ごろに戻ります。"), "{known}");
            let gone = state_text(&unknown, Some(hold), time);
            assert!(known.ends_with(&gone) && gone.contains(why), "{gone}");
            assert!(!gone.contains("同じ会話で続けます"), "{gone}");
        }
        // 判断待ちは、もう閉じていることがある。
        let stopped = text(&stop(LimitStopState::TrackStopped));
        assert!(
            stopped.contains("閉じていれば、この会話に話しかけるか"),
            "{stopped}"
        );
        let hold = Some(WaitHold::TrackAndBotStopped);
        let both = state_text(&stop(LimitStopState::TrackStopped), hold, time);
        assert!(both.contains("先に bot を再開してください") && !both.contains("話しかける"));
        for state in [
            LimitStopState::Expired,
            LimitStopState::GaveUp,
            LimitStopState::Off,
            LimitStopState::NotAdopted,
        ] {
            assert!(text(&stop(state)).starts_with("自動では続けません"));
        }
        assert_eq!(remove_label(LimitStopState::Asked), None);
        for state in [LimitStopState::Waiting, LimitStopState::NotAdopted] {
            assert_eq!(remove_label(state), Some("この会話は続けない"));
        }
        let label = remove_label(LimitStopState::Expired);
        assert_eq!(label, Some("一覧から外す"));
    }

    #[test]
    fn a_row_is_named_after_its_track() {
        let mut row = stop(LimitStopState::Waiting);
        assert_eq!(title(&row), "名前");
        row.track_title = Some("題".into());
        assert_eq!(title(&row), "題");
        row.coordinator = Some(CoordinatorId("project-p".into()));
        assert_eq!(title(&row), "bot の会話");
    }
}
