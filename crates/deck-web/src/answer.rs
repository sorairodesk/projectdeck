//! 判断待ちに答えるときの、入力の持ち方と送る値。ブラウザなしで試験できる。

use deck_api::{AttentionAnswer, AttentionItem, PermissionRequest};

use crate::base::RetryKey;

/// 最初に選んでおく案（推奨の案）。
pub fn initial_selection(item: &AttentionItem) -> Vec<u32> {
    item.recommended.into_iter().collect()
}

/// 案を押したあとの選択。1つ選択は入れ替え、複数選択は足し引きする。
pub fn toggle(selected: &mut Vec<u32>, index: u32, multi: bool) {
    if !multi {
        *selected = vec![index];
    } else if let Some(at) = selected.iter().position(|&i| i == index) {
        selected.remove(at);
    } else {
        selected.push(index);
        selected.sort_unstable();
    }
}

/// 内容がすべて画面に出ているか。省略されていれば、取った全文が揃うまで許可できない。
pub fn can_allow(request: &PermissionRequest, full: Option<&str>) -> bool {
    request.truncation.is_none() || full.is_some_and(|full| request.is_full_input(full))
}

/// 送った回答と、その冪等性の鍵。同じ回答を送り直すときは同じ鍵を使い、二重に答えない。
pub type SentAnswer = RetryKey<AttentionAnswer>;

#[cfg(test)]
mod tests {
    use deck_api::Truncation;

    use super::*;

    #[test]
    fn toggle_replaces_or_adds_and_removes() {
        let mut selected = vec![1];
        toggle(&mut selected, 0, false);
        assert_eq!(selected, [0]);
        toggle(&mut selected, 2, true);
        toggle(&mut selected, 1, true);
        assert_eq!(selected, [0, 1, 2]);
        toggle(&mut selected, 0, true);
        assert_eq!(selected, [1, 2]);
    }

    #[test]
    fn truncated_input_needs_the_full_text_before_allow() {
        let mut request = PermissionRequest {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            tool_use_id: None,
            block_id: None,
            input_preview: "ls".into(),
            truncation: None,
            blocked_path: None,
        };
        assert!(can_allow(&request, None));
        request.truncation = Some(Truncation {
            shown_chars: 2,
            total_bytes: 5,
        });
        assert!(!can_allow(&request, None));
        assert!(!can_allow(&request, Some("ls")));
        assert!(!can_allow(&request, Some("rm -r")));
        assert!(can_allow(&request, Some("ls -l")));
    }
}
