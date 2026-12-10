//! 通信量のモードを決める。ブラウザにも通信にも依存しないので、native の試験で確かめる。
//!
//! 選んだモード（手動）は保存する。回線の情報（`navigator.connection`）を出すブラウザでは、
//! 保存した選択がなければ自動で決め、回線が省通信に変わったときも切り替える。

use crate::base::{DataMode, ModeState, NetworkHint, SaverReason};

/// 保存先（localStorage）の名前。
pub const STORAGE_KEY: &str = "deck-web.data-mode";

/// 保存する文字列。
pub fn to_stored(mode: DataMode) -> &'static str {
    match mode {
        DataMode::Normal => "normal",
        DataMode::Saver => "saver",
    }
}

/// 保存した文字列を読む。知らない値は無いものとして扱う。
pub fn from_stored(value: &str) -> Option<DataMode> {
    match value {
        "normal" => Some(DataMode::Normal),
        "saver" => Some(DataMode::Saver),
        _ => None,
    }
}

/// 下りがこれより遅ければ、回線が遅いとみなす（kbps）。
pub const SLOW_DOWNLINK_KBPS: u32 = 1_000;

/// 回線の情報から、省通信にする理由を出す。
///
/// 省通信は送る量を減らすモードなので、下りの速さで決める。`effectiveType` は遅延（RTT）だけでも
/// `3g` や `2g` になる（Tailscale 越しや、回線が混んで遅延が伸びたとき）ので、下りの見積もりがあればそちらを使う。
/// 見積もりがないブラウザでだけ、`effectiveType` の `slow-2g` と `2g` を遅いとみなす。
pub fn hint_reason(hint: &NetworkHint) -> Option<SaverReason> {
    if hint.save_data {
        return Some(SaverReason::SaveData);
    }
    let slow = match hint.downlink_kbps {
        Some(kbps) => kbps < SLOW_DOWNLINK_KBPS,
        None => matches!(hint.effective_type.as_deref(), Some("slow-2g" | "2g")),
    };
    slow.then_some(SaverReason::SlowLine)
}

/// 開いたときのモード。保存した選択を先にし、なければ回線の情報で決める。
pub fn initial(stored: Option<DataMode>, hint: &NetworkHint) -> ModeState {
    match stored {
        Some(DataMode::Saver) => ModeState::saver(SaverReason::Chosen),
        Some(DataMode::Normal) => ModeState::NORMAL,
        None => hint_reason(hint).map_or(ModeState::NORMAL, ModeState::saver),
    }
}

/// 利用者が切り替えたあとのモード。
pub fn chosen(mode: DataMode) -> ModeState {
    match mode {
        DataMode::Normal => ModeState::NORMAL,
        DataMode::Saver => ModeState::saver(SaverReason::Chosen),
    }
}

/// 回線の情報が変わったときのモード。
///
/// - 省通信の理由が新しく出たら、手動で通常にしていても省通信にする（回線が変わったので選び直す）。
/// - 自動で省通信にしていて、理由がなくなったら通常に戻す。
/// - 手動で省通信にしているときは、回線が戻っても変えない。
pub fn on_hint_change(
    current: ModeState,
    before: Option<SaverReason>,
    now: Option<SaverReason>,
) -> ModeState {
    if current.reason == Some(SaverReason::Chosen) {
        return current;
    }
    match (before, now) {
        (None, Some(reason)) => ModeState::saver(reason),
        (Some(_), None) if current.reason.is_some() => ModeState::NORMAL,
        _ => current,
    }
}

#[cfg(test)]
mod tests {
    use deck_api::Detail;

    use super::*;

    fn hint(save_data: bool, effective_type: Option<&str>) -> NetworkHint {
        NetworkHint {
            save_data,
            effective_type: effective_type.map(Into::into),
            downlink_kbps: None,
        }
    }

    fn line(effective_type: &str, downlink_kbps: u32) -> NetworkHint {
        NetworkHint {
            save_data: false,
            effective_type: Some(effective_type.into()),
            downlink_kbps: Some(downlink_kbps),
        }
    }

    #[test]
    fn saver_asks_the_service_for_the_summary_and_normal_for_everything() {
        assert_eq!(DataMode::Saver.detail(), Detail::Summary);
        assert_eq!(DataMode::Normal.detail(), Detail::Full);
    }

    #[test]
    fn stored_values_round_trip_and_unknown_values_are_ignored() {
        for mode in [DataMode::Normal, DataMode::Saver] {
            assert_eq!(from_stored(to_stored(mode)), Some(mode));
        }
        assert_eq!(from_stored(""), None);
        assert_eq!(from_stored("Saver"), None);
    }

    #[test]
    fn hint_reason_covers_save_data_and_slow_lines_only() {
        assert_eq!(
            hint_reason(&hint(true, Some("4g"))),
            Some(SaverReason::SaveData)
        );
        for slow in ["slow-2g", "2g"] {
            assert_eq!(
                hint_reason(&hint(false, Some(slow))),
                Some(SaverReason::SlowLine)
            );
        }
        assert_eq!(hint_reason(&hint(false, Some("3g"))), None);
        assert_eq!(hint_reason(&hint(false, Some("4g"))), None);
        // iOS の Safari は何も知らせない。
        assert_eq!(hint_reason(&hint(false, None)), None);
    }

    #[test]
    fn a_stored_choice_beats_the_hint_and_the_hint_decides_otherwise() {
        let slow = hint(true, None);
        assert_eq!(initial(Some(DataMode::Normal), &slow), ModeState::NORMAL);
        assert_eq!(
            initial(Some(DataMode::Saver), &hint(false, None)),
            ModeState::saver(SaverReason::Chosen)
        );
        assert_eq!(
            initial(None, &slow),
            ModeState::saver(SaverReason::SaveData)
        );
        assert_eq!(initial(None, &hint(false, None)), ModeState::NORMAL);
    }

    #[test]
    fn a_new_reason_switches_even_after_a_manual_normal() {
        let switched = on_hint_change(ModeState::NORMAL, None, Some(SaverReason::SlowLine));
        assert_eq!(switched, ModeState::saver(SaverReason::SlowLine));
        // 理由が続いているだけなら、手動で戻した通常を変えない。
        let kept = on_hint_change(
            ModeState::NORMAL,
            Some(SaverReason::SlowLine),
            Some(SaverReason::SlowLine),
        );
        assert_eq!(kept, ModeState::NORMAL);
    }

    #[test]
    fn an_automatic_saver_ends_with_its_reason_but_a_chosen_one_stays() {
        let auto = ModeState::saver(SaverReason::SaveData);
        assert_eq!(
            on_hint_change(auto, Some(SaverReason::SaveData), None),
            ModeState::NORMAL
        );
        let chosen = ModeState::saver(SaverReason::Chosen);
        assert_eq!(
            on_hint_change(chosen, Some(SaverReason::SaveData), None),
            chosen
        );
    }

    #[test]
    fn a_chosen_saver_survives_a_slow_line_that_comes_and_goes() {
        // 手動で省通信にしたあと回線が遅くなって戻っても、手動の省通信を保つ。
        let chosen = ModeState::saver(SaverReason::Chosen);
        let slow = on_hint_change(chosen, None, Some(SaverReason::SlowLine));
        assert_eq!(slow, chosen);
        assert_eq!(
            on_hint_change(slow, Some(SaverReason::SlowLine), None),
            chosen
        );
    }

    #[test]
    fn choosing_sets_the_reason_to_chosen() {
        assert_eq!(chosen(DataMode::Saver).reason, Some(SaverReason::Chosen));
        assert_eq!(chosen(DataMode::Normal), ModeState::NORMAL);
    }

    #[test]
    fn a_fast_downlink_is_normal_even_when_latency_makes_it_look_slow() {
        // 下り 20 Mbps でも、混んで遅延が伸びると Chrome は 3g や 2g と知らせる（2026-12-07 利用者の回線）。
        for effective_type in ["slow-2g", "2g", "3g", "4g"] {
            assert_eq!(hint_reason(&line(effective_type, 10_000)), None);
            assert_eq!(hint_reason(&line(effective_type, 1_000)), None);
        }
        assert_eq!(hint_reason(&line("4g", 999)), Some(SaverReason::SlowLine));
        assert_eq!(hint_reason(&line("3g", 400)), Some(SaverReason::SlowLine));
    }
}
