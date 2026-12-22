import Foundation

/// 許可の答えを断られたときの読み方（#90）。Web の `answer::asks_fresh_answer` と、deck-api の
/// `ApiError::asks_fresh_answer` と同じ決め方にする。
public enum ApprovalRefusal {
    /// 答えを確かめている間に確認の中身が変わった、の名前（deck-api の `approval_kinds`）。
    static let validationConflict = "approval_validation_conflict"
    /// 届かなかった理由として出す文。
    public static let freshAnswerText = "確認の中身が変わったので、この答えは使っていません。新しい内容を見て、答え直してください。"

    /// 新しいカードを見て答え直してもらう断りか。`retry_later` が付いていても、同じ答えを自動で送り直さない。
    /// 409 は判断待ちが閉じているので含めない。
    public static func asksFreshAnswer(_ error: Error) -> Bool {
        guard let error = error as? DeckClientError, case .api(let api) = error else { return false }
        return api.kind != .conflict && api.approval_kind == validationConflict
    }
}
