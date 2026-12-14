//! 起動の前に、危ない設定の組み合わせを調べる（#159）。
//!
//! 設定の1つ1つの欄の正しさは [`FileConfig::parse`] が確かめる（待ち受けを loopback と 100.64.0.0/10 に
//! 限る、`cloud_mcp.bind` を loopback に限る、権限のモードの値など）。ここでは、それぞれは書ける値でも、
//! 組み合わせやファイルの権限で危なくなるものを見る。
//!
//! - 断る（[`Level::Refuse`]）: 起動しない。`deck-service` は待ち受けを始める前に、全部を出して止まる。
//! - 注意（[`Level::Warn`]）: 起動はするが、`deck-service: 注意: …` を標準エラーに出す。
//!
//! `deck-service --check <設定.json>` は、何も起こさずに結果だけを出す（断るものがあれば 0 以外で終わる）。
//!
//! 調べないもの（このサービスでは起こらないため）:
//!
//! - 本人を示すヘッダー（`X-Forwarded-For` など）を信じる組み合わせ。HTTP の層はそうしたヘッダーを
//!   読まず、認証は API のトークン（[`crate::ApiToken`]）で行う。例外の `Tailscale-User-Login` は、
//!   `tailscale_identity` を書いたときだけ、確かに loopback の相手からの要求に限って読む
//!   （[`crate::TailscaleIdentity::allows`]。入口の後ろでは入口の PROXY の行が要り、どの設定でも
//!   loopback の外の相手は見出しで通らない。組み合わせの注意は [`check_tailscale_identity`] が出す）。
//!   もう1つ決めてある例外は UI pick の5つのルート（4つの POST と `GET /v2/ui-pick/context`）で、`Origin` が企画の有効な mod に
//!   あるオリジンと一致すればトークンなしで通す（`http/auth.rs` の `check_token`、docs/security.md の
//!   「セキュリティの前提と API のトークン」）。`Origin` はブラウザでないクライアントなら偽れるので、
//!   この5つはサービスに届く相手ならだれでも呼べる。本人を示すヘッダーとは別の、docs/security.md に書いた取り決め。
//! - CORS の `*` と資格情報の組み合わせ。CORS は UI pick のルートだけに、企画の有効な mod にある
//!   オリジンだけへ開け（`http/ui_pick.rs` の `pick_cors`）、`*` も `Access-Control-Allow-Credentials` も
//!   返さない。トークンの Cookie は SameSite=Strict なので、別のサイトからは届かない。
//! - Claude Duet の窓口の `permission_mode` は `dontAsk` と `auto` だけが書け、どちらも許していない
//!   操作を聞かずに通すモードではない（`dontAsk` は断り、`auto` は分類器が判断する）。

use std::path::{Path, PathBuf};

use crate::FileConfig;

/// 見つけたものの重さ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// 起動しない。
    Refuse,
    /// 起動はするが、注意を出す。
    Warn,
}

/// 見つけたもの1つ。`message` は何が危ないかと、どう直すか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub level: Level,
    pub message: String,
}

impl Finding {
    fn refuse(message: String) -> Self {
        Self {
            level: Level::Refuse,
            message,
        }
    }

    fn warn(message: String) -> Self {
        Self {
            level: Level::Warn,
            message,
        }
    }
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self.level {
            Level::Refuse => "断る",
            Level::Warn => "注意",
        };
        write!(f, "{label}: {}", self.message)
    }
}

/// 断るものがあるか。
pub fn has_refusal(findings: &[Finding]) -> bool {
    findings
        .iter()
        .any(|finding| finding.level == Level::Refuse)
}

/// 調べるときに読む、ファイルとフォルダのこと。本物は [`SystemFs`]、試験では差し替える。
pub trait Inspect {
    /// Unix の権限（`st_mode` の下の 12 ビット）。symlink はたどる。ないものと読めないものは
    /// `None`（調べない）。
    fn mode(&self, path: &Path) -> Option<u32>;
    /// 持ち主の uid。symlink はたどらない（フォルダの中にある項目そのものの持ち主）。
    fn owner(&self, path: &Path) -> Option<u32>;
    /// symlink を全部たどった本当の場所（[`std::fs::canonicalize`]）。ないものは `None`。
    fn real_path(&self, path: &Path) -> Option<PathBuf>;
    /// サービスを動かしている利用者（実効 uid）。
    fn me(&self) -> Option<u32>;
}

/// 本物のファイルシステムを読む。
pub struct SystemFs;

impl Inspect for SystemFs {
    fn mode(&self, path: &Path) -> Option<u32> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(path)
                .ok()
                .map(|meta| meta.permissions().mode() & 0o7777)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            None
        }
    }

    fn owner(&self, path: &Path) -> Option<u32> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(path).ok().map(|meta| meta.uid())
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            None
        }
    }

    fn real_path(&self, path: &Path) -> Option<PathBuf> {
        std::fs::canonicalize(path).ok()
    }

    fn me(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            Some(rustix::process::geteuid().as_raw())
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

/// だれでも書ける。
const OTHERS_WRITE: u32 = 0o002;
/// sticky bit。だれでも書けるフォルダでも、ほかの利用者は自分のものでない項目を消せず、名前を変えられない。
const STICKY: u32 = 0o1000;

/// 本物のファイルの権限で調べる。API のトークンのファイルも読んでみて、読めなければ断る
/// （[`crate::ApiToken::from_file`] と同じ決まり。起動のときは、待ち受けを始める前に分かる）。
pub fn examine(config: &FileConfig, config_path: &Path) -> Vec<Finding> {
    let mut findings = examine_with(config, config_path, &SystemFs);
    if let Some(path) = &config.api_token_file
        && let Err(error) = crate::ApiToken::from_file(path)
    {
        findings.push(Finding::refuse(format!(
            "api_token_file を使えない: {error}"
        )));
    }
    check_hook_names(config, &mut findings);
    findings
}

/// 手元の clone の `.deck/hooks.json`（#94）に、Deck の知らない名前（`pre-merge` など）があれば、動かさない
/// ことと Deck での受け持ちを1行ずつ注意する。
fn check_hook_names(config: &FileConfig, findings: &mut Vec<Finding>) {
    for (name, clone) in &config.repos {
        if let Ok(Some(declared)) = crate::workspace::hooks::declared(clone) {
            for line in crate::workspace::hooks::unknown_lines(&declared.hooks) {
                findings.push(Finding::warn(format!("{name}: {line}")));
            }
        }
    }
}

/// 設定と、ファイルシステムを読むもの（[`SystemFs`] か、試験用の差し替え）から調べる。
pub fn examine_with(config: &FileConfig, config_path: &Path, fs: &dyn Inspect) -> Vec<Finding> {
    let mut findings = Vec::new();
    check_open_bind(config, &mut findings);
    check_paths(config, config_path, fs, &mut findings);
    check_permission_modes(config, &mut findings);
    check_host_names(config, &mut findings);
    check_tailscale_identity(config, &mut findings);
    check_old_orca(config, &mut findings);
    findings
}

/// 古い Orca の窓の設定。窓はなくなったので、`program` と `allow` は何も変えない。
fn check_old_orca(config: &FileConfig, findings: &mut Vec<Finding>) {
    if config.orca.as_ref().is_some_and(|orca| orca.has_unused()) {
        findings.push(Finding::warn(
            "orca の program と allow はもう使わない（Orca の窓はなくなった）。除く範囲は \
             exclude_dirs と exclude_bots に書く"
                .into(),
        ));
    }
}

/// Tailscale Serve の利用者の見出しで通す設定（#148）の組み合わせ。見出しを信じるのは確かに loopback の
/// 相手からの要求だけ（[`crate::TailscaleIdentity::allows`]）なので断りはしないが、効かない・届き方が
/// 想定と違う組み合わせには注意を出す。deckctl の本番は版の設定の `bind` を loopback にするので、入口の
/// 待ち受けはここでは見ない（入口は loopback の外の待ち受けで受けた相手を PROXY の行で伝え、その要求の
/// 見出しは信じない）。
fn check_tailscale_identity(config: &FileConfig, findings: &mut Vec<Finding>) {
    let Some(identity) = &config.tailscale_identity else {
        return;
    };
    if !identity.enabled() {
        return;
    }
    if config.api_token_file.is_none() {
        findings.push(Finding::warn(
            "tailscale_identity を書いたが api_token_file がない。トークンがなければ API に認証は\
             かからないので、見出しで通す設定は何も変えない"
                .into(),
        ));
    }
    let open: Vec<String> = config
        .bind
        .iter()
        .filter(|bind| !bind.ip().is_loopback())
        .map(ToString::to_string)
        .collect();
    if !open.is_empty() {
        findings.push(Finding::warn(format!(
            "tailscale_identity を書いたのに {} でも待ち受ける。そこへ直接届いた要求の\
             Tailscale-User-Login は信じず、トークンで確かめる。Tailscale Serve を使うなら bind は\
             127.0.0.1 だけにし、tailnet へは tailscale serve で出す（docs/security.md の「Tailscale Serve の利用者で\
             認証する」）",
            open.join("・")
        )));
    }
}

/// loopback の外で待ち受けるのに、API のトークンがない。100.64.0.0/10 は CGNAT と共用で、
/// サービスはそのアドレスが Tailscale のものかを確かめないので、届く相手がだれでも読み書きできる。
/// loopback だけならトークンなしでもよい（開発用）。
fn check_open_bind(config: &FileConfig, findings: &mut Vec<Finding>) {
    if config.api_token_file.is_some() {
        return;
    }
    let open: Vec<String> = config
        .bind
        .iter()
        .filter(|bind| !bind.ip().is_loopback())
        .map(ToString::to_string)
        .collect();
    if !open.is_empty() {
        findings.push(Finding::refuse(format!(
            "{} で待ち受けるのに api_token_file がない。100.64.0.0/10 は CGNAT と共用で、サービスは \
             Tailscale のアドレスかを確かめないので、届く相手がだれでも API を読み書きできる。\
             api_token_file を書くか（docs/security.md の「セキュリティの前提と API のトークン」）、bind を \
             127.0.0.1 だけにする",
            open.join("・")
        )));
    }
}

/// 設定ファイル・data_dir・API のトークンのフォルダの権限。
fn check_paths(
    config: &FileConfig,
    config_path: &Path,
    fs: &dyn Inspect,
    findings: &mut Vec<Finding>,
) {
    // だれでも書ける場所は、ほかの利用者が設定・データ・トークンを差し替えられる。
    if fs
        .mode(config_path)
        .is_some_and(|mode| mode & OTHERS_WRITE != 0)
    {
        findings.push(Finding::refuse(format!(
            "設定ファイル {} はだれでも書ける。ほかの利用者が中身を差し替えられるので、\
             chmod o-w {} にする",
            config_path.display(),
            config_path.display()
        )));
    }
    check_folder_of(
        fs,
        config_path,
        ("設定ファイルのフォルダ", "設定ファイルのリンク先のフォルダ"),
        findings,
    );
    if let Some(mode) = fs.mode(&config.data_dir)
        && mode & OTHERS_WRITE != 0
    {
        let data_dir = config.data_dir.display();
        findings.push(Finding::refuse(if mode & STICKY != 0 {
            // /tmp のような共用のフォルダの権限を変えると、ほかのプログラムが壊れる。
            format!(
                "data_dir {data_dir} はだれでも書ける共用のフォルダ（sticky bit 付き。/tmp など）。\
                 ほかの利用者が保存先や鍵のファイルを先に置けるので、本人だけが書ける別のフォルダを \
                 data_dir にする（共用のフォルダの権限は変えない）"
            )
        } else {
            format!(
                "data_dir {data_dir} はだれでも書ける。ほかの利用者が中身を差し替えられるので、\
                 chmod o-w {data_dir} にする"
            )
        }));
    }
    if let Some(token) = &config.api_token_file {
        check_folder_of(
            fs,
            token,
            (
                "api_token_file のフォルダ",
                "api_token_file のリンク先のフォルダ",
            ),
            findings,
        );
    }

    // data_dir には保存先（deck.sqlite3）、クラウド接続のトークンのハッシュ、端末の SSH の鍵などを置く。
    if let Some(mode) = fs.mode(&config.data_dir)
        && mode & OTHERS_WRITE == 0
        && mode & 0o077 != 0
    {
        findings.push(Finding::warn(format!(
            "data_dir {} に本人以外も入れる（権限 {mode:o}）。保存先や鍵を置くので、chmod 700 {} にする",
            config.data_dir.display(),
            config.data_dir.display()
        )));
    }

    // 設定ファイルにじかに書く秘密は、ntfy の topic だけ（トークン類はファイルの場所だけを書く）。
    // token_file のない topic は、名前を知っていればだれでも読めるので、名前が合言葉になる。
    let ntfy_secret = config
        .ntfy
        .as_ref()
        .is_some_and(|ntfy| ntfy.token_file.is_none());
    if ntfy_secret && fs.mode(config_path).is_some_and(|mode| mode & 0o004 != 0) {
        findings.push(Finding::warn(format!(
            "設定ファイル {} をだれでも読め、鍵のない ntfy の topic が書いてある。topic を知れば通知を\
             読めるので、chmod o-r {} にするか、ntfy の token_file で topic に鍵をかける",
            config_path.display(),
            config_path.display()
        )));
    }
}

/// ファイルを置いたフォルダがだれでも書けないか。symlink なら、リンクを置いたフォルダと、たどった先の
/// 本当のフォルダの両方を見る（どちらで差し替えられても同じ）。`names` は（リンクのフォルダ、リンク先の
/// フォルダ）の呼び名。
fn check_folder_of(
    fs: &dyn Inspect,
    file: &Path,
    names: (&str, &str),
    findings: &mut Vec<Finding>,
) {
    let folder = parent_of(file);
    let mut places = vec![(names.0, folder.clone(), file.to_path_buf())];
    if let Some(real) = fs.real_path(file) {
        let real_folder = parent_of(&real);
        // リンクでなければ同じフォルダなので、2回は見ない（相対パスの `.` も本当の場所にそろえて比べる）。
        if fs.real_path(&folder).unwrap_or(folder) != real_folder {
            places.push((names.1, real_folder, real));
        }
    }
    for (name, folder, entry) in places {
        let Some(mode) = fs.mode(&folder) else {
            continue;
        };
        if mode & OTHERS_WRITE == 0 {
            continue;
        }
        if mode & STICKY == 0 {
            findings.push(Finding::refuse(format!(
                "{name} {} はだれでも書ける。ほかの利用者が中身を差し替えられるので、chmod o-w {} にする",
                folder.display(),
                folder.display()
            )));
            continue;
        }
        // sticky bit のフォルダ（/tmp など）では、ほかの利用者は自分のものでない項目を消せず、
        // 名前を変えられない。中の項目の持ち主がサービスを動かす利用者か root なら差し替えられない。
        let trusted = fs
            .owner(&entry)
            .is_some_and(|uid| uid == 0 || Some(uid) == fs.me());
        if !trusted {
            // 共用のフォルダの権限を変えると、ほかのプログラムが壊れるので、ファイルを移すように言う。
            findings.push(Finding::refuse(format!(
                "{name} {} はだれでも書ける共用のフォルダ（sticky bit 付き）で、{} の持ち主がサービスを\
                 動かす利用者でも root でもない（または読めない）。ほかの利用者が置いたものを使ってしまう\
                 ので、{} を本人だけが書けるフォルダへ移す（共用のフォルダの権限は変えない）",
                folder.display(),
                entry.display(),
                entry.display()
            )));
        }
    }
}

/// パスのフォルダ。`config.json` のようにフォルダのない相対パスは今のフォルダ。
fn parent_of(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// 何も聞かない権限のモード。
fn check_permission_modes(config: &FileConfig, findings: &mut Vec<Finding>) {
    if config.work_permission_mode.as_deref() == Some("bypassPermissions") {
        findings.push(Finding::warn(
            "work_permission_mode が bypassPermissions なので、作業用のセッションは作業フォルダの外への\
             操作も含めて何も聞かずに動く。省くか auto にすると、危ない操作だけを止める"
                .into(),
        ));
    }
    // risk_policy の auto は、CLI が毎回聞くモードでだけ効かせる（deck-agent の RiskPolicy::action_in）。
    let mode = config
        .work_permission_mode
        .as_deref()
        .unwrap_or(crate::DEFAULT_WORK_PERMISSION_MODE);
    let has_auto = config
        .risk_policy
        .as_ref()
        .is_some_and(|policy| policy.has_auto());
    if has_auto && !deck_agent::auto_allowed_in(Some(mode)) {
        findings.push(Finding::warn(format!(
            "risk_policy に auto があるが、work_permission_mode が {mode}（省くと auto）なので、auto は効かず\
             聞く（ask）として扱う。auto を使うなら work_permission_mode を {} にする",
            deck_agent::AUTO_PERMISSION_MODES.join(" か ")
        )));
    }
}

/// `host_names` は名前が完全に一致したときだけ許すので、`*` などはワイルドカードとして効かない。
/// 空の名前は `Host` が空の要求に当たる。要求の `Host` はポートを外してから比べるので、ポート（`:`）や
/// スキーム・パス（`/`）を付けた名前も一致しない。
fn check_host_names(config: &FileConfig, findings: &mut Vec<Finding>) {
    for name in &config.host_names {
        if name.trim().is_empty() || name.contains(['*', '?']) || name.contains(char::is_whitespace)
        {
            findings.push(Finding::warn(format!(
                "host_names の {name:?} は名前として効かない（ワイルドカードは使えず、完全に一致した名前\
                 だけを許す）。消すか、実際の名前を1つずつ書く"
            )));
        } else if name.contains([':', '/']) {
            findings.push(Finding::warn(format!(
                "host_names の {name:?} は名前として効かない（要求の Host はポートを外して比べるので、\
                 ポートやスキーム・パスを付けた名前は一致しない）。deck.tail1.ts.net のように名前だけを書く"
            )));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const BASE: &str = r#"{
        "bind": ["127.0.0.1:18767"],
        "data_dir": "/data",
        "host_id": "h",
        "worktree_root": "/w",
        "projects": []
    }"#;

    /// `BASE` の欄を足すか上書きした設定。
    fn config(extra: serde_json::Value) -> FileConfig {
        let mut value: serde_json::Value = serde_json::from_str(BASE).unwrap();
        for (key, field) in extra.as_object().unwrap() {
            value[key] = field.clone();
        }
        FileConfig::parse(&value.to_string()).unwrap()
    }

    /// サービスを動かす利用者の uid（差し替えの読み取り）。
    const ME: u32 = 1000;

    /// 決めたパスだけに権限・持ち主・リンクがある、差し替えの読み取り。リンクでないパスの本当の場所は
    /// そのパス。
    #[derive(Default)]
    struct FakeFs {
        modes: BTreeMap<PathBuf, u32>,
        owners: BTreeMap<PathBuf, u32>,
        links: BTreeMap<PathBuf, PathBuf>,
    }

    impl FakeFs {
        fn owned(mut self, path: &str, uid: u32) -> Self {
            self.owners.insert(PathBuf::from(path), uid);
            self
        }

        fn linked(mut self, path: &str, target: &str) -> Self {
            self.links
                .insert(PathBuf::from(path), PathBuf::from(target));
            self
        }
    }

    impl Inspect for FakeFs {
        fn mode(&self, path: &Path) -> Option<u32> {
            self.modes.get(path).copied()
        }

        fn owner(&self, path: &Path) -> Option<u32> {
            self.owners.get(path).copied()
        }

        fn real_path(&self, path: &Path) -> Option<PathBuf> {
            Some(self.links.get(path).cloned().unwrap_or(path.to_path_buf()))
        }

        fn me(&self) -> Option<u32> {
            Some(ME)
        }
    }

    fn modes(list: &[(&str, u32)]) -> FakeFs {
        FakeFs {
            modes: list
                .iter()
                .map(|(path, mode)| (PathBuf::from(path), *mode))
                .collect(),
            ..FakeFs::default()
        }
    }

    fn none() -> FakeFs {
        FakeFs::default()
    }

    fn levels(findings: &[Finding]) -> Vec<Level> {
        findings.iter().map(|finding| finding.level).collect()
    }

    #[test]
    fn tailscale_identity_warns_about_open_binds_and_a_missing_token() {
        let with = |extra: serde_json::Value| {
            let findings = examine_with(&config(extra), Path::new("/etc/deck.json"), &none());
            levels(&findings)
        };
        let logins = serde_json::json!({"allowed_logins": ["alice@example.com"]});
        // 書かない・空の一覧は何も言わない。
        assert_eq!(with(serde_json::json!({})), []);
        assert_eq!(
            with(serde_json::json!({"tailscale_identity": {"allowed_logins": []}})),
            []
        );
        // トークンがなければ効かない。
        assert_eq!(
            with(serde_json::json!({"tailscale_identity": logins})),
            [Level::Warn]
        );
        assert_eq!(
            with(serde_json::json!({
                "tailscale_identity": logins, "api_token_file": "/etc/deck/token"
            })),
            []
        );
        // loopback の外でも待ち受けるなら注意する。
        let findings = examine_with(
            &config(serde_json::json!({
                "tailscale_identity": logins, "api_token_file": "/etc/deck/token",
                "bind": ["127.0.0.1:1", "100.64.1.2:18767"]
            })),
            Path::new("/etc/deck.json"),
            &none(),
        );
        assert_eq!(levels(&findings), [Level::Warn]);
        assert!(findings[0].message.contains("100.64.1.2:18767"));
        // 文の途中に、行の続きの書き方を間違えた空白が入っていない。
        let no_token = examine_with(
            &config(serde_json::json!({"tailscale_identity": logins})),
            Path::new("/etc/deck.json"),
            &none(),
        );
        for finding in findings.iter().chain(&no_token) {
            assert!(!finding.message.contains("  "), "{:?}", finding.message);
        }
    }

    #[test]
    fn old_orca_window_settings_warn() {
        let with = |extra: serde_json::Value| {
            levels(&examine_with(
                &config(extra),
                Path::new("/etc/deck.json"),
                &none(),
            ))
        };
        assert_eq!(
            with(serde_json::json!({"orca": {"exclude": ["/x"], "exclude_bots": ["b"]}})),
            []
        );
        assert_eq!(
            with(serde_json::json!({"orca": {"program": "/opt/orca"}})),
            [Level::Warn]
        );
    }

    #[test]
    fn tailnet_bind_without_token_is_refused() {
        let open = config(serde_json::json!({"bind": ["127.0.0.1:1", "100.64.1.2:18767"]}));
        let findings = examine_with(&open, Path::new("/etc/deck.json"), &none());
        assert_eq!(levels(&findings), [Level::Refuse]);
        assert!(findings[0].message.contains("100.64.1.2:18767"));
        assert!(findings[0].message.contains("api_token_file"));
        assert!(has_refusal(&findings));

        // トークンがあれば通す。
        let with_token = config(serde_json::json!({
            "bind": ["100.64.1.2:18767"],
            "api_token_file": "/secret/token"
        }));
        assert!(examine_with(&with_token, Path::new("/etc/deck.json"), &none()).is_empty());

        // loopback だけならトークンなしでもよい（開発用）。
        let local = config(serde_json::json!({"bind": ["127.0.0.1:18767", "[::1]:18767"]}));
        assert!(examine_with(&local, Path::new("/etc/deck.json"), &none()).is_empty());
    }

    #[test]
    fn world_writable_places_are_refused() {
        let with_token = config(serde_json::json!({"api_token_file": "/secret/token"}));
        let safe = modes(&[
            ("/etc/deck.json", 0o644),
            ("/etc", 0o755),
            ("/data", 0o700),
            ("/secret", 0o700),
        ]);
        assert!(examine_with(&with_token, Path::new("/etc/deck.json"), &safe).is_empty());

        for (path, name) in [
            ("/etc/deck.json", "設定ファイル /etc/deck.json"),
            ("/etc", "設定ファイルのフォルダ /etc"),
            ("/data", "data_dir /data"),
            ("/secret", "api_token_file のフォルダ /secret"),
        ] {
            let mut list = vec![
                ("/etc/deck.json", 0o644),
                ("/etc", 0o755),
                ("/data", 0o700),
                ("/secret", 0o700),
            ];
            for entry in &mut list {
                if entry.0 == path {
                    entry.1 = if path == "/etc/deck.json" {
                        0o666
                    } else {
                        0o777
                    };
                }
            }
            let findings = examine_with(&with_token, Path::new("/etc/deck.json"), &modes(&list));
            assert_eq!(levels(&findings), [Level::Refuse], "{path}: {findings:?}");
            assert!(findings[0].message.starts_with(name), "{findings:?}");
        }
    }

    #[test]
    fn relative_config_path_checks_the_current_folder() {
        let findings = examine_with(
            &config(serde_json::json!({})),
            Path::new("config.json"),
            &modes(&[(".", 0o777)]),
        );
        assert_eq!(levels(&findings), [Level::Refuse]);
        assert!(findings[0].message.contains("設定ファイルのフォルダ ."));
    }

    #[test]
    fn data_dir_open_to_others_is_warned() {
        let plain = config(serde_json::json!({}));
        let path = Path::new("/etc/deck.json");
        for mode in [0o755, 0o750, 0o710] {
            let findings = examine_with(&plain, path, &modes(&[("/data", mode)]));
            assert_eq!(levels(&findings), [Level::Warn], "{mode:o}");
            assert!(findings[0].message.contains("chmod 700 /data"));
        }
        assert!(examine_with(&plain, path, &modes(&[("/data", 0o700)])).is_empty());
        // だれでも書けるときは断るだけで、注意を重ねない。
        assert_eq!(
            levels(&examine_with(&plain, path, &modes(&[("/data", 0o777)]))),
            [Level::Refuse]
        );
    }

    #[test]
    fn readable_config_with_open_ntfy_topic_is_warned() {
        let path = Path::new("/etc/deck.json");
        let readable = modes(&[("/etc/deck.json", 0o644)]);
        let open_topic = config(serde_json::json!({"ntfy": {"topic": "secret-topic"}}));
        let findings = examine_with(&open_topic, path, &readable);
        assert_eq!(levels(&findings), [Level::Warn]);
        assert!(findings[0].message.contains("ntfy"));

        // 本人だけが読めるか、topic に鍵があれば言わない。
        let private = modes(&[("/etc/deck.json", 0o600)]);
        assert!(examine_with(&open_topic, path, &private).is_empty());
        let locked = config(serde_json::json!({
            "ntfy": {"topic": "t", "token_file": "/secret/ntfy"}
        }));
        assert!(examine_with(&locked, path, &readable).is_empty());
        // ntfy がなければ、設定に秘密はない。
        assert!(examine_with(&config(serde_json::json!({})), path, &readable).is_empty());
    }

    #[test]
    fn bypass_permissions_is_warned() {
        let path = Path::new("/etc/deck.json");
        let bypass = config(serde_json::json!({"work_permission_mode": "bypassPermissions"}));
        let findings = examine_with(&bypass, path, &none());
        assert_eq!(levels(&findings), [Level::Warn]);
        assert!(findings[0].message.contains("bypassPermissions"));
        for mode in ["auto", "default", "acceptEdits"] {
            let other = config(serde_json::json!({"work_permission_mode": mode}));
            assert!(examine_with(&other, path, &none()).is_empty(), "{mode}");
        }
        // 窓口のモードは何も聞かずに通すものを書けない。
        for mode in crate::DUET_PERMISSION_MODES {
            let duet = config(serde_json::json!({"duet_gateway": {"permission_mode": mode}}));
            assert!(examine_with(&duet, path, &none()).is_empty(), "{mode}");
        }
    }

    #[test]
    fn risk_policy_auto_without_an_asking_mode_is_warned() {
        let path = Path::new("/etc/deck.json");
        let policy = serde_json::json!({"read": "auto"});
        // 省いた work_permission_mode は auto なので、効かない。
        for value in [
            serde_json::json!({"risk_policy": policy}),
            serde_json::json!({"risk_policy": policy, "work_permission_mode": "auto"}),
        ] {
            let findings = examine_with(&config(value.clone()), path, &none());
            assert_eq!(levels(&findings), [Level::Warn], "{value}");
            assert!(findings[0].message.contains("risk_policy"), "{value}");
        }
        let bypass = config(
            serde_json::json!({"risk_policy": policy, "work_permission_mode": "bypassPermissions"}),
        );
        assert_eq!(
            levels(&examine_with(&bypass, path, &none())),
            [Level::Warn, Level::Warn]
        );
        for mode in ["default", "acceptEdits"] {
            let ok =
                config(serde_json::json!({"risk_policy": policy, "work_permission_mode": mode}));
            assert!(examine_with(&ok, path, &none()).is_empty(), "{mode}");
        }
        // auto のない設定は注意しない。
        let ask =
            config(serde_json::json!({"risk_policy": {"read": "ask", "irreversible": "deny"}}));
        assert!(examine_with(&ask, path, &none()).is_empty());
    }

    #[test]
    fn wildcard_host_names_are_warned() {
        let path = Path::new("/etc/deck.json");
        for name in ["*", "*.ts.net", "", " ", "deck server"] {
            let wild = config(serde_json::json!({"host_names": [name]}));
            let findings = examine_with(&wild, path, &none());
            assert_eq!(levels(&findings), [Level::Warn], "{name:?}");
        }
        let plain = config(serde_json::json!({"host_names": ["deck-server", "deck.tail1.ts.net"]}));
        assert!(examine_with(&plain, path, &none()).is_empty());
    }

    #[test]
    fn host_names_with_port_or_scheme_are_warned() {
        let path = Path::new("/etc/deck.json");
        for name in [
            "deck-server:18767",
            "https://deck.tail1.ts.net",
            "deck.tail1.ts.net/",
        ] {
            let named = config(serde_json::json!({"host_names": [name]}));
            let findings = examine_with(&named, path, &none());
            assert_eq!(levels(&findings), [Level::Warn], "{name:?}");
            assert!(findings[0].message.contains("ポート"), "{findings:?}");
        }
    }

    #[test]
    fn sticky_shared_folder_is_not_chmodded() {
        let path = Path::new("/tmp/deck.json");
        let plain = config(serde_json::json!({}));
        // 中のファイルが本人か root のものなら、ほかの利用者は差し替えられないので断らない。
        for uid in [ME, 0] {
            let fs =
                modes(&[("/tmp", 0o1777), ("/tmp/deck.json", 0o600)]).owned("/tmp/deck.json", uid);
            assert!(examine_with(&plain, path, &fs).is_empty(), "{uid}");
        }
        // ほかの利用者のもの（または持ち主が読めない）なら断るが、共用のフォルダの chmod は勧めない。
        for fs in [
            modes(&[("/tmp", 0o1777)]).owned("/tmp/deck.json", 1001),
            modes(&[("/tmp", 0o1777)]),
        ] {
            let findings = examine_with(&plain, path, &fs);
            assert_eq!(levels(&findings), [Level::Refuse], "{findings:?}");
            assert!(findings[0].message.contains("移す"), "{findings:?}");
            assert!(!findings[0].message.contains("chmod"), "{findings:?}");
        }
        // sticky bit のない、だれでも書けるフォルダは今までどおり chmod o-w を勧める。
        let open = modes(&[("/tmp", 0o777)]).owned("/tmp/deck.json", ME);
        let findings = examine_with(&plain, path, &open);
        assert_eq!(levels(&findings), [Level::Refuse]);
        assert!(findings[0].message.contains("chmod o-w /tmp"));

        // data_dir が共用のフォルダなら、別のフォルダにするように言う。
        let shared = config(serde_json::json!({"data_dir": "/tmp"}));
        let findings = examine_with(
            &shared,
            Path::new("/etc/deck.json"),
            &modes(&[("/tmp", 0o1777)]),
        );
        assert_eq!(levels(&findings), [Level::Refuse]);
        assert!(!findings[0].message.contains("chmod"), "{findings:?}");
    }

    #[test]
    fn symlink_target_folder_is_checked() {
        let with_token = config(serde_json::json!({"api_token_file": "/secret/token"}));
        let path = Path::new("/etc/deck.json");
        // リンクを置いたフォルダは本人だけでも、リンク先のフォルダがだれでも書ければ断る。
        let fs =
            modes(&[("/secret", 0o700), ("/open", 0o777)]).linked("/secret/token", "/open/token");
        let findings = examine_with(&with_token, path, &fs);
        assert_eq!(levels(&findings), [Level::Refuse]);
        assert!(
            findings[0]
                .message
                .starts_with("api_token_file のリンク先のフォルダ /open"),
            "{findings:?}"
        );
        // リンクを置いたフォルダも今までどおり見る。
        let fs =
            modes(&[("/secret", 0o777), ("/safe", 0o700)]).linked("/secret/token", "/safe/token");
        let findings = examine_with(&with_token, path, &fs);
        assert_eq!(levels(&findings), [Level::Refuse]);
        assert!(
            findings[0]
                .message
                .starts_with("api_token_file のフォルダ /secret")
        );
        // 設定ファイルも同じ。
        let fs =
            modes(&[("/etc", 0o755), ("/open", 0o777)]).linked("/etc/deck.json", "/open/deck.json");
        let findings = examine_with(&config(serde_json::json!({})), path, &fs);
        assert_eq!(levels(&findings), [Level::Refuse]);
        assert!(
            findings[0]
                .message
                .starts_with("設定ファイルのリンク先のフォルダ /open")
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_permissions_are_read() {
        use std::os::unix::fs::PermissionsExt;
        let set = |path: &Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let secret = root.path().join("secret");
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&secret).unwrap();
        let token = secret.join("token");
        std::fs::write(&token, "a".repeat(64)).unwrap();
        set(&token, 0o600);
        set(&secret, 0o700);
        set(&data, 0o700);
        let config_path = root.path().join("config.json");
        let text = serde_json::json!({
            "bind": ["100.64.1.2:18767"],
            "data_dir": data,
            "api_token_file": token,
            "host_id": "h",
            "worktree_root": "/w",
            "projects": []
        })
        .to_string();
        std::fs::write(&config_path, &text).unwrap();
        set(&config_path, 0o600);
        let loaded = FileConfig::load(&config_path).unwrap();
        assert_eq!(examine(&loaded, &config_path), []);

        set(&data, 0o755);
        assert_eq!(levels(&examine(&loaded, &config_path)), [Level::Warn]);
        set(&data, 0o777);
        assert_eq!(levels(&examine(&loaded, &config_path)), [Level::Refuse]);
        set(&data, 0o700);

        set(&secret, 0o777);
        assert_eq!(levels(&examine(&loaded, &config_path)), [Level::Refuse]);
        set(&secret, 0o700);

        set(&config_path, 0o666);
        assert_eq!(levels(&examine(&loaded, &config_path)), [Level::Refuse]);
        set(&config_path, 0o600);

        // トークンのファイルをほかの利用者が読めると、ApiToken::from_file と同じく断る。
        set(&token, 0o644);
        let findings = examine(&loaded, &config_path);
        assert_eq!(levels(&findings), [Level::Refuse]);
        assert!(findings[0].message.contains("chmod 600"));
        set(&token, 0o600);

        // sticky bit の共用のフォルダ（/tmp のような 1777）に本人のファイルを置くのは断らない。
        let shared = root.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        set(&shared, 0o1777);
        let shared_config = shared.join("config.json");
        std::fs::write(&shared_config, &text).unwrap();
        set(&shared_config, 0o600);
        assert_eq!(examine(&loaded, &shared_config), []);

        // symlink の api_token_file は、リンク先のフォルダ（だれでも書ける 0777）も見る。
        let open = root.path().join("open");
        std::fs::create_dir(&open).unwrap();
        let real_token = open.join("token");
        std::fs::write(&real_token, "b".repeat(64)).unwrap();
        set(&real_token, 0o600);
        set(&open, 0o777);
        let link = secret.join("link");
        std::os::unix::fs::symlink(&real_token, &link).unwrap();
        let mut linked = loaded.clone();
        linked.api_token_file = Some(link);
        let findings = examine(&linked, &config_path);
        assert_eq!(levels(&findings), [Level::Refuse], "{findings:?}");
        assert!(
            findings[0].message.contains("リンク先のフォルダ"),
            "{findings:?}"
        );

        // ないフォルダ（これから作る data_dir）は調べない。
        std::fs::remove_dir(&data).unwrap();
        assert_eq!(examine(&loaded, &config_path), []);
    }
    #[test]
    fn unknown_hook_names_in_a_clone_are_one_warning_each() {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("r");
        std::fs::create_dir_all(clone.join(".deck")).unwrap();
        std::fs::write(
            clone.join(crate::workspace::hooks::HOOKS_FILE),
            r#"{"setup": ["true"], "pre-merge": ["cargo test"]}"#,
        )
        .unwrap();
        let loaded = config(serde_json::json!({ "repos": { "o/r": clone } }));
        let findings: Vec<_> = examine(&loaded, &dir.path().join("c.json"))
            .into_iter()
            .filter(|f| f.message.contains("hooks.json"))
            .collect();
        assert_eq!(levels(&findings), [Level::Warn]);
        assert!(findings[0].message.starts_with("o/r: "), "{}", findings[0]);
        assert!(findings[0].message.contains("pre-merge") && findings[0].message.contains("CI"));
    }
}
