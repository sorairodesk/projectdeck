//! 企画ごとの Claude のアカウント（#646、docs/claude-accounts.md）。
//!
//! 設定の隣の `claude-accounts.json` で企画にアカウントを書くと、その企画の作業セッションだけを、
//! そのアカウントのフォルダ（`CLAUDE_CONFIG_DIR`）で起こす。統括 bot・全体の bot・独立レビューは
//! 今までどおり。起こす前にその端末でフォルダがありログインできているかを確かめ、だめなら始めずに
//! 判断待ちを出す（黙って既定のアカウントには回さない）。直れば判断待ちは閉じ、止めていた作業は次の
//! 見回りで始まる。

use std::collections::HashMap;
use std::sync::Arc;

use deck_agent::{ClaudeAccount, LoginCheck, LoginState, RemoteHost};
use deck_api::*;
use deck_store::{StoreError, StoredState};

use super::{MAX_PAGE, Service, attention_timeout, conflict, lock, project_of};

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

/// 企画のアカウントを使えないので開始を断ったときの理由か。
pub(crate) fn is_account_refusal(message: &str) -> bool {
    message.starts_with(REFUSAL_HEAD)
}

/// 企画のアカウントを使えない判断待ちか。
pub(crate) fn is_account_ask(id: &AttentionId) -> bool {
    id.0.starts_with(ACCOUNT_ASK_PREFIX)
}

/// 読んだ設定と、ログインの確かめ方。
pub(super) struct AccountsUse {
    /// 窓口の `read_session` の守り（service/cloud/gateway.rs）も、企画のアカウントを引く。
    pub(super) accounts: crate::ClaudeAccounts,
    check: Arc<dyn LoginCheck>,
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
    /// 渡さないか、どの企画にも書いていなければ、今までどおり。
    pub fn enable_claude_accounts(
        &self,
        accounts: crate::ClaudeAccounts,
        check: Arc<dyn LoginCheck>,
    ) -> Result<(), String> {
        if accounts.is_empty() {
            return Ok(());
        }
        self.claude_accounts
            .set(AccountsUse { accounts, check })
            .map_err(|_| "企画ごとの Claude のアカウントはもう決めてある".to_string())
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
                    refusal.refused.reason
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
        let name = set.accounts.account_of(project)?.to_string();
        let account = match set.accounts.for_project(project, host)? {
            Ok(account) => account,
            Err(reason) => {
                return Some(Err(Refusal {
                    account: name,
                    host: host.clone(),
                    check: check_key(host, ""),
                    refused: Refused {
                        reason,
                        how: WRITE_HOW.into(),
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
            }),
            LoginState::NotLoggedIn => Err(Refused {
                reason: format!("フォルダ {dir} でログインしていない"),
                how: format!("{LOGIN_HOW}{login}"),
            }),
            LoginState::Unchecked(reason) => Err(Refused {
                reason,
                how: CHECK_HOW.into(),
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
        if set.accounts.account_of(project) != Some(account) {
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
