//! 「稼働状況」の「利用枠が切れて止まった会話」（`GET /v2/limit-resume`、#1223）の、行の言葉。どうするかを決めるのは
//! サービスで、ここは言葉にするだけ。ブラウザにも通信にも依存しないので、native の試験で確かめる。

use deck_api::{LimitStopState, LimitStopped, Timestamp};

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

/// これからどうするか。`time` は時刻を画面の形にする。
pub fn state_text(stop: &LimitStopped, time: impl Fn(Timestamp) -> String) -> String {
    let left = |why: &str| format!("自動では続けません（{why}）");
    match stop.state {
        LimitStopState::Waiting => match stop.back_at {
            Some(at) => format!("{} ごろに枠が戻ったら、同じ会話で続けます", time(at)),
            None => "枠が戻りしだい、同じ会話で続けます".into(),
        },
        LimitStopState::Asked => "続きを頼み、返事を待っています".into(),
        LimitStopState::Expired => left("止まってから24時間を過ぎるため"),
        LimitStopState::GaveUp => left("続きが3回続けて枠切れで止まったため"),
        LimitStopState::Off => left("止まったとき、自動で続ける設定が切だったため"),
        LimitStopState::NotAdopted => left("採用した Track の作業ではないため"),
        LimitStopState::TrackStopped => {
            "Track の作業の失敗が続いて止めています。判断待ちで再開すると続けます".into()
        }
    }
}

/// 一覧から外すボタンの言葉。続きを頼んだあとは外せない。
pub fn remove_label(state: LimitStopState) -> Option<&'static str> {
    match state {
        LimitStopState::Asked => None,
        LimitStopState::Waiting | LimitStopState::TrackStopped | LimitStopState::Off => {
            Some("この会話は続けない")
        }
        LimitStopState::Expired | LimitStopState::GaveUp | LimitStopState::NotAdopted => {
            Some("一覧から外す")
        }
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
        let text = |stop: &LimitStopped| state_text(stop, time);
        let waiting = stop(LimitStopState::Waiting);
        assert_eq!(text(&waiting), "1時 ごろに枠が戻ったら、同じ会話で続けます");
        let unknown = LimitStopped {
            back_at: None,
            ..waiting
        };
        assert_eq!(text(&unknown), "枠が戻りしだい、同じ会話で続けます");
        for state in [
            LimitStopState::Expired,
            LimitStopState::GaveUp,
            LimitStopState::Off,
            LimitStopState::NotAdopted,
        ] {
            assert!(text(&stop(state)).starts_with("自動では続けません"));
        }
        assert_eq!(remove_label(LimitStopState::Asked), None);
        let label = remove_label(LimitStopState::Waiting);
        assert_eq!(label, Some("この会話は続けない"));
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
