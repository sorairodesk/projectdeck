//! SQLite の保存。使うのは deck-service だけ。
//!
//! - 本物の実装は [`SqliteStore`]。テスト用のメモリ上の実装は [`fake::MemoryStore`]。
//! - バックアップと復元は [`backup_database`] と [`restore_database`]。復元できるかの確かめは
//!   [`drill_backup`]、古い写しの片付けは [`prune_backups`]、SQLite の外のファイルの写しは
//!   [`backup_data_files`]、写しを別の置き場所へ同じ名前で写すのは [`place_backup`]。
//! - 整合性の監査は [`audit_database`]、監査で見つけたものを直す計画は [`plan_repair`]。
//! - 旧形式の保存先からの移行は [`import_legacy`]。
//! - Idea（思いつき）は SQLite ではなく Markdown のファイルに置く（[`IdeaStore`]）。
//! - コマンドから使うときは `deck-store-admin`（`src/bin/`）。
//! - 企画のアイコンの画像は SQLite に入れず、[`IconStore`] がフォルダのファイルに置く。
//! - UI pick の指示メモに添える画像も同じで、[`PickImageStore`] がフォルダのファイルに置く。
//! - 会話に添える画像も同じで、[`AttachmentStore`] がフォルダのファイルに置く。

mod approvals;
mod attachment;
mod audit;
mod backup;
mod base;
mod data_files;
mod decision_explanation;
mod executors;
pub mod fake;
mod icon;
mod ideas;
mod legacy;
mod messages;
mod pick_image;
mod repair;
mod slow_run;
mod sqlite;
mod vault_index;

pub use approvals::*;
pub use attachment::{
    AttachmentError, AttachmentFormat, AttachmentImage, AttachmentStore, is_heic,
};
pub use audit::{AUDIT_CHECKS, AUDIT_SAMPLES, AuditCheck, AuditLevel, AuditReport, audit_database};
pub use backup::{
    DrillReport, PruneReport, STALE_PARTIAL, backup_database, drill_backup, newest_backup,
    place_backup, prune_backups, restore_database,
};
pub use base::*;
pub use data_files::{DATA_FILES, DataFilesReport, NOT_COPIED, backup_data_files};
pub use decision_explanation::*;
pub use executors::*;
pub use icon::{IconError, IconFormat, IconImage, IconStore};
pub use ideas::{IdeaRecord, IdeaStore};
pub use legacy::{ImportReport, LegacyClaudeLink, LegacyCodexLink, LegacyTarget, import_legacy};
pub use messages::*;
pub use pick_image::{PickImage, PickImageError, PickImageStore};
pub use repair::{REPAIR_REASON, REPAIRABLE, RESTORE_ONLY, RepairPlan, plan_repair};
pub use slow_run::*;
pub use sqlite::{SUPPORTED_SCHEMA, SqliteStore};
pub use vault_index::{
    VAULT_INDEX_SCHEMA_VERSION, VaultBacklinkRow, VaultIndex, VaultIndexFile, VaultIndexLink,
    VaultIndexRow,
};
