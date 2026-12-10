//! Deck の Vault：企画ごとに利用者が自由にファイルを置ける書類の置き場所。
//!
//! # 置き場所
//!
//! 企画ごとに `<data_dir>/docs/<企画 ID>/` に置き、その中は自由に置く（Markdown のほか、画像や PDF も）。
//! ファイル共有（SMB など）で他の端末からも同じフォルダを開ける。書き込むのは deck-service だけで、クライアントは
//! API を使う。パスは企画のフォルダから見た `/` 区切りの相対パスで、外へは出られない（`..`、絶対パス、
//! `\`、URL エンコード、symlink を通るパスは `invalid` か `forbidden`）。隠しファイル（`.` で始まる名前）と
//! 設定で除外したフォルダ（deck-service の設定の `exclude_names`）は扱わない。
//!
//! # 版
//!
//! 書類の版（[`VaultDoc::version`]）は中身の SHA-256 の頭16桁で、書類を読む外部の窓口でも同じ値になる。保存（`SaveVaultDoc`）は開いたときの版を渡し、
//! 今の版と違えば（ファイル共有などで他が書き換えていれば）上書きせずに `conflict` を返す。上書きした前の中身は `<data_dir>/docs/.history/` に
//! 残す。保存と作成は、同じ中身をもう一度送ると成功を返すので、`idempotency_key` を持たない。
//!
//! # Track との結びつき
//!
//! Track の link（[`crate::TrackItem::Doc`] の [`crate::DocItem::path`]）か、Markdown の frontmatter の
//! `track:` で結ぶ。ファイルを移したり名前を変えたりしても link は追いかけない。link の先にファイルがなければ [`VaultList::missing`] に出し、つなぎ直しは手で行う。
//!
//! # 検索・リンク・タグ
//!
//! 本文の正本はファイルで、deck-service は検索とリンクとタグの索引だけを SQLite に持つ。ファイル共有などで外から
//! 作成・変更・削除したファイルは、検索・リンク・タグを問い合わせたときに（企画ごとに2秒に1回まで）
//! 大きさと更新時刻を比べて取り込み直す。索引を捨てても、ファイルから同じものを作り直せる。
//!
//! - 検索：空白で区切った語をすべて含む書類（パスか本文）。日本語の語でも、1文字からでも当たる。英字の
//!   大文字と小文字は区別しない。
//! - リンク：Obsidian と同じ `[[名前]]`（`[[名前|表示]]`・`[[名前#見出し]]`・`![[…]]` も）と、Markdown の
//!   `[文字](相対パス)`・`![…](…)`。`http:` などの外のリンクは数えない。`[[名前]]` は、同じフォルダ、
//!   企画のフォルダから見たパス、名前が同じファイル（いちばん短いパス）の順で探す。`.md` は省いてよい。
//! - タグ：本文の `#タグ`（行の頭か空白のあと。文字・数字・`_`・`-`・`/`。数字だけは数えない）と、
//!   frontmatter の `tags:`（`tag:` も）。大文字と小文字は区別する。
//! - コードブロック（```` ``` ````・`~~~`）とインラインのコードの中は、リンクとタグに数えない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::{IdempotencyKey, ProjectId, Timestamp, TrackId};

/// 本文として読み書きする書類の大きさ（バイト）の上限。
pub const VAULT_TEXT_MAX_BYTES: usize = 1024 * 1024;
/// 一覧に出すファイルの数の上限。超えた分は [`VaultList::truncated`] で知らせる。
pub const VAULT_LIST_MAX: usize = 5000;
/// 検索の結果の数の既定値。
pub const VAULT_SEARCH_DEFAULT_LIMIT: u32 = 50;
/// 検索の結果の数の上限。
pub const VAULT_SEARCH_MAX_LIMIT: u32 = 200;

/// Vault のファイルの種類。拡張子で決める。
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VaultFileKind {
    /// `.md`・`.markdown`。
    Markdown,
    /// そのほかの文章（`.txt`、`.json`、`.toml`、ソースコードなど）。
    Text,
    /// 画像（`.png`・`.jpg`・`.gif`・`.webp`・`.svg`）。
    Image,
    /// `.pdf`。
    Pdf,
    /// それ以外。中身は `GetVaultFile` で読む。
    Other,
}

impl VaultFileKind {
    /// ファイルの名前（パス）の拡張子から決める。大文字と小文字は区別しない。
    pub fn of(path: &str) -> Self {
        let name = path.rsplit('/').next().unwrap_or(path);
        let ext = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
            _ => return VaultFileKind::Other,
        };
        match ext.as_str() {
            "md" | "markdown" => VaultFileKind::Markdown,
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" => VaultFileKind::Image,
            "pdf" => VaultFileKind::Pdf,
            "txt" | "text" | "log" | "csv" | "tsv" | "json" | "jsonl" | "toml" | "yaml" | "yml"
            | "ini" | "cfg" | "conf" | "xml" | "html" | "css" | "js" | "ts" | "rs" | "py"
            | "swift" | "c" | "h" | "cc" | "cpp" | "hpp" | "sh" | "tex" | "bib" => {
                VaultFileKind::Text
            }
            _ => VaultFileKind::Other,
        }
    }

    /// 本文として読み書きできる種類か。
    pub fn is_text(self) -> bool {
        matches!(self, VaultFileKind::Markdown | VaultFileKind::Text)
    }
}

/// 一覧の1ファイル。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultEntry {
    /// 企画のフォルダから見た相対パス（`/` 区切り）。
    pub path: String,
    pub kind: VaultFileKind,
    /// 大きさ（バイト）。`u32` に収まらなければ `u32::MAX`。
    pub size: u32,
    /// 最後に書き換わった時刻。
    pub modified_at: Timestamp,
    /// 結んだ Track（Track の link と frontmatter の `track:`）。企画にある Track だけ。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<TrackId>,
}

/// Track の link の先にファイルがないもの。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultMissingLink {
    pub track: TrackId,
    /// link に書いてあるパス。
    pub path: String,
}

/// `GET /v2/projects/{project}/vault` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultList {
    pub project: ProjectId,
    /// パスの順。
    pub entries: Vec<VaultEntry>,
    /// しまっていない Track の link のうち、先にファイルがないもの。Track の順、link の順。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<VaultMissingLink>,
    /// [`VAULT_LIST_MAX`] で切った。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// `?path=` で書類を指す問い合わせ（`GetVaultDoc`・`GetVaultFile`）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultPathQuery {
    pub path: String,
}

/// 書類1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultDoc {
    pub path: String,
    pub kind: VaultFileKind,
    pub size: u32,
    pub modified_at: Timestamp,
    /// 中身の版。保存のときに [`SaveVaultDocRequest::version`] で渡す。
    pub version: String,
    /// 本文。文章の種類（[`VaultFileKind::is_text`]）で UTF-8 として読めるときだけ。画像・PDF などは
    /// 省くので、`GetVaultFile` で読む。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// 結んだ Track。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<TrackId>,
}

/// `POST /v2/projects/{project}/vault/docs`：新しい書類を作る。
///
/// 同じパスにファイルがあれば `conflict`。ただし中身が同じなら（再送）、そのまま返す。作れるのは文章の
/// 種類（[`VaultFileKind::is_text`]）だけ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreateVaultDocRequest {
    pub path: String,
    pub text: String,
    /// 作った書類を結ぶ Track（企画の Track）。Track の link に足す。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<TrackId>,
    /// Track の link を足すときの再送の鍵に使う。
    pub idempotency_key: IdempotencyKey,
}

/// `POST /v2/projects/{project}/vault/doc`：書類を保存する。
///
/// `version` が今の版と違えば上書きせず `conflict`。ただし今の中身が `text` と同じなら（再送）、そのまま
/// 返す。ファイルが消えていれば `not_found`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveVaultDocRequest {
    pub path: String,
    pub text: String,
    /// 開いたときの [`VaultDoc::version`]。
    pub version: String,
}

/// `GET /v2/projects/{project}/vault/search?q=&limit=`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultSearchQuery {
    /// 探す語。空白で区切ると、すべてを含む書類を返す。
    pub q: String,
    /// 結果の数。既定は [`VAULT_SEARCH_DEFAULT_LIMIT`]、上限は [`VAULT_SEARCH_MAX_LIMIT`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// 検索やタグで見つかった書類1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultHit {
    pub path: String,
    pub kind: VaultFileKind,
    pub modified_at: Timestamp,
    /// 本文の中で最初に当たったところの前後（改行は空白にする）。パスだけで当たったときやタグの一覧では
    /// 省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

/// `GET /v2/projects/{project}/vault/search` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultSearchResult {
    pub project: ProjectId,
    /// 受け取った語（前後の空白を除く）。
    pub query: String,
    /// 新しく書き換わった順（同じならパスの順）。
    pub hits: Vec<VaultHit>,
    /// 数の上限で切った。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// 書類の中のリンク1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultLink {
    /// 書いてあるリンク先（`[[…]]` の中の名前、Markdown のリンクの括弧の中）。
    pub raw: String,
    /// 先にあるファイルのパス。見つからなければ省く。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// 書いてある行（1から）。
    pub line: u32,
}

/// ほかの書類からのリンク（バックリンク）1つ。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultBacklink {
    /// リンクを書いた書類。
    pub path: String,
    pub line: u32,
    /// リンクを書いた行（前後の空白を除き、長ければ切る）。
    pub context: String,
}

/// `GET /v2/projects/{project}/vault/links?path=` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultDocLinks {
    pub path: String,
    /// 書いてある順。
    pub links: Vec<VaultLink>,
    /// パスの順、行の順。
    pub backlinks: Vec<VaultBacklink>,
    /// 書類のタグ（重なりなし、名前の順）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// タグ1つと、それを付けた書類の数。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultTagCount {
    /// `#` を除いた名前。
    pub name: String,
    pub count: u32,
}

/// `GET /v2/projects/{project}/vault/tags` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultTags {
    pub project: ProjectId,
    /// 名前の順。
    pub tags: Vec<VaultTagCount>,
}

/// `GET /v2/projects/{project}/vault/tag?name=`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultTagQuery {
    /// `#` を除いた名前（付けてもよい）。
    pub name: String,
}

/// `GET /v2/projects/{project}/vault/tag` の応答。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VaultTagDocs {
    pub project: ProjectId,
    pub tag: String,
    /// パスの順。
    pub hits: Vec<VaultHit>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_comes_from_the_extension() {
        assert_eq!(VaultFileKind::of("notes/plan.md"), VaultFileKind::Markdown);
        assert_eq!(VaultFileKind::of("a/B.PNG"), VaultFileKind::Image);
        assert_eq!(VaultFileKind::of("paper.pdf"), VaultFileKind::Pdf);
        assert_eq!(VaultFileKind::of("x.toml"), VaultFileKind::Text);
        assert_eq!(VaultFileKind::of("x.bin"), VaultFileKind::Other);
        assert_eq!(VaultFileKind::of("Makefile"), VaultFileKind::Other);
        assert_eq!(VaultFileKind::of("dir.md/.md"), VaultFileKind::Other);
        assert!(VaultFileKind::Markdown.is_text());
        assert!(!VaultFileKind::Image.is_text());
    }
}
