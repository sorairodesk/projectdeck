//! 作っているアプリ（Track の dev server、#102）の画面に出す文と、押せるもの・取り直す間隔を決める
//! （試せるように画面の部品から分けておく）。画面では、作業の列の「Preview」と紛れないように「アプリ」と呼ぶ。

use deck_api::{
    BindingTarget, PreviewApproval, PreviewState, SessionId, TrackId, TrackPreview, WorkBinding,
};

/// セッションが紐づいている Track。
pub fn track_of(bindings: &[WorkBinding], session: &SessionId) -> Option<TrackId> {
    bindings.iter().find_map(|binding| match &binding.target {
        BindingTarget::Track(track) if &binding.session == session => Some(track.clone()),
        _ => None,
    })
}

/// 今の様子の見出し。
pub fn state_text(state: PreviewState) -> &'static str {
    match state {
        PreviewState::Stopped => "止まっています",
        PreviewState::Starting => "始めています…",
        PreviewState::Running => "動いています",
        PreviewState::Failed => "止まってしまいました",
    }
}

/// 動いているか、始めている途中か（止められる）。
pub fn is_live(state: PreviewState) -> bool {
    matches!(state, PreviewState::Starting | PreviewState::Running)
}

/// 始められるか。
pub fn can_start(preview: &TrackPreview) -> bool {
    !is_live(preview.state) && preview.approval == PreviewApproval::Approved
}

/// まだ始められないわけと、することの案内。始められるか、もう動いていれば `None`。
pub fn setup_text(preview: &TrackPreview) -> Option<&'static str> {
    if is_live(preview.state) {
        return None;
    }
    match preview.approval {
        PreviewApproval::Approved => None,
        PreviewApproval::Missing => Some(
            "この作業のフォルダの .deck/hooks.json に、アプリを動かすコマンドが書いてありません。\
             \"preview\": \"npm run dev -- --port $PORT\" のように書くと、ここから始められます。",
        ),
        PreviewApproval::Unreadable => {
            Some(".deck/hooks.json を読めません。書き方を直すと、ここから始められます。")
        }
        PreviewApproval::Needed => Some(
            "コマンドの承認がまだです。判断待ちに出ている .deck/hooks.json の問いで承認してください\
             （問いが出ていなければ、この作業のセッションを新しく始めると出ます）。",
        ),
    }
}

/// 動いているのに、ここでは見られないわけ。
pub fn unviewable_text(preview: &TrackPreview) -> Option<&'static str> {
    (preview.state == PreviewState::Running && !preview.viewable).then_some(
        "アプリは動いていますが、この Deck には見る入口がありません（設定の preview）。\
         始める・止める・出力だけ使えます。",
    )
}

/// 次に様子を取り直すまでのミリ秒。始めている途中は細かく見る。
pub fn poll_ms(state: Option<PreviewState>) -> i32 {
    match state {
        Some(PreviewState::Starting) => 1_500,
        _ => 15_000,
    }
}

/// アプリを出す枠の大きさ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Fit,
    Phone,
    Tablet,
    Desktop,
}

impl Device {
    pub const ALL: [Device; 4] = [Device::Fit, Device::Phone, Device::Tablet, Device::Desktop];

    pub fn label(self) -> &'static str {
        match self {
            Device::Fit => "画面に合わせる",
            Device::Phone => "スマホ",
            Device::Tablet => "タブレット",
            Device::Desktop => "PC",
        }
    }

    /// 幅と高さ（CSS の px）。画面に合わせるときは `None`。
    pub fn size(self) -> Option<(u32, u32)> {
        match self {
            Device::Fit => None,
            Device::Phone => Some((390, 844)),
            Device::Tablet => Some((820, 1180)),
            Device::Desktop => Some((1280, 800)),
        }
    }

    /// 枠の `style`。
    pub fn style(self) -> String {
        self.size()
            .map(|(width, height)| format!("width: {width}px; height: {height}px;"))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(state: PreviewState, approval: PreviewApproval) -> TrackPreview {
        TrackPreview {
            track: TrackId("t".into()),
            state,
            approval,
            reason: None,
            viewable: true,
        }
    }

    #[test]
    fn the_track_is_the_one_this_session_works_on() {
        let bind = |session: &str, target| WorkBinding {
            target,
            session: SessionId(session.into()),
        };
        let bindings = [
            bind("other", BindingTarget::Track(TrackId("t1".into()))),
            bind(
                "me",
                BindingTarget::Project(deck_api::ProjectId("p".into())),
            ),
            bind("me", BindingTarget::Track(TrackId("t2".into()))),
        ];
        let of = |id: &str| track_of(&bindings, &SessionId(id.into()));
        assert_eq!(of("me"), Some(TrackId("t2".into())));
        assert_eq!(of("nobody"), None);
    }

    #[test]
    fn only_an_approved_stopped_app_starts() {
        use PreviewApproval::*;
        use PreviewState::*;
        assert!(can_start(&preview(Stopped, Approved)));
        assert!(can_start(&preview(Failed, Approved)));
        assert!(!can_start(&preview(Running, Approved)));
        for approval in [Missing, Unreadable, Needed] {
            let stopped = preview(Stopped, approval);
            assert!(!can_start(&stopped) && setup_text(&stopped).is_some());
            // 動いているあいだに書き換えても、今のものには関わらない。
            assert_eq!(setup_text(&preview(Running, approval)), None);
        }
        assert_eq!(setup_text(&preview(Stopped, Approved)), None);
    }

    #[test]
    fn a_running_app_without_an_entry_says_so() {
        let mut running = preview(PreviewState::Running, PreviewApproval::Approved);
        assert_eq!(unviewable_text(&running), None);
        running.viewable = false;
        assert!(unviewable_text(&running).is_some());
        running.state = PreviewState::Stopped;
        assert_eq!(unviewable_text(&running), None);
    }

    #[test]
    fn frames_have_the_size_of_the_device() {
        assert_eq!(Device::Fit.style(), "");
        assert_eq!(Device::Phone.style(), "width: 390px; height: 844px;");
        assert!(poll_ms(Some(PreviewState::Starting)) < poll_ms(Some(PreviewState::Running)));
    }
}
