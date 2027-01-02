//! 企画ごとの Claude のアカウント（#646、docs/claude-accounts.md）。
//!
//! 設定の隣の `claude-accounts.json` で企画にアカウントを書くと、その企画の作業セッションだけを、
//! そのアカウントのフォルダ（`CLAUDE_CONFIG_DIR`）で起こす。統括 bot・全体の bot・独立レビューは
//! 今までどおり。起こす前にその端末でフォルダがありログインできているかを確かめ、だめなら始めずに
//! 判断待ちを出す（黙って既定のアカウントには回さない）。直れば判断待ちは閉じ、止めていた作業は次の
//! 見回りで始まる。
//!
//! 企画とアカウントの対応は、画面と API でも選べる（`<data_dir>/claude-account-choices.json` に残し、
//! ファイルの対応より先に使う）。再開と fork は、そのセッションの起動の記録に残った名前で起こす
//! （会話の記録はそのアカウントのフォルダにあるため）。
//!
//! ファイルに順番（`order`）を書くと、アカウントを決めていない企画の新しい作業セッションを、順番の中で
//! 今使える先頭のアカウントで起こす（#683）。書かなければ今までどおり。
//!
//! 動いているセッションから届いた利用枠の知らせは、アカウントを書いていなくても残す（`limits.rs`、#1223）。

pub(super) mod limits;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use deck_agent::{
    ClaudeAccount, LimitSeen, LimitSignal, LoginCheck, LoginState, RateLimit, RemoteHost, StartedBy,
};
use deck_api::*;
use deck_store::{StoreError, StoredState};

use serde::{Deserialize, Serialize};

use crate::config::AccountSlot;

use self::limits::{AccountLimits, LimitPhase, TRY_EVERY_SECS, blocking, first_usable};
use super::bot_control::fenced;
use super::{
    MAX_PAGE, Service, api_error, attention_timeout, check_target, conflict, invalid, lock,
    project_of,
};

/// 企画のアカウントを使えないときに Deck が出す判断待ちの ID の頭。ID は
/// `claude-account:<企画>:<アカウント>:<端末>:<理由の印>:<開いた時刻>`（どれも `:` を含まない）。
pub(crate) const ACCOUNT_ASK_PREFIX: &str = "claude-account:";

/// 企画のアカウントを使えないので開始を断ったときの、理由の頭。
const REFUSAL_HEAD: &str = "企画の Claude アカウントを使えないので、作業セッションを始めない：";
/// アカウント（順番を使う企画では、そのどれも）の利用枠が切れていて、戻れば始められるときの、理由の頭。続けて、いちばん早く戻る
/// 時刻と `）` を書く（[`limit_refusal_until`] が読む）。
const LIMIT_HEAD: &str = "Claude の利用枠が戻るまで、作業セッションを始めない（戻るのは ";

/// 確かめられたことを覚えておく秒数（その間は同じ端末・フォルダを確かめ直さない）。
const READY_FOR_SECS: i64 = 600;
/// 使えなかったことを覚えておく秒数（見回りのたびに `claude` や SSH を呼ばない）。
const REFUSED_FOR_SECS: i64 = 60;

/// ログインし直してもらうときの文。
const LOGIN_HOW: &str = "その端末で次の命令を1回実行してログインしてください：";
/// 設定のファイルを直してもらうときの文。
const WRITE_HOW: &str =
    "claude-accounts.json に、この端末で使うフォルダを書いて Deck を再起動してください。";
/// 確かめられなかったときの文。
const CHECK_HOW: &str = "その端末に入れるか、そこで claude が動くかを確かめてください。";
/// 画面で選んだアカウントが今のファイルにないときの文。
const CHOOSE_HOW: &str = "企画の設定で Claude のアカウントを選び直すか、claude-accounts.json に書いて Deck を再起動してください。";
/// セッションに残ったアカウントで起こせなかったときの、理由の頭（再開・fork）。
const SESSION_REFUSAL_HEAD: &str = "このセッションを起こした Claude アカウントを使えないので、";

/// 企画のアカウントを使えないので開始を断ったときの理由か。
pub(crate) fn is_account_refusal(message: &str) -> bool {
    message.starts_with(REFUSAL_HEAD) || message.starts_with(LIMIT_HEAD)
}

/// 利用枠が戻るのを待てば始められる断りなら、いちばん早く戻る時刻。
pub(super) fn limit_refusal_until(message: &str) -> Option<Timestamp> {
    let (until, _) = message.strip_prefix(LIMIT_HEAD)?.split_once('）')?;
    Timestamp::parse_rfc3339(until).ok()
}

/// 企画のアカウントを使えない判断待ちか。
pub(crate) fn is_account_ask(id: &AttentionId) -> bool {
    id.0.starts_with(ACCOUNT_ASK_PREFIX)
}

/// 利用枠の戻りを待つ作業が、断られたときに使おうとしたアカウント（枠切れの記録での名前）とモデル。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UsageSeat {
    pub(super) login: String,
    pub(super) model: String,
    /// 知らされた戻る時刻。
    pub(super) back_at: Option<Timestamp>,
}

/// 読んだ設定と、ログインの確かめ方と、画面で選んだ対応。
pub(super) struct AccountsUse {
    /// 窓口の `read_session` の守り（service/cloud/gateway.rs）も、企画のアカウントを引く。
    pub(super) accounts: crate::ClaudeAccounts,
    check: Arc<dyn LoginCheck>,
    /// 画面と API で選んだ対応。`None` は「既定のログイン」を選んだ（ファイルの対応も使わない）。
    choices: Mutex<BTreeMap<ProjectId, Option<String>>>,
    /// 選んだ対応を残すファイル。`None` は残さない（試験）。
    file: Option<PathBuf>,
    /// 選んだ対応のファイルを読めなかった（壊れている）。上書きで消さないよう、選び直しは断る。
    broken: bool,
    /// ファイルの項目を読み飛ばした企画と、その項目。何を選んだか分からないので、選び直すまで順番（#683）を
    /// 使わない。項目は、ほかの企画を選び直したときにそのまま書き戻す。
    skipped: Mutex<BTreeMap<ProjectId, serde_json::Value>>,
}

impl AccountsUse {
    fn choices(&self) -> std::sync::MutexGuard<'_, BTreeMap<ProjectId, Option<String>>> {
        lock(&self.choices)
    }

    /// 企画の今のアカウントの名前と、その出どころ。画面の選択をファイルの対応より先に使う。どちらも
    /// なければ `None`（既定のログイン）。
    fn project_account(
        &self,
        project: &ProjectId,
    ) -> Option<(Option<String>, ClaudeAccountSource)> {
        if let Some(choice) = self.choices().get(project) {
            return Some((choice.clone(), ClaudeAccountSource::Screen));
        }
        self.accounts
            .account_of(project)
            .map(|name| (Some(name.to_string()), ClaudeAccountSource::File))
    }

    /// 企画の今のアカウントの名前。既定のログインなら `None`。
    fn account_name(&self, project: &ProjectId) -> Option<String> {
        self.project_account(project).and_then(|(name, _)| name)
    }

    /// 企画の作業で使う順番（#683）。企画のアカウントを（既定のログインも含めて）決めていれば、固定なので空。
    /// 画面で選んだものを読めなかった企画も、固定していたかもしれないので空（今までどおりの対応で動く）。
    fn order_for(&self, project: &ProjectId) -> &[AccountSlot] {
        if self.broken
            || self.project_account(project).is_some()
            || lock(&self.skipped).contains_key(project)
        {
            return &[];
        }
        self.accounts.order()
    }
}

/// 選んだ対応のファイルの中身。知らない欄は読み飛ばす（後の版が足しても読める）。
#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedChoices {
    /// 企画の ID からアカウントの名前へ。`null` は「既定のログイン」。読むときは項目ごとに確かめる
    /// （[`load_choices`]）。
    #[serde(default)]
    projects: BTreeMap<String, serde_json::Value>,
}

/// 読んだ、選んだ対応。
#[derive(Default)]
struct LoadedChoices {
    choices: BTreeMap<ProjectId, Option<String>>,
    /// [`AccountsUse::skipped`]。
    skipped: BTreeMap<ProjectId, serde_json::Value>,
    /// [`AccountsUse::broken`]。
    broken: bool,
}

/// 選んだ対応を読む。ファイルがなければ空。読めない（壊れている）ときは警告して空で始め、`broken` を
/// 立てる（起動は止めない）。名前でも `null` でもない項目と、アカウントの名前に使えない文字を含む項目は、
/// 警告して読み飛ばす（後の版が形を変えても、前の版が起動できるように）。
fn load_choices(file: &Path) -> LoadedChoices {
    let broken = || LoadedChoices {
        broken: true,
        ..Default::default()
    };
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return LoadedChoices::default();
        }
        Err(error) => {
            eprintln!(
                "deck-service: 画面で選んだ Claude のアカウントを読めないので、ファイルの対応で動く\
                 （選び直しは断る）: {}: {error}",
                file.display()
            );
            return broken();
        }
    };
    let saved: SavedChoices = match serde_json::from_str(&text) {
        Ok(saved) => saved,
        Err(error) => {
            eprintln!(
                "deck-service: 画面で選んだ Claude のアカウントのファイルが壊れているので、ファイルの\
                 対応で動く（選び直しは断る。直すか消して再起動する）: {}: {error}",
                file.display()
            );
            return broken();
        }
    };
    let mut loaded = LoadedChoices::default();
    for (project, value) in saved.projects {
        let name = match value {
            serde_json::Value::Null => None,
            serde_json::Value::String(name) if crate::config::check_account_name(&name).is_ok() => {
                Some(name)
            }
            other => {
                eprintln!(
                    "deck-service: 画面で選んだ Claude のアカウントの、企画 {project} の項目を読み飛ばす: {other}"
                );
                loaded.skipped.insert(ProjectId(project), other);
                continue;
            }
        };
        loaded.choices.insert(ProjectId(project), name);
    }
    loaded
}

/// 選んだ対応を残す。読み飛ばした項目（`skipped`）は、読んだときのまま書く。
fn save_choices(
    file: &Path,
    choices: &BTreeMap<ProjectId, Option<String>>,
    skipped: &BTreeMap<ProjectId, serde_json::Value>,
) -> Result<(), String> {
    let kept = skipped
        .iter()
        .map(|(project, value)| (project.0.clone(), value.clone()));
    let saved = SavedChoices {
        projects: choices
            .iter()
            .map(|(project, name)| (project.0.clone(), serde_json::json!(name)))
            .chain(kept)
            .collect(),
    };
    let text = serde_json::to_string_pretty(&saved).map_err(|error| error.to_string())?;
    write_durable(file, &text)
}

/// 一時ファイルに書いて確かめてから名前を変え、フォルダも確かめる。
pub(super) fn write_durable(file: &Path, text: &str) -> Result<(), String> {
    use std::io::Write as _;
    fn at(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
        move |error| format!("{}: {error}", path.display())
    }
    let dir = file.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(at(dir))?;
    let temp = file.with_extension("json.tmp");
    let mut out = std::fs::File::create(&temp).map_err(at(&temp))?;
    out.write_all(text.as_bytes()).map_err(at(&temp))?;
    out.sync_all().map_err(at(&temp))?;
    drop(out);
    std::fs::rename(&temp, file).map_err(at(file))?;
    std::fs::File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(at(dir))
}

/// セッションの起動の記録に残ったアカウント（#646）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RecordedAccount {
    /// 名前を残す前の版の記録か、記録がない。今の企画の対応で起こす。
    Unknown,
    /// 既定のログインで起こした。
    DefaultLogin,
    /// そのアカウントで起こした。
    Named(String),
}

/// ログインを確かめた覚え。鍵は端末とフォルダ（[`check_key`]）。
#[derive(Default)]
pub(super) struct LoginMemory {
    /// 最後に確かめた時刻（unix 秒）と結果。
    checked: HashMap<String, (i64, Result<(), Refused>)>,
    /// 最後に使えると確かめた時刻。利用者が判断待ちを閉じたあと、一度も直っていなければ出し直さない。
    ready: HashMap<String, Timestamp>,
}

/// 使えない理由と、直し方。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Refused {
    reason: String,
    how: String,
    /// フォルダの道のりを含まない短い理由。API で呼んだ相手（bot の道具を含む）に返す文に使う。
    /// 道のりを含む `reason` と `how` は、利用者向けの判断待ちとログにだけ出す。
    brief: &'static str,
}

/// 企画のアカウントを使えなかったこと。
struct Refusal {
    account: String,
    host: HostId,
    /// [`check_key`]。
    check: String,
    refused: Refused,
    /// 順番（`order`）の途中のアカウント。次のアカウントへ進むので、判断待ちの文が変わる。
    in_order: bool,
}

/// 端末とフォルダで決まる、確かめた覚えの鍵。
fn check_key(host: &HostId, dir: &str) -> String {
    format!("{}\n{dir}", host.0)
}

/// 企画で決まる ID の頭（`:` で終わる）。企画ごとに開いているものは1つ。
pub(super) fn ask_head(project: &ProjectId) -> String {
    format!("{ACCOUNT_ASK_PREFIX}{}:", project.0)
}

/// 企画・アカウント・端末・理由で決まる ID の頭（開いた時刻の前まで、`:` で終わる）。
fn ask_key(project: &ProjectId, refusal: &Refusal) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(refusal.refused.reason.as_bytes());
    // 同じアカウントでも、固定したときと順番の途中とでは文が違うので、別の判断待ちにする。
    if refusal.in_order {
        hasher.update(b"\norder");
    }
    let digest = hasher.finalize();
    let mark: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}{}:{}:{mark}:",
        ask_head(project),
        refusal.account,
        refusal.host.0
    )
}

/// ID から企画・アカウント・端末を読む。
fn parse_ask(id: &AttentionId) -> Option<(ProjectId, String, HostId)> {
    let rest = id.0.strip_prefix(ACCOUNT_ASK_PREFIX)?;
    let mut parts = rest.split(':');
    let project = parts.next()?;
    let account = parts.next()?;
    let host = parts.next()?;
    Some((
        ProjectId(project.into()),
        account.into(),
        HostId(host.into()),
    ))
}

/// 利用者が閉じた（Deck が差し替えたものを除く）判断待ちか。
fn dismissed_by_user(item: &AttentionItem) -> bool {
    item.status != AttentionStatus::Open && item.resolution.is_none()
}

impl Service {
    /// 判断待ちに出す端末の名前。
    fn account_host(&self, host: &HostId) -> String {
        if host == self.devices.service_host() {
            return "サービスの PC".into();
        }
        self.devices
            .find(host)
            .map_or_else(|| host.0.clone(), |device| device.name.clone())
    }

    /// 企画ごとの Claude のアカウント（設定の隣の `claude-accounts.json`）。起動のときに1度だけ渡す。
    /// 渡さないか、アカウントを1つも書いていなければ、今までどおり。画面で選んだ対応は残さない（試験）。
    pub fn enable_claude_accounts(
        &self,
        accounts: crate::ClaudeAccounts,
        check: Arc<dyn LoginCheck>,
    ) -> Result<(), String> {
        self.set_claude_accounts(accounts, check, None)
    }

    /// [`Self::enable_claude_accounts`] に、画面で選んだ対応を残すファイル
    /// （`<data_dir>/claude-account-choices.json`）を添える。ファイルがなければ、選んだものなしで始める。
    pub fn enable_claude_accounts_saved(
        &self,
        accounts: crate::ClaudeAccounts,
        check: Arc<dyn LoginCheck>,
        file: PathBuf,
    ) -> Result<(), String> {
        self.set_claude_accounts(accounts, check, Some(file))
    }

    fn set_claude_accounts(
        &self,
        accounts: crate::ClaudeAccounts,
        check: Arc<dyn LoginCheck>,
        file: Option<PathBuf>,
    ) -> Result<(), String> {
        // 枠切れの記録（#683・#1223）は、選んだ対応のファイルの横に置く。アカウントを書いていなくても残す。
        self.account_limits.get_or_init(|| {
            let beside = |file: &Path| file.with_file_name("claude-account-limits.json");
            AccountLimits::open(file.as_deref().map(beside))
        });
        if accounts.account_names().next().is_none() && accounts.is_empty() {
            return Ok(());
        }
        let loaded = file.as_deref().map(load_choices).unwrap_or_default();
        self.claude_accounts
            .set(AccountsUse {
                accounts,
                check,
                choices: Mutex::new(loaded.choices),
                file,
                broken: loaded.broken,
                skipped: Mutex::new(loaded.skipped),
            })
            .map_err(|_| "企画ごとの Claude のアカウントはもう決めてある".to_string())
    }

    /// 選べるアカウントの名前と、企画ごとの今の選択（#646）。フォルダの道のりは返さない。
    pub fn claude_accounts(&self) -> Result<ClaudeAccountsResponse, ApiError> {
        Ok(self.accounts_response())
    }

    fn accounts_response(&self) -> ClaudeAccountsResponse {
        let Some(set) = self.claude_accounts.get() else {
            return ClaudeAccountsResponse {
                accounts: Vec::new(),
                selected: Vec::new(),
            };
        };
        let accounts = set.accounts.account_names().map(String::from).collect();
        let mut projects: Vec<ProjectId> = set.choices().keys().cloned().collect();
        projects.extend(set.accounts.file_projects().map(|(p, _)| p.clone()));
        projects.sort();
        projects.dedup();
        let selected = projects
            .into_iter()
            .filter_map(|project| {
                let (account, source) = set.project_account(&project)?;
                Some(ProjectClaudeAccount {
                    project,
                    account,
                    source,
                })
            })
            .collect();
        ClaudeAccountsResponse { accounts, selected }
    }

    /// 企画のアカウントを選ぶ・既定のログインにする・ファイルの対応に戻す。利用者の操作だけで、bot の
    /// 道具には出さない。保存するだけで、動いているセッションは変えない（次に起動するセッションから効く。
    /// 開いている「アカウントを使えない」判断待ちは、次の見回りで閉じるか差し替える）。
    pub fn set_project_claude_account(
        &self,
        request: SetProjectClaudeAccountRequest,
    ) -> Result<ClaudeAccountsResponse, ApiError> {
        let _writes = lock(&self.runtime);
        let print = Self::fingerprint(SettingsRoute::SetProjectClaudeAccount, "", &request);
        let key = request.idempotency_key.clone();
        let (response, _) = self.once(&key, print, || {
            let Some(set) = self.claude_accounts.get() else {
                return Err(invalid(
                    "claude-accounts.json にアカウントを書いていないので選べない",
                ));
            };
            if set.broken {
                return Err(conflict(
                    "画面で選んだアカウントのファイル（claude-account-choices.json）が壊れているので選び直せない。\
                     直すか消して Deck を再起動する",
                ));
            }
            let choice = match (&request.account, request.default_login) {
                (Some(_), true) => {
                    return Err(invalid("account と default_login は一緒に送らない"));
                }
                (Some(name), false) => {
                    if !set.accounts.account_names().any(|known| known == name) {
                        return Err(invalid(format!(
                            "claude-accounts.json にないアカウント: {name}"
                        )));
                    }
                    Some(Some(name.clone()))
                }
                (None, true) => Some(None),
                (None, false) => None,
            };
            check_target(
                &lock(&self.inner),
                &BindingTarget::Project(request.project.clone()),
            )?;
            let mut choices = set.choices();
            let mut next = choices.clone();
            match choice {
                Some(choice) => next.insert(request.project.clone(), choice),
                None => next.remove(&request.project),
            };
            let mut skipped = lock(&set.skipped).clone();
            skipped.remove(&request.project);
            if let Some(file) = &set.file {
                save_choices(file, &next, &skipped).map_err(|error| {
                    api_error(
                        ApiErrorKind::Internal,
                        format!("選んだアカウントを残せない: {error}"),
                    )
                })?;
            }
            *choices = next;
            drop(choices);
            *lock(&set.skipped) = skipped;
            eprintln!(
                "deck-service: 企画 {} の Claude のアカウントを選んだ（{}）",
                request.project.0,
                match (&request.account, request.default_login) {
                    (Some(name), _) => name.as_str(),
                    (None, true) => "既定のログイン",
                    (None, false) => "ファイルの対応に戻す",
                }
            );
            Ok((self.accounts_response(), Vec::new()))
        })?;
        Ok(response)
    }

    /// セッションの最後の起動の記録に残った、アカウント（#646）。記録を読めなければ起こさない（黙って今の
    /// 企画の対応に回さない）。
    pub(super) fn recorded_account(&self, id: &SessionId) -> Result<RecordedAccount, ApiError> {
        let stamps = lock(&self.inner).store.launch_stamps(id)?;
        Ok(match stamps.into_iter().last() {
            Some(LaunchStamp {
                claude_account: Some(name),
                ..
            }) => RecordedAccount::Named(name),
            Some(LaunchStamp {
                claude_default_login: true,
                ..
            }) => RecordedAccount::DefaultLogin,
            _ => RecordedAccount::Unknown,
        })
    }

    /// 再開・fork で起こすときのアカウント。セッションに名前が残っていればその名前で（今の企画の対応が
    /// 変わっていても、会話の記録はそのアカウントのフォルダにある）、残っていなければ今の企画の対応で
    /// 決める（[`Self::project_account_for`]）。名前のアカウントを使えなければ起こさない（既定のアカウントには
    /// 回さない）。会話の記録のない所で起こさないよう、順番（`order`）はどの場合も使わない。
    pub(super) fn session_account(
        &self,
        role: SessionRole,
        targets: &[BindingTarget],
        remote: Option<&RemoteHost>,
        recorded: &RecordedAccount,
        by: StartedBy,
    ) -> Result<Option<ClaudeAccount>, ApiError> {
        let name = match recorded {
            RecordedAccount::Unknown => return self.project_account_for(role, targets, remote, by),
            // 既定のログインで起こしたセッションは、企画のアカウントが後で変わっても既定のログインで。
            RecordedAccount::DefaultLogin => return Ok(None),
            RecordedAccount::Named(name) => name.as_str(),
        };
        if role != SessionRole::Work {
            return Ok(None);
        }
        let refuse = |reason: String| {
            conflict(format!(
                "{SESSION_REFUSAL_HEAD}起こさない（アカウント {name}：{reason}）。新しいセッションで始める"
            ))
            .with_hint(ApiErrorHint::NewSession)
        };
        let Some(set) = self.claude_accounts.get() else {
            return Err(refuse("claude-accounts.json がない".into()));
        };
        // 今の企画の対応と同じなら、新しく始めるときと同じく、使えなければ判断待ちも出す。
        let project = targets.first().and_then(|target| {
            let state = lock(&self.inner).store.state().ok()?;
            project_of(target, &state.tracks).cloned()
        });
        if project
            .as_ref()
            .is_some_and(|project| set.account_name(project).as_deref() == Some(name))
        {
            return self.project_account_for(role, targets, remote, by);
        }
        let host = remote.map_or_else(|| self.devices.service_host().clone(), |r| r.host.clone());
        let account = match set.accounts.for_account(name, &host) {
            None => return Err(refuse("claude-accounts.json にない".into())),
            Some(Err(reason)) => return Err(refuse(reason)),
            Some(Ok(account)) => account,
        };
        let key = check_key(&host, &account.config_dir);
        match self.login_state(set, &key, remote, &account) {
            Ok(()) => Ok(Some(account)),
            Err(refused) => {
                // 道のりと直し方はログにだけ出す（呼んだ相手には短い理由だけを返す）。
                eprintln!(
                    "deck-service: セッションのアカウント {name} を{}で使えないので起こさない（{}。{}）",
                    self.account_host(&host),
                    refused.reason,
                    refused.how
                );
                Err(refuse(refused.brief.into()))
            }
        }
    }

    /// 新しく始める作業セッションのアカウント。作業用だけ。紐づけ先（最初のもの）の企画にアカウントを決めて
    /// いればそれで（[`Self::project_account_for`]）、決めていなければ順番（`order`）の中で今使える先頭で
    /// （[`Self::ordered_account`]、#683）。どちらもなければ `None`（今までどおり）。`model` は始めるモデルで、
    /// 順番で見る枠（Opus だけ、など）を決める。`by` は始める側（[`Self::ask_account`]）。
    pub(super) fn work_account(
        &self,
        role: SessionRole,
        targets: &[BindingTarget],
        remote: Option<&RemoteHost>,
        model: &str,
        by: StartedBy,
    ) -> Result<Option<ClaudeAccount>, ApiError> {
        let Some((set, project)) = self.account_project(role, targets)? else {
            return Ok(None);
        };
        if set.order_for(&project).is_empty() {
            self.fixed_account(set, &project, remote, by)
        } else {
            self.ordered_account(set, &project, remote, model, by)
        }
    }

    /// アカウントを決める相手の企画。作業用でないか、アカウントの設定がないか、企画が決まらなければ `None`。
    fn account_project(
        &self,
        role: SessionRole,
        targets: &[BindingTarget],
    ) -> Result<Option<(&AccountsUse, ProjectId)>, ApiError> {
        if role != SessionRole::Work {
            return Ok(None);
        }
        let (Some(set), Some(target)) = (self.claude_accounts.get(), targets.first()) else {
            return Ok(None);
        };
        let state = lock(&self.inner).store.state()?;
        Ok(project_of(target, &state.tracks).map(|project| (set, project.clone())))
    }

    /// 順番（`order`）の中で、今使える先頭のアカウント（#683）。`None` は既定のログイン。枠が切れているものは
    /// 飛ばす。ログイン切れなどで使えないものも飛ばすが、判断待ちを1つ出す（順番の先のもの）。どれも
    /// 使えなければ `conflict`（始めない。枠か設定が戻れば、次の見回りで始まる。枠が戻れば始められるものが
    /// あれば、理由にその時刻を入れる）。
    fn ordered_account(
        &self,
        set: &AccountsUse,
        project: &ProjectId,
        remote: Option<&RemoteHost>,
        model: &str,
        by: StartedBy,
    ) -> Result<Option<ClaudeAccount>, ApiError> {
        let host = remote.map_or_else(|| self.devices.service_host().clone(), |r| r.host.clone());
        let now = self.clock.now();
        let limits = self.account_limits().all();
        let named = |slot: &AccountSlot| self.slot_login(slot, &host);
        let model = Some(model);
        let mut back: Option<Timestamp> = None;
        let mut skipped: Vec<String> = Vec::new();
        let mut asked: Option<Refusal> = None;
        let mut found = None;
        let mut rest = set.order_for(project);
        while found.is_none() && !rest.is_empty() {
            let next = first_usable(rest, named, &limits, model, now);
            let (limited, usable) = rest.split_at(next.unwrap_or(rest.len()));
            skipped.extend(limited.iter().filter_map(|slot| {
                let until = blocking(&named(slot), &limits, model, now)?.until;
                back = Some(back.map_or(until, |back| back.min(until)));
                Some(format!(
                    "{}：利用枠が切れている（{until} まで）",
                    slot.name()
                ))
            }));
            let Some((slot, after)) = usable.split_first() else {
                break;
            };
            rest = after;
            match slot {
                // 既定のログインは、今までどおり確かめずに起こす。
                AccountSlot::DefaultLogin => found = Some((slot, None)),
                AccountSlot::Named(name) => match self.named_state(set, name, &host, remote) {
                    Ok(account) => found = Some((slot, Some(account))),
                    Err(refusal) => {
                        skipped.push(format!("{name}：{}", refusal.refused.brief));
                        asked.get_or_insert(Refusal {
                            in_order: true,
                            ..*refusal
                        });
                    }
                },
            }
        }
        if let Some(refusal) = &asked
            && let Err(error) = self.ask_account(project, refusal, by)
        {
            eprintln!(
                "deck-service: 企画 {} のアカウントを使えない判断待ちを出せない: {error}",
                project.0
            );
        }
        let skipped = skipped.join("、");
        let Some((slot, account)) = found else {
            self.refuse_if_paused(by)?;
            let head = back.map_or_else(
                || REFUSAL_HEAD.to_owned(),
                |back| format!("{LIMIT_HEAD}{back}）："),
            );
            return Err(conflict(format!(
                "{head}企画 {} の作業に使う順番（order）のアカウントを、{}でどれも使えない（{skipped}）",
                project.0,
                self.account_host(&host)
            )));
        };
        if !skipped.is_empty() {
            eprintln!(
                "deck-service: 企画 {} の作業を、順番の {} のアカウントで始める（{skipped}）",
                project.0,
                slot.name()
            );
        }
        Ok(account)
    }

    /// `project` の順番の中に、`host` で `model` の枠が残っているアカウントがあるか（#683）。順番を使わない企画は
    /// `false`。ログインできるかは、始めるときに確かめる。
    pub(super) fn order_has_room(
        &self,
        project: &ProjectId,
        host: &HostId,
        model: Option<&str>,
    ) -> bool {
        self.claude_accounts.get().is_some_and(|set| {
            let limits = self.account_limits().all();
            let named = |slot: &AccountSlot| self.slot_login(slot, host);
            let order = set.order_for(project);
            first_usable(order, named, &limits, model, self.clock.now()).is_some()
        })
    }

    /// Deck か bot が、順番（`order`）を使わない企画の作業を `account` で始めるときに、枠が切れていないかを見る
    /// アカウントの、記録での名前（#484）。順番を使う企画は、使えるものを選ぶときに見てある。見ない設定
    /// （`start-policy.json` の `usage_hold`）なら `None`。
    pub(super) fn held_login(
        &self,
        targets: &[BindingTarget],
        account: Option<&ClaudeAccount>,
        remote: Option<&RemoteHost>,
    ) -> Result<Option<String>, ApiError> {
        if let Some((set, project)) = self.account_project(SessionRole::Work, targets)?
            && !set.order_for(&project).is_empty()
        {
            return Ok(None);
        }
        let state = lock(&self.inner).store.state()?;
        if self.start_policy(&state).start_on_limit {
            return Ok(None);
        }
        let host = remote.map_or_else(|| self.devices.service_host(), |remote| &remote.host);
        Ok(Some(self.login_name(
            account.map(|account| account.name.as_str()),
            host,
        )))
    }

    /// 企画の作業を、端末ごとの既定のログインで始めることがあるか（#1823）。名前のあるアカウントの枠はどの端末でも同じ
    /// なので、既定のログインを使わない企画は、端末を選び直しても始められない。
    pub(super) fn uses_default_login(&self, targets: &[BindingTarget]) -> Result<bool, ApiError> {
        let found = self.account_project(SessionRole::Work, targets)?;
        Ok(found.is_none_or(|(set, project)| {
            let order = set.order_for(&project);
            order.contains(&AccountSlot::DefaultLogin)
                || order.is_empty() && set.account_name(&project).is_none()
        }))
    }

    /// 端末を選び直したあと、順番（`order`）を使う企画の作業を、その端末の既定のログインの枠が `model` で切れて
    /// いれば断る（#1823）。始められない端末でアカウントを確かめたり、判断待ちを出したりしないよう、
    /// [`Self::work_account`] より先に見る。順番を使わない企画は、[`Self::refuse_on_limit`] が見る。
    pub(super) fn refuse_other_login_on_limit(
        &self,
        targets: &[BindingTarget],
        host: &HostId,
        model: &str,
    ) -> Result<(), ApiError> {
        let found = self.account_project(SessionRole::Work, targets)?;
        if found.is_none_or(|(set, project)| set.order_for(&project).is_empty()) {
            return Ok(());
        }
        let name = self.login_name(None, host);
        let limits = self.account_limits().all();
        match blocking(&name, &limits, Some(model), self.clock.now()) {
            Some(limit) => Err(conflict(format!(
                "{LIMIT_HEAD}{}）：{}の既定のログインの利用枠が切れている",
                limit.until,
                self.account_host(host)
            ))),
            None => Ok(()),
        }
    }

    /// `login` の枠が `model` で切れている間は、新しい作業を断る（#484）。戻る時刻を過ぎても、戻ったと分かる
    /// までは、止まった会話の続き（`limit_resume.rs`）と合わせて [`TRY_EVERY_SECS`] 秒に1件だけ通す。同じ枠の戻りを
    /// 待つ作業が先に並んでいれば（`ahead`）、その1件を先に取らないように断る（#1823）。
    pub(super) fn refuse_on_limit(
        &self,
        login: &str,
        model: &str,
        ahead: &[UsageSeat],
    ) -> Result<(), ApiError> {
        let now = self.clock.now();
        let until = match self.account_limits().phase(login, Some(model), now) {
            LimitPhase::Open { until, .. } => until,
            LimitPhase::HalfOpen { let_at: Some(at) } if at.secs_until(now) < TRY_EVERY_SECS => {
                Timestamp::from_unix_secs(at.unix_secs() + TRY_EVERY_SECS).unwrap_or(at)
            }
            LimitPhase::HalfOpen { .. } | LimitPhase::Closed => {
                let limits = self.account_limits();
                let same = |seat: &&UsageSeat| {
                    seat.login == login
                        && (seat.model == model || limits.shared(login, &seat.model, model, now))
                };
                return match ahead.iter().find(same) {
                    Some(seat) => Err(conflict(format!(
                        "{LIMIT_HEAD}{}）：同じ企画で、先に並んでいる作業が同じ利用枠の戻りを待っている",
                        seat.back_at.map_or(now, |at| at.max(now))
                    ))),
                    None => Ok(()),
                };
            }
        };
        Err(conflict(format!(
            "{LIMIT_HEAD}{until}）：この作業を始める Claude アカウントの利用枠が切れている"
        )))
    }

    /// 戻る時刻を過ぎた `login` で、`model` の新しい作業を1件試したことを残す。
    pub(super) fn note_new_start(&self, login: &str, model: &str) {
        self.account_limits()
            .let_through(login, Some(model), self.clock.now());
    }

    /// 枠切れの記録での、順番のアカウントの名前。
    fn slot_login(&self, slot: &AccountSlot, host: &HostId) -> String {
        match slot {
            AccountSlot::DefaultLogin => self.login_name(None, host),
            AccountSlot::Named(name) => self.login_name(Some(name), host),
        }
    }

    /// 枠切れの記録。
    fn account_limits(&self) -> &AccountLimits {
        self.account_limits
            .get_or_init(|| AccountLimits::open(None))
    }

    /// 枠切れの記録での、アカウントの名前。`account` は起動の記録に残る名前で、`None` は既定のログイン。別の
    /// 端末の既定のログインは別のアカウントかもしれないので、端末の名前を付けて分ける（アカウントの名前に `@`
    /// は使えないので、混ざらない）。
    fn login_name(&self, account: Option<&str>, host: &HostId) -> String {
        match account {
            Some(name) => name.into(),
            None if host == self.devices.service_host() => AccountSlot::DefaultLogin.name().into(),
            None => format!("{}@{}", AccountSlot::DefaultLogin.name(), host.0),
        }
    }

    /// どれかのアカウントに、戻る時刻を待っている枠切れの記録があるか。
    pub(super) fn any_limit_waiting(&self) -> bool {
        let now = self.clock.now();
        let limits = self.account_limits().all();
        limits.iter().any(|known| known.waiting(now))
    }

    /// 企画の bot が使う既定のログインの枠が、bot のモデルで切れていると分かっていれば、また使えるとみなす
    /// 時刻と、それが Claude Code の知らせた時刻か（#843）。bot がいなければ `None`。
    pub(super) fn bot_limit(
        &self,
        project: &ProjectId,
    ) -> Result<Option<(Timestamp, bool)>, ApiError> {
        let host = match self.devices.bot_host(Some(project)).0 {
            BotHost::Device(host) => host,
            BotHost::Service | BotHost::Fallback { .. } => self.devices.service_host().clone(),
        };
        let name = self.login_name(None, &host);
        let now = self.clock.now();
        // 戻る時刻ちょうどには起こさない。余裕のうちに断られると、同じ枠切れの続きとみなして残さず、ほかの
        // 予定も断られに行く。
        let mut limits = self.account_limits().all();
        limits.retain(|known| known.account == name && known.waiting(now));
        // モデルは、記録を読まないと分からない。切れた枠がなければ読みに行かない。
        if limits.is_empty() {
            return Ok(None);
        }
        let Some(model) = self.project_dot_model(project)? else {
            return Ok(None);
        };
        Ok(limits
            .iter()
            .filter(|known| known.kind.applies_to(Some(&model)))
            .max_by_key(|known| known.until)
            .map(|limit| (limit.until, limit.known())))
    }

    /// 動いているセッションから届いた利用枠の知らせを、アカウントごとに残す（#1223）。動いているセッションは
    /// 変えない（次に始める作業から効く）。
    pub(super) fn note_limits(&self, seen: &[LimitSeen]) {
        for LimitSeen {
            session,
            host,
            model,
            signal,
            ..
        } in seen
        {
            let account = match self.recorded_account(session) {
                Ok(RecordedAccount::Named(name)) => Some(name),
                // 記録に名前が残らないのは、既定のログインで動く会話用と bot。
                Ok(RecordedAccount::DefaultLogin | RecordedAccount::Unknown) => None,
                Err(error) => {
                    eprintln!(
                        "deck-service: {session} のアカウントを読めないので、利用枠の知らせを残さない: {error:?}"
                    );
                    continue;
                }
            };
            match signal {
                LimitSignal::Hit(limit) => {
                    self.note_claude_account_limit(account.as_deref(), host, *limit);
                }
                LimitSignal::Allowed => {
                    let name = self.login_name(account.as_deref(), host);
                    for over in
                        self.account_limits()
                            .allowed(&name, model.as_deref(), self.clock.now())
                    {
                        eprintln!(
                            "deck-service: Claude のアカウント {name} の利用枠が戻った（{}）",
                            over.kind.name()
                        );
                    }
                }
            }
        }
    }

    /// `session` を起こしたアカウントの、枠切れの記録での名前。
    fn session_login(&self, session: &AgentSession) -> Result<String, ApiError> {
        let account = match self.recorded_account(&session.id)? {
            RecordedAccount::Named(name) => Some(name),
            RecordedAccount::DefaultLogin | RecordedAccount::Unknown => None,
        };
        Ok(self.login_name(account.as_deref(), &self.session_host(session)))
    }

    /// `session` のアカウントとモデルから見た、枠の様子（#1223）。アカウントの名前も返す。
    pub(super) fn limit_phase(
        &self,
        session: &AgentSession,
    ) -> Result<(String, LimitPhase), ApiError> {
        let name = self.session_login(session)?;
        let model = session.model.as_deref();
        let phase = self.account_limits().phase(&name, model, self.clock.now());
        Ok((name, phase))
    }

    /// 戻る時刻を過ぎた `account` で、`session` の続きを試したことを残す（#1223）。
    pub(super) fn note_let_through(&self, account: &str, session: &AgentSession) {
        self.account_limits()
            .let_through(account, session.model.as_deref(), self.clock.now());
    }

    /// `host` で動くアカウントの枠が切れたことを残す（#683）。`account` は起動の記録に残る名前で、`None` は
    /// 既定のログイン。
    pub fn note_claude_account_limit(
        &self,
        account: Option<&str>,
        host: &HostId,
        limit: RateLimit,
    ) {
        let name = self.login_name(account, host);
        if let Some(noted) = self.account_limits().note(&name, limit, self.clock.now()) {
            eprintln!(
                "deck-service: Claude のアカウント {name} の利用枠が切れた（{}、{} まで{}{}）",
                noted.kind.name(),
                noted.until,
                if limit.until.is_some() {
                    ""
                } else {
                    "。戻る時刻は不明なので、そのころ試し直す"
                },
                if limit.overage {
                    "。追加の従量課金で動いている"
                } else {
                    ""
                },
            );
        }
    }

    /// 紐づけ先（最初のもの）の企画に決めたアカウント。作業用だけ。決めていなければ `None`（今までどおり）。
    /// 決めてあるのに使えなければ、判断待ちを出して `conflict`（その企画の作業は始めない）。
    fn project_account_for(
        &self,
        role: SessionRole,
        targets: &[BindingTarget],
        remote: Option<&RemoteHost>,
        by: StartedBy,
    ) -> Result<Option<ClaudeAccount>, ApiError> {
        match self.account_project(role, targets)? {
            Some((set, project)) => self.fixed_account(set, &project, remote, by),
            None => Ok(None),
        }
    }

    /// [`Self::project_account_for`] の、企画が決まったあと。
    fn fixed_account(
        &self,
        set: &AccountsUse,
        project: &ProjectId,
        remote: Option<&RemoteHost>,
        by: StartedBy,
    ) -> Result<Option<ClaudeAccount>, ApiError> {
        let Some(name) = set.account_name(project) else {
            return Ok(None);
        };
        let host = remote.map_or_else(|| self.devices.service_host().clone(), |r| r.host.clone());
        match self.named_state(set, &name, &host, remote) {
            Ok(account) => Ok(Some(account)),
            Err(refusal) => {
                if let Err(error) = self.ask_account(project, &refusal, by) {
                    eprintln!(
                        "deck-service: 企画 {} のアカウントを使えない判断待ちを出せない: {error}",
                        project.0
                    );
                }
                self.refuse_if_paused(by)?;
                Err(conflict(format!(
                    "{REFUSAL_HEAD}企画 {} のアカウント {} を{}で使えない（{}）。判断待ちを見て直す",
                    project.0,
                    refusal.account,
                    self.account_host(&host),
                    refusal.refused.brief
                )))
            }
        }
    }

    /// bot が起こそうとしている間に bot が停止したら、判断待ちを出していないので、アカウントの断りでなく停止の断り
    /// にする（受ける側が、並びを残して再開を待つ）。
    fn refuse_if_paused(&self, by: StartedBy) -> Result<(), ApiError> {
        self.may_ask_for(by).then_some(()).ok_or_else(fenced)
    }

    /// アカウント `name` を `host` で解いて、使えるかを確かめる。
    fn named_state(
        &self,
        set: &AccountsUse,
        name: &str,
        host: &HostId,
        remote: Option<&RemoteHost>,
    ) -> Result<ClaudeAccount, Box<Refusal>> {
        let account = match set.accounts.for_account(name, host) {
            Some(Ok(account)) => account,
            // 画面で選んだアカウントが、今のファイルにない。
            None => {
                return Err(Box::new(Refusal {
                    account: name.into(),
                    host: host.clone(),
                    check: check_key(host, ""),
                    refused: Refused {
                        reason: format!("アカウント {name} は claude-accounts.json にない"),
                        how: CHOOSE_HOW.into(),
                        brief: "claude-accounts.json にない",
                    },
                    in_order: false,
                }));
            }
            Some(Err(reason)) => {
                return Err(Box::new(Refusal {
                    account: name.into(),
                    host: host.clone(),
                    check: check_key(host, ""),
                    refused: Refused {
                        reason,
                        how: WRITE_HOW.into(),
                        brief: "この端末で使うフォルダを書いていない",
                    },
                    in_order: false,
                }));
            }
        };
        let key = check_key(host, &account.config_dir);
        match self.login_state(set, &key, remote, &account) {
            Ok(()) => Ok(account),
            Err(refused) => Err(Box::new(Refusal {
                account: name.into(),
                host: host.clone(),
                check: key,
                refused,
                in_order: false,
            })),
        }
    }

    /// その端末でフォルダがありログインできているか。少しの間は前の結果を使う。
    fn login_state(
        &self,
        set: &AccountsUse,
        key: &str,
        remote: Option<&RemoteHost>,
        account: &ClaudeAccount,
    ) -> Result<(), Refused> {
        let now = self.clock.now();
        let secs = now.unix_secs();
        if let Some((at, result)) = lock(&self.account_checks).checked.get(key) {
            let keep = if result.is_ok() {
                READY_FOR_SECS
            } else {
                REFUSED_FOR_SECS
            };
            if secs - at < keep {
                return result.clone();
            }
        }
        let dir = &account.config_dir;
        let login = format!("CLAUDE_CONFIG_DIR={dir} claude auth login");
        let result = match set.check.check(remote, account) {
            LoginState::Ready => Ok(()),
            LoginState::FolderOnly => {
                eprintln!(
                    "deck-service: この claude はログインの状態を答えないので、アカウント {} の\
                     フォルダがあることだけを確かめた（起動に失敗したら、そこで断る）",
                    account.name
                );
                Ok(())
            }
            LoginState::NoFolder => Err(Refused {
                reason: format!("フォルダ {dir} がない"),
                how: format!("{LOGIN_HOW}{login}"),
                brief: "この端末にフォルダがない",
            }),
            LoginState::NotLoggedIn => Err(Refused {
                reason: format!("フォルダ {dir} でログインしていない"),
                how: format!("{LOGIN_HOW}{login}"),
                brief: "ログインしていない",
            }),
            LoginState::Unchecked(reason) => Err(Refused {
                reason,
                how: CHECK_HOW.into(),
                brief: "使えるか確かめられなかった",
            }),
        };
        let mut memory = lock(&self.account_checks);
        memory
            .checked
            .insert(key.to_string(), (secs, result.clone()));
        if result.is_ok() {
            memory.ready.insert(key.to_string(), now);
        }
        result
    }

    /// 使えないアカウントの判断待ちを1つ出す。同じ企画・アカウント・端末・理由で開いていれば重ねない。
    /// 理由が変われば前のものを差し替える。同じ理由のものを利用者が閉じたあと、一度も使えると
    /// 確かめていなければ出さない（開始はそのまま断る）。bot が起こすとき（`by`）に bot が停止していれば出さず、
    /// 再開したあとの回に任せる。
    fn ask_account(
        &self,
        project: &ProjectId,
        refusal: &Refusal,
        by: StartedBy,
    ) -> Result<(), StoreError> {
        let head = ask_head(project);
        let key = ask_key(project, refusal);
        let now = self.clock.now();
        if refusal.in_order && self.asked_elsewhere(project, refusal)? {
            return Ok(());
        }
        let mut inner = lock(&self.inner);
        if !self.may_ask_for(by) {
            return Ok(());
        }
        let open: Vec<AttentionId> = inner
            .store
            .state()?
            .open_attention
            .into_iter()
            .filter(|item| item.id.0.starts_with(&head))
            .map(|item| item.id)
            .collect();
        if open.iter().any(|id| id.0.starts_with(&key)) {
            return Ok(());
        }
        // 順番では、ほかのアカウントの判断待ちが開いていても、利用者が閉じたものは出し直さない（枠が戻る
        // たびに、閉じたものと入れ替わらないように）。
        if open.is_empty() || refusal.in_order {
            let closed_at = inner
                .store
                .closed_attention(MAX_PAGE)?
                .into_iter()
                .filter(|item| item.id.0.starts_with(&key))
                .max_by_key(|item| item.resolved_at)
                .filter(dismissed_by_user)
                .and_then(|item| item.resolved_at);
            let ready = lock(&self.account_checks)
                .ready
                .get(&refusal.check)
                .copied();
            if closed_at.is_some_and(|closed| ready.is_none_or(|ready| ready < closed)) {
                return Ok(());
            }
        }
        let mut events: Vec<DeckEvent> = open
            .iter()
            .map(|id| attention_timeout::superseded(id, now))
            .collect();
        let item = self.account_item(project, refusal, &key, now, open.last().cloned());
        let id = item.id.clone();
        events.push(DeckEvent::AttentionOpened(item));
        self.record_all(&mut inner, now, events)?;
        eprintln!(
            "deck-service: 企画 {} のアカウント {} を使えないので、{}聞いた（{}）",
            project.0,
            refusal.account,
            if refusal.in_order {
                "順番の次へ進んで"
            } else {
                "作業を始めずに"
            },
            id.0
        );
        Ok(())
    }

    /// 同じアカウントの、別の端末の判断待ちが、まだ当てはまるまま開いているか。順番では、端末をまたいで始める
    /// たびに入れ替わらないように、そちらが閉じるまで差し替えない。
    fn asked_elsewhere(&self, project: &ProjectId, refusal: &Refusal) -> Result<bool, StoreError> {
        let Some(set) = self.claude_accounts.get() else {
            return Ok(false);
        };
        let head = format!("{}{}:", ask_head(project), refusal.account);
        let open = lock(&self.inner).store.state()?.open_attention;
        Ok(open.iter().any(|item| {
            item.id.0.starts_with(&head)
                && parse_ask(&item.id).is_some_and(|(_, account, host)| {
                    host != refusal.host
                        && !self.account_settled(set, project, &account, &host, &item.id)
                })
        }))
    }

    /// 使えないアカウントの判断待ち。選択肢も期限もなく、直るか企画のアカウントを変えると Deck が閉じる。
    fn account_item(
        &self,
        project: &ProjectId,
        refusal: &Refusal,
        key: &str,
        now: Timestamp,
        replaces: Option<AttentionId>,
    ) -> AttentionItem {
        let ask = if refusal.in_order {
            // 次のアカウントがあってもなくても同じ文にする（あとで変わっても、開いたままで正しいように）。
            format!(
                "企画 {} の作業に使う順番（order）の Claude アカウント {} を{}で使えません（{}）。\
                 作業は順番の次のアカウントで始め、使えるものがなければ始めずに待ちます。{}\
                 直ると、この判断待ちは閉じ、次に始める作業から、またこのアカウントも順番に入ります。",
                project.0,
                refusal.account,
                self.account_host(&refusal.host),
                refusal.refused.reason,
                refusal.refused.how
            )
        } else {
            format!(
                "企画 {} の Claude アカウント {} を{}で使えないので、この企画の作業セッションを始めずに\
                 止めています（{}）。既定のアカウントには回しません。{}直ると、この判断待ちは閉じ、\
                 止めている作業は次の見回りで始まります。",
                project.0,
                refusal.account,
                self.account_host(&refusal.host),
                refusal.refused.reason,
                refusal.refused.how
            )
        };
        AttentionItem {
            id: AttentionId(format!("{key}{:x}", now.unix_secs())),
            kind: AttentionKind::Blocked,
            status: AttentionStatus::Open,
            ask,
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: now,
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: Some(format!(
                "企画 {} のアカウント {} を使えない理由: {}",
                project.0, refusal.account, refusal.refused.reason
            )),
            replaces,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    /// 判断待ちがもう当てはまらないか。
    fn account_settled(
        &self,
        set: &AccountsUse,
        project: &ProjectId,
        account: &str,
        host: &HostId,
        id: &AttentionId,
    ) -> bool {
        // 順番の途中のアカウント（#683）の判断待ちは、企画のアカウントを決めたら当てはまらない。
        let in_order = set
            .order_for(project)
            .iter()
            .any(|slot| matches!(slot, AccountSlot::Named(name) if name == account));
        if !in_order && set.account_name(project).as_deref() != Some(account) {
            return true;
        }
        let remote = if host == self.devices.service_host() {
            None
        } else {
            match self.devices.find(host).and_then(|d| d.remote_host()) {
                Some(remote) => Some(remote),
                // 端末が設定からなくなったか、Deck から動かせなくなった。
                None => return true,
            }
        };
        match self.named_state(set, account, host, remote.as_ref()) {
            Ok(_) => true,
            // 順番では、理由が変わったら前の理由のまま残さない（今の理由のものを利用者が閉じていれば、差し替える
            // ものが出ないので、ここで閉じる）。
            Err(refusal) if in_order => {
                let current = Refusal {
                    in_order,
                    ..*refusal
                };
                !id.0.starts_with(&ask_key(project, &current))
            }
            // 固定と順番が入れ替わったら、もう一方の文のままにしない（次に始めるときに出し直す）。
            Err(refusal) => {
                let other = Refusal {
                    in_order: !in_order,
                    ..*refusal
                };
                id.0.starts_with(&ask_key(project, &other))
            }
        }
    }

    /// 開いている「アカウントを使えない」判断待ちのうち、もう当てはまらないもの（使えるようになった、
    /// 企画のアカウントが変わった、端末がなくなった）を閉じる（定期の処理から、`runtime` のロックを
    /// 持ったまま呼ぶ）。
    pub(super) fn settle_account_asks(&self, state: &StoredState) -> Result<(), StoreError> {
        let asks: Vec<&AttentionId> = state
            .open_attention
            .iter()
            .filter(|item| is_account_ask(&item.id))
            .map(|item| &item.id)
            .collect();
        for id in asks {
            let settled = match (self.claude_accounts.get(), parse_ask(id)) {
                (Some(set), Some((project, account, host))) => {
                    self.account_settled(set, &project, &account, &host, id)
                }
                _ => true,
            };
            if !settled {
                continue;
            }
            let now = self.clock.now();
            let mut inner = lock(&self.inner);
            if inner.store.attention(id)?.status != AttentionStatus::Open {
                continue;
            }
            self.record(&mut inner, now, attention_timeout::superseded(id, now))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::board_sync::tests::harness;
    use super::*;

    /// どのフォルダもない。
    struct NoFolder;

    impl LoginCheck for NoFolder {
        fn check(&self, _: Option<&RemoteHost>, _: &ClaudeAccount) -> LoginState {
            LoginState::NoFolder
        }
    }

    /// 起こそうとしている間に bot が停止したら、bot の分は判断待ちを開かず、停止の断りにする。利用者の分は開く
    /// （#877）。
    #[test]
    fn a_paused_bot_opens_no_account_ask_but_the_user_still_does() {
        for text in [
            r#"{"accounts":{"lab":{"config_dir":"/lab"}},"projects":{"deck":"lab"}}"#,
            r#"{"accounts":{"lab":{"config_dir":"/lab"}},"order":["lab"]}"#,
        ] {
            let h = harness();
            let service = &h.service;
            let accounts = crate::ClaudeAccounts::read(text, &[], &["deck"]).unwrap();
            service
                .set_claude_accounts(accounts, Arc::new(NoFolder), None)
                .unwrap();
            let targets = [BindingTarget::Project(ProjectId("deck".into()))];
            let start = |by| {
                let refused = service.work_account(SessionRole::Work, &targets, None, "opus", by);
                let open = lock(&service.inner).store.state().unwrap().open_attention;
                (refused.unwrap_err().message, open.len())
            };
            service.bot_test_pause_now();
            let (message, open) = start(StartedBy::Bot);
            assert!(message.starts_with("bot_pause_fenced"), "{message}");
            assert_eq!(open, 0);
            let (message, open) = start(StartedBy::Manual);
            assert!(is_account_refusal(&message), "{message}");
            assert_eq!(open, 1);
        }
    }
}
