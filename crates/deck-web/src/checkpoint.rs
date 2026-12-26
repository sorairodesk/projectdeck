//! 作業のチェックポイント（#100）の、画面に出す文を決める（試せるように画面の部品から分けておく）。
//!
//! 戻すのは worktree のファイルだけで、会話・コミット（`HEAD`・ブランチ）は戻らない。戻す前の状態は
//! サービスが「戻す前」のチェックポイントとして残すので、戻したことも取り消せる。確かめる窓の文は
//! [`restore_question`] にまとめる。

use deck_api::{
    Checkpoint, CheckpointChanges, CheckpointKind, IdempotencyKey, MAX_CHECKPOINT_LABEL_CHARS,
    SessionState,
};

use crate::chat;

/// チェックポイントの見出し。名前があれば名前、なければ種類と番号。
pub fn title(checkpoint: &Checkpoint) -> String {
    match (&checkpoint.label, checkpoint.kind) {
        (Some(label), _) => label.clone(),
        (None, CheckpointKind::BeforeRestore) => format!("戻す前（#{}）", checkpoint.number),
        (None, CheckpointKind::Manual) => format!("チェックポイント #{}", checkpoint.number),
    }
}

/// 今の worktree との違い。数えていなければ `None`。
pub fn changes_text(changes: Option<CheckpointChanges>) -> Option<String> {
    let changes = changes?;
    Some(match changes.files {
        0 => "今のファイルと同じ".to_string(),
        files => format!(
            "今と {files} ファイル違う（+{} −{}）",
            changes.additions, changes.deletions
        ),
    })
}

/// そのときの会話の位置。
pub fn conversation_text(checkpoint: &Checkpoint) -> Option<String> {
    checkpoint
        .message_seq
        .map(|seq| format!("会話の #{seq} のころ"))
}

/// 「いまを残す」の名前の欄の値を、送る形にする（前後の空白を落とし、長すぎれば切る。空なら名前なし）。
/// サービスでも同じように整える。
pub fn label_to_send(raw: &str) -> Option<String> {
    let flat: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let cut: String = flat
        .trim()
        .chars()
        .take(MAX_CHECKPOINT_LABEL_CHARS as usize)
        .collect();
    let cut = cut.trim_end().to_string();
    (!cut.is_empty()).then_some(cut)
}

/// チェックポイントの書き込みの操作（同じ操作かを見分けるもの）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointOp {
    /// 「いまを残す」（送る名前）。
    Create(Option<String>),
    /// 「ここへ戻す」（戻す先の番号）。
    Restore(u32),
}

/// 送るときの再送の鍵。前に失敗した（時間切れなどで、サービスでは済んでいるかもしれない）操作と同じ
/// 操作なら、そのときの鍵を使い直す（サービスは同じ鍵の要求を二重に動かさず、済んでいれば記録した結果を
/// 返す）。違う操作なら新しい鍵（`fresh`）。成功したら `pending` を空にし、失敗したら
/// `Some((op, 鍵))` を残す。
pub fn key_for(
    pending: Option<&(CheckpointOp, IdempotencyKey)>,
    op: &CheckpointOp,
    fresh: impl FnOnce() -> IdempotencyKey,
) -> IdempotencyKey {
    match pending {
        Some((before, key)) if before == op => key.clone(),
        _ => fresh(),
    }
}

/// 今「ここへ戻す」を押せないわけ。押せるなら `None`。サービスも同じ決まりで断る。
pub fn restore_blocked(state: Option<SessionState>) -> Option<&'static str> {
    match state {
        None => Some("セッションの状態を読み込んでいます。"),
        Some(state) if chat::is_busy(state) => {
            Some("作業中は戻せません。ターンが終わるのを待つか、止めてから戻してください。")
        }
        Some(_) => None,
    }
}

/// 「ここへ戻す」の確かめる窓の文。
pub fn restore_question(checkpoint: &Checkpoint) -> String {
    format!(
        "「{}」の時点へ、worktree のファイルを戻しますか？\n\n\
         ・今のファイル（コミットしていない変更、追跡していないファイル）が書き換わります。\n\
         ・戻す前の今の状態は「戻す前」として残すので、あとで戻せます。\n\
         ・会話とコミット（ブランチ）は戻りません。git が無視するファイル（target/ など）は消しません。",
        title(checkpoint)
    )
}

/// 戻したあとに出す文。`agent` は会話の相手の名前。
pub fn restored_text(restored: &Checkpoint, kept: &Checkpoint, agent: &str) -> String {
    format!(
        "「{}」の時点へファイルを戻しました。戻す前の状態は「{}」に残しています。会話は戻っていないので、続けるときは戻したことを {agent} に伝えてください。",
        title(restored),
        title(kept)
    )
}

/// チェックポイントの数の文（上限に近いと、古いものが消えることも書く）。
pub fn count_text(count: usize, max: u32) -> String {
    let max = max as usize;
    if count + 5 >= max {
        format!("{count} / {max} 件。超えると古いものから消えます。")
    } else {
        format!("{count} 件")
    }
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    fn checkpoint(number: u32, label: Option<&str>, kind: CheckpointKind) -> Checkpoint {
        Checkpoint {
            number,
            commit: "5d41402abc4b".into(),
            head: "7eccc75a1b2c".into(),
            label: label.map(str::to_string),
            kind,
            created_at: Timestamp::from_unix_secs(1_000).unwrap(),
            message_seq: Some(42),
            message_uuid: None,
            changes: None,
        }
    }

    #[test]
    fn a_retry_of_the_same_operation_reuses_the_key() {
        let old = IdempotencyKey("web-old".into());
        let fresh = || IdempotencyKey("web-new".into());
        let restore = CheckpointOp::Restore(3);
        let pending = (restore.clone(), old.clone());
        assert_eq!(key_for(Some(&pending), &restore, fresh), old);
        assert_eq!(
            key_for(Some(&pending), &CheckpointOp::Restore(4), fresh).0,
            "web-new"
        );
        assert_eq!(
            key_for(Some(&pending), &CheckpointOp::Create(None), fresh).0,
            "web-new"
        );
        assert_eq!(key_for(None, &restore, fresh).0, "web-new");
        let named = CheckpointOp::Create(Some("a".into()));
        let pending = (named.clone(), old.clone());
        assert_eq!(key_for(Some(&pending), &named, fresh), old);
        assert_eq!(
            key_for(
                Some(&pending),
                &CheckpointOp::Create(Some("b".into())),
                fresh
            )
            .0,
            "web-new"
        );
    }

    #[test]
    fn titles_use_the_label_or_the_kind() {
        let named = checkpoint(3, Some("テストが通った"), CheckpointKind::Manual);
        assert_eq!(title(&named), "テストが通った");
        let plain = checkpoint(3, None, CheckpointKind::Manual);
        assert_eq!(title(&plain), "チェックポイント #3");
        let before = checkpoint(4, None, CheckpointKind::BeforeRestore);
        assert_eq!(title(&before), "戻す前（#4）");
        assert_eq!(
            conversation_text(&before).as_deref(),
            Some("会話の #42 のころ")
        );
    }

    #[test]
    fn changes_are_counted_in_words() {
        assert_eq!(changes_text(None), None);
        let same = CheckpointChanges {
            files: 0,
            additions: 0,
            deletions: 0,
        };
        assert_eq!(
            changes_text(Some(same)).as_deref(),
            Some("今のファイルと同じ")
        );
        let some = CheckpointChanges {
            files: 2,
            additions: 14,
            deletions: 3,
        };
        assert_eq!(
            changes_text(Some(some)).as_deref(),
            Some("今と 2 ファイル違う（+14 −3）")
        );
    }

    #[test]
    fn labels_are_trimmed_and_cut() {
        assert_eq!(label_to_send("  ここまで\n"), Some("ここまで".into()));
        assert_eq!(label_to_send("   "), None);
        let long = "あ".repeat(200);
        assert_eq!(
            label_to_send(&long).map(|l| l.chars().count()),
            Some(MAX_CHECKPOINT_LABEL_CHARS as usize)
        );
    }

    #[test]
    fn restoring_waits_while_the_session_works() {
        assert!(restore_blocked(None).is_some());
        for busy in [
            SessionState::Working,
            SessionState::Queued,
            SessionState::WaitingPermission,
            SessionState::WaitingInput,
        ] {
            assert!(restore_blocked(Some(busy)).is_some(), "{busy:?}");
        }
        for idle in [
            SessionState::Idle,
            SessionState::Interrupted,
            SessionState::Done,
            SessionState::Failed,
            SessionState::Unknown,
        ] {
            assert_eq!(restore_blocked(Some(idle)), None, "{idle:?}");
        }
    }

    #[test]
    fn the_question_says_what_is_and_is_not_restored() {
        let named = checkpoint(3, Some("テストが通った"), CheckpointKind::Manual);
        let question = restore_question(&named);
        assert!(question.contains("「テストが通った」"));
        assert!(question.contains("戻す前"));
        assert!(question.contains("会話とコミット（ブランチ）は戻りません"));
        let kept = checkpoint(4, None, CheckpointKind::BeforeRestore);
        let done = restored_text(&named, &kept, "Claude");
        assert!(done.contains("「戻す前（#4）」"));
        assert!(done.ends_with("続けるときは戻したことを Claude に伝えてください。"));
        assert!(restored_text(&named, &kept, "Codex").ends_with("Codex に伝えてください。"));
    }

    #[test]
    fn the_count_warns_near_the_limit() {
        assert_eq!(count_text(3, 50), "3 件");
        assert_eq!(
            count_text(46, 50),
            "46 / 50 件。超えると古いものから消えます。"
        );
    }
}
