//! 起動の設定ファイル（JSON）。知らない欄は書き間違いとして断る。

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use deck_agent::{DotPolicy, PoolLimits, RiskPolicy, SshKeys, TierAction};
use deck_api::{
    ApprovalMode, Column, DeviceKind, HostId, Priority, ProjectId, RepoRef, SessionRole, Tag,
};
use deck_sources::{Exclusions, GhAccounts, GitHubBoard, ProjectConfig};
use serde::{Deserialize, Deserializer};

use crate::devices::push::NtfySettings;
use crate::{
    DefaultModels, DeviceSettings, DotSettings, DuetGatewaySettings, Intervals, QueueRepo,
    RemoteDevice, ServiceConfig, Shell, WORK_PERMISSION_MODES, Workspaces, check_bind, check_model,
};

/// `github_accounts` を確かめる。owner は GitHub の login に使える文字（英数字と `-`）だけにし、
/// 大文字と小文字だけが違う owner の重なりを断る。フォルダは環境変数で渡すので、制御文字のない
/// UTF-8 の絶対パスに限る。
fn check_github_accounts(accounts: &BTreeMap<String, PathBuf>) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for (owner, dir) in accounts {
        if owner.is_empty() || !owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(format!(
                "github_accounts の owner は英数字と - だけで書く: {owner:?}"
            ));
        }
        if !seen.insert(owner.to_ascii_lowercase()) {
            return Err(format!(
                "github_accounts の owner {owner} が2回ある（大文字と小文字は区別しない）"
            ));
        }
        let Some(text) = dir.to_str() else {
            return Err(format!(
                "github_accounts の {owner} のフォルダが UTF-8 でない"
            ));
        };
        if !dir.is_absolute() || text.chars().any(char::is_control) {
            return Err(format!(
                "github_accounts の {owner} のフォルダは制御文字のない絶対パスで書く: {text:?}"
            ));
        }
    }
    Ok(())
}

/// 設定に書くリポジトリ（`{"owner": …, "name": …}`）。API の [`RepoRef`] は知らない項目を黙って
/// 捨てるので、設定ではこれで読み、書き間違いの項目を断る。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictRepo {
    owner: String,
    name: String,
}

impl From<StrictRepo> for RepoRef {
    fn from(repo: StrictRepo) -> Self {
        Self {
            owner: repo.owner,
            name: repo.name,
        }
    }
}

/// 設定のリポジトリ1つを、知らない項目を断って読む。
fn strict_repo<'de, D: Deserializer<'de>>(deserializer: D) -> Result<RepoRef, D::Error> {
    StrictRepo::deserialize(deserializer).map(RepoRef::from)
}

/// 設定のリポジトリの並びを、知らない項目を断って読む。
fn strict_repos<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<RepoRef>, D::Error> {
    let repos = Vec::<StrictRepo>::deserialize(deserializer)?;
    Ok(repos.into_iter().map(RepoRef::from).collect())
}

/// 企画の優先度を読む。前の版が保存先を読めなくなる値（[`Priority::WRITABLE`] にない）は断る。
fn writable_priority<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Priority>, D::Error> {
    let priority = Option::<Priority>::deserialize(deserializer)?;
    if let Some(refused) = priority.filter(|p| !p.is_writable()) {
        return Err(serde::de::Error::custom(format!(
            "優先度 p{} はこの版ではまだ使えない（p1〜p3）",
            refused.value()
        )));
    }
    Ok(priority)
}

/// 作業の列（Status）を読む GitHub Projects。企画の Active はここから決めない。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardSettings {
    pub owner: String,
    pub number: u32,
}

/// 企画1つ。GitHub には企画にあたるものがないので、設定で決める。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSettings {
    pub id: ProjectId,
    pub name: String,
    /// 画面は使わない（企画の層は API で切り替える Active で分ける）。
    pub column: Column,
    #[serde(default, deserialize_with = "writable_priority")]
    pub priority: Option<Priority>,
    #[serde(default)]
    pub tags: Vec<Tag>,
    #[serde(deserialize_with = "strict_repos")]
    pub repos: Vec<RepoRef>,
    #[serde(default)]
    pub board: Option<BoardSettings>,
}

impl From<ProjectSettings> for ProjectConfig {
    fn from(project: ProjectSettings) -> Self {
        Self {
            id: project.id,
            name: project.name,
            column: project.column,
            priority: project.priority,
            tags: project.tags,
            repos: project.repos,
            board: project.board.map(|board| GitHubBoard {
                owner: board.owner,
                number: board.number,
            }),
        }
    }
}

/// 古い Orca の窓の設定（`orca`）。窓はなくなったが、書いたままの設定でも起動できるよう読むだけ読む。
/// `exclude` と `exclude_bots` は外のセッションの除外（[`FileConfig::exclusions`]）に足す。
/// `program` と `allow` は使わない（doctor が注意を出す）。新しく書くなら `exclude_dirs` と
/// `exclude_bots` へ。Orca からの引き継ぎは `deck-orca-export`（deck-sources の `orca-import`）で行う。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyOrcaSettings {
    /// 使わない。
    #[serde(default)]
    pub program: Option<PathBuf>,
    /// 使わない。
    #[serde(default)]
    pub allow: Vec<PathBuf>,
    /// `exclude_dirs` と同じ。
    #[serde(default)]
    pub exclude: Vec<PathBuf>,
    /// `exclude_bots` と同じ。
    #[serde(default)]
    pub exclude_bots: Vec<String>,
}

impl LegacyOrcaSettings {
    /// もう効かない項目を書いているか。
    pub fn has_unused(&self) -> bool {
        self.program.is_some() || !self.allow.is_empty()
    }
}

/// 開発に使う端末1つ。画面で「開発に使える」の印を切り替えられる。
///
/// `ssh` を書いた端末は、印が立っていると、新しい作業用のセッションをその端末で動かす
/// （サービスの PC から `ssh <ssh>` で入り、端末の `claude` を起動する）。`ssh` がない端末
/// （iPhone など）は印だけを持つ。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    /// 端末の ID。英数字と `.` `_` `-`。この端末で動いたセッションのホストになる。
    pub id: String,
    /// 画面に出す名前。
    pub name: String,
    pub kind: DeviceKind,
    /// `ssh` に渡す接続先（`user@host` や `~/.ssh/config` の名前）。
    #[serde(default)]
    pub ssh: Option<String>,
    /// 端末の `claude` の絶対パス（SSH の中では PATH が短いことがあるため）。`ssh` を書くときは必須。
    #[serde(default)]
    pub claude: Option<PathBuf>,
    /// 端末の上で worktree を作る場所。`ssh` を書くときは必須。
    #[serde(default)]
    pub worktree_root: Option<PathBuf>,
    /// 端末の上の `owner/name` ごとの clone。ここにないリポジトリの作業は、この端末では起動できない。
    #[serde(default)]
    pub repos: BTreeMap<String, PathBuf>,
    /// この端末から、同じパスで見えるほかの PC（`host_id` か devices の id）のデータ。NFS や SMB で
    /// その PC の `worktree_root` と `repos` を同じパスにつないだときに書く。企画のデータの PC が
    /// 別でも、ここにあればこの端末で作業用のセッションを動かせる。
    #[serde(default)]
    pub mounts: Vec<String>,
    /// この端末に入る SSH の秘密鍵の絶対パス（Deck の `data/ssh/` などに置く）。書くと `ssh` に
    /// `-i <鍵> -o IdentitiesOnly=yes` を渡す。省くと `~/.ssh` の既定の鍵と `~/.ssh/config` に任せる。`ssh` がある端末だけ。
    #[serde(default)]
    pub identity_file: Option<PathBuf>,
    /// この端末の known_hosts のファイルの絶対パス。書くと `ssh` に `-o UserKnownHostsFile=<ファイル>` を渡す。
    /// `ssh` がある端末だけ。
    #[serde(default)]
    pub known_hosts: Option<PathBuf>,
    /// この端末で同時に動かす作業用のセッションの上限。省くと件数では止めず（メモリを読めなければ4件まで）、
    /// 空きメモリと load average で待たせる。1以上。`ssh` がある端末だけ。
    #[serde(default)]
    pub max_work_sessions: Option<u32>,
    /// 新しい作業の置き方。省くと `auto`。`explicit` の端末には、`host` で選んだときと
    /// 企画で決めた PC のときだけ作業を置く。`ssh` がある端末だけ。
    #[serde(default)]
    pub placement: DevicePlacement,
}

/// 端末に新しい作業を置く条件。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DevicePlacement {
    /// `host` を省いた作業も、空きを見て置く。
    #[default]
    Auto,
    /// `host` で選んだとき（と企画で決めた PC）だけ置く。
    Explicit,
}

impl DeviceConfig {
    fn check(&self, host_id: &str) -> Result<(), String> {
        let id = &self.id;
        let safe = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !safe {
            return Err(format!("devices の id「{id}」は英数字と . _ - だけで書く"));
        }
        if id == host_id {
            return Err(format!("devices の id「{id}」は host_id と別の名前にする"));
        }
        if self.name.trim().is_empty() {
            return Err(format!("devices の {id} の name が空"));
        }
        if self.max_work_sessions == Some(0) {
            return Err(format!(
                "devices の {id} の max_work_sessions は1以上にする"
            ));
        }
        if self.placement == DevicePlacement::Explicit && self.ssh.is_none() {
            return Err(format!(
                "devices の {id} は ssh がないので、placement は explicit にできない"
            ));
        }
        let Some(ssh) = &self.ssh else {
            if self.max_work_sessions.is_some() {
                return Err(format!(
                    "devices の {id} は ssh がないので、max_work_sessions は書けない"
                ));
            }
            if self.claude.is_some() || self.worktree_root.is_some() || !self.repos.is_empty() {
                return Err(format!(
                    "devices の {id} は ssh がないので、claude と worktree_root と repos は書けない"
                ));
            }
            if self.identity_file.is_some() || self.known_hosts.is_some() {
                return Err(format!(
                    "devices の {id} は ssh がないので、identity_file と known_hosts は書けない"
                ));
            }
            return Ok(());
        };
        if ssh.trim().is_empty() || ssh.starts_with('-') || ssh.chars().any(char::is_whitespace) {
            return Err(format!(
                "devices の {id} の ssh「{ssh}」は接続先の名前だけを書く"
            ));
        }
        let (Some(claude), Some(root)) = (&self.claude, &self.worktree_root) else {
            return Err(format!(
                "devices の {id} は ssh を書くなら claude と worktree_root も書く"
            ));
        };
        for path in [claude, root]
            .into_iter()
            .chain(self.repos.values())
            .chain(self.identity_file.iter())
            .chain(self.known_hosts.iter())
        {
            if !path.is_absolute() || path.to_str().is_none() {
                return Err(format!(
                    "devices の {id} の {} は絶対パスで書く",
                    path.display()
                ));
            }
        }
        // `-o` の値は ssh が設定の1行として読むので、空白や引用符などを含むパスは別の意味になる。
        for (key, path) in [
            ("identity_file", &self.identity_file),
            ("known_hosts", &self.known_hosts),
        ] {
            let text = path.as_ref().and_then(|path| path.to_str());
            if text.is_some_and(|text| {
                text.chars()
                    .any(|c| c.is_whitespace() || c.is_control() || "\"'#%\\".contains(c))
            }) {
                return Err(format!(
                    "devices の {id} の {key} は空白・引用符・# % \\ を含まないパスで書く"
                ));
            }
        }
        for name in self.repos.keys() {
            if name.split('/').count() != 2 {
                return Err(format!(
                    "devices の {id} の repos の {name} は owner/name の形にする"
                ));
            }
        }
        Ok(())
    }
}

/// 統括 dot の定期整理の条件。省いた欄は既定（15万トークン、1日）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoordinatorSettings {
    #[serde(default)]
    pub handoff_tokens: Option<u32>,
    #[serde(default)]
    pub handoff_every_secs: Option<u32>,
}

/// マージキューを使うリポジトリ1つ。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeQueueSettings {
    /// 企画。`repo` はその企画の `repos` にあるもの。
    pub project: ProjectId,
    #[serde(deserialize_with = "strict_repo")]
    pub repo: RepoRef,
    /// merge する先のブランチ。省くと `develop`。
    #[serde(default)]
    pub base: Option<String>,
    /// 前の版の項目（Deck が merge していたころの本番投入）。読んで使わない（[`FileConfig::queue_notes`]）。
    #[serde(default)]
    pub deploy: Option<serde_json::Value>,
    /// 前の版の項目（本番に入ったあと main を進める）。読んで使わない。
    #[serde(default)]
    pub promote_branch: Option<serde_json::Value>,
    /// 前の版の項目（検査のないコミットを通ったとみなす）。読んで使わない。
    #[serde(default)]
    pub allow_no_checks: Option<serde_json::Value>,
    /// 統括 dot が `enqueue_pr` でキューに入れるときの承認。`manual`（省いたとき）は判断待ちで利用者に
    /// 聞き、`auto` は聞かずにその場で入れる。
    #[serde(default)]
    pub dot_enqueue: Option<ApprovalMode>,
    /// `true` なら、開いていて Draft でなく、merge 先が `base` で、CI が通った同じリポジトリのブランチの
    /// PR を、利用者が入れなくても自動でキューに入れる（Draft を外すことが merge の承認になる）。
    /// キューから外れた PR は、新しい push があるまで入れ直さない。省くと `false`。
    #[serde(default)]
    pub auto_enqueue: bool,
    /// `auto_enqueue` で入れる前のレビュー。`agent`（省いたとき。前の名前の `bot` も同じ）は、独立した
    /// レビュー担当が CI を待たずに本文と差分を読み、通した PR を決まり（順番・二重・`hold` ラベル）で確かめて
    /// から入れる。`off` は Draft でない PR をそのまま入れる。どちらも CI はキューが待つ。
    /// `auto_enqueue` が `true` のときだけ書ける。
    #[serde(default)]
    pub review: Option<QueueReview>,
    /// `review` が `agent` のとき、Draft の PR も読むか。省くと `true`（作業セッションが作った Draft を、
    /// push が30分止まったら読み、入れるときに Ready にする）。`auto_enqueue` が `true` のときだけ書ける。
    #[serde(default)]
    pub review_drafts: Option<bool>,
    /// `review` が `agent` のとき、同時に動かす独立レビューの数（1〜8）。省くと 3。`auto_enqueue` が
    /// `true` のときだけ書ける。
    #[serde(default)]
    pub review_parallel: Option<u32>,
    /// 前の版の項目（main を進める決め方）。読んで使わない。
    #[serde(default)]
    pub promote: Option<serde_json::Value>,
    /// 前の版の項目（誰が merge するか）。今は対象のリポジトリの GitHub Actions のキューのワークフロー
    /// だけが merge するので、`deck` と書いてあっても Actions のキューに渡す。
    #[serde(default)]
    pub merged_by: Option<QueueMerger>,
    /// キューに入れるときに PR に付けるラベル。ワークフローの `QUEUE_LABEL` と同じにする。省くと `queue`。
    #[serde(default)]
    pub queue_label: Option<String>,
    /// GitHub の自動マージを待つ PR を、merge 先に1本ずつ追いつかせるか（「Update branch」）。
    /// merge 先のブランチ保護が「最新に追いつく」を求めると、1本 merge するたびにほかの PR が古くなって
    /// 止まるのを、Deck がほどく。省くと `true`。`false` で止める（GitHub の設定は変えない）。
    #[serde(default)]
    pub catch_up: Option<bool>,
    /// Dependabot の PR に、更新の大きさのラベル（`deps:major`・`deps:minor`・`deps:patch`）を付けるか。
    /// 自動マージはしない（ラベルは中身を読む人のため）。省くと `true`。
    #[serde(default)]
    pub dependency_labels: Option<bool>,
}

/// `merge_queue` の `merged_by`（前の版の項目）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueMerger {
    /// 前の版で Deck のキューが merge していた。今は Actions のキューに渡す。
    Deck,
    /// GitHub Actions のキューが merge する。
    Actions,
}

/// `merge_queue` の `review`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueReview {
    /// 独立したレビュー担当が読み、決まり（順番・二重・`hold` ラベル）でキューに入れるかを決める。
    /// `bot` は前の名前。
    #[serde(alias = "bot")]
    Agent,
    /// 読まない。
    Off,
}

/// git のブランチの名前として使えるか（URL のパスにも入れるので、おかしな文字を断る）。
pub(crate) fn valid_branch(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '/'])
        && !name.ends_with(['/', '.'])
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

/// `merge_queue` の `review_parallel` の既定。
const DEFAULT_REVIEW_PARALLEL: usize = 3;
/// 省いた `queue_label`。
const DEFAULT_QUEUE_LABEL: &str = "queue";

/// Claude Duet の窓口（`claude remote-control`）の設定。書けば起こす。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DuetGatewayConfig {
    /// Remote Control のセッションの名前。省くと [`crate::DEFAULT_DUET_NAME`]。
    #[serde(default)]
    pub name: Option<String>,
    /// `claude` の場所（絶対パス）。省くと PATH の `claude`。
    #[serde(default)]
    pub program: Option<PathBuf>,
    /// 窓口のモデル。省くと `claude` の既定。
    #[serde(default)]
    pub model: Option<String>,
    /// 窓口の `--permission-mode`（[`crate::DUET_PERMISSION_MODES`] のどれか）。省くと `dontAsk`。
    #[serde(default)]
    pub permission_mode: Option<String>,
}

/// リスクの段階ごとの扱い（`risk_policy`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskPolicyConfig {
    /// 読むだけの操作。省くと `ask`。
    #[serde(default)]
    pub read: Option<TierActionConfig>,
    /// 作業フォルダの中の編集など、元に戻せる書き込み。省くと `ask`。
    #[serde(default)]
    pub reversible_write: Option<TierActionConfig>,
    /// 元に戻せない・外へ出る操作と、分からない操作。`ask` か `deny` だけ。省くと `ask`。
    #[serde(default)]
    pub irreversible: Option<TierActionConfig>,
}

/// リスクの段階の扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TierActionConfig {
    Auto,
    Ask,
    Deny,
}

impl From<TierActionConfig> for TierAction {
    fn from(action: TierActionConfig) -> Self {
        match action {
            TierActionConfig::Auto => TierAction::Auto,
            TierActionConfig::Ask => TierAction::Ask,
            TierActionConfig::Deny => TierAction::Deny,
        }
    }
}

impl RiskPolicyConfig {
    fn check(&self) -> Result<(), String> {
        if self.irreversible == Some(TierActionConfig::Auto) {
            return Err(
                "risk_policy の irreversible は auto にできない（元に戻せない・外へ出る操作は、いつも利用者が決める）。ask か deny にする"
                    .into(),
            );
        }
        Ok(())
    }

    /// `auto` の段階があるか。
    pub fn has_auto(&self) -> bool {
        self.policy().has_auto()
    }

    fn policy(&self) -> RiskPolicy {
        let action = |value: Option<TierActionConfig>| value.map_or(TierAction::Ask, Into::into);
        RiskPolicy {
            read: action(self.read),
            reversible_write: action(self.reversible_write),
            irreversible: action(self.irreversible),
        }
    }
}

/// クラウド接続。書いたときだけ、クラウドのエージェントの MCP を待ち受ける。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudMcpConfig {
    /// 待ち受ける場所。loopback（`127.0.0.1:<ポート>`）だけ。Tailscale Funnel などのトンネルの先にする。
    pub bind: SocketAddr,
    /// 掲示板。書いたときだけ、掲示板のトークンと道具を使える。
    #[serde(default)]
    pub board: Option<crate::CloudBoardConfig>,
}

/// 作っているアプリのプレビュー（dev server）を Deck を通して見る入口（#102、[`crate::preview_router`]）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewConfig {
    /// 待ち受ける場所。画面の API と同じく、loopback か 100.64.0.0/10 だけ。ほかの待ち受けと別の固定のポート。
    pub bind: SocketAddr,
    /// ブラウザから見えるポート（deck-entry や Tailscale Serve の後ろで `bind` と違うとき）。省くと `bind` の
    /// ポート。
    #[serde(default)]
    pub public_port: Option<u16>,
    /// ブラウザから見えるオリジン（`https://preview.example.ts.net` のように、Deck と名前を分けるとき）。
    /// `public_port` とは、どちらか1つだけ書く。
    #[serde(default)]
    pub public_origin: Option<String>,
}

impl PreviewConfig {
    fn check(&self, taken: impl IntoIterator<Item = u16>) -> Result<(), String> {
        check_bind(self.bind).map_err(|error| format!("preview の bind: {error}"))?;
        let port = self.bind.port();
        if port == 0 || taken.into_iter().any(|other| other == port) {
            return Err(
                "preview の bind は、画面の API・クラウドの MCP と別の固定のポートにする".into(),
            );
        }
        if self.public_port == Some(0) {
            return Err("preview の public_port は 1 以上にする".into());
        }
        if self.public_port.is_some() && self.public_origin.is_some() {
            return Err("preview の public_port と public_origin は、どちらか1つだけ書く".into());
        }
        if let Some(origin) = &self.public_origin {
            let authority = ["https://", "http://"]
                .iter()
                .find_map(|scheme| origin.strip_prefix(scheme));
            // CSP の1語としてそのまま書けて、パスや利用者の名前が混ざらない形だけ。
            let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':');
            // ブラウザは既定のポートを省いて送るので、書いてあると `Host` と合わない。
            let default = if origin.starts_with("https:") {
                ":443"
            } else {
                ":80"
            };
            if !authority
                .is_some_and(|a| !a.is_empty() && a.chars().all(plain) && !a.ends_with(default))
            {
                return Err(format!(
                    "preview の public_origin は https://<名前> の形にする（パスと、既定のポートは付けない）: {origin:?}"
                ));
            }
        }
        Ok(())
    }

    /// `public_origin` の `名前:ポート` の部分。
    pub(crate) fn public_authority(&self) -> Option<&str> {
        self.public_origin
            .as_deref()
            .and_then(|origin| origin.split_once("://"))
            .map(|(_, authority)| authority)
    }

    /// Deck を `deck_origin`（`<scheme>://<host>[:<ポート>]`）で開いているブラウザから見た、入口のオリジン。
    pub(crate) fn origin_for(&self, deck_origin: &str) -> String {
        if let Some(origin) = &self.public_origin {
            return origin.clone();
        }
        let (scheme, authority) = deck_origin
            .split_once("://")
            .unwrap_or(("http", deck_origin));
        let port = self.public_port.unwrap_or(self.bind.port());
        format!("{scheme}://{}:{port}", host_of(authority))
    }

    /// `origin` が、この入口のものになりうるか（名前は問わず、ポートで見る）。外から見えるポートや名前を
    /// 分けていても、待ち受けのポートを直接開いたものを含める。
    pub(crate) fn may_be_origin(&self, origin: &str) -> bool {
        if self
            .public_origin
            .as_ref()
            .is_some_and(|own| origin.eq_ignore_ascii_case(own))
        {
            return true;
        }
        let Some((scheme, authority)) = origin.split_once("://") else {
            return false;
        };
        let host = host_of(authority);
        let port = authority[host.len()..]
            .strip_prefix(':')
            .and_then(|port| port.parse().ok())
            .unwrap_or(if scheme == "https" { 443 } else { 80 });
        port == self.bind.port() || Some(port) == self.public_port
    }
}

/// `host[:ポート]` の host（IPv6 は `[…]` のまま）。
fn host_of(authority: &str) -> &str {
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    }
}

/// Tailscale Serve の利用者の見出しで認証する（#148）。
///
/// 見出しを信じるのは、相手が loopback で、そのことを確かな出どころから知った要求だけ
/// （[`crate::TailscaleIdentity::allows`]）。deck-entry の後ろ（deckctl の本番）では、入口が中継の初めに
/// 送る PROXY の行（[`crate::ClientAddressListener`]）が伝える相手が loopback のとき（Serve → 入口の
/// loopback の待ち受け → deck-service）だけ。Serve がこの deck-service へ直接つなぐ形では
/// `serve_direct` を書き、TCP の相手が loopback のときに通す。tailnet や LAN から直接届いた要求の見出しは、
/// 相手が好きに書けるので見ない。見出しがないか、一覧にない利用者の要求は、今までどおりトークン
/// （Bearer か Cookie）で確かめる。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TailscaleIdentityConfig {
    /// 通す利用者の login（`Tailscale-User-Login` の値。例: `alice@example.com`、`alice@github`）。
    /// `@` の前は大文字と小文字を区別し、後ろは区別しない。空なら見出しでは通さない（使わないのと同じ）。
    pub allowed_logins: Vec<String>,
    /// Tailscale Serve がこの deck-service の待ち受けへ直接つなぎ、間に deck-entry などの TCP の中継を
    /// 置かない。そのときだけ、PROXY の行のない loopback の接続を Serve からのものとして信じる。省くと
    /// `false`（入口の後ろにいるものとして、入口の行が要る）。deckctl は版の設定を作るときに外す。
    #[serde(default)]
    pub serve_direct: bool,
}

impl TailscaleIdentityConfig {
    fn check(&self) -> Result<(), String> {
        for login in &self.allowed_logins {
            let well_formed = login
                .rsplit_once('@')
                .is_some_and(|(user, domain)| !user.is_empty() && !domain.is_empty())
                && login.chars().all(|c| c.is_ascii_graphic());
            if !well_formed {
                return Err(format!(
                    "tailscale_identity の allowed_logins は「名前@ドメイン」の形で、空白などを含めずに書く: {login:?}"
                ));
            }
        }
        Ok(())
    }

    /// 見出しで通すか（一覧が空でない）。
    pub fn enabled(&self) -> bool {
        !self.allowed_logins.is_empty()
    }
}

/// 報告のファイルの合計の上限の既定（GiB）。
const DEFAULT_REPORTS_LIMIT_GIB: u32 = 20;

/// `idle_stop_secs` を省いたときの秒数（15分）。作業の数を件数で絞らないので、待機中のプロセスに
/// メモリを持たせ続けない（#807）。
const DEFAULT_IDLE_STOP_SECS: u32 = 900;

/// `work_pr_interval_secs` の下限（0 を除く）。PR ごとに `gh pr view`（GraphQL で約1点）を呼ぶので詰めすぎない。
const MIN_WORK_PR_INTERVAL_SECS: u32 = 15;

/// 設定ファイルの中身。パスはすべて絶対パスで書く。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
    /// 待ち受ける場所。127.0.0.1 か 100.64.0.0/10 のアドレス（Tailscale が割り当てたものを書く。
    /// この範囲は CGNAT と共用で、サービスは Tailscale のアドレスかを確かめない）。
    pub bind: Vec<SocketAddr>,
    /// SQLite（`deck.sqlite3`）、バックアップ、会話用の作業フォルダを置く場所。
    pub data_dir: PathBuf,
    /// `index.html` などを置いたフォルダ（`crates/deck-ui/web/build.sh` の出力先）。
    #[serde(default)]
    pub web_dir: Option<PathBuf>,
    /// `Host` に IP アドレスと `localhost` のほかに許す名前。
    #[serde(default)]
    pub host_names: Vec<String>,
    /// API のトークンを書いたファイル（本人だけが読める権限にする。中身は32文字以上）。書くと
    /// `/v2/…` のすべての要求にトークンが要る（`deck_api::AUTH_SESSION_PATH` の説明を見る）。
    /// 省くと認証はなく、信頼できる経路（loopback と tailnet）だけで使う前提になる（待ち受けの制限は
    /// 100.64.0.0/10 の範囲までで、tailnet だけには限らない）。
    #[serde(default)]
    pub api_token_file: Option<PathBuf>,
    /// Tailscale Serve が付ける利用者の見出し（`Tailscale-User-Login`）でも認証する（#148）。省くと
    /// 使わない（今までどおり）。`api_token_file` を書いたときだけ意味がある。
    #[serde(default)]
    pub tailscale_identity: Option<TailscaleIdentityConfig>,
    /// このサービスが動いているホストの名前。
    pub host_id: String,
    /// 作業用セッションの worktree を作る場所（`<ここ>/<owner>/<リポジトリ名>/issue-<番号>`。前の版の
    /// `<ここ>/<リポジトリ名>/issue-<番号>` にあるものも使う）。
    pub worktree_root: PathBuf,
    /// PR がマージされたか閉じられた作業の worktree を片付ける。省くと片付けない。動いている
    /// セッションも、そのフォルダを cwd にしたプロセスもない worktree のうち、何も失わないもの
    /// （続きを送れるセッションがなく、変更・追跡していないファイル・`target/` と `.yomiyasu/`
    /// 以外の無視するファイルがなく、HEAD が PR の head と同じ）は外し、そうでないものは `target/`
    /// だけを消す（`Workspaces::clean_merged`）。
    #[serde(default)]
    pub cleanup_merged_worktrees: bool,
    /// `owner/name` ごとの手元の clone。ここにないリポジトリの作業用セッションは起動できない。
    #[serde(default)]
    pub repos: BTreeMap<String, PathBuf>,
    /// 会話用のセッションの既定のモデル。省くと `sonnet`。企画とセッションの設定がこれより優先される。
    #[serde(default)]
    pub chat_model: Option<String>,
    /// 作業用のセッションの既定のモデル。省くと `sonnet`。
    #[serde(default)]
    pub work_model: Option<String>,
    /// 統括（dot）の既定のモデル。省くと `opus`。
    #[serde(default)]
    pub coordinator_model: Option<String>,
    /// 作業用のセッションの権限のモード（`auto`・`default`・`acceptEdits`・`bypassPermissions`）。省くと
    /// `auto`（Claude Code が危ない操作だけを止める）。`default` は操作ごとに判断待ちを出し、
    /// `bypassPermissions` は何も聞かない。
    #[serde(default)]
    pub work_permission_mode: Option<String>,
    /// 作業用のセッションの権限の確認を、リスクの段階（`read`・`reversible_write`・`irreversible`）ごとに
    /// 自動で許可する（`auto`）か、聞く（`ask`）か、断る（`deny`）か。省いた段階は `ask`（今までどおり）。
    /// `irreversible` は `auto` にできない。`work_permission_mode` で CLI が聞かないと決めた操作は
    /// Deck に届かないので、ここは届いた確認にだけ効く（`bypassPermissions` では何も届かない）。`auto` は
    /// `work_permission_mode` が `default` か `acceptEdits` のときだけ効き、ほかでは `ask` として扱う
    /// （doctor が注意を出す）。
    #[serde(default)]
    pub risk_policy: Option<RiskPolicyConfig>,
    /// この下を作業フォルダにした外のセッションも出さない。
    #[serde(default)]
    pub exclude_dirs: Vec<PathBuf>,
    /// この名前（または `-<名前>` で終わる名前）のフォルダを含む作業フォルダも出さない。
    /// Vault の書類のパス（画面の一覧・検索・読み書きと、クラウドの MCP の書類）にも
    /// 同じ名前が効く。見せたくない業務のフォルダ名はここに書く
    /// （書かなければ除かれない。コードに決め打ちの名前はない）。
    #[serde(default)]
    pub exclude_names: Vec<String>,
    /// GitHub を自動で取得する間隔（秒）。省くと1800（30分）。60以上。
    #[serde(default)]
    pub works_interval_secs: Option<u32>,
    /// 作業セッションが書いている開いた PR の CI を、PR ごとに読み直す間隔（秒）。省くと60。0 にすると
    /// 読み直さない（CI は `works_interval_secs` の取得と、GitHub の変化の調べで知る）。0 以外は15以上。
    #[serde(default)]
    pub work_pr_interval_secs: Option<u32>,
    /// 節目の報告とスレッドの投稿のファイルの合計の上限（GiB）。省くと20。超える投稿は 507 で断る。1以上。
    #[serde(default)]
    pub reports_limit_gib: Option<u32>,
    /// サービスの PC で同時に動かす作業用のセッションの上限。数えるのは枠を使っているもの（ターンの途中・
    /// 権限の待ち・裏の作業）だけで、待機中は数えない。省くと件数では止めず（メモリを読めなければ4件まで）、空きメモリと load average で
    /// 待たせる（`devices/placement.rs`、#807）。1以上。端末の上限は devices の `max_work_sessions`。企画の作業の PC とデータの PC をどちらも決めていない作業は、
    /// 上限に届いたホストを避けて起こす。
    #[serde(default)]
    pub max_work_sessions: Option<u32>,
    /// 列の変更を GitHub Projects へ書くか。省くと `false`。`false` でも Status の取得は行い、
    /// 送っていない変更は残る。
    #[serde(default)]
    pub github_projects_write: bool,
    /// Track を採用した印の「採用」ラベルを、つないだ Issue に書くか（#775）。省くと
    /// `github_projects_write` と同じ。`github_projects_write` が `false` でこちらが `true` なら、看板には
    /// 書かずラベルだけを書く。
    #[serde(default)]
    pub github_adopted_label_write: Option<bool>,
    /// GitHub の owner（利用者か組織の login。大文字と小文字は区別しない）ごとに、`gh` が使う設定の
    /// フォルダ（`GH_CONFIG_DIR` に渡す絶対パス）。その owner のリポジトリと GitHub Projects の読み書き、
    /// その owner の Issue の作業用のセッションで使う。ここにない owner と、省いたときは、サービスの
    /// 環境の `gh` のまま（今までどおり）。
    #[serde(default)]
    pub github_accounts: BTreeMap<String, PathBuf>,
    /// この名前の bot（`~/.orca/bots/<名前>` などを作業フォルダにした外のセッション）も出さない。
    #[serde(default)]
    pub exclude_bots: Vec<String>,
    /// 古い書き方（[`LegacyOrcaSettings`]）。読むだけ。
    #[serde(default)]
    pub orca: Option<LegacyOrcaSettings>,
    /// 統括 dot の定期整理の条件。
    #[serde(default)]
    pub coordinator: Option<CoordinatorSettings>,
    /// Deck が同時に動かす Claude Code のプロセスの上限。省くと上限なし。1以上。
    #[serde(default)]
    pub max_live_processes: Option<u32>,
    /// Claude Duet の窓口。省くと起こさない。
    #[serde(default)]
    pub duet_gateway: Option<DuetGatewayConfig>,
    /// クラウド接続。省くと待ち受けず、トークンも Track の印も使えない。
    #[serde(default)]
    pub cloud_mcp: Option<CloudMcpConfig>,
    /// 作っているアプリのプレビューを、Deck を通して見る入口。省くと待ち受けず、見られない。
    #[serde(default)]
    pub preview: Option<PreviewConfig>,
    /// 無操作の Claude Code のプロセスを止めるまでの秒数（dot も含む）。省くと
    /// [`DEFAULT_IDLE_STOP_SECS`]。1以上。会話は残り、次の送信で続きから起こす。裏の作業（コマンド、
    /// サブエージェント）が動いている間は止めない。
    #[serde(default)]
    pub idle_stop_secs: Option<u32>,
    /// 開発に使う端末。並びは画面の順で、作業用のセッションは印の立った最初の端末で動く。
    #[serde(default)]
    pub devices: Vec<DeviceConfig>,
    /// サービスの PC から、同じパスで見える端末（devices の id）のデータ。書き方は devices の mounts と同じ。
    #[serde(default)]
    pub mounts: Vec<String>,
    pub projects: Vec<ProjectSettings>,
    /// マージキュー。省くと使わない。
    #[serde(default)]
    pub merge_queue: Vec<MergeQueueSettings>,
    /// 判断待ちを ntfy でスマホに知らせる。省くと知らせない。
    #[serde(default)]
    pub ntfy: Option<NtfyConfig>,
    /// Slack の読み取り。省くと読まない。
    #[serde(default)]
    pub slack: Option<SlackConfig>,
    /// AI の構成（skill のプラグインなど）を置いた別リポジトリ。`deploy/deckctl agent-sync` が追いかけて
    /// このPCに置く（docs/agent-config.md）。省くと使わない。
    #[serde(default)]
    pub agent_repos: Vec<crate::agent_config::AgentRepoConfig>,
    /// `agent_repos` を置くフォルダ（deckctl の `DECK_HOME/agent-config`）の絶対パス。作業セッションを
    /// 起動するたびに、ここの `<name>/current` の行き先を企画のプラグインとして渡す。`agent_repos` の
    /// `plugins` を書くときは書く。
    #[serde(default)]
    pub agent_config_dir: Option<PathBuf>,

    // ---- CI の直しの止めどころ（`service/fix_loop.rs`） ----
    /// 作業セッションの PR の CI の失敗を、1つの PR に何回まで知らせるか。上限まで知らせたあとにまた
    /// 落ちたら、知らせずに利用者の判断待ちを開く。省くと5。1〜50。
    #[serde(default)]
    pub fix_loop_max_rounds: Option<u32>,
    /// 最初の CI の失敗の知らせから、何分まで直しを待つか。過ぎてからまた落ちたら、知らせずに利用者の
    /// 判断待ちを開く。省くと120。5〜10080（7日）。
    #[serde(default)]
    pub fix_loop_max_minutes: Option<u32>,
}

/// Claude の利用枠の金額（`host_status/claude_prices.rs`、#526）の単価を上書き・追加するファイル。設定の
/// ファイルと同じフォルダに置く。
///
/// 設定の欄にしないのは、前の版が設定の知らない欄を受け付けない（`deny_unknown_fields`）ため。別の
/// ファイルなら、書いたままでも前の版に戻せる（前の版はこのファイルを読まない）。
pub const CLAUDE_PRICES_FILE: &str = "claude-prices.json";

/// 設定のファイル（`config_path`）の隣の [`CLAUDE_PRICES_FILE`] を読む。中身はモデルの名前の先頭
/// （例: `claude-opus-5-5`）から単価（[`ClaudePriceConfig`]）への表。ファイルがなければ空（組み込みの
/// 表のまま）。
pub fn load_claude_prices(config_path: &Path) -> Result<Vec<(String, crate::ClaudePrice)>, String> {
    let path = config_path.with_file_name(CLAUDE_PRICES_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    parse_claude_prices(&text).map_err(|error| format!("{}: {error}", path.display()))
}

/// [`CLAUDE_PRICES_FILE`] の中身を読む。
pub fn parse_claude_prices(text: &str) -> Result<Vec<(String, crate::ClaudePrice)>, String> {
    let prices: BTreeMap<String, ClaudePriceConfig> =
        serde_json::from_str(text).map_err(|error| error.to_string())?;
    prices
        .into_iter()
        .map(|(model, price)| {
            price.check(&model)?;
            Ok((model, price.price()))
        })
        .collect()
}

/// モデル1つの単価（100万トークンあたりのドル）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudePriceConfig {
    pub input: UsdPerMtok,
    pub output: UsdPerMtok,
    /// キャッシュの書き込み（5分）。省くと入力の 1.25 倍。
    #[serde(default)]
    pub cache_write_5m: Option<UsdPerMtok>,
    /// キャッシュの書き込み（1時間）。省くと入力の 2 倍。
    #[serde(default)]
    pub cache_write_1h: Option<UsdPerMtok>,
    /// キャッシュの読み。省くと入力の 0.1 倍。
    #[serde(default)]
    pub cache_read: Option<UsdPerMtok>,
    /// 高速モードの入力。`fast_output` と一緒に書く。省くと高速モードでも通常の単価。
    #[serde(default)]
    pub fast_input: Option<UsdPerMtok>,
    #[serde(default)]
    pub fast_output: Option<UsdPerMtok>,
}

/// 100万トークンあたりのドル（0 以上 10000 以下）。中では1トークンあたりの 10億分の1ドルで持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "f64")]
pub struct UsdPerMtok(pub i64);

impl TryFrom<f64> for UsdPerMtok {
    type Error = String;

    fn try_from(usd: f64) -> Result<Self, String> {
        if !usd.is_finite() || !(0.0..=10_000.0).contains(&usd) {
            return Err(format!(
                "claude-prices.json の単価は 0 以上 10000 以下のドルで書く: {usd}"
            ));
        }
        Ok(Self(crate::per_mtok(usd)))
    }
}

impl ClaudePriceConfig {
    fn check(&self, model: &str) -> Result<(), String> {
        if model.trim().is_empty() || model.chars().any(char::is_whitespace) {
            return Err(format!(
                "claude-prices.json のモデルの名前「{model}」は空白を入れずに書く"
            ));
        }
        if self.fast_input.is_some() != self.fast_output.is_some() {
            return Err(format!(
                "claude-prices.json の {model} は fast_input と fast_output を両方書くか、両方省く"
            ));
        }
        Ok(())
    }

    fn price(&self) -> crate::ClaudePrice {
        crate::ClaudePrice {
            input: self.input.0,
            output: self.output.0,
            cache_write_5m: self.cache_write_5m.map(|price| price.0),
            cache_write_1h: self.cache_write_1h.map(|price| price.0),
            cache_read: self.cache_read.map(|price| price.0),
            fast: self
                .fast_input
                .zip(self.fast_output)
                .map(|(i, o)| (i.0, o.0)),
        }
    }
}

/// 別の目のレビュー（#685 の段取り A）の設定のファイル。設定のファイルと同じフォルダに置く。なければ使わない。
///
/// [`CLAUDE_PRICES_FILE`] と同じく設定の欄にしないのは、前の版が設定の知らない欄を受け付けないため。別の
/// ファイルなら、書いたままでも前の版に戻せる。同じ理由で、このファイルの知らない欄は断らずに知らせて読み
/// 飛ばす（後の版で欄を足しても、この版に戻せるように）。
pub const SECOND_REVIEW_FILE: &str = "second-review.json";

/// 別の目のレビューを使う区画の既定：マージキュー・秘密の伏字・保存するデータの形。
pub const DEFAULT_SECOND_REVIEW_LANES: [&str; 3] = ["merge", "redact", "store.schema"];
/// 別の目のレビューを使うファイルの既定：ハーネス（区画では core に入っているもの、#296）。
pub const DEFAULT_SECOND_REVIEW_PATHS: [&str; 4] = [
    "crates/deck-service/src/harness.rs",
    "crates/deck-service/src/service/harness.rs",
    "crates/deck-service/src/agent_config.rs",
    "schema/harness.json",
];
/// 1件を待つ時間の既定と範囲（秒）。
const DEFAULT_SECOND_REVIEW_SECS: u32 = 600;
const SECOND_REVIEW_SECS: std::ops::RangeInclusive<u32> = 60..=3600;

/// [`SECOND_REVIEW_FILE`] の中身。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct SecondReviewFile {
    /// Antigravity CLI（`agy`）を2人目のレビュー担当にする。書けば使う。
    #[serde(default)]
    pub antigravity: Option<AntigravityReviewConfig>,
    /// この版の知らない欄（読み飛ばす）。
    #[serde(flatten)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

/// `antigravity` の欄。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct AntigravityReviewConfig {
    /// `agy` の場所。省くと `PATH` の `agy`。
    #[serde(default)]
    pub program: Option<PathBuf>,
    /// `--model` に渡すモデル（`agy models` の名前）。省くと agy の既定。
    #[serde(default)]
    pub model: Option<String>,
    /// 使う区画（docs/lanes.md の名前）。差分がこの区画のファイルに触る PR だけを読む。省くと
    /// [`DEFAULT_SECOND_REVIEW_LANES`]。
    #[serde(default)]
    pub lanes: Option<Vec<String>>,
    /// 区画のほかに、触れば読むファイル（リポジトリの直下から。`/**` で終われば下のすべて）。省くと
    /// [`DEFAULT_SECOND_REVIEW_PATHS`]。
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    /// 1件を待つ秒数（60〜3600）。省くと600。
    #[serde(default)]
    pub timeout_secs: Option<u32>,
    /// この版の知らない欄（読み飛ばす）。
    #[serde(flatten)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

/// 読んで確かめた、別の目のレビュー（Antigravity）の設定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecondReviewSettings {
    pub program: PathBuf,
    pub model: Option<String>,
    pub lanes: Vec<String>,
    pub paths: Vec<String>,
    pub timeout: Duration,
    /// 読み飛ばした欄の名前（起動のときに知らせる）。
    pub ignored: Vec<String>,
}

impl SecondReviewSettings {
    /// `path`（リポジトリの直下からの道のり）が [`SecondReviewSettings::paths`] に当たるか。
    pub fn matches_path(&self, path: &str) -> bool {
        path_listed(&self.paths, path)
    }
}

/// `path` が `paths`（ファイルの道のりか、`/**` で終わるフォルダ）のどれかに当たるか。
pub(crate) fn path_listed(paths: &[String], path: &str) -> bool {
    paths.iter().any(|entry| match entry.strip_suffix("/**") {
        Some(dir) => path.starts_with(&format!("{dir}/")),
        None => path == entry,
    })
}

/// 設定のファイル（`config_path`）の隣の [`SECOND_REVIEW_FILE`] を読む。ファイルがないか `antigravity` が
/// なければ `None`（使わない）。
pub fn load_second_review(config_path: &Path) -> Result<Option<SecondReviewSettings>, String> {
    // 設定のファイルの隣（data_dir ではない）。
    let path = config_path
        .parent()
        .unwrap_or(Path::new(""))
        .join(SECOND_REVIEW_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    parse_second_review(&text).map_err(|error| format!("{}: {error}", path.display()))
}

/// [`SECOND_REVIEW_FILE`] の中身を読んで確かめる。
pub fn parse_second_review(text: &str) -> Result<Option<SecondReviewSettings>, String> {
    let file: SecondReviewFile = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let mut ignored: Vec<String> = file.unknown.into_keys().collect();
    let Some(agy) = file.antigravity else {
        return Ok(None);
    };
    ignored.extend(
        agy.unknown
            .into_keys()
            .map(|key| format!("antigravity.{key}")),
    );
    if let Some(model) = &agy.model {
        check_model(model)?;
    }
    let program = agy.program.unwrap_or_else(|| PathBuf::from("agy"));
    let program_text = program.to_string_lossy();
    // 相対の道（`bin/agy` など）は、空の作業フォルダから探すことになり見つからないので、絶対の道か名前だけにする。
    if program_text.is_empty()
        || program_text.starts_with('-')
        || (!program.is_absolute() && program_text.contains('/'))
    {
        return Err(format!("antigravity の program が不正: {program_text:?}"));
    }
    let list = |given: Option<Vec<String>>, default: &[&str], name: &str| {
        let list = given.unwrap_or_else(|| default.iter().map(|s| s.to_string()).collect());
        if list
            .iter()
            .any(|item| item.trim().is_empty() || item.trim() != item)
        {
            return Err(format!(
                "antigravity の {name} に空の名前か前後の空白がある"
            ));
        }
        Ok(list)
    };
    let lanes = list(agy.lanes, &DEFAULT_SECOND_REVIEW_LANES, "lanes")?;
    let paths = list(agy.paths, &DEFAULT_SECOND_REVIEW_PATHS, "paths")?;
    if lanes.is_empty() && paths.is_empty() {
        return Err("antigravity の lanes と paths が両方空で、読む PR がない".into());
    }
    let secs = agy.timeout_secs.unwrap_or(DEFAULT_SECOND_REVIEW_SECS);
    if !SECOND_REVIEW_SECS.contains(&secs) {
        return Err("antigravity の timeout_secs は60から3600にする".into());
    }
    Ok(Some(SecondReviewSettings {
        program,
        model: agy.model,
        lanes,
        paths,
        timeout: Duration::from_secs(u64::from(secs)),
        ignored,
    }))
}

/// サービスが、設定のファイルの隣から読むファイルの全部。`deploy/deckctl` は、版を切り替えるときにこれだけを版の
/// 設定の隣へ写す（`SIDE_FILES`、#866）。足すときは両方に足す（ずれると `tests/deploy.rs` が落ちる）。
pub const CONFIG_SIDE_FILES: [&str; 7] = [
    CLAUDE_ACCOUNTS_FILE,
    CLAUDE_PRICES_FILE,
    SECOND_REVIEW_FILE,
    crate::GH_IDENTITIES_FILE,
    crate::WORK_AUTONOMY_FILE,
    crate::AGENT_TRACES_OFF_FILE,
    crate::CODEX_FILE,
];

/// 企画ごとの Claude のアカウント（#646）を書くファイル。設定のファイルと同じフォルダに置く。
///
/// [`CLAUDE_PRICES_FILE`] と同じく設定の欄にしないのは、前の版が設定の知らない欄を受け付けないため。
/// 中身は `{"accounts": {"lab": {"config_dir": "~/.claude-lab", "devices": {"gpu": "/home/u/.claude-lab"}}},
/// "projects": {"basketstar": "lab"}}`。書いていない企画は今までどおり、サービスの環境の Claude で動く。
/// `"order": ["team", "default"]` を書くと、書いていない企画の作業を、その順で使えるアカウントから始める
/// （#683）。
pub const CLAUDE_ACCOUNTS_FILE: &str = "claude-accounts.json";

/// `order` の中で、その端末の既定のログイン（サービスの環境の Claude）を指す決まった語（#683）。
pub(crate) const DEFAULT_LOGIN: &str = "default";

/// [`CLAUDE_ACCOUNTS_FILE`] の中身。
#[derive(Debug, Default, Deserialize)]
struct ClaudeAccountsFile {
    #[serde(default)]
    accounts: BTreeMap<String, ClaudeAccountEntry>,
    /// 企画の ID → アカウントの名前。
    #[serde(default)]
    projects: BTreeMap<String, String>,
    /// 企画にアカウントを決めていない作業で使う順番（#683）。アカウントの名前か [`DEFAULT_LOGIN`]。
    #[serde(default)]
    order: Vec<String>,
    /// この版の知らない欄（読み飛ばす）。
    #[serde(flatten)]
    unknown: BTreeMap<String, serde_json::Value>,
}

/// `accounts` の1つ。
#[derive(Debug, Default, Deserialize)]
struct ClaudeAccountEntry {
    /// サービスの PC と、`devices` に書いていない端末で使う `CLAUDE_CONFIG_DIR`。絶対パスか `~/…`。
    #[serde(default)]
    config_dir: Option<String>,
    /// 端末の ID（設定の `host_id` か `devices` の `id`）→ その端末で使う `CLAUDE_CONFIG_DIR`。
    #[serde(default)]
    devices: BTreeMap<String, String>,
    /// この版の知らない欄（読み飛ばす）。
    #[serde(flatten)]
    unknown: BTreeMap<String, serde_json::Value>,
}

/// アカウントの名前に使える文字（英数字と `-` `_`、32文字まで）。判断待ちの ID に `:` で区切って入れる。
pub(crate) fn check_account_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 32
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "アカウントの名前は英数字と - _ だけで、32文字までにする: {name:?}"
        ));
    }
    Ok(())
}

/// 1つのアカウントのフォルダ。
#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountDirs {
    default: Option<String>,
    devices: BTreeMap<HostId, String>,
}

/// 順番（`order`）の1つ（#683）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AccountSlot {
    /// その端末の既定のログイン（[`DEFAULT_LOGIN`]）。
    DefaultLogin,
    /// `accounts` に書いたアカウント。
    Named(String),
}

impl AccountSlot {
    /// 設定に書く名前。
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::DefaultLogin => DEFAULT_LOGIN,
            Self::Named(name) => name,
        }
    }
}

/// 読んで確かめた、企画ごとの Claude のアカウント。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeAccounts {
    accounts: BTreeMap<String, AccountDirs>,
    projects: BTreeMap<ProjectId, String>,
    order: Vec<AccountSlot>,
    /// 読み飛ばした欄の名前（起動のときに知らせる）。
    pub ignored: Vec<String>,
}

impl ClaudeAccounts {
    /// どの企画にもアカウントを書いておらず、順番もない（今までどおり）。
    pub fn is_empty(&self) -> bool {
        self.projects.is_empty() && self.order.is_empty()
    }

    /// 企画にアカウントを決めていない作業で、先頭から使う順番（#683）。書いていなければ空。
    pub(crate) fn order(&self) -> &[AccountSlot] {
        &self.order
    }

    /// 企画に書いたアカウントの名前。書いていなければ `None`（サービスの環境の Claude で動く）。
    pub fn account_of(&self, project: &ProjectId) -> Option<&str> {
        self.projects.get(project).map(String::as_str)
    }

    /// 書いたすべてのアカウント（使う企画がなくても）の、`host` で使うフォルダ。その端末のフォルダを
    /// 書いていないアカウントは入れない。Deck が会話の記録と起動中の一覧を読む場所に使う。
    pub fn on_host(&self, host: &HostId) -> Vec<deck_agent::ClaudeAccount> {
        self.accounts
            .iter()
            .filter_map(|(name, dirs)| {
                let dir = dirs.devices.get(host).or(dirs.default.as_ref())?;
                Some(deck_agent::ClaudeAccount {
                    name: name.clone(),
                    config_dir: dir.clone(),
                })
            })
            .collect()
    }

    /// 企画のアカウントを、`host` で使うフォルダで解く。企画に書いていなければ `None`。書いてあるのに
    /// その端末のフォルダがなければ `Some(Err(理由))`（既定のアカウントには回さない）。
    pub fn for_project(
        &self,
        project: &ProjectId,
        host: &HostId,
    ) -> Option<Result<deck_agent::ClaudeAccount, String>> {
        self.for_account(self.projects.get(project)?, host)
    }

    /// アカウントの名前を、`host` で使うフォルダで解く（#646。画面で選んだものと、セッションに残った
    /// 名前で使う）。書いていない名前なら `None`。その端末のフォルダがなければ `Some(Err(理由))`。
    pub fn for_account(
        &self,
        name: &str,
        host: &HostId,
    ) -> Option<Result<deck_agent::ClaudeAccount, String>> {
        let dirs = self.accounts.get(name)?;
        let dir = dirs.devices.get(host).or(dirs.default.as_ref());
        Some(match dir {
            Some(dir) => Ok(deck_agent::ClaudeAccount {
                name: name.to_string(),
                config_dir: dir.clone(),
            }),
            None => Err(format!(
                "アカウント {name} に端末 {} で使うフォルダを書いていない（config_dir か devices.{}）",
                host.0, host.0
            )),
        })
    }

    /// 書いたアカウントの名前（名前の順）。フォルダの道のりは返さない（#646）。
    pub fn account_names(&self) -> impl Iterator<Item = &str> {
        self.accounts.keys().map(String::as_str)
    }

    /// ファイルの `projects` に書いた、企画とアカウントの対応（企画の ID の順）。
    pub fn file_projects(&self) -> impl Iterator<Item = (&ProjectId, &str)> {
        self.projects.iter().map(|(p, a)| (p, a.as_str()))
    }
}

/// 設定のファイル（`config_path`）の隣の [`CLAUDE_ACCOUNTS_FILE`] を読み、`config` の企画と端末と
/// 突き合わせる。ファイルがなければ空（今までどおり）。
pub fn load_claude_accounts(
    config_path: &Path,
    config: &FileConfig,
) -> Result<ClaudeAccounts, String> {
    // 設定のファイルの隣（data_dir ではない）。
    let path = config_path
        .parent()
        .unwrap_or(Path::new(""))
        .join(CLAUDE_ACCOUNTS_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ClaudeAccounts::default());
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    parse_claude_accounts(&text, config).map_err(|error| format!("{}: {error}", path.display()))
}

/// [`CLAUDE_ACCOUNTS_FILE`] の中身を読んで確かめる。知らないアカウントを指す企画、設定にない企画・
/// 端末、使えないフォルダ、読み違えうる順番は誤りにする（黙って既定のアカウントで動かさない）。
pub fn parse_claude_accounts(text: &str, config: &FileConfig) -> Result<ClaudeAccounts, String> {
    let hosts: Vec<&str> = std::iter::once(config.host_id.as_str())
        .chain(config.devices.iter().map(|d| d.id.as_str()))
        .collect();
    let projects: Vec<&str> = config.projects.iter().map(|p| p.id.0.as_str()).collect();
    ClaudeAccounts::read(text, &hosts, &projects)
}

impl ClaudeAccounts {
    /// [`CLAUDE_ACCOUNTS_FILE`] の中身を、知っている端末（`hosts`）と企画（`projects`）と突き合わせて読む。
    pub fn read(text: &str, hosts: &[&str], projects: &[&str]) -> Result<Self, String> {
        read_claude_accounts(text, hosts, projects)
    }
}

fn read_claude_accounts(
    text: &str,
    hosts: &[&str],
    known_projects: &[&str],
) -> Result<ClaudeAccounts, String> {
    let file: ClaudeAccountsFile = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let mut ignored: Vec<String> = file.unknown.into_keys().collect();
    let mut accounts = BTreeMap::new();
    for (name, entry) in file.accounts {
        check_account_name(&name)?;
        ignored.extend(
            entry
                .unknown
                .into_keys()
                .map(|key| format!("accounts.{name}.{key}")),
        );
        let check = |dir: &str, place: &str| {
            deck_agent::ClaudeAccount::check_dir(dir)
                .map_err(|reason| format!("アカウント {name} の {place}: {reason}"))
        };
        if let Some(dir) = &entry.config_dir {
            check(dir, "config_dir")?;
        }
        let mut devices = BTreeMap::new();
        for (host, dir) in entry.devices {
            if !hosts.contains(&host.as_str()) {
                return Err(format!(
                    "アカウント {name} の devices の {host} は host_id にも devices にもない"
                ));
            }
            check(&dir, &format!("devices.{host}"))?;
            devices.insert(HostId(host), dir);
        }
        if entry.config_dir.is_none() && devices.is_empty() {
            return Err(format!("アカウント {name} に config_dir も devices もない"));
        }
        accounts.insert(
            name,
            AccountDirs {
                default: entry.config_dir,
                devices,
            },
        );
    }
    let mut projects = BTreeMap::new();
    for (project, name) in file.projects {
        if !known_projects.contains(&project.as_str()) {
            return Err(format!(
                "projects の企画 {project} は設定の projects にない（画面から足した企画のアカウントは、企画の設定で選ぶ）"
            ));
        }
        if !accounts.contains_key(&name) {
            return Err(format!(
                "企画 {project} のアカウント {name} は accounts にない"
            ));
        }
        projects.insert(ProjectId(project), name);
    }
    let order = read_account_order(file.order, &accounts)?;
    Ok(ClaudeAccounts {
        accounts,
        projects,
        order,
        ignored,
    })
}

/// `order` を確かめる（#683）。書いていない（空の）ときは何も断らない：`default` という名前のアカウントも、
/// 順番を使わなければ今までどおり使える。
fn read_account_order(
    names: Vec<String>,
    accounts: &BTreeMap<String, AccountDirs>,
) -> Result<Vec<AccountSlot>, String> {
    if !names.is_empty() && accounts.contains_key(DEFAULT_LOGIN) {
        return Err(format!(
            "order を書くときは、accounts に {DEFAULT_LOGIN} という名前を使えない\
             （order の {DEFAULT_LOGIN} は端末の既定のログインを指す）"
        ));
    }
    let mut order: Vec<AccountSlot> = Vec::new();
    for name in names {
        let slot = if name == DEFAULT_LOGIN {
            AccountSlot::DefaultLogin
        } else if accounts.contains_key(&name) {
            AccountSlot::Named(name)
        } else {
            return Err(format!("order のアカウント {name} は accounts にない"));
        };
        if order.contains(&slot) {
            return Err(format!("order に {} を2回書いている", slot.name()));
        }
        order.push(slot);
    }
    Ok(order)
}

impl MergeQueueSettings {
    pub fn base(&self) -> &str {
        self.base.as_deref().unwrap_or("develop")
    }
}

/// 判断待ちを ntfy で知らせる。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NtfyConfig {
    /// ntfy のサーバー。省くと `https://ntfy.sh`。
    #[serde(default)]
    pub server: Option<String>,
    /// 送る topic。英数字と `-`・`_` の1〜64文字。ntfy.sh では誰でも読めるので、推測されない名前にする。
    pub topic: String,
    /// `Authorization: Bearer <token>` の1行を書いたファイル（絶対パス）。鍵をかけた topic に使う。
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    /// 判断待ちの中身（問いと作業）も送る。省くと種類だけを送る。
    #[serde(default)]
    pub detail: bool,
    /// Deck の Web 版の URL（`http://…/web/`）。通知を押すと、その判断待ち1件が開く。
    #[serde(default)]
    pub click: Option<String>,
    /// 開いてから送るまで待つ秒数。その間に答えられたものは送らない。省くと10。
    #[serde(default)]
    pub delay_secs: Option<u32>,
}

impl NtfyConfig {
    fn check(&self) -> Result<(), String> {
        let topic_ok = (1..=64).contains(&self.topic.len())
            && self
                .topic
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !topic_ok {
            return Err("ntfy の topic は英数字と -・_ の1〜64文字にする".into());
        }
        for (name, url) in [("server", &self.server), ("click", &self.click)] {
            if let Some(url) = url
                && !(url.starts_with("https://") || url.starts_with("http://"))
            {
                return Err(format!("ntfy の {name} は http:// か https:// で始める"));
            }
        }
        if let Some(file) = &self.token_file
            && !file.is_absolute()
        {
            return Err("ntfy の token_file は絶対パスで書く".into());
        }
        Ok(())
    }

    fn settings(&self) -> NtfySettings {
        NtfySettings {
            server: self
                .server
                .as_deref()
                .unwrap_or("https://ntfy.sh")
                .trim_end_matches('/')
                .to_owned(),
            topic: self.topic.clone(),
            token_file: self.token_file.clone(),
            detail: self.detail,
            click: self.click.clone(),
            delay: Duration::from_secs(self.delay_secs.unwrap_or(10).into()),
        }
    }
}

/// Slack の読み取り。読み取りだけのユーザートークンで、決めたチャンネルだけを読む。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlackConfig {
    /// `Authorization: Bearer xoxp-…` の1行を書いたファイル（絶対パス）。サービスは中身を読まず、
    /// `curl -H @<ファイル>` に渡す。Git の外に置き、持ち主だけが読めるようにする。
    pub token_file: PathBuf,
    /// 読んでよいチャンネル。ここにないチャンネルと DM は読まない。
    pub channels: Vec<SlackChannelConfig>,
    /// 決めたチャンネルの新しい発言を見て、あれば統括 bot に知らせる間隔（分）。省くと60。0 で見ない。
    #[serde(default)]
    pub check_minutes: Option<u32>,
}

/// 読んでよいチャンネル1つ。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlackChannelConfig {
    /// チャンネルの ID（`C…`）。Slack のチャンネルの詳細の一番下に出る。
    pub id: String,
    /// 会話で呼ぶ名前（`#` なし）。省くと ID で呼ぶ。
    #[serde(default)]
    pub name: Option<String>,
}

impl SlackConfig {
    fn check(&self) -> Result<(), String> {
        if !self.token_file.is_absolute() {
            return Err("slack の token_file は絶対パスで書く".into());
        }
        if self.channels.is_empty() {
            return Err("slack の channels に、読んでよいチャンネルを1つ以上書く".into());
        }
        let mut seen = std::collections::HashSet::new();
        for channel in &self.channels {
            deck_sources::SlackChannel::check_id(&channel.id)?;
            if !seen.insert(channel.id.as_str()) {
                return Err(format!("slack のチャンネル {} が2回ある", channel.id));
            }
            if let Some(name) = &channel.name {
                let ok = !name.is_empty()
                    && !name.starts_with('#')
                    && !name.chars().any(char::is_whitespace);
                if !ok {
                    return Err(format!(
                        "slack のチャンネルの name は # と空白なしで書く: {name:?}"
                    ));
                }
                if !seen.insert(name.as_str()) {
                    return Err(format!("slack のチャンネルの name {name} が2回ある"));
                }
            }
        }
        Ok(())
    }

    /// 読んでよいチャンネル。
    pub fn channels(&self) -> Vec<deck_sources::SlackChannel> {
        self.channels
            .iter()
            .map(|channel| deck_sources::SlackChannel {
                id: channel.id.clone(),
                name: channel.name.clone(),
            })
            .collect()
    }

    /// 統括 bot に知らせるために見る間隔。`None` は見ない。
    pub fn check_every(&self) -> Option<Duration> {
        match self.check_minutes.unwrap_or(60) {
            0 => None,
            minutes => Some(Duration::from_secs(u64::from(minutes) * 60)),
        }
    }
}

impl FileConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let config: Self = serde_json::from_str(text).map_err(|error| error.to_string())?;
        if config.bind.is_empty() {
            return Err("bind に待ち受ける場所を1つ以上書く".into());
        }
        for bind in &config.bind {
            check_bind(*bind)?;
        }
        let paths = [&config.data_dir, &config.worktree_root]
            .into_iter()
            .chain(config.web_dir.as_ref())
            .chain(config.repos.values())
            .chain(&config.exclude_dirs)
            .chain(config.orca.iter().flat_map(|orca| &orca.exclude))
            .chain(config.duet_gateway.iter().flat_map(|duet| &duet.program));
        for path in paths {
            if !path.is_absolute() {
                return Err(format!("{} は絶対パスで書く", path.display()));
            }
        }
        let models = [
            &config.chat_model,
            &config.work_model,
            &config.coordinator_model,
        ];
        let duet_model = config
            .duet_gateway
            .as_ref()
            .and_then(|duet| duet.model.as_ref());
        for model in models.into_iter().flatten().chain(duet_model) {
            check_model(model)?;
        }
        if let Some(mode) = &config.work_permission_mode
            && !WORK_PERMISSION_MODES.contains(&mode.as_str())
        {
            return Err(format!(
                "work_permission_mode は {} のどれかにする: {mode:?}",
                WORK_PERMISSION_MODES.join("・")
            ));
        }
        if let Some(policy) = &config.risk_policy {
            policy.check()?;
        }
        // 企画の ID は書類のフォルダの名前と会話の作業フォルダに使うので、そのまま名前にできる形に限る。
        for project in &config.projects {
            if !deck_api::is_plain_id(&project.id.0) {
                return Err(format!(
                    "projects の id「{}」は英数字と - _ . だけで、先頭を . と - 以外にして書く（128文字まで）",
                    project.id
                ));
            }
        }
        // 空の名前は、どのフォルダにも当たるので断る。
        if config.exclude_names.iter().any(String::is_empty) {
            return Err("exclude_names に空の名前は書けない".into());
        }
        if config.works_interval_secs.is_some_and(|secs| secs < 60) {
            return Err("works_interval_secs は60以上にする".into());
        }
        if config
            .work_pr_interval_secs
            .is_some_and(|secs| secs != 0 && secs < MIN_WORK_PR_INTERVAL_SECS)
        {
            return Err(format!(
                "work_pr_interval_secs は0（読み直さない）か{MIN_WORK_PR_INTERVAL_SECS}以上にする"
            ));
        }
        if config.reports_limit_gib == Some(0) {
            return Err("reports_limit_gib は1以上にする".into());
        }
        if config.max_work_sessions == Some(0) {
            return Err("max_work_sessions は1以上にする".into());
        }
        if let Some(ntfy) = &config.ntfy {
            ntfy.check()?;
        }
        if let Some(slack) = &config.slack {
            slack.check()?;
        }
        crate::agent_config::check_agent_repos(&config.agent_repos)?;
        crate::agent_config::check_agent_config_dir(
            config.agent_config_dir.as_deref(),
            &config.agent_repos,
        )?;
        if let Some(identity) = &config.tailscale_identity {
            identity.check()?;
        }
        let dot = config.coordinator.clone().unwrap_or_default();
        if [dot.handoff_tokens, dot.handoff_every_secs].contains(&Some(0)) {
            return Err("coordinator の値は1以上にする".into());
        }
        if [config.max_live_processes, config.idle_stop_secs].contains(&Some(0)) {
            return Err("max_live_processes と idle_stop_secs は1以上にする".into());
        }
        if let Some(name) = config
            .duet_gateway
            .as_ref()
            .and_then(|duet| duet.name.as_ref())
            && (name.trim().is_empty() || name.starts_with('-'))
        {
            return Err("duet_gateway の name は空にせず、- で始めない".into());
        }
        if let Some(mode) = config
            .duet_gateway
            .as_ref()
            .and_then(|duet| duet.permission_mode.as_ref())
            && !crate::DUET_PERMISSION_MODES.contains(&mode.as_str())
        {
            return Err(format!(
                "duet_gateway の permission_mode は {} のどれかにする: {mode:?}",
                crate::DUET_PERMISSION_MODES.join("・")
            ));
        }
        if let Some(cloud) = &config.cloud_mcp {
            if !cloud.bind.ip().is_loopback() {
                return Err(format!(
                    "cloud_mcp の bind は 127.0.0.1 か ::1 にする（外へはトンネルで出す）: {}",
                    cloud.bind
                ));
            }
            if cloud.bind.port() == 0 || config.bind.iter().any(|b| b.port() == cloud.bind.port()) {
                return Err("cloud_mcp の bind は、画面の API と別の固定のポートにする".into());
            }
            if let Some(board) = &cloud.board {
                board.check()?;
            }
        }
        if let Some(preview) = &config.preview {
            let cloud = config.cloud_mcp.as_ref().map(|cloud| cloud.bind);
            preview.check(config.bind.iter().chain(&cloud).map(SocketAddr::port))?;
        }
        for name in config.repos.keys() {
            if name.split('/').count() != 2 {
                return Err(format!("repos の {name} は owner/name の形にする"));
            }
        }
        config.check_merge_queue()?;
        config.check_fix_loop()?;
        check_github_accounts(&config.github_accounts)?;
        let mut ids = std::collections::BTreeSet::new();
        for device in &config.devices {
            device.check(&config.host_id)?;
            if !ids.insert(device.id.as_str()) {
                return Err(format!("devices の id「{}」が重なっている", device.id));
            }
        }
        let known = |id: &str| id == config.host_id || ids.contains(id);
        let mounts = config
            .devices
            .iter()
            .map(|device| (device.id.as_str(), &device.mounts))
            .chain([(config.host_id.as_str(), &config.mounts)]);
        for (owner, list) in mounts {
            for id in list {
                if !known(id) || id == owner {
                    return Err(format!(
                        "{owner} の mounts の「{id}」は、ほかの PC の id（host_id か devices の id）にする"
                    ));
                }
            }
        }
        Ok(config)
    }

    fn check_fix_loop(&self) -> Result<(), String> {
        use crate::service::{MAX_MINUTES_RANGE, MAX_ROUNDS_RANGE};
        if let Some(rounds) = self.fix_loop_max_rounds
            && !MAX_ROUNDS_RANGE.contains(&rounds)
        {
            return Err(format!(
                "fix_loop_max_rounds は {}〜{} にする",
                MAX_ROUNDS_RANGE.start(),
                MAX_ROUNDS_RANGE.end()
            ));
        }
        if let Some(minutes) = self.fix_loop_max_minutes
            && !MAX_MINUTES_RANGE.contains(&minutes)
        {
            return Err(format!(
                "fix_loop_max_minutes は {}〜{} にする",
                MAX_MINUTES_RANGE.start(),
                MAX_MINUTES_RANGE.end()
            ));
        }
        Ok(())
    }

    /// CI の直しの止めどころ。省いた値は既定。
    pub fn fix_loop_settings(&self) -> crate::FixLoopSettings {
        let fallback = crate::FixLoopSettings::default();
        crate::FixLoopSettings {
            max_rounds: self.fix_loop_max_rounds.unwrap_or(fallback.max_rounds),
            max_minutes: self.fix_loop_max_minutes.unwrap_or(fallback.max_minutes),
        }
    }

    fn check_merge_queue(&self) -> Result<(), String> {
        let mut seen = Vec::new();
        for queue in &self.merge_queue {
            let name = format!("{}/{}", queue.repo.owner, queue.repo.name);
            let project = self
                .projects
                .iter()
                .find(|p| p.id == queue.project)
                .ok_or_else(|| {
                    format!("merge_queue の企画 {} は projects にない", queue.project)
                })?;
            if !project.repos.iter().any(|r| {
                r.owner.eq_ignore_ascii_case(&queue.repo.owner)
                    && r.name.eq_ignore_ascii_case(&queue.repo.name)
            }) {
                return Err(format!(
                    "merge_queue の {name} は企画 {} の repos にない",
                    queue.project
                ));
            }
            if seen.contains(&name.to_lowercase()) {
                return Err(format!("merge_queue に {name} が2つある"));
            }
            seen.push(name.to_lowercase());
            if queue.base.as_deref().is_some_and(|b| !valid_branch(b)) {
                return Err(format!(
                    "merge_queue の {name} のブランチの名前が正しくない"
                ));
            }
            if queue.review_parallel.is_some_and(|n| !(1..=8).contains(&n)) {
                return Err(format!(
                    "merge_queue の {name} の review_parallel は1から8にする"
                ));
            }
            if (queue.review.is_some()
                || queue.review_drafts.is_some()
                || queue.review_parallel.is_some())
                && !queue.auto_enqueue
            {
                return Err(format!(
                    "merge_queue の {name} の review と review_drafts と review_parallel は auto_enqueue が true のときだけ書ける"
                ));
            }
            if queue.queue_label.as_deref().is_some_and(|l| {
                l.is_empty()
                    || l.len() > 50
                    || !l
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            }) {
                return Err(format!(
                    "merge_queue の {name} の queue_label は英数字と - _ . の50文字までにする"
                ));
            }
        }
        Ok(())
    }

    /// owner ごとの `gh` のアカウント（`github_accounts`）。
    /// 作業セッションに渡す AI の構成（`agent_repos` と `agent_config_dir`）。
    pub fn agent_plugins(&self) -> crate::agent_config::AgentPlugins {
        crate::agent_config::AgentPlugins::new(self.agent_config_dir.clone(), &self.agent_repos)
    }

    pub fn gh_accounts(&self) -> GhAccounts {
        GhAccounts::new(
            self.github_accounts
                .iter()
                .map(|(owner, dir)| (owner.clone(), dir.clone())),
        )
    }

    /// `github_accounts` のフォルダがないときの注意（起動のときにログに出す）。後から
    /// `gh auth login` で作ることもあるので、断らずに起動する。そのあいだ、その owner の `gh` は
    /// ログインのないフォルダで動いて失敗する。作業の取得（`fetch_works`）と GitHub Projects の
    /// 取得は、初めに企画が使うアカウントごとに利用枠を調べ（`check_rate_limits`）、1つでも失敗すると
    /// 全体を失敗にするので、その owner だけでなく、ほかの owner の作業も取れなくなる。
    pub fn account_notes(&self) -> Vec<String> {
        self.github_accounts
            .iter()
            .filter(|(_, dir)| !dir.is_dir())
            .map(|(owner, dir)| {
                format!(
                    "github_accounts の {owner} のフォルダ {} がない。GH_CONFIG_DIR={} gh auth login \
                     でログインするまで、その owner の gh は失敗し、作業と GitHub Projects の取得も\
                     （ほかの owner の分を含めて）丸ごと失敗する",
                    dir.display(),
                    dir.display()
                )
            })
            .collect()
    }

    /// マージキューの設定にある、前の版の項目への注意（起動のときにログに出す）。前の版の
    /// config.json のままでも起動できるように、断らずに読み飛ばす。
    pub fn queue_notes(&self) -> Vec<String> {
        self.merge_queue
            .iter()
            .filter_map(|queue| {
                let old: Vec<&str> = [
                    ("deploy", queue.deploy.is_some()),
                    ("promote_branch", queue.promote_branch.is_some()),
                    ("promote", queue.promote.is_some()),
                    ("allow_no_checks", queue.allow_no_checks.is_some()),
                    ("merged_by", queue.merged_by == Some(QueueMerger::Deck)),
                ]
                .into_iter()
                .filter_map(|(name, set)| set.then_some(name))
                .collect();
                (!old.is_empty()).then(|| {
                    format!(
                        "merge_queue の {}/{} の {} は使わない（merge は Actions のキューが行い、本番投入はキューの外で行う）。消してよい",
                        queue.repo.owner,
                        queue.repo.name,
                        old.join("、")
                    )
                })
            })
            .collect()
    }

    /// 作業用の worktree で新しいブランチの起点にするブランチ（`owner/name` ごと）。マージキューを
    /// 設定したリポジトリは、その merge 先（`base`）。
    pub fn worktree_bases(&self) -> BTreeMap<String, String> {
        self.merge_queue
            .iter()
            .map(|queue| {
                (
                    format!("{}/{}", queue.repo.owner, queue.repo.name),
                    queue.base().to_owned(),
                )
            })
            .collect()
    }

    /// マージキューの設定。
    pub fn queue_repos(&self) -> Vec<QueueRepo> {
        self.merge_queue
            .iter()
            .map(|queue| QueueRepo {
                project: queue.project.clone(),
                repo: queue.repo.clone(),
                base: queue.base().to_owned(),
                label: queue
                    .queue_label
                    .clone()
                    .unwrap_or_else(|| DEFAULT_QUEUE_LABEL.to_owned()),
                dot_enqueue_auto: queue.dot_enqueue == Some(ApprovalMode::Auto),
                auto_enqueue: queue.auto_enqueue,
                agent_review: queue.review != Some(QueueReview::Off),
                review_drafts: queue.review_drafts.unwrap_or(true),
                review_parallel: queue
                    .review_parallel
                    .map_or(DEFAULT_REVIEW_PARALLEL, |n| n as usize),
                catch_up: queue.catch_up.unwrap_or(true),
                dependency_labels: queue.dependency_labels.unwrap_or(true),
            })
            .collect()
    }

    pub fn dot_policy(&self) -> DotPolicy {
        let settings = self.coordinator.clone().unwrap_or_default();
        let fallback = DotPolicy::default();
        DotPolicy {
            on_tokens: settings.handoff_tokens.unwrap_or(fallback.on_tokens),
            every_secs: settings.handoff_every_secs.unwrap_or(fallback.every_secs),
            ..fallback
        }
    }

    fn idle_stop(&self) -> u32 {
        self.idle_stop_secs.unwrap_or(DEFAULT_IDLE_STOP_SECS)
    }

    /// Claude Code のプロセスの制限。
    pub fn pool_limits(&self) -> PoolLimits {
        PoolLimits {
            max_live_processes: self.max_live_processes,
            idle_stop_secs: Some(self.idle_stop()),
        }
    }

    /// 統括 dot の設定。`repos` のうち、外のセッションを出さない範囲の clone は読ませない。
    /// 記憶は `<data_dir>/coordinators` に置く。
    pub fn dot_settings(&self, home: &Path, mcp_url: Option<String>) -> DotSettings {
        let exclusions = self.exclusions(home);
        DotSettings {
            dir: self.data_dir.join("coordinators"),
            repos: self
                .repos
                .iter()
                .filter(|(_, path)| !exclusions.excludes(path))
                .map(|(repo, path)| (repo.clone(), path.clone()))
                .collect(),
            mcp_url,
            policy: self.dot_policy(),
            idle_stop_secs: Some(self.idle_stop()),
        }
    }

    /// 報告のファイルの合計の上限（バイト）。
    pub fn reports_limit_bytes(&self) -> u64 {
        u64::from(self.reports_limit_gib.unwrap_or(DEFAULT_REPORTS_LIMIT_GIB)) << 30
    }

    pub fn intervals(&self) -> Intervals {
        let mut intervals = Intervals::default();
        if let Some(secs) = self.works_interval_secs {
            intervals.works = Duration::from_secs(secs.into());
        }
        if let Some(secs) = self.work_pr_interval_secs {
            intervals.work_prs = (secs > 0).then(|| Duration::from_secs(secs.into()));
        }
        intervals
    }

    pub fn default_models(&self) -> DefaultModels {
        let fallback = DefaultModels::default();
        DefaultModels {
            chat: self.chat_model.clone().unwrap_or(fallback.chat),
            work: self.work_model.clone().unwrap_or(fallback.work),
            coordinator: self
                .coordinator_model
                .clone()
                .unwrap_or(fallback.coordinator),
            in_config: [
                (&self.chat_model, SessionRole::Chat),
                (&self.work_model, SessionRole::Work),
                (&self.coordinator_model, SessionRole::Coordinator),
            ]
            .into_iter()
            .filter_map(|(model, role)| model.is_some().then_some(role))
            .collect(),
            work_permission_mode: Some(
                self.work_permission_mode
                    .clone()
                    .unwrap_or_else(|| crate::DEFAULT_WORK_PERMISSION_MODE.to_string()),
            ),
            risk_policy: self
                .risk_policy
                .as_ref()
                .map(RiskPolicyConfig::policy)
                .unwrap_or_default(),
        }
    }

    /// 外のセッションのうち、出さない範囲。決まった範囲に、設定の分を足す
    /// （古い `orca` の `exclude` と `exclude_bots` もここに効く）。
    pub fn exclusions(&self, home: &Path) -> Exclusions {
        let orca = self.orca.clone().unwrap_or_default();
        Exclusions::for_home(home)
            .with_dirs(self.exclude_dirs.iter().chain(&orca.exclude).cloned())
            .with_names(self.exclude_names.clone())
            .with_bots(self.exclude_bots.iter().chain(&orca.exclude_bots).cloned())
    }

    /// 端末の設定。SSH の接続先がある端末は、`ssh_program` で入って作業フォルダを用意する。
    pub fn device_settings(&self, ssh_program: &Path) -> Vec<DeviceSettings> {
        self.devices
            .iter()
            .map(|device| DeviceSettings {
                id: HostId(device.id.clone()),
                name: device.name.clone(),
                kind: device.kind,
                mounts: device.mounts.iter().cloned().map(HostId).collect(),
                remote: device.ssh.as_ref().map(|ssh| {
                    let keys = SshKeys {
                        identity_file: device.identity_file.clone(),
                        known_hosts: device.known_hosts.clone(),
                    };
                    let workspaces = Workspaces {
                        worktree_root: device.worktree_root.clone().unwrap_or_default(),
                        repos: device.repos.clone(),
                        // 会話用のセッションは別の端末で動かさないので使わない。
                        chat_root: PathBuf::new(),
                        shell: Shell::Ssh {
                            program: ssh_program.to_path_buf(),
                            destination: ssh.clone(),
                            keys: keys.clone(),
                        },
                        // 別の端末の git は、その端末のログインのまま使う。
                        gh_accounts: GhAccounts::default(),
                        bases: self.worktree_bases(),
                    };
                    RemoteDevice {
                        ssh: ssh.clone(),
                        keys,
                        program: device
                            .claude
                            .as_ref()
                            .map(|path| path.display().to_string())
                            .unwrap_or_default(),
                        workspaces: Arc::new(move |role, target, hint| {
                            workspaces.resolve(role, target, hint)
                        }),
                    }
                }),
            })
            .collect()
    }

    /// 判断待ちを ntfy で知らせる設定。書いていなければ `None`。
    pub fn ntfy(&self) -> Option<NtfySettings> {
        self.ntfy.as_ref().map(NtfyConfig::settings)
    }

    /// ホストごとの、同時に動かす作業用のセッションの上限（書いたホストだけ）。
    pub fn work_limits(&self) -> BTreeMap<HostId, u32> {
        let service = self
            .max_work_sessions
            .map(|limit| (HostId(self.host_id.clone()), limit));
        let devices = self
            .devices
            .iter()
            .filter_map(|device| Some((HostId(device.id.clone()), device.max_work_sessions?)));
        service.into_iter().chain(devices).collect()
    }

    /// `host` を省いた作業を置かない端末（`placement` が `explicit`）。
    pub fn explicit_devices(&self) -> BTreeSet<HostId> {
        self.devices
            .iter()
            .filter(|device| device.placement == DevicePlacement::Explicit)
            .map(|device| HostId(device.id.clone()))
            .collect()
    }

    /// サービスの PC の ID と、そこから同じパスで見える端末のデータ。
    pub fn service_mounts(&self) -> (HostId, Vec<HostId>) {
        (
            HostId(self.host_id.clone()),
            self.mounts.iter().cloned().map(HostId).collect(),
        )
    }

    /// Claude Duet の窓口の設定。書いていなければ `None`。作業フォルダは `<data_dir>/duet-gateway`、
    /// `--settings` のファイルはその外の `<data_dir>/duet-gateway-settings.json`。
    pub fn duet_gateway(&self) -> Option<DuetGatewaySettings> {
        let duet = self.duet_gateway.as_ref()?;
        Some(DuetGatewaySettings {
            name: duet
                .name
                .clone()
                .unwrap_or_else(|| crate::DEFAULT_DUET_NAME.to_string()),
            program: duet
                .program
                .clone()
                .unwrap_or_else(|| PathBuf::from("claude")),
            dir: self.data_dir.join("duet-gateway"),
            settings_file: self.data_dir.join("duet-gateway-settings.json"),
            model: duet.model.clone(),
            permission_mode: duet
                .permission_mode
                .clone()
                .unwrap_or_else(|| crate::DEFAULT_DUET_PERMISSION_MODE.to_string()),
        })
    }

    pub fn service(&self) -> ServiceConfig {
        ServiceConfig {
            binds: self.bind.clone(),
            data_dir: self.data_dir.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "bind": ["127.0.0.1:18767", "100.64.1.2:18767"],
        "data_dir": "/data",
        "host_id": "h",
        "worktree_root": "/w",
        "repos": {"o/r": "/src/r"},
        "projects": [{"id": "P1", "name": "n", "column": "todo",
                      "repos": [{"owner": "o", "name": "r"}],
                      "board": {"owner": "o", "number": 3}}]
    }"#;

    #[test]
    fn example_config_in_the_repo_parses() {
        // 雛形（リポジトリ直下の config.example.json）が実態とずれたら気づけるようにする。
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config.example.json");
        let text = std::fs::read_to_string(&path).unwrap();
        FileConfig::parse(&text).unwrap();
    }

    #[test]
    fn the_adopted_label_follows_the_board_setting_unless_written() {
        // 省いたことと `false` を分けて読む。省くと `github_projects_write` に従う（#775）。
        assert_eq!(
            FileConfig::parse(SAMPLE)
                .unwrap()
                .github_adopted_label_write,
            None
        );
        for write in [true, false] {
            let text = SAMPLE.replacen(
                '{',
                &format!("{{\"github_adopted_label_write\": {write},"),
                1,
            );
            let config = FileConfig::parse(&text).unwrap();
            assert_eq!(config.github_adopted_label_write, Some(write));
            assert!(!config.github_projects_write);
        }
    }

    #[test]
    fn a_project_priority_the_previous_version_cannot_read_is_refused() {
        let with = |priority: &str| {
            let text = SAMPLE.replace(
                r#""column": "todo","#,
                &format!(r#""column": "todo", "priority": "{priority}","#),
            );
            assert!(text.contains(priority));
            FileConfig::parse(&text)
        };
        for priority in ["p1", "p2", "p3"] {
            with(priority).unwrap();
        }
        for priority in ["p0", "p4"] {
            let error = with(priority).unwrap_err().to_string();
            assert!(error.contains(priority), "{error}");
        }
    }

    #[test]
    fn unknown_fields_are_refused_in_every_section() {
        // 書き間違いの項目は、どの段に書いても黙って捨てずに断る。雛形のすべての節で確かめる。
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config.example.json");
        let example: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for at in [
            "",
            "/coordinator",
            "/duet_gateway",
            "/cloud_mcp",
            "/cloud_mcp/board",
            "/cloud_mcp/board/review",
            "/preview",
            "/devices/0",
            "/projects/0",
            "/projects/0/repos/0",
            "/projects/0/board",
            "/merge_queue/0",
            "/merge_queue/0/repo",
            "/ntfy",
            "/slack",
            "/slack/channels/0",
            "/agent_repos/0",
            "/tailscale_identity",
        ] {
            let mut config = example.clone();
            config
                .pointer_mut(at)
                .and_then(serde_json::Value::as_object_mut)
                .unwrap_or_else(|| panic!("雛形に {at} がない"))
                .insert("typo_field".into(), serde_json::json!(1));
            let error = FileConfig::parse(&config.to_string()).unwrap_err();
            assert!(error.contains("typo_field"), "{at}: {error}");
        }
    }

    #[test]
    fn claude_prices_file_overrides_models_in_usd_per_mtok() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        // ファイルがなければ組み込みの表のまま。
        assert!(load_claude_prices(&config).unwrap().is_empty());
        std::fs::write(
            dir.path().join(CLAUDE_PRICES_FILE),
            r#"{"claude-opus-5-5": {"input": 4, "output": 20, "cache_read": 0.2,
                                    "fast_input": 8, "fast_output": 40},
                "claude-private-1": {"input": 0.125, "output": 1}}"#,
        )
        .unwrap();
        let prices = load_claude_prices(&config).unwrap();
        assert_eq!(prices.len(), 2);
        assert_eq!(prices[0].0, "claude-opus-5-5");
        assert_eq!(
            prices[0].1,
            crate::ClaudePrice {
                input: 4_000,
                output: 20_000,
                cache_write_5m: None,
                cache_write_1h: None,
                cache_read: Some(200),
                fast: Some((8_000, 40_000)),
            }
        );
        assert_eq!(prices[1].1.input, 125);
        std::fs::write(dir.path().join(CLAUDE_PRICES_FILE), "{").unwrap();
        let error = load_claude_prices(&config).unwrap_err();
        assert!(error.contains(CLAUDE_PRICES_FILE), "{error}");
        for bad in [
            r#"{"claude-x": {"input": -1, "output": 1}}"#,
            r#"{"claude-x": {"input": 20000, "output": 1}}"#,
            r#"{"claude-x": {"input": 1}}"#,
            r#"{"claude-x": {"input": 1, "output": 1, "fast_input": 2}}"#,
            r#"{"claude-x": {"input": 1, "output": 1, "typo": 2}}"#,
            r#"{"claude x": {"input": 1, "output": 1}}"#,
            r#"{"": {"input": 1, "output": 1}}"#,
        ] {
            assert!(parse_claude_prices(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn claude_prices_are_not_a_config_field() {
        // 前の版に戻せるように、設定の欄にはしない（前の版は知らない欄で起動しない）。
        let with = SAMPLE.replacen("\"host_id\"", "\"claude_prices\": {}, \"host_id\"", 1);
        assert!(FileConfig::parse(&with).is_err());
    }

    #[test]
    fn tailscale_identity_is_optional_and_checked() {
        let with = |field: &str| {
            FileConfig::parse(&SAMPLE.replacen("\"host_id\"", &format!("{field}, \"host_id\""), 1))
        };
        // 省くと使わない（今までどおり）。
        assert_eq!(FileConfig::parse(SAMPLE).unwrap().tailscale_identity, None);
        let config = with(
            r#""tailscale_identity": {"allowed_logins": ["alice@example.com", "bob@github"]}"#,
        )
        .unwrap();
        assert!(config.tailscale_identity.unwrap().enabled());
        let empty = with(r#""tailscale_identity": {"allowed_logins": []}"#).unwrap();
        assert!(!empty.tailscale_identity.unwrap().enabled());
        // 既定は入口の後ろ（行が要る）。直接つなぐ形は書いたときだけ。
        let config = with(r#""tailscale_identity": {"allowed_logins": ["a@b"]}"#).unwrap();
        assert!(!config.tailscale_identity.unwrap().serve_direct);
        let config =
            with(r#""tailscale_identity": {"allowed_logins": ["a@b"], "serve_direct": true}"#)
                .unwrap();
        assert!(config.tailscale_identity.unwrap().serve_direct);
        for bad in [
            r#""tailscale_identity": {"allowed_logins": ["alice"]}"#,
            r#""tailscale_identity": {"allowed_logins": ["@example.com"]}"#,
            r#""tailscale_identity": {"allowed_logins": ["alice@"]}"#,
            r#""tailscale_identity": {"allowed_logins": ["alice @example.com"]}"#,
            r#""tailscale_identity": {}"#,
            r#""tailscale_identity": {"allowed_logins": ["a@b"], "serve_direct": "yes"}"#,
        ] {
            assert!(with(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn github_accounts_map_owners_to_gh_config_dirs() {
        // 省くと今までどおり、どの owner もサービスの環境の gh を使う。
        let config = FileConfig::parse(SAMPLE).unwrap();
        assert!(config.github_accounts.is_empty());
        assert!(config.gh_accounts().is_empty());
        assert_eq!(config.gh_accounts().config_dir("o"), None);

        let with = |accounts: &str| {
            SAMPLE.replace(
                "\"host_id\"",
                &format!("\"github_accounts\": {accounts}, \"host_id\""),
            )
        };
        let good =
            with(r#"{"Example-Org": "/home/u/.config/project-deck/gh", "my-org-2": "/gh/org"}"#);
        let accounts = FileConfig::parse(&good).unwrap().gh_accounts();
        assert_eq!(
            accounts.config_dir("example-org"),
            Some(Path::new("/home/u/.config/project-deck/gh"))
        );
        assert_eq!(accounts.config_dir("MY-ORG-2"), Some(Path::new("/gh/org")));
        assert_eq!(accounts.config_dir("example-user"), None);
        assert!(
            FileConfig::parse(&with("{}"))
                .unwrap()
                .gh_accounts()
                .is_empty()
        );

        // ないフォルダは断らず、起動のときに注意する。
        let missing = FileConfig::parse(&good).unwrap();
        let notes = missing.account_notes();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(
            notes
                .iter()
                .any(|note| note.contains("my-org-2") && note.contains("/gh/org"))
        );
        assert!(notes.iter().any(|note| note.contains("Example-Org")));
        let dir = tempfile::TempDir::new().unwrap();
        let present = with(&serde_json::json!({ "o": dir.path() }).to_string());
        assert!(
            FileConfig::parse(&present)
                .unwrap()
                .account_notes()
                .is_empty()
        );

        for broken in [
            r#"{"": "/gh"}"#,
            r#"{"owner/name": "/gh"}"#,
            r#"{"has space": "/gh"}"#,
            r#"{"under_score": "/gh"}"#,
            r#"{"o": "relative/gh"}"#,
            r#"{"o": "~/.config/gh"}"#,
            r#"{"o": "/gh\nX=1"}"#,
            r#"{"Owner": "/a", "owner": "/b"}"#,
            r#"["/gh"]"#,
        ] {
            assert!(FileConfig::parse(&with(broken)).is_err(), "{broken}");
        }
    }

    #[test]
    fn reads_sample() {
        let config = FileConfig::parse(SAMPLE).unwrap();
        assert_eq!(config.service().binds.len(), 2);
        assert_eq!(config.default_models(), DefaultModels::default());
        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"chat_model\": \"haiku\", \"work_model\": \"opus\", \"host_id\"",
        );
        let models = FileConfig::parse(&text).unwrap().default_models();
        assert_eq!(
            (models.chat.as_str(), models.work.as_str()),
            ("haiku", "opus")
        );
        assert_eq!(models.in_config, [SessionRole::Chat, SessionRole::Work]);
        assert_eq!(
            config.default_models().work_permission_mode.as_deref(),
            Some("auto")
        );
        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"work_permission_mode\": \"bypassPermissions\", \"host_id\"",
        );
        let models = FileConfig::parse(&text).unwrap().default_models();
        assert_eq!(
            models.work_permission_mode.as_deref(),
            Some("bypassPermissions")
        );
        assert_eq!(config.intervals().works, Duration::from_secs(1800));
        let text = SAMPLE.replace("\"host_id\"", "\"works_interval_secs\": 600, \"host_id\"");
        let intervals = FileConfig::parse(&text).unwrap().intervals();
        assert_eq!(intervals.works, Duration::from_secs(600));
        // 作業の PR の読み直しは、省くと60秒。0 で止める。全件の取得の間隔は変えない。
        assert_eq!(config.intervals().work_prs, Some(Duration::from_secs(60)));
        let text = SAMPLE.replace("\"host_id\"", "\"work_pr_interval_secs\": 20, \"host_id\"");
        let intervals = FileConfig::parse(&text).unwrap().intervals();
        assert_eq!(intervals.work_prs, Some(Duration::from_secs(20)));
        assert_eq!(intervals.works, Duration::from_secs(1800));
        let text = SAMPLE.replace("\"host_id\"", "\"work_pr_interval_secs\": 0, \"host_id\"");
        assert_eq!(FileConfig::parse(&text).unwrap().intervals().work_prs, None);
        let project = ProjectConfig::from(config.projects[0].clone());
        assert_eq!(project.board.map(|b| b.number), Some(3));
    }

    #[test]
    fn dot_settings_default_and_skip_work_clones() {
        let home = Path::new("/home/u");
        let config = FileConfig::parse(SAMPLE).unwrap();
        assert_eq!(config.dot_policy(), DotPolicy::default());
        assert_eq!(config.dot_policy().on_tokens, 150_000);
        assert_eq!(config.dot_policy().every_secs, 86_400);
        let settings = config.dot_settings(home, None);
        assert_eq!(settings.dir, Path::new("/data/coordinators"));
        assert_eq!(settings.repos.len(), 1);

        let text = SAMPLE.replace(
            "{\"o/r\": \"/src/r\"}",
            "{\"o/r\": \"/src/r\", \"o/robot\": \"/home/u/company/robot\"}",
        );
        let text = text.replace(
            "\"host_id\"",
            "\"exclude_names\": [\"company\"], \"coordinator\": {\"handoff_tokens\": 1000}, \"host_id\"",
        );
        let config = FileConfig::parse(&text).unwrap();
        assert_eq!(config.dot_policy().on_tokens, 1000);
        let repos: Vec<_> = config.dot_settings(home, None).repos.into_keys().collect();
        assert_eq!(repos, ["o/r"], "除く名前の clone は読ませない");
        let broken = SAMPLE.replace(
            "\"host_id\"",
            "\"coordinator\": {\"handoff_every_secs\": 0}, \"host_id\"",
        );
        assert!(FileConfig::parse(&broken).is_err());
    }

    #[test]
    fn idle_processes_stop_by_default_and_the_count_is_free() {
        let config = FileConfig::parse(SAMPLE).unwrap();
        assert_eq!(
            config.pool_limits(),
            PoolLimits {
                max_live_processes: None,
                idle_stop_secs: Some(DEFAULT_IDLE_STOP_SECS),
            }
        );
        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"max_live_processes\": 8, \"idle_stop_secs\": 60, \"host_id\"",
        );
        let config = FileConfig::parse(&text).unwrap();
        assert_eq!(
            config.pool_limits(),
            PoolLimits {
                max_live_processes: Some(8),
                idle_stop_secs: Some(60),
            }
        );
        for broken in ["\"max_live_processes\": 0", "\"idle_stop_secs\": 0"] {
            let text = SAMPLE.replace("\"host_id\"", &format!("{broken}, \"host_id\""));
            assert!(FileConfig::parse(&text).is_err(), "{broken}");
        }
    }

    #[test]
    fn old_orca_settings_are_still_read() {
        assert_eq!(FileConfig::parse(SAMPLE).unwrap().orca, None);
        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"orca\": {\"program\": \"/opt/orca\", \"allow\": [\"/p\"]}, \"host_id\"",
        );
        let orca = FileConfig::parse(&text).unwrap().orca.unwrap();
        assert!(orca.has_unused());
        for broken in [
            "\"orca\": {\"exclude\": [\"x\"]}",
            "\"orca\": {\"send\": true}",
        ] {
            let text = SAMPLE.replace("\"host_id\"", &format!("{broken}, \"host_id\""));
            assert!(FileConfig::parse(&text).is_err(), "{broken}");
        }
    }

    #[test]
    fn exclusions_come_from_the_config() {
        let home = Path::new("/home/u");
        let config = FileConfig::parse(SAMPLE).unwrap();
        assert_eq!(config.exclusions(home), Exclusions::for_home(home));
        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"exclude_dirs\": [\"/x\"], \"exclude_names\": [\"secret\"], \
             \"exclude_bots\": [\"work-bot\"], \
             \"orca\": {\"exclude\": [\"/y\"], \"exclude_bots\": [\"old-bot\"]}, \"host_id\"",
        );
        let exclusions = FileConfig::parse(&text).unwrap().exclusions(home);
        for hidden in [
            "/x/a",
            "/y/a",
            "/w/secret",
            "/home/u/.orca/bots/work-bot",
            "/home/u/.orca/bots/old-bot",
            "/home/u/secret/a",
        ] {
            assert!(exclusions.excludes(Path::new(hidden)), "{hidden}");
        }
        assert!(!exclusions.excludes(Path::new("/home/u/.orca/bots/other")));
        for broken in ["\"exclude_dirs\": [\"x\"]", "\"exclude_names\": [\"\"]"] {
            let text = SAMPLE.replace("\"host_id\"", &format!("{broken}, \"host_id\""));
            assert!(FileConfig::parse(&text).is_err(), "{broken}");
        }
    }

    #[test]
    fn rejects_public_bind_relative_path_and_unknown_field() {
        for broken in [
            SAMPLE.replace("100.64.1.2:18767", "0.0.0.0:18767"),
            SAMPLE.replace("\"/data\"", "\"data\""),
            SAMPLE.replace("\"host_id\"", "\"hostid\": \"x\", \"host_id\""),
            SAMPLE.replace("\"o/r\"", "\"r\""),
            SAMPLE.replace("\"host_id\"", "\"work_model\": \"-x\", \"host_id\""),
            SAMPLE.replace(
                "\"host_id\"",
                "\"work_permission_mode\": \"yolo\", \"host_id\"",
            ),
            SAMPLE.replace("\"host_id\"", "\"works_interval_secs\": 5, \"host_id\""),
            SAMPLE.replace("\"host_id\"", "\"work_pr_interval_secs\": 5, \"host_id\""),
            SAMPLE.replace("\"P1\"", "\"..\""),
            SAMPLE.replace("\"P1\"", "\"a/b\""),
            SAMPLE.replace("\"P1\"", "\"-rf\""),
            SAMPLE.replace("\"P1\"", "\"\""),
        ] {
            assert!(FileConfig::parse(&broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn risk_policy_defaults_to_asking_and_refuses_auto_for_irreversible() {
        // 書かなければ、すべて今までどおり聞く。
        let config = FileConfig::parse(SAMPLE).unwrap();
        assert_eq!(config.default_models().risk_policy, RiskPolicy::default());
        for tier in deck_api::RiskTier::ALL {
            assert_eq!(
                config.default_models().risk_policy.action(tier),
                TierAction::Ask
            );
        }
        // 書いた段階だけが変わる。
        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"risk_policy\": {\"read\": \"auto\", \"irreversible\": \"deny\"}, \"host_id\"",
        );
        let policy = FileConfig::parse(&text)
            .unwrap()
            .default_models()
            .risk_policy;
        assert_eq!(
            policy,
            RiskPolicy {
                read: TierAction::Auto,
                reversible_write: TierAction::Ask,
                irreversible: TierAction::Deny,
            }
        );
        let text = SAMPLE.replace("\"host_id\"", "\"risk_policy\": {}, \"host_id\"");
        assert_eq!(
            FileConfig::parse(&text)
                .unwrap()
                .default_models()
                .risk_policy,
            RiskPolicy::default()
        );
        // 元に戻せない操作は自動にできない。
        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"risk_policy\": {\"irreversible\": \"auto\"}, \"host_id\"",
        );
        let error = FileConfig::parse(&text).unwrap_err();
        assert!(error.contains("irreversible は auto にできない"), "{error}");
        for broken in [
            "\"risk_policy\": {\"read\": \"always\"}, \"host_id\"",
            "\"risk_policy\": {\"write\": \"auto\"}, \"host_id\"",
        ] {
            let text = SAMPLE.replace("\"host_id\"", broken);
            assert!(FileConfig::parse(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn reads_merge_queue() {
        let text = SAMPLE.replace(
            "\"projects\"",
            r#""merge_queue": [{"project": "P1", "repo": {"owner": "O", "name": "r"},
                "dot_enqueue": "auto", "auto_enqueue": true}],
               "projects""#,
        );
        let config = FileConfig::parse(&text).unwrap();
        let repos = config.queue_repos();
        assert_eq!(repos[0].base, "develop");
        assert_eq!(repos[0].label, "queue");
        assert!(repos[0].dot_enqueue_auto && repos[0].auto_enqueue);
        assert!(config.queue_notes().is_empty());
        // auto_enqueue の既定は独立レビューが Draft も3件まで並列に読む。
        assert!(repos[0].agent_review && repos[0].review_drafts);
        assert_eq!(repos[0].review_parallel, 3);
        // 自動マージを待つ PR の追いつかせは、省くと動き、false で止める。
        assert!(repos[0].catch_up);
        let stopped = text.replace(
            "\"auto_enqueue\": true",
            "\"auto_enqueue\": true, \"catch_up\": false",
        );
        assert!(!FileConfig::parse(&stopped).unwrap().queue_repos()[0].catch_up);
        // 依存の更新のラベルも、省くと付け、false で止める。
        assert!(repos[0].dependency_labels);
        let quiet = text.replace(
            "\"auto_enqueue\": true",
            "\"auto_enqueue\": true, \"dependency_labels\": false",
        );
        assert!(!FileConfig::parse(&quiet).unwrap().queue_repos()[0].dependency_labels);

        // 前の名前の bot も、独立レビューとして読む。
        let bot = text.replace(
            "\"auto_enqueue\": true",
            "\"auto_enqueue\": true, \"review\": \"bot\", \"review_parallel\": 5",
        );
        let repos = FileConfig::parse(&bot).unwrap().queue_repos();
        assert!(repos[0].agent_review);
        assert_eq!(repos[0].review_parallel, 5);

        let off = text.replace(
            "\"auto_enqueue\": true",
            "\"auto_enqueue\": true, \"review\": \"off\", \"review_drafts\": false",
        );
        let repos = FileConfig::parse(&off).unwrap().queue_repos();
        assert!(!repos[0].agent_review && !repos[0].review_drafts);

        let named = text.replace(
            "\"auto_enqueue\": true",
            "\"auto_enqueue\": true, \"merged_by\": \"actions\", \"queue_label\": \"ship-it\"",
        );
        let config = FileConfig::parse(&named).unwrap();
        assert_eq!(config.queue_repos()[0].label, "ship-it");
        assert!(config.queue_notes().is_empty());
    }

    #[test]
    fn an_old_merge_queue_config_still_starts() {
        // Deck が merge していたころの config.json（本番に残っていても起動できる）。
        let text = SAMPLE.replace(
            "\"projects\"",
            r#""merge_queue": [{"project": "P1", "repo": {"owner": "O", "name": "r"},
                "deploy": {"command": ["systemd-run", "--user", "--collect",
                    "/src/r/ops/deploy-v2.sh", "{sha}"], "timeout_secs": 900},
                "promote_branch": "main", "promote": "auto", "allow_no_checks": true,
                "merged_by": "deck"}],
               "projects""#,
        );
        let config = FileConfig::parse(&text).unwrap();
        let repos = config.queue_repos();
        assert_eq!(repos[0].label, "queue");
        let notes = config.queue_notes();
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].contains("deploy、promote_branch、promote、allow_no_checks、merged_by"),
            "{notes:?}"
        );
    }

    #[test]
    fn rejects_bad_merge_queue() {
        let queue = |body: &str| {
            SAMPLE.replace(
                "\"projects\"",
                &format!(r#""merge_queue": [{body}], "projects""#),
            )
        };
        let bad = [
            r#"{"project": "P9", "repo": {"owner": "o", "name": "r"}}"#,
            r#"{"project": "P1", "repo": {"owner": "o", "name": "other"}}"#,
            r#"{"project": "P1", "repo": {"owner": "o", "name": "r"}, "base": "a b"}"#,
            r#"{"project": "P1", "repo": {"owner": "o", "name": "r"}, "dot_enqueue": "yes"}"#,
            r#"{"project": "P1", "repo": {"owner": "o", "name": "r"}, "review": "bot"}"#,
            r#"{"project": "P1", "repo": {"owner": "o", "name": "r"}, "auto_enqueue": true, "review": "ai"}"#,
            r#"{"project": "P1", "repo": {"owner": "o", "name": "r"}, "review_parallel": 2}"#,
            r#"{"project": "P1", "repo": {"owner": "o", "name": "r"}, "auto_enqueue": true, "review_parallel": 0}"#,
            r#"{"project": "P1", "repo": {"owner": "o", "name": "r"}, "merged_by": "github"}"#,
            r#"{"project": "P1", "repo": {"owner": "o", "name": "r"}, "queue_label": "a b"}"#,
        ];
        for body in bad {
            assert!(FileConfig::parse(&queue(body)).is_err(), "{body}");
        }
        let twice = r#"{"project": "P1", "repo": {"owner": "o", "name": "r"}},
                       {"project": "P1", "repo": {"owner": "o", "name": "R"}}"#;
        assert!(FileConfig::parse(&queue(twice)).is_err());
    }

    #[test]
    fn reads_devices_and_rejects_broken_ones() {
        let mac = r#"{"id": "macbook", "name": "MacBook", "kind": "mac", "ssh": "user@macbook",
                      "claude": "/Users/user/.local/bin/claude", "worktree_root": "/Users/user/wt",
                      "repos": {"o/r": "/Users/user/src/r"}}"#;
        let phone = r#"{"id": "iphone", "name": "iPhone", "kind": "phone"}"#;
        let with = |devices: &str| {
            SAMPLE.replace(
                "\"host_id\"",
                &format!("\"devices\": [{devices}], \"host_id\""),
            )
        };
        let config = FileConfig::parse(&with(&format!("{phone}, {mac}"))).unwrap();
        let settings = config.device_settings(Path::new("ssh"));
        assert_eq!(settings.len(), 2);
        assert_eq!(settings[0].kind, DeviceKind::Phone);
        assert!(settings[0].remote.is_none());
        let remote = settings[1].remote_host().unwrap();
        assert_eq!(remote.host, HostId("macbook".into()));
        assert_eq!(remote.ssh, "user@macbook");
        assert_eq!(remote.program, "/Users/user/.local/bin/claude");
        // 鍵を書かなければ、ssh の既定のまま。
        assert_eq!(remote.keys, SshKeys::default());
        // 会話用の作業フォルダは別の端末に作らない。
        let target = deck_api::BindingTarget::Project(ProjectId("P1".into()));
        let chat = (settings[1].remote.as_ref().unwrap().workspaces)(
            deck_api::SessionRole::Chat,
            &target,
            crate::WorkHint::default(),
        );
        assert!(chat.is_err());

        for broken in [
            r#"{"id": "h", "name": "x", "kind": "mac"}"#.to_string(),
            r#"{"id": "a b", "name": "x", "kind": "mac"}"#.into(),
            r#"{"id": "a", "name": " ", "kind": "mac"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "tablet"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "mac", "claude": "/c"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "mac", "ssh": "m"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "mac", "ssh": "-oProxyCommand=x", "claude": "/c", "worktree_root": "/w"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "mac", "ssh": "m", "claude": "claude", "worktree_root": "/w"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "mac", "ssh": "m", "claude": "/c", "worktree_root": "/w", "repos": {"r": "/r"}}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "mac", "ssh": "m", "claude": "/c", "worktree_root": "/w", "identity_file": "k"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "mac", "ssh": "m", "claude": "/c", "worktree_root": "/w", "known_hosts": "kh"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "mac", "ssh": "m", "claude": "/c", "worktree_root": "/w", "identity_file": "/my keys/k"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "mac", "ssh": "m", "claude": "/c", "worktree_root": "/w", "known_hosts": "/k/%h"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "phone", "identity_file": "/k"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "phone", "known_hosts": "/kh"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "phone", "placement": "explicit"}"#.into(),
            r#"{"id": "a", "name": "x", "kind": "mac", "ssh": "m", "claude": "/c", "worktree_root": "/w", "placement": "sometimes"}"#.into(),
            format!("{phone}, {phone}"),
        ] {
            assert!(FileConfig::parse(&with(&broken)).is_err(), "{broken}");
        }
    }

    #[test]
    fn device_placement_defaults_to_auto_and_explicit_is_listed() {
        let device = |id: &str, placement: &str| {
            format!(
                r#"{{"id": "{id}", "name": "x", "kind": "mac", "ssh": "m", "claude": "/c",
                    "worktree_root": "/w" {placement}}}"#
            )
        };
        let devices = [
            device("a", ""),
            device("b", r#", "placement": "auto""#),
            device("c", r#", "placement": "explicit""#),
        ]
        .join(",");
        let json = SAMPLE.replace(
            "\"host_id\"",
            &format!("\"devices\": [{devices}], \"host_id\""),
        );
        let config = FileConfig::parse(&json).unwrap();
        assert_eq!(
            config.explicit_devices(),
            BTreeSet::from([HostId("c".into())])
        );
    }

    #[test]
    fn device_keys_come_from_identity_file_and_known_hosts() {
        let mac = r#"{"id": "macbook", "name": "MacBook", "kind": "mac", "ssh": "user@100.64.1.2",
                      "claude": "/c", "worktree_root": "/w",
                      "identity_file": "/data/ssh/deck_mac", "known_hosts": "/data/ssh/known_hosts"}"#;
        let json = SAMPLE.replace("\"host_id\"", &format!("\"devices\": [{mac}], \"host_id\""));
        let config = FileConfig::parse(&json).unwrap();
        let settings = config.device_settings(Path::new("ssh"));
        let remote = settings[0].remote_host().unwrap();
        assert_eq!(
            remote.keys.args(),
            [
                "-i",
                "/data/ssh/deck_mac",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "UserKnownHostsFile=/data/ssh/known_hosts"
            ]
        );
        // 空き測定にも同じ鍵を渡す。
        let probes = crate::Devices::in_memory(settings).probe_targets();
        assert_eq!(probes[0].keys, remote.keys);
    }

    #[test]
    fn cloud_mcp_is_loopback_on_its_own_port() {
        assert_eq!(FileConfig::parse(SAMPLE).unwrap().cloud_mcp, None);
        let with = |bind: &str| {
            SAMPLE.replace(
                "\"host_id\"",
                &format!("\"cloud_mcp\": {{\"bind\": \"{bind}\"}}, \"host_id\""),
            )
        };
        let config = FileConfig::parse(&with("127.0.0.1:18766")).unwrap();
        assert_eq!(
            config.cloud_mcp.unwrap().bind,
            "127.0.0.1:18766".parse().unwrap()
        );
        for bad in ["0.0.0.0:18766", "100.64.1.3:18766", "127.0.0.1:0"] {
            assert!(FileConfig::parse(&with(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn preview_has_its_own_port_and_a_plain_origin() {
        assert_eq!(FileConfig::parse(SAMPLE).unwrap().preview, None);
        let with = |preview: &str| {
            FileConfig::parse(&SAMPLE.replace(
                "\"host_id\"",
                &format!("\"cloud_mcp\": {{\"bind\": \"127.0.0.1:18766\"}}, \"preview\": {preview}, \"host_id\""),
            ))
            .map(|config| config.preview.unwrap())
        };
        let own = with(r#"{"bind": "127.0.0.1:28767"}"#).unwrap();
        assert_eq!(own.origin_for("http://deck"), "http://deck:28767");
        assert_eq!(own.origin_for("http://[::1]:18765"), "http://[::1]:28767");
        assert_eq!(own.origin_for("https://a.b:8443"), "https://a.b:28767");
        assert!(own.may_be_origin("http://other:28767"));
        assert!(!own.may_be_origin("http://other:5173") && !own.may_be_origin("http://other"));
        let moved = with(r#"{"bind": "127.0.0.1:28767", "public_port": 443}"#).unwrap();
        assert_eq!(moved.origin_for("https://deck"), "https://deck:443");
        assert!(moved.may_be_origin("https://deck") && !moved.may_be_origin("http://deck"));
        assert!(moved.may_be_origin("http://deck:28767"));
        let named =
            with(r#"{"bind": "127.0.0.1:28767", "public_origin": "https://p.example.ts.net"}"#)
                .unwrap();
        assert_eq!(named.origin_for("https://deck"), "https://p.example.ts.net");
        assert_eq!(named.public_authority(), Some("p.example.ts.net"));
        assert!(named.may_be_origin("https://p.example.ts.net"));
        assert!(named.may_be_origin("http://deck:28767") && !named.may_be_origin("https://deck"));
        for bad in [
            r#"{"bind": "0.0.0.0:28767"}"#,
            r#"{"bind": "127.0.0.1:0"}"#,
            r#"{"bind": "127.0.0.1:18767"}"#,
            r#"{"bind": "127.0.0.1:18766"}"#,
            r#"{"bind": "127.0.0.1:28767", "public_port": 0}"#,
            r#"{"bind": "127.0.0.1:28767", "public_port": 1, "public_origin": "https://a"}"#,
            r#"{"bind": "127.0.0.1:28767", "public_origin": "a.example"}"#,
            r#"{"bind": "127.0.0.1:28767", "public_origin": "https://a/b"}"#,
            r#"{"bind": "127.0.0.1:28767", "public_origin": "https://a; script-src *"}"#,
            r#"{"bind": "127.0.0.1:28767", "public_origin": "https://"}"#,
            r#"{"bind": "127.0.0.1:28767", "public_origin": "https://a.example:443"}"#,
            r#"{"bind": "127.0.0.1:28767", "public_origin": "http://a.example:80"}"#,
        ] {
            assert!(with(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_slack_and_rejects_dms_and_unknown_fields() {
        assert_eq!(FileConfig::parse(SAMPLE).unwrap().slack, None);
        let with = |slack: &str| {
            SAMPLE.replace("\"host_id\"", &format!("\"slack\": {slack}, \"host_id\""))
        };
        let text = with(
            r#"{"token_file": "/etc/deck/slack", "channels": [{"id": "C0GENERAL1", "name": "general"}, {"id": "G0PRIV0001"}]}"#,
        );
        let slack = FileConfig::parse(&text).unwrap().slack.unwrap();
        assert_eq!(slack.channels().len(), 2);
        assert_eq!(slack.check_every(), Some(Duration::from_secs(3600)));
        let off = with(
            r#"{"token_file": "/etc/deck/slack", "channels": [{"id": "C0GENERAL1"}], "check_minutes": 0}"#,
        );
        assert_eq!(
            FileConfig::parse(&off)
                .unwrap()
                .slack
                .unwrap()
                .check_every(),
            None
        );
        let bad = [
            r#"{"token_file": "slack", "channels": [{"id": "C0GENERAL1"}]}"#,
            r#"{"token_file": "/etc/deck/slack", "channels": []}"#,
            r#"{"token_file": "/etc/deck/slack", "channels": [{"id": "D0DM000001"}]}"#,
            r##"{"token_file": "/etc/deck/slack", "channels": [{"id": "C0GENERAL1", "name": "#general"}]}"##,
            r#"{"token_file": "/etc/deck/slack", "channels": [{"id": "C0GENERAL1"}, {"id": "C0GENERAL1"}]}"#,
            r#"{"token": "xoxp-1", "token_file": "/etc/deck/slack", "channels": [{"id": "C0GENERAL1"}]}"#,
        ];
        for slack in bad {
            assert!(FileConfig::parse(&with(slack)).is_err(), "{slack}");
        }
    }

    #[test]
    fn ntfy_is_off_unless_written() {
        assert_eq!(FileConfig::parse(SAMPLE).unwrap().ntfy(), None);
        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"ntfy\": {\"topic\": \"deck-x1\"}, \"host_id\"",
        );
        let ntfy = FileConfig::parse(&text).unwrap().ntfy().unwrap();
        assert_eq!(ntfy.server, "https://ntfy.sh");
        assert_eq!(ntfy.topic, "deck-x1");
        assert!(!ntfy.detail);
        assert_eq!(ntfy.delay, Duration::from_secs(10));

        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"ntfy\": {\"topic\": \"t\", \"server\": \"https://ntfy.example/\", \"token_file\": \"/etc/deck/ntfy\", \"detail\": true, \"delay_secs\": 0}, \"host_id\"",
        );
        let ntfy = FileConfig::parse(&text).unwrap().ntfy().unwrap();
        assert_eq!(ntfy.server, "https://ntfy.example");
        assert_eq!(
            ntfy.token_file.as_deref(),
            Some(Path::new("/etc/deck/ntfy"))
        );
        assert!(ntfy.detail);
        assert_eq!(ntfy.delay, Duration::ZERO);

        for broken in [
            "\"ntfy\": {}",
            "\"ntfy\": {\"topic\": \"a/b\"}",
            "\"ntfy\": {\"topic\": \"t\", \"server\": \"ntfy.sh\"}",
            "\"ntfy\": {\"topic\": \"t\", \"click\": \"javascript:x\"}",
            "\"ntfy\": {\"topic\": \"t\", \"token_file\": \"token\"}",
            "\"ntfy\": {\"topic\": \"t\", \"token\": \"secret\"}",
        ] {
            let text = SAMPLE.replace("\"host_id\"", &format!("{broken}, \"host_id\""));
            assert!(FileConfig::parse(&text).is_err(), "{broken}");
        }
    }

    #[test]
    fn duet_gateway_is_off_unless_written() {
        let config = FileConfig::parse(SAMPLE).unwrap();
        assert_eq!(config.duet_gateway(), None);

        let text = SAMPLE.replace("\"host_id\"", "\"duet_gateway\": {}, \"host_id\"");
        let duet = FileConfig::parse(&text).unwrap().duet_gateway().unwrap();
        assert_eq!(duet.name, crate::DEFAULT_DUET_NAME);
        assert_eq!(duet.program, Path::new("claude"));
        assert_eq!(duet.dir, Path::new("/data/duet-gateway"));
        assert_eq!(
            duet.settings_file,
            Path::new("/data/duet-gateway-settings.json")
        );
        assert_eq!(duet.model, None);
        assert_eq!(duet.permission_mode, "dontAsk");

        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"duet_gateway\": {\"name\": \"deck-server-duet\", \"program\": \"/usr/bin/claude\", \"model\": \"opus\"}, \"host_id\"",
        );
        let duet = FileConfig::parse(&text).unwrap().duet_gateway().unwrap();
        assert_eq!(duet.name, "deck-server-duet");
        assert_eq!(duet.program, Path::new("/usr/bin/claude"));
        assert_eq!(duet.model.as_deref(), Some("opus"));

        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"duet_gateway\": {\"permission_mode\": \"auto\"}, \"host_id\"",
        );
        let duet = FileConfig::parse(&text).unwrap().duet_gateway().unwrap();
        assert_eq!(duet.permission_mode, "auto");
        // 確認を飛ばすモードなど、ほかの値は断る。
        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"duet_gateway\": {\"permission_mode\": \"bypassPermissions\"}, \"host_id\"",
        );
        assert!(FileConfig::parse(&text).is_err());

        for broken in [
            "{\"name\": \"\"}",
            "{\"name\": \"-x\"}",
            "{\"program\": \"claude\"}",
            "{\"model\": \"opus --bad\"}",
            "{\"other\": 1}",
        ] {
            let text = SAMPLE.replace(
                "\"host_id\"",
                &format!("\"duet_gateway\": {broken}, \"host_id\""),
            );
            assert!(FileConfig::parse(&text).is_err(), "{broken}");
        }
    }

    #[test]
    fn fix_loop_limits_default_and_are_checked() {
        let config = FileConfig::parse(SAMPLE).unwrap();
        assert_eq!(
            config.fix_loop_settings(),
            crate::FixLoopSettings::default()
        );
        assert_eq!(config.fix_loop_settings().max_rounds, 5);
        assert_eq!(config.fix_loop_settings().max_minutes, 120);
        let text = SAMPLE.replace(
            "\"host_id\"",
            "\"fix_loop_max_rounds\": 3, \"fix_loop_max_minutes\": 30, \"host_id\"",
        );
        let settings = FileConfig::parse(&text).unwrap().fix_loop_settings();
        assert_eq!((settings.max_rounds, settings.max_minutes), (3, 30));
        for broken in [
            "\"fix_loop_max_rounds\": 0",
            "\"fix_loop_max_rounds\": 51",
            "\"fix_loop_max_minutes\": 4",
            "\"fix_loop_max_minutes\": 10081",
        ] {
            let text = SAMPLE.replace("\"host_id\"", &format!("{broken}, \"host_id\""));
            assert!(FileConfig::parse(&text).is_err(), "{broken}");
        }
    }

    fn config_with_device() -> FileConfig {
        let text = SAMPLE.replacen(
            "\"projects\"",
            r#""devices": [{"id": "gpu", "name": "GPU", "kind": "other"}], "projects""#,
            1,
        );
        FileConfig::parse(&text).unwrap()
    }

    #[test]
    fn the_claude_accounts_file_is_optional_and_maps_projects_to_folders() {
        let config = config_with_device();
        let empty = parse_claude_accounts("{}", &config).unwrap();
        assert!(empty.is_empty());
        assert_eq!(
            empty.for_project(&ProjectId("P1".into()), &HostId("h".into())),
            None
        );

        let accounts = parse_claude_accounts(
            r#"{"accounts": {"lab": {"config_dir": "~/.claude-lab",
                                     "devices": {"gpu": "/home/u/.claude-lab"}, "note": 1}},
                "projects": {"P1": "lab"}, "later": true}"#,
            &config,
        )
        .unwrap();
        assert!(!accounts.is_empty());
        assert_eq!(accounts.ignored, ["later", "accounts.lab.note"]);
        let p1 = ProjectId("P1".into());
        assert_eq!(accounts.account_of(&p1), Some("lab"));
        let here = accounts.for_project(&p1, &HostId("h".into()));
        assert_eq!(
            here,
            Some(Ok(deck_agent::ClaudeAccount {
                name: "lab".into(),
                config_dir: "~/.claude-lab".into()
            }))
        );
        let gpu = accounts
            .for_project(&p1, &HostId("gpu".into()))
            .unwrap()
            .unwrap();
        assert_eq!(gpu.config_dir, "/home/u/.claude-lab");
        assert_eq!(
            accounts.for_project(&ProjectId("P2".into()), &HostId("h".into())),
            None
        );

        // 端末だけに書いたアカウントは、ほかの端末では使えない（既定のアカウントには回さない）。
        let only_gpu = parse_claude_accounts(
            r#"{"accounts": {"lab": {"devices": {"gpu": "/home/u/.claude-lab"}}},
                "projects": {"P1": "lab"}}"#,
            &config,
        )
        .unwrap();
        assert!(matches!(
            only_gpu.for_project(&p1, &HostId("h".into())),
            Some(Err(_))
        ));

        let dir = std::env::temp_dir().join(format!("deck-claude-accounts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        assert!(load_claude_accounts(&path, &config).unwrap().is_empty());
        std::fs::write(
            dir.join(CLAUDE_ACCOUNTS_FILE),
            "{\"projects\": {\"P1\": \"x\"}}",
        )
        .unwrap();
        let error = load_claude_accounts(&path, &config).unwrap_err();
        assert!(error.contains("accounts にない"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accounts_without_a_project_are_still_listed_for_reading() {
        let config = config_with_device();
        let accounts = parse_claude_accounts(
            r#"{"accounts": {"lab": {"config_dir": "~/.claude-lab"},
                             "spare": {"config_dir": "/srv/.claude-spare"},
                             "gpu_only": {"devices": {"gpu": "/home/u/.claude-g"}}},
                "projects": {"P1": "lab"}}"#,
            &config,
        )
        .unwrap();
        let names = |host: &str| -> Vec<(String, String)> {
            accounts
                .on_host(&HostId(host.into()))
                .into_iter()
                .map(|a| (a.name, a.config_dir))
                .collect()
        };
        assert_eq!(
            names("h"),
            [
                ("lab".to_string(), "~/.claude-lab".to_string()),
                ("spare".to_string(), "/srv/.claude-spare".to_string()),
            ]
        );
        assert_eq!(names("gpu").len(), 3);
        assert!(
            ClaudeAccounts::default()
                .on_host(&HostId("h".into()))
                .is_empty()
        );
    }

    #[test]
    fn the_claude_accounts_file_refuses_what_would_run_on_the_wrong_account() {
        let config = config_with_device();
        for text in [
            // 知らないアカウントを指す企画。
            r#"{"projects": {"P1": "lab"}}"#,
            // 設定にない企画。
            r#"{"accounts": {"lab": {"config_dir": "/a/b"}}, "projects": {"P9": "lab"}}"#,
            // 設定にない端末。
            r#"{"accounts": {"lab": {"devices": {"mac": "/a/b"}}}}"#,
            // フォルダがない。
            r#"{"accounts": {"lab": {}}}"#,
            // 相対のフォルダ・ホームそのもの・別の人のホーム。
            r#"{"accounts": {"lab": {"config_dir": "claude-lab"}}}"#,
            r#"{"accounts": {"lab": {"config_dir": "~/"}}}"#,
            r#"{"accounts": {"lab": {"config_dir": "~other/.claude"}}}"#,
            // 名前に使えない文字（判断待ちの ID の区切り）。
            r#"{"accounts": {"a:b": {"config_dir": "/a/b"}}}"#,
            r#"{"accounts": {"": {"config_dir": "/a/b"}}}"#,
            // 形の違い。
            r#"{"projects": ["P1"]}"#,
            "[]",
        ] {
            assert!(parse_claude_accounts(text, &config).is_err(), "{text}");
        }
    }

    #[test]
    fn the_account_order_is_read_and_checked() {
        let config = config_with_device();
        let read = |order: &str, accounts: &str| {
            parse_claude_accounts(
                &format!(r#"{{"accounts": {{{accounts}}}, "order": {order}}}"#),
                &config,
            )
        };
        let team = r#""team": {"config_dir": "~/.claude-team"}"#;

        // 順番だけを書いた設定も「今までどおり」ではない。
        let ordered = read(r#"["team", "default"]"#, team).unwrap();
        assert!(!ordered.is_empty());
        assert_eq!(
            ordered.order(),
            [AccountSlot::Named("team".into()), AccountSlot::DefaultLogin]
        );
        assert!(ordered.ignored.is_empty());
        assert!(!read(r#"["default"]"#, "").unwrap().is_empty());

        // 空の順番は、書いていないのと同じ。順番がなければ default という名前も今までどおり使える。
        assert!(read("[]", team).unwrap().is_empty());
        let named_default = r#""default": {"config_dir": "/a/b"}"#;
        assert!(read("[]", named_default).unwrap().order().is_empty());

        for (order, accounts, reason) in [
            (r#"["other"]"#, team, "accounts にない"),
            (r#"["Default"]"#, team, "accounts にない"),
            (r#"["team", "team"]"#, team, "2回"),
            (r#"["default", "team", "default"]"#, team, "2回"),
            (r#"["default"]"#, named_default, "使えない"),
        ] {
            let error = read(order, accounts).unwrap_err();
            assert!(error.contains(reason), "{order}: {error}");
        }
        for broken in [r#""team""#, "[null]", "null", r#"{"team": 1}"#] {
            assert!(read(broken, team).is_err(), "{broken}");
        }
    }

    #[test]
    fn claude_accounts_are_not_a_config_field() {
        let with = SAMPLE.replacen("\"host_id\"", "\"claude_accounts\": {}, \"host_id\"", 1);
        assert!(FileConfig::parse(&with).is_err());
    }

    #[test]
    fn the_second_review_file_is_optional_and_has_defaults() {
        assert_eq!(parse_second_review("{}").unwrap(), None);
        let settings = parse_second_review(r#"{"antigravity": {}}"#)
            .unwrap()
            .unwrap();
        assert_eq!(settings.program, PathBuf::from("agy"));
        assert_eq!(settings.model, None);
        assert_eq!(settings.lanes, DEFAULT_SECOND_REVIEW_LANES);
        assert_eq!(settings.paths, DEFAULT_SECOND_REVIEW_PATHS);
        assert_eq!(settings.timeout, Duration::from_secs(600));
        assert!(settings.ignored.is_empty());
        assert!(settings.matches_path("crates/deck-service/src/harness.rs"));
        assert!(!settings.matches_path("crates/deck-service/src/harness.rs.bak"));

        let dir = std::env::temp_dir().join(format!("deck-second-review-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.json");
        assert_eq!(
            load_second_review(&config).unwrap(),
            None,
            "ファイルがなければ使わない"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_second_review_file_reads_its_fields_and_skips_unknown_ones() {
        let settings = parse_second_review(
            r#"{"antigravity": {"program": "/opt/agy/bin/agy", "model": "gemini-3-pro",
                "lanes": ["merge"], "paths": ["schema/**"], "timeout_secs": 900, "later": 1},
               "copilot": {}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(settings.program, PathBuf::from("/opt/agy/bin/agy"));
        assert_eq!(settings.model.as_deref(), Some("gemini-3-pro"));
        assert_eq!(settings.lanes, ["merge"]);
        assert!(settings.matches_path("schema/harness.json"));
        assert!(!settings.matches_path("schemas/x.json"));
        assert_eq!(settings.timeout, Duration::from_secs(900));
        assert_eq!(settings.ignored, ["copilot", "antigravity.later"]);
    }

    #[test]
    fn the_second_review_file_refuses_bad_values() {
        for text in [
            r#"{"antigravity": {"model": "-x"}}"#,
            r#"{"antigravity": {"program": "--help"}}"#,
            r#"{"antigravity": {"program": "bin/agy"}}"#,
            r#"{"antigravity": {"lanes": [" merge"]}}"#,
            r#"{"antigravity": {"paths": [""]}}"#,
            r#"{"antigravity": {"lanes": [], "paths": []}}"#,
            r#"{"antigravity": {"timeout_secs": 30}}"#,
            r#"{"antigravity": {"lanes": "merge"}}"#,
        ] {
            assert!(parse_second_review(text).is_err(), "{text}");
        }
    }
}
