import Foundation
import Security

/// サービスの API のトークンを Keychain に置く。`UserDefaults` には置かない。
/// 変えたことを画面に知らせるため、保存のたびに `SettingsKey.tokenRevision` を1つ進める。
enum TokenStore {
    private static let service = "projectdeck.api-token"
    private static let account = "deck-service"

    static func load() -> String {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var item: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess,
            let data = item as? Data, let token = String(data: data, encoding: .utf8)
        else { return "" }
        return token
    }

    /// 空の文字を保存すると消す。
    @discardableResult
    static func save(_ token: String) -> Bool {
        let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
        let match: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(match as CFDictionary)
        guard !trimmed.isEmpty else { return true }
        var add = match
        add[kSecValueData as String] = Data(trimmed.utf8)
        // 端末のロックを一度解いたあとは、裏でつなぎ直すときにも読めるようにする。
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        return SecItemAdd(add as CFDictionary, nil) == errSecSuccess
    }
}
