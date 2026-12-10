//! SQLite の保存。使うのは deck-service だけ（依存の向きは `ci/check_crate_deps.py` で検査する）。
//!
//! - 本物の実装は [`SqliteStore`]。テスト用のメモリ上の実装は [`fake::MemoryStore`]。
//! - バックアップと復元は [`backup_database`] と [`restore_database`]。
//! - 旧形式の保存先からの移行は [`import_legacy`]。
//! - Idea（思いつき）は SQLite ではなく Markdown のファイルに置く（[`IdeaStore`]）。
//! - コマンドから使うときは `deck-store-admin`（`src/bin/`）。
//! - 企画のアイコンの画像は SQLite に入れず、[`IconStore`] がフォルダのファイルに置く。
//! - UI pick の指示メモに添える画像も同じで、[`PickImageStore`] がフォルダのファイルに置く。
//! - 会話に添える画像も同じで、[`AttachmentStore`] がフォルダのファイルに置く。

mod attachment;
mod backup;
mod base;
pub mod fake;
mod icon;
mod ideas;
mod legacy;
mod pick_image;
mod sqlite;
mod vault_index;

pub use attachment::{
    AttachmentError, AttachmentFormat, AttachmentImage, AttachmentStore, is_heic,
};
pub use backup::{backup_database, restore_database};
pub use base::*;
pub use icon::{IconError, IconFormat, IconImage, IconStore};
pub use ideas::{IdeaRecord, IdeaStore};
pub use legacy::{ImportReport, LegacyClaudeLink, LegacyCodexLink, LegacyTarget, import_legacy};
pub use pick_image::{PickImage, PickImageError, PickImageStore};
pub use sqlite::SqliteStore;
pub use vault_index::{
    VAULT_INDEX_SCHEMA_VERSION, VaultBacklinkRow, VaultIndex, VaultIndexFile, VaultIndexLink,
    VaultIndexRow,
};
