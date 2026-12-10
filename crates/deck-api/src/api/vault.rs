lane_routes! {
    /// Deck の Vault（企画ごとの書類の置き場所、#240）のルート。決まりは `vault.rs` の冒頭。
    pub enum VaultRoute {
        /// → [`crate::VaultList`]。企画の書類の一覧と、先にファイルがない Track の link。
        ListVault = (Get, "/v2/projects/{project}/vault", "list_vault"),
        /// `?path=`（[`crate::VaultPathQuery`]）→ [`crate::VaultDoc`]。書類の版と、文章なら本文。
        /// なければ `not_found`。
        GetVaultDoc = (Get, "/v2/projects/{project}/vault/doc", "get_vault_doc"),
        /// `?path=`（[`crate::VaultPathQuery`]）→ ファイルの中身そのもの。画像と PDF はその
        /// `Content-Type`、文章は `text/plain; charset=utf-8`、それ以外は `application/octet-stream` で
        /// `Content-Disposition: attachment`。ブラウザが別のものとして動かさないよう、`nosniff` と
        /// `Content-Security-Policy` を付ける。
        GetVaultFile = (Get, "/v2/projects/{project}/vault/file", "get_vault_file"),
        /// [`crate::CreateVaultDocRequest`] → [`crate::VaultDoc`]。新しい書類を作る。
        CreateVaultDoc = (Post, "/v2/projects/{project}/vault/docs", "create_vault_doc"),
        /// [`crate::SaveVaultDocRequest`] → [`crate::VaultDoc`]。版を確かめて書類を保存する。
        SaveVaultDoc = (Post, "/v2/projects/{project}/vault/doc", "save_vault_doc"),
        /// `?q=&limit=`（[`crate::VaultSearchQuery`]）→ [`crate::VaultSearchResult`]。本文とパスの検索。
        SearchVault = (Get, "/v2/projects/{project}/vault/search", "search_vault"),
        /// `?path=`（[`crate::VaultPathQuery`]）→ [`crate::VaultDocLinks`]。書類のリンク先、バックリンク、
        /// タグ。ファイルがなければ `not_found`。
        GetVaultLinks = (Get, "/v2/projects/{project}/vault/links", "get_vault_links"),
        /// → [`crate::VaultTags`]。企画のタグの一覧。
        ListVaultTags = (Get, "/v2/projects/{project}/vault/tags", "list_vault_tags"),
        /// `?name=`（[`crate::VaultTagQuery`]）→ [`crate::VaultTagDocs`]。タグを付けた書類。
        GetVaultTag = (Get, "/v2/projects/{project}/vault/tag", "get_vault_tag"),
    }
}
