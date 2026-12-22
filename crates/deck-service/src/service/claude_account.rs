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

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use deck_agent::{ClaudeAccount, LoginCheck, LoginState, RemoteHost};
use deck_api::*;
use deck_store::{StoreError, StoredState};

use serde::{Deserialize, Serialize};

use super::{
    MAX_PAGE, Service, api_error, attention_timeout, check_target, conflict, invalid, lock,
    project_of,
};

/// 企画のアカウントを使えないときに Deck が出す判断待ちの ID の頭。ID は
/// `claude-account:<企画>:<アカウント>:<端末>:<理由の印>:<開いた時刻>`（どれも `:` を含まない）。
pub(crate) const ACCOUNT_ASK_PREFIX: &str = "claude-account:";

/// 企画のアカウントを使えないので開始を断ったときの、理由の頭。
const REFUSAL_HEAD: &str = "企画の Claude アカウントを使えないので、作業セッションを始めない：";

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
    message.starts_with(REFUSAL_HEAD)
}

/// 企画のアカウントを使えない判断待ちか。
pub(crate) fn is_account_ask(id: &AttentionId) -> bool {
    id.0.starts_with(ACCOUNT_ASK_PREFIX)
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
}

/// 選んだ対応のファイルの中身。知らない欄は読み飛ばす（後の版が足しても読める）。
#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedChoices {
    /// 企画の ID からアカウントの名前へ。`null` は「既定のログイン」。読むときは項目ごとに確かめる
    /// （[`load_choices`]）。
    #[serde(default)]
    projects: BTreeMap<String, serde_json::Value>,
}

/// 選んだ対応を読む。ファイルがなければ空。読めない（壊れている）ときは警告して空で始め、`true`
/// （壊れている）を返す（起動は止めない）。名前でも `null` でもない項目と、アカウントの名前に使えない
/// 文字を含む項目は、警告して読み飛ばす（後の版が形を変えても、前の版が起動できるように）。
fn load_choices(file: &Path) -> (BTreeMap<ProjectId, Option<String>>, bool) {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (BTreeMap::new(), false);
        }
        Err(error) => {
            eprintln!(
                "deck-service: 画面で選んだ Claude のアカウントを読めないので、ファイルの対応で動く\
                 （選び直しは断る）: {}: {error}",
                file.display()
            );
            return (BTreeMap::new(), true);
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
            return (BTreeMap::new(), true);
        }
    };
    let mut choices = BTreeMap::new();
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
                continue;
            }
        };
        choices.insert(ProjectId(project), name);
    }
    (choices, false)
}

/// 選んだ対応を残す（一時ファイルに書いて確かめてから名前を変え、フォルダも確かめる）。
fn save_choices(file: &Path, choices: &BTreeMap<ProjectId, Option<String>>) -> Result<(), String> {
    use std::io::Write as _;
    let saved = SavedChoices {
        projects: choices
            .iter()
            .map(|(project, name)| (project.0.clone(), serde_json::json!(name)))
            .collect(),
    };
    let text = serde_json::to_string_pretty(&saved).map_err(|error| error.to_string())?;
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
}

/// 端末とフォルダで決まる、確かめた覚えの鍵。
fn check_key(host: &HostId, dir: &str) -> String {
    format!("{}\n{dir}", host.0)
}

/// 企画で決まる ID の頭（`:` で終わる）。企画ごとに開いているものは1つ。
fn ask_head(project: &ProjectId) -> String {
    format!("{ACCOUNT_ASK_PREFIX}{}:", project.0)
}

/// 企画・アカウント・端末・理由で決まる ID の頭（開いた時刻の前まで、`:` で終わる）。
fn ask_key(project: &ProjectId, refusal: &Refusal) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(refusal.refused.reason.as_bytes());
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
        if accounts.account_names().next().is_none() {
            return Ok(());
        }
        let (choices, broken) = match &file {
            Some(file) => load_choices(file),
            None => (BTreeMap::new(), false),
        };
        self.claude_accounts
            .set(AccountsUse {
                accounts,
                check,
                choices: Mutex::new(choices),
                file,
                broken,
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
            if let Some(file) = &set.file {
                save_choices(file, &next).map_err(|error| {
                    api_error(
                        ApiErrorKind::Internal,
                        format!("選んだアカウントを残せない: {error}"),
                    )
                })?;
            }
            *choices = next;
            drop(choices);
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
    /// 決める（[`Self::work_account`]）。名前のアカウントを使えなければ起こさない（既定のアカウントには
    /// 回さない）。
    pub(super) fn session_account(
        &self,
        role: SessionRole,
        targets: &[BindingTarget],
        remote: Option<&RemoteHost>,
        recorded: &RecordedAccount,
    ) -> Result<Option<ClaudeAccount>, ApiError> {
        let name = match recorded {
            RecordedAccount::Unknown => return self.work_account(role, targets, remote),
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
            return self.work_account(role, targets, remote);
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

    /// 紐づけ先（最初のもの）の企画のアカウント。作業用だけ。企画に書いていなければ `None`（今までどおり）。
    /// 書いてあるのに使えなければ、判断待ちを出して `conflict`（その企画の作業は始めない）。
    pub(super) fn work_account(
        &self,
        role: SessionRole,
        targets: &[BindingTarget],
        remote: Option<&RemoteHost>,
    ) -> Result<Option<ClaudeAccount>, ApiError> {
        if role != SessionRole::Work {
            return Ok(None);
        }
        let Some(set) = self.claude_accounts.get() else {
            return Ok(None);
        };
        let Some(target) = targets.first() else {
            return Ok(None);
        };
        let project = {
            let state = lock(&self.inner).store.state()?;
            project_of(target, &state.tracks).cloned()
        };
        let Some(project) = project else {
            return Ok(None);
        };
        let host = remote.map_or_else(|| self.devices.service_host().clone(), |r| r.host.clone());
        match self.account_state(set, &project, &host, remote) {
            None => Ok(None),
            Some(Ok(account)) => Ok(Some(account)),
            Some(Err(refusal)) => {
                if let Err(error) = self.ask_account(&project, &refusal) {
                    eprintln!(
                        "deck-service: 企画 {} のアカウントを使えない判断待ちを出せない: {error}",
                        project.0
                    );
                }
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

    /// 企画のアカウントを `host` で解いて、使えるかを確かめる。企画に書いていなければ `None`。
    fn account_state(
        &self,
        set: &AccountsUse,
        project: &ProjectId,
        host: &HostId,
        remote: Option<&RemoteHost>,
    ) -> Option<Result<ClaudeAccount, Refusal>> {
        let name = set.account_name(project)?;
        let account = match set.accounts.for_account(&name, host) {
            Some(Ok(account)) => account,
            // 画面で選んだアカウントが、今のファイルにない。
            None => {
                return Some(Err(Refusal {
                    account: name.clone(),
                    host: host.clone(),
                    check: check_key(host, ""),
                    refused: Refused {
                        reason: format!("アカウント {name} は claude-accounts.json にない"),
                        how: CHOOSE_HOW.into(),
                        brief: "claude-accounts.json にない",
                    },
                }));
            }
            Some(Err(reason)) => {
                return Some(Err(Refusal {
                    account: name,
                    host: host.clone(),
                    check: check_key(host, ""),
                    refused: Refused {
                        reason,
                        how: WRITE_HOW.into(),
                        brief: "この端末で使うフォルダを書いていない",
                    },
                }));
            }
        };
        let key = check_key(host, &account.config_dir);
        Some(match self.login_state(set, &key, remote, &account) {
            Ok(()) => Ok(account),
            Err(refused) => Err(Refusal {
                account: name,
                host: host.clone(),
                check: key,
                refused,
            }),
        })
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
    /// 確かめていなければ出さない（開始はそのまま断る）。
    fn ask_account(&self, project: &ProjectId, refusal: &Refusal) -> Result<(), StoreError> {
        let head = ask_head(project);
        let key = ask_key(project, refusal);
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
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
        if open.is_empty() {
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
            "deck-service: 企画 {} のアカウント {} を使えないので、作業を始めずに聞いた（{}）",
            project.0, refusal.account, id.0
        );
        Ok(())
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
        AttentionItem {
            id: AttentionId(format!("{key}{:x}", now.unix_secs())),
            kind: AttentionKind::Blocked,
            status: AttentionStatus::Open,
            ask: format!(
                "企画 {} の Claude アカウント {} を{}で使えないので、この企画の作業セッションを始めずに\
                 止めています（{}）。既定のアカウントには回しません。{}直ると、この判断待ちは閉じ、\
                 止めている作業は次の見回りで始まります。",
                project.0,
                refusal.account,
                self.account_host(&refusal.host),
                refusal.refused.reason,
                refusal.refused.how
            ),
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
            by_policy: None,
            reversal: None,
            display: None,
        }
    }

    /// 判断待ちがもう当てはまらないか。
    fn account_settled(
        &self,
        set: &AccountsUse,
        project: &ProjectId,
        account: &str,
        host: &HostId,
    ) -> bool {
        if set.account_name(project).as_deref() != Some(account) {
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
        !matches!(
            self.account_state(set, project, host, remote.as_ref()),
            Some(Err(_))
        )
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
                    self.account_settled(set, &project, &account, &host)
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
