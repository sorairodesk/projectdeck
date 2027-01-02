//! `gh` の関門（#306、[`crate::gh_gate`]）を会話に渡し、関門が止めたことを判断待ちにする。

use std::sync::OnceLock;

use deck_api::*;
use deck_sources::GhAccounts;
use deck_store::StoreError;

use super::{MAX_PAGE, Service, lock};
use crate::gh_gate::{Blocked, GhGate, GhIdentities};

/// 判断待ちの ID の頭。続けて、関門の記録の名前（会話と名義の組）と開いた時刻。
const PREFIX: &str = "gh-identity:";
/// 読んでいる記録の名前の頭。
const READING: &str = ".reading-";

/// 会話の `gh` を決めるもの：owner ごとのアカウントのフォルダと、名義の関門。
pub(crate) struct SessionGh {
    accounts: GhAccounts,
    gate: OnceLock<GhGate>,
}

impl SessionGh {
    pub(super) fn new(accounts: GhAccounts) -> Self {
        Self {
            accounts,
            gate: OnceLock::new(),
        }
    }

    pub(super) fn accounts(&self) -> &GhAccounts {
        &self.accounts
    }

    /// 会話に足す名義の関門の環境変数。関門がないか、どの owner も名義を決めていなければ空。
    pub(super) fn gate_env<'a>(
        &self,
        owners: impl IntoIterator<Item = &'a str>,
    ) -> Vec<(String, String)> {
        self.gate
            .get()
            .map(|gate| gate.env(owners))
            .unwrap_or_default()
    }

    /// 会話に何も渡さないか（アカウントも名義も決めていない）。
    pub(super) fn is_empty(&self) -> bool {
        self.accounts.is_empty() && self.gate.get().is_none()
    }
}

impl Service {
    /// 名義の関門を `dir`（`<data_dir>/gh-gate`）に置く。起動のときに1度だけ渡す。名義を1つも決めて
    /// いなければ何も置かず、どの会話も今までどおり。
    pub fn enable_gh_gate(
        &self,
        identities: GhIdentities,
        dir: &std::path::Path,
    ) -> Result<(), String> {
        if identities.is_empty() {
            return Ok(());
        }
        let path = std::env::var_os("PATH");
        let gate = GhGate::install(identities, dir, path.as_deref())?;
        self.gh_accounts
            .gate
            .set(gate)
            .map_err(|_| "gh の名義はもう決めてある".to_string())
    }

    /// 関門が止めた記録を判断待ちにする（定期の処理）。判断待ちにした記録は消す。
    pub fn gh_gate_tick(&self) {
        let Some(gate) = self.gh_accounts.gate.get() else {
            return;
        };
        // 切り替えの途中なら、次の版が拾う。
        if self.draining() {
            return;
        }
        let dir = gate.blocked_dir();
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!(
                    "deck-service: gh の関門の記録を読めない: {}: {error}",
                    dir.display()
                );
                return;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            // 数字と `-` だけの名前が、書き終えた記録（`.` で始まるものは書いている途中）。`.reading-` は、
            // 前の回に判断待ちにできなかったか、途中で Deck が止まったもの。
            let Some(key) = name
                .to_str()
                .map(|name| name.strip_prefix(READING).unwrap_or(name))
                .filter(|key| {
                    !key.is_empty() && key.chars().all(|c| c.is_ascii_digit() || c == '-')
                })
            else {
                continue;
            };
            // 読んでから消すまでに置かれた次の記録を消さないよう、先に名前を変える。
            let path = dir.join(format!("{READING}{key}"));
            let read = std::fs::rename(entry.path(), &path).and_then(|()| std::fs::read(&path));
            let text = match read {
                Ok(text) => text,
                // 同じ会話の新しい記録を先に読んで、消した。
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    eprintln!("deck-service: gh の関門の記録 {key} を読めない: {error}");
                    continue;
                }
            };
            // フォルダの名前は UTF-8 とは限らない。
            match Blocked::read(&String::from_utf8_lossy(&text)) {
                Some(blocked) => {
                    if let Err(error) = self.ask_gh_identity(key, &blocked) {
                        // 記録を残し、次の回にもう一度試す。
                        eprintln!("deck-service: gh の名義の判断待ちを出せない: {error}");
                        continue;
                    }
                }
                None => eprintln!("deck-service: gh の関門の記録 {key} の形が違うので捨てる"),
            }
            if let Err(error) = std::fs::remove_file(&path) {
                eprintln!(
                    "deck-service: gh の関門の記録 {} を消せない: {error}",
                    path.display()
                );
            }
        }
    }

    /// 止めた1件の判断待ちを開く。同じ会話・同じ名義の食い違いが開いているか、この記録のあとに答えて
    /// あれば、開かない。
    fn ask_gh_identity(&self, key: &str, blocked: &Blocked) -> Result<(), StoreError> {
        let prefix = format!("{PREFIX}{key}:");
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        let same = |item: &AttentionItem| item.id.0.starts_with(&prefix);
        if state.open_attention.iter().any(same)
            || inner.store.closed_attention(MAX_PAGE)?.iter().any(|item| {
                same(item)
                    && item
                        .resolved_at
                        .is_some_and(|at| at.unix_secs() >= blocked.at)
            })
        {
            return Ok(());
        }
        let session = find_session(&state.sessions, blocked);
        let item = AttentionItem {
            id: AttentionId(format!("{prefix}{:x}", now.unix_secs())),
            kind: AttentionKind::Blocked,
            status: AttentionStatus::Open,
            ask: ask_text(blocked),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session,
            permission: None,
            answer: None,
            created_at: now,
            resolved_at: None,
            // 名義を直すのは利用者だけなので、期限で進めない。
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        };
        self.record(&mut inner, now, DeckEvent::AttentionOpened(item))
    }
}

/// 止めた会話。ID が分からないか知らないものなら、作業フォルダがいちばん深く合う会話（同じ深さなら
/// 後から始めたもの）。
fn find_session(sessions: &[AgentSession], blocked: &Blocked) -> Option<SessionId> {
    // 観測しているだけの会話には付けない（会話の中で起こした `claude` も、外の会話として見つかる）。
    let owned = || sessions.iter().filter(|s| s.ownership.accepts_send());
    if let Some(session) = owned().find(|s| Some(&s.id.0) == blocked.session.as_ref()) {
        return Some(session.id.clone());
    }
    let cwd = std::path::Path::new(blocked.cwd.as_deref()?);
    owned()
        .filter_map(|session| {
            let root = session.cwd.as_deref().filter(|root| !root.is_empty())?;
            cwd.starts_with(root)
                .then_some((root.len(), session.started_at, &session.id))
        })
        .max_by_key(|(depth, at, _)| (*depth, *at))
        .map(|(_, _, id)| id.clone())
}

fn ask_text(blocked: &Blocked) -> String {
    let why = match (&blocked.expected, &blocked.actual) {
        (None, _) => {
            "企画の GitHub の owner ごとに決めた名義が違い、どれで書くかを決められません".into()
        }
        (Some(expected), None) => {
            format!("決めた名義は {expected} ですが、gh の今の名義を読めません")
        }
        (Some(expected), Some(actual)) => {
            format!("決めた名義は {expected} ですが、gh の今の名義は {actual} です")
        }
    };
    let kind = match blocked.kind.as_str() {
        "other" => "gh（一覧にないコマンド）".to_string(),
        kind => format!("gh {kind}"),
    };
    let repo = match &blocked.repo {
        Some(repo) => format!("、リポジトリ: {repo}"),
        None => String::new(),
    };
    format!(
        "会話の中の gh の書き込みを、名義を確かめられないので止めました（GitHub には何も書いていません）。\
         {why}。コマンド: {kind}{repo}。gh の名義を直してから、この判断待ちを閉じ、会話に続けてよいと送ってください。"
    )
}
