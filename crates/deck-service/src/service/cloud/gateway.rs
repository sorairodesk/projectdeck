//! 窓口（Duet・Muse など、利用者が使うエージェントが bot とやり取りする口）。
//!
//! # 何をするか
//!
//! - クラウドの MCP（`/mcp-cloud`）に、窓口のトークン（`pda_`）を足す。トークンは送り手の名前（`duet`・
//!   `muse` など）ごとに作り、要求ごとにだれが送ったかが分かる。bot への発言の頭にも送り手を書く。
//! - bot から窓口への質問と報告を「便り」として残す（新しいものから [`MAIL_KEPT`] 件）。送り手は
//!   `read_mailbox` で読み、どこまで読んだかを送り手ごとに覚える。
//!
//! # 保存
//!
//! `<data_dir>/gateway.json`（本人だけが読める）。トークンは SHA-256 だけを残す。古い版はこのファイルを
//! 読まないので、戻したあとは窓口が使えないだけで、ほかは変わらない。

use std::collections::{BTreeMap, HashMap};

use super::*;
use crate::service::dot_writes::adopted_work;

/// 窓口のトークンの頭。
pub(crate) const AGENT_TOKEN_PREFIX: &str = "pda_";
/// 残す便りの数。
pub(super) const MAIL_KEPT: usize = 200;
/// 便り1通の本文の上限（文字数）。
pub(super) const MAIL_MAX_CHARS: usize = 4000;
/// 1回の `read_mailbox` で返す上限。
const READ_MAX: usize = 50;
/// 窓口から bot や作業セッションへ送る文の上限（文字数）。外から文脈を埋めさせない。
pub(crate) const SEND_MAX_CHARS: usize = 16_000;
/// 送り手の名前の長さの上限。
const AGENT_NAME_MAX: usize = 32;
/// `adopt_track` の承認の1行の上限（文字数）。
const APPROVAL_MAX_CHARS: usize = 200;

/// 窓口のトークン1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct AgentToken {
    /// 送り手の名前。
    pub agent: String,
    pub token_sha256: String,
    pub created_at: Timestamp,
    /// 最後に使った時刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<Timestamp>,
}

/// bot から窓口への便り。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct MailItem {
    pub id: u64,
    pub at: Timestamp,
    /// 書いた bot（dot の ID）。
    pub dot: String,
    /// `question` か `report`。
    pub kind: String,
    pub text: String,
    /// かかわる Issue（`owner/repo#12`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
}

/// `gateway.json` の中身。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct GatewayState {
    #[serde(default)]
    pub tokens: Vec<AgentToken>,
    #[serde(default)]
    pub mailbox: Vec<MailItem>,
    /// 次の便りの番号。
    #[serde(default)]
    pub next_mail: u64,
    /// 送り手ごとに、読んだ便りの番号。
    #[serde(default)]
    pub read_upto: BTreeMap<String, u64>,
    /// OAuth で登録したクライアント（Claude のコネクタなど）。
    #[serde(default)]
    pub clients: Vec<super::oauth::OAuthClient>,
    /// OAuth で渡したトークン（利用者が Deck で許可したつなぎ）。
    #[serde(default)]
    pub grants: Vec<super::oauth::OAuthGrant>,
}

/// 窓口の状態。
pub(super) struct Gateway {
    file: PathBuf,
    pub(super) state: Mutex<GatewayState>,
    /// OAuth の、覚えておくだけで書かないもの（許可を待つ要求と、渡したばかりの code）。
    pub(super) oauth: Mutex<super::oauth::OAuthMemory>,
}

/// 送り手の名前が使えるか。英小文字・数字・`-`・`_` の 1〜32 文字。
pub(super) fn check_agent_name(name: &str) -> Result<(), ApiError> {
    let valid = !name.is_empty()
        && name.len() <= AGENT_NAME_MAX
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    match valid {
        true => Ok(()),
        false => Err(invalid(
            "送り手の名前は英小文字・数字・- ・_ の 1〜32 文字にする（例：duet、muse）",
        )),
    }
}

impl Gateway {
    pub(super) fn open(file: PathBuf) -> io::Result<Self> {
        let state = match fs::read(&file) {
            // 読めないファイルで Deck ごと起動しないことはしない。脇へ寄せて空から始める
            // （トークンは作り直す）。
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(state) => state,
                Err(error) => {
                    let aside = file.with_extension("json.bad");
                    eprintln!(
                        "deck-service: 窓口: {} が読めないので {} へ寄せ、空から始める: {error}",
                        file.display(),
                        aside.display()
                    );
                    fs::rename(&file, &aside)?;
                    GatewayState::default()
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => GatewayState::default(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            file,
            state: Mutex::new(state),
            oauth: Mutex::default(),
        })
    }

    /// 写しを変えて書き、書けたときだけ覚えている状態を置き換える。書くのは錠を持ったままなので、
    /// 書き込みどうしが重ならず、古い写しが新しい中身を上書きすることもない。
    pub(super) fn change<T>(
        &self,
        apply: impl FnOnce(&mut GatewayState) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let mut state = lock(&self.state);
        let mut next = state.clone();
        let out = apply(&mut next)?;
        self.save(&next)?;
        *state = next;
        Ok(out)
    }

    fn save(&self, state: &GatewayState) -> Result<(), ApiError> {
        let mut text = serde_json::to_string_pretty(state).map_err(internal)?;
        text.push('\n');
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent).map_err(internal)?;
        }
        let tmp = self.file.with_extension("json.tmp");
        write_private(&tmp, text.as_bytes()).map_err(internal)?;
        fs::rename(&tmp, &self.file).map_err(internal)
    }

    /// トークンが窓口のものなら、送り手の名前を返す。比べるのは SHA-256 どうしで、時間は一定にする。
    pub(super) fn agent_of(&self, token: &str, now: Timestamp) -> Option<String> {
        let hashed = sha256_hex(token.as_bytes());
        let mut state = lock(&self.state);
        let mut found = None;
        for entry in &state.tokens {
            if same(&hashed, &entry.token_sha256) && found.is_none() {
                found = Some(entry.agent.clone());
            }
        }
        // OAuth で渡したトークン（期限の内のもの）。
        for grant in &state.grants {
            if same(&hashed, &grant.access_sha256) && now < grant.access_expires && found.is_none()
            {
                found = Some(grant.agent.clone());
            }
        }
        let agent = found?;
        // 最後に使った時刻は覚えておくだけで、ここではファイルに書かない（要求のたびに書かず、
        // 錠の外で古い写しを書き戻すこともない）。ほかの変更を書くときに一緒に残る。
        for entry in state.tokens.iter_mut().filter(|t| t.agent == agent) {
            entry.last_seen = Some(now);
        }
        Some(agent)
    }

    /// 送り手のトークンを作り直す（前のものは使えなくなる）。値はこのときだけ返す。
    pub(super) fn new_token(&self, agent: &str, now: Timestamp) -> Result<String, ApiError> {
        check_agent_name(agent)?;
        let token = new_token(AGENT_TOKEN_PREFIX).map_err(internal)?;
        let hashed = sha256_hex(token.as_bytes());
        self.change(|state| {
            state.tokens.retain(|t| t.agent != agent);
            state.tokens.push(AgentToken {
                agent: agent.to_owned(),
                token_sha256: hashed,
                created_at: now,
                last_seen: None,
            });
            Ok(())
        })?;
        Ok(token)
    }

    /// 送り手のトークンを取り消す（OAuth でつないだものも）。なかったら `false`。
    pub(super) fn revoke(&self, agent: &str) -> Result<bool, ApiError> {
        {
            let state = lock(&self.state);
            if !state.tokens.iter().any(|t| t.agent == agent)
                && !state.grants.iter().any(|g| g.agent == agent)
            {
                return Ok(false);
            }
        }
        self.change(|state| {
            state.tokens.retain(|t| t.agent != agent);
            state.grants.retain(|g| g.agent != agent);
            Ok(true)
        })
    }

    /// bot の便りを残す。番号を返す。
    pub(super) fn post(
        &self,
        dot: &str,
        kind: &str,
        text: &str,
        issue: Option<String>,
        now: Timestamp,
    ) -> Result<u64, ApiError> {
        self.change(|state| {
            state.next_mail += 1;
            let id = state.next_mail;
            state.mailbox.push(MailItem {
                id,
                at: now,
                dot: dot.to_owned(),
                kind: kind.to_owned(),
                text: text.to_owned(),
                issue,
            });
            let over = state.mailbox.len().saturating_sub(MAIL_KEPT);
            state.mailbox.drain(..over);
            Ok(id)
        })
    }

    /// 送り手が便りを読む。`after` を省くと、その送り手がまだ読んでいないものから。読んだ分を覚える。
    pub(super) fn read(
        &self,
        agent: &str,
        after: Option<u64>,
        limit: Option<usize>,
        visibility: impl Fn(&str) -> (Vec<ProjectId>, bool),
    ) -> Result<Value, ApiError> {
        let limit = limit.unwrap_or(20).clamp(1, READ_MAX);
        let state = lock(&self.state).clone();
        let saved = state.read_upto.get(agent).copied().unwrap_or(0);
        let from = after.unwrap_or(saved);
        let newer: Vec<&MailItem> = state.mailbox.iter().filter(|m| m.id > from).collect();
        let items: Vec<Value> = newer
            .iter()
            .take(limit)
            .map(|m| {
                let (projects, withheld) = visibility(&m.dot);
                json!({
                    "id": m.id,
                    "at": m.at,
                    "dot": m.dot,
                    "kind": m.kind,
                    "projects": projects,
                    "issue": m.issue,
                    "text": if withheld { None } else { Some(&m.text) },
                    "content_withheld": withheld,
                })
            })
            .collect();
        let has_more = newer.len() > items.len();
        let latest = state.next_mail;
        let oldest = state.mailbox.first().map(|m| m.id);
        // 読む前に古いものから消えた便りがあったか（受け箱は新しい MAIL_KEPT 件だけ残す）。
        let missed = oldest.is_some_and(|oldest| oldest > from + 1);
        // 読んだ位置は、after を省いて続きを読んだときだけ進める（読み直しで飛ばさない）。
        let last = items.last().and_then(|m| m["id"].as_u64());
        if after.is_none()
            && let Some(last) = last
            && last > saved
        {
            let agent = agent.to_owned();
            self.change(move |state| {
                let seen = state.read_upto.entry(agent).or_insert(0);
                *seen = (*seen).max(last);
                Ok(())
            })?;
        }
        Ok(json!({
            "items": items,
            "has_more": has_more,
            "latest": latest,
            "oldest": oldest,
            "missed": missed,
            "note": "bot からの質問（question）と報告（report）。古い順。bot は返事を待たずに自分で決めて進むので、答えるときは send_to_dot で、便りの id を添えて送る。content_withheld の便りは、既定でない Claude のアカウントの企画で、利用者が窓口から読んでよいにしていないので本文（text）を出さない。",
        }))
    }

    /// 設定の API に出す、送り手の一覧（トークンの値は出さない）。
    pub(super) fn agents(&self) -> Value {
        let state = lock(&self.state);
        let mut list: Vec<Value> = state
            .tokens
            .iter()
            .map(|t| {
                json!({
                    "agent": t.agent,
                    "via": "token",
                    "created_at": t.created_at,
                    "last_seen": t.last_seen,
                })
            })
            .collect();
        list.extend(state.grants.iter().map(|g| {
            let client = state
                .clients
                .iter()
                .find(|c| c.client_id == g.client_id)
                .map(|c| c.name.as_str());
            json!({
                "agent": g.agent,
                "via": "oauth",
                "client": client,
                "created_at": g.created_at,
                "refresh_expires": g.refresh_expires,
            })
        }));
        json!(list)
    }
}

/// 窓口から作業セッションへ送る発言の頭。
fn session_prefix(agent: &str) -> String {
    format!(
        "［Deck の窓口から：{agent}］利用者が許可したエージェントが、Deck の MCP 窓口から送った依頼です。\n\n"
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PostArgs {
    kind: String,
    text: String,
    #[serde(default)]
    issue: Option<String>,
}

impl Service {
    /// `Authorization` が窓口のトークンなら、送り手の名前。
    pub(crate) fn cloud_agent(&self, authorization: Option<&str>) -> Option<String> {
        self.cloud
            .get()?
            .agent_token(authorization, self.clock.now())
    }

    /// `POST /v2/cloud/agents/{agent}/token`：送り手のトークンを作り直す。値はこの応答でだけ返す。
    pub(crate) fn cloud_new_agent_token(&self, agent: &str) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let token = access.gateway.new_token(agent, self.clock.now())?;
        Ok(json!({
            "agent": agent,
            "token": token,
            "note": "値はこの応答でだけ返す。コネクタの Authorization: Bearer に入れる。",
        }))
    }

    /// `DELETE /v2/cloud/agents/{agent}/token`。
    pub(crate) fn cloud_revoke_agent_token(&self, agent: &str) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let revoked = access.gateway.revoke(agent)?;
        Ok(json!({ "agent": agent, "revoked": revoked }))
    }

    /// 設定の API に出す、窓口の送り手。
    pub(super) fn cloud_agents_status(&self, access: &CloudAccess) -> Value {
        access.gateway.agents()
    }

    /// 窓口の `read_mailbox`。
    pub(crate) fn cloud_agent_read_mailbox(
        &self,
        agent: &str,
        arguments: &Value,
    ) -> Result<Value, ApiError> {
        let access = self.cloud_access()?;
        let after = arguments["after"].as_u64();
        let limit = arguments["limit"]
            .as_u64()
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX));
        // 既定でないアカウントの企画の bot の便りは、読んでよいにしていなければ本文を伏せる（#646。
        // read_session・read_events と同じ。どの企画から何の種類の便りが来たかは残す）。
        let seen = self.gateway_visibility();
        let dots: HashMap<String, Vec<ProjectId>> = self
            .coordinators()
            .map(|list| {
                list.coordinators
                    .into_iter()
                    .map(|dot| (dot.id.0, dot.scope))
                    .collect()
            })
            .unwrap_or_default();
        access.gateway.read(agent, after, limit, |dot| {
            let scope = dots.get(dot).cloned().unwrap_or_default();
            let withheld = seen.mail_withheld(&scope);
            (scope, withheld)
        })
    }

    /// 窓口の `read_session`：作業セッション（統括 bot でないもの）の最近の発言。
    pub(crate) fn cloud_agent_read_session(&self, arguments: &Value) -> Result<Value, ApiError> {
        let session = session_argument(arguments)?;
        let number = |key: &str| arguments[key].as_u64().and_then(|n| u32::try_from(n).ok());
        // Deck が起こした作業セッションだけ（統括 bot と、PC で手で開いたセッションは読ませない）。
        self.dot_send_target(&session)?;
        // 既定でない Claude のアカウントの会話は、窓口に出さない（#646、service/cloud/sessions.rs）。
        self.refuse_withheld_session(&session)?;
        self.read_session_messages(&session, number("limit"), number("before"))
    }

    /// 窓口の `send_to_session`：Deck が持つ作業セッションに、送り手の名前を付けて送る。
    pub(crate) fn cloud_agent_send_to_session(
        &self,
        agent: &str,
        arguments: &Value,
    ) -> Result<Value, ApiError> {
        let session = session_argument(arguments)?;
        let text = gateway_text(arguments)?;
        let mut runtime = lock(&self.runtime);
        let on_codex = self.dot_message_target(&session)?.provider == Provider::Codex;
        // 送ってよいのは、利用者が採用した Track の Issue の作業セッションだけ。ほかのセッションへ
        // 窓口から仕事を足させない（拾う Issue の決まりを、送るだけで越えないように）。
        let state = lock(&self.inner).store.state()?;
        if !state.bindings.iter().any(|b| {
            b.session == session
                && matches!(&b.target, BindingTarget::Work(work) if adopted_work(&state, work))
        }) {
            return Err(api_error(
                ApiErrorKind::Forbidden,
                "採用した Track（Todo・作業中・Preview）につないだ Issue の作業セッションにだけ送れる。ほかは send_to_dot で bot に頼む",
            ));
        }
        self.refuse_stopped_session(&session)?;
        let text = format!("{}{text}", session_prefix(agent));
        // 版の切り替えの前のドレインの間と、相手が作業中の間は、渡さずにためる。
        let draining = self.draining();
        let sent = self
            .bot_send_to_session(runtime.as_mut(), &session, &text, &[])?
            .accepted(self.bot_running())?;
        if sent.queued {
            let note = if on_codex {
                "順番待ちに入れた。手が空いていればすぐ、作業中なら今のターンのあとに渡る。少し待ってから read_session で読む。"
            } else if draining {
                "版の切り替えの準備中なので、順番待ちにためた。切り替えのあとに渡る。少し待ってから read_session で読む。"
            } else {
                "作業中なので、順番待ちにためた。今のターンのあとに渡る。少し待ってから read_session で読む。"
            };
            return Ok(json!({ "session": session, "queued": true, "note": note }));
        }
        Ok(json!({
            "session": session,
            "note": "送っただけで、返事はまだ。少し待ってから read_session で読む。",
        }))
    }

    /// dot の MCP の `post_to_gateway`：窓口への質問か報告を残す。
    pub(crate) fn dot_post_to_gateway(
        &self,
        coordinator: &CoordinatorId,
        input: &Value,
    ) -> Result<Value, ApiError> {
        let args = PostArgs::deserialize(input)
            .map_err(|error| invalid(format!("引数が正しくない: {error}")))?;
        if !matches!(args.kind.as_str(), "question" | "report") {
            return Err(invalid("kind は question か report"));
        }
        let text = args.text.trim();
        if text.is_empty() || text.chars().count() > MAIL_MAX_CHARS {
            return Err(invalid(format!("text は 1〜{MAIL_MAX_CHARS} 文字にする")));
        }
        let issue = args
            .issue
            .map(|issue| issue.trim().to_owned())
            .filter(|issue| !issue.is_empty());
        if issue
            .as_ref()
            .is_some_and(|issue| issue.chars().count() > 200)
        {
            return Err(invalid("issue は owner/repo#12 の形で書く"));
        }
        // dot があるかを確かめる（ない dot の名前で残さない）。
        self.coordinator_scope(coordinator)?;
        let Some(access) = self.cloud.get() else {
            return Err(invalid(
                "窓口がない（config.json の cloud_mcp を設定していない）。返事を待たずに、自分で決めて進める",
            ));
        };
        let id = access
            .gateway
            .post(&coordinator.0, &args.kind, text, issue, self.clock.now())?;
        Ok(json!({
            "status": "posted",
            "id": id,
            "note": "窓口に残した。返事を待たずに自分で決めて進め、決めたことは作業の PR の説明に書かせる。返事は「【ほかのエージェントの窓口から】」の発言で届くことがある。",
        }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdoptArgs {
    track: TrackId,
    /// 利用者がどこで・いつ承認したかの1行。
    approval: String,
}

/// 制御文字と、見えない書式の文字（幅のない空白・向きの上書きなど）。窓口から来た文から取り除く。
pub(in crate::service) fn invisible(c: char) -> bool {
    c.is_control() || super::oauth::invisible(c)
}

/// 承認の1行を、空白をまとめ、見えない文字を除いた1行にする。空と長すぎるものは断る。
pub(super) fn approval_line(text: &str) -> Result<String, ApiError> {
    let visible: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !invisible(*c))
        .collect();
    let line = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return Err(invalid(
            "approval に、利用者がどこで・いつ指示したかを1行で書く（例：Duet のチャット 2026-12-14 11:38 JST、利用者の指示）",
        ));
    }
    if line.chars().count() > APPROVAL_MAX_CHARS {
        return Err(invalid(format!(
            "approval は {APPROVAL_MAX_CHARS} 文字までの1行にする"
        )));
    }
    Ok(line)
}

/// 公開の Issue のコメントに、外から来た文（題・承認の1行）を書くときの形。人を呼ぶ `@`、ほかの Issue を
/// 指す `#`、Markdown と HTML の記号を全角にし、ただの文として見せる。秘密らしいものは伏せる。
fn plain_text(text: &str) -> String {
    crate::redact::redacted(text)
        .chars()
        .map(|c| match c {
            '@' => '＠',
            '#' => '＃',
            '<' => '＜',
            '>' => '＞',
            '[' => '［',
            ']' => '］',
            '(' => '（',
            ')' => '）',
            '!' => '！',
            '`' => '｀',
            '*' => '＊',
            '_' => '＿',
            '|' => '｜',
            '\\' => '＼',
            '~' => '～',
            c if invisible(c) => ' ',
            c => c,
        })
        .collect()
}

/// 採用を残す Issue のコメント。送り手と時刻（Deck が決めるもの）を先に書く。
fn adopt_comment(title: &str, agent: &str, approval: &str, now: Timestamp) -> String {
    format!(
        "Deck の窓口から、この Issue の Track「{}」を Idea から Todo に上げました（採用）。\n\n- 送り手：{agent}\n- Deck が受けた時刻：{now}\n- 承認（送り手が書いた1行）：{}",
        plain_text(title),
        plain_text(approval),
    )
}

impl Service {
    /// 窓口の `adopt_track`：利用者がチャットで指示した Track を、Idea から Todo に上げる。ほかの列への
    /// 動きと、Idea にない Track は断る。動かしたら Track のスレッドと、つないだ Issue に承認を残す。
    pub(crate) fn cloud_agent_adopt_track(
        &self,
        agent: &str,
        arguments: &Value,
    ) -> Result<Value, ApiError> {
        let args = AdoptArgs::deserialize(arguments)
            .map_err(|error| invalid(format!("引数が正しくない: {error}")))?;
        let approval = approval_line(&args.approval)?;
        self.cloud_access()?;
        let now = self.clock.now();
        let track = {
            // Track の API と同じ順にロックを取り、確かめてから記録するまで `inner` を持つ（取得も
            // Track を書くので、間に手放すと列が変わりうる）。
            let _writes = lock(&self.runtime);
            let mut inner = lock(&self.inner);
            let state = inner.store.state()?;
            let found = state
                .tracks
                .iter()
                .find(|t| t.id == args.track && t.archived_at.is_none())
                .ok_or_else(|| not_found(format!("Track {}", args.track)))?;
            if merge_queue::adopted_column(found.column) {
                return Err(conflict(format!(
                    "Track「{}」はもう採用済み（「{}」にある）なので、何もしない",
                    found.title,
                    super::super::tracks::column_name(found.column)
                )));
            }
            if found.column != Column::Idea {
                return Err(conflict(format!(
                    "Track「{}」は Idea ではなく「{}」にあるので動かさない。この道具は Idea から Todo に上げるだけ",
                    found.title,
                    super::super::tracks::column_name(found.column)
                )));
            }
            let request = UpdateTrackRequest {
                title: None,
                column: Some(Column::Todo),
                priority: None,
                clear_priority: false,
                tags: None,
                // `once` を通さないので、鍵は使わない（2度目は Idea にないので断る）。
                idempotency_key: IdempotencyKey(String::new()),
                clear_model: false,
                model: None,
            };
            let change = super::super::tracks::updated_track(&state, &args.track, &request, now)?;
            // 採用の記録は、上げたのと同じ書き込みで残す（#319）。承認の文も残す。
            let by = deck_api::TrackActor::Gateway(agent.to_owned());
            let records = change.records(&by, Some(&approval), now);
            let (track, events, moves) = self.track_records(change);
            let events = batch(&inner, now, events)?;
            let count = events.len();
            let rev = inner.store.write_with_records(
                now,
                deck_store::StoreWrite {
                    events,
                    moves,
                    response: None,

                    ..StoreWrite::default()
                },
                &records,
                None,
            )?;
            self.publish(&inner, rev, count)?;
            track
        };
        // 記録はここから。書けなくても、上げたことは取り消さない（書けなかったものを返す）。
        let line = format!(
            "窓口（{agent}）が、利用者の承認を受けて列を「Idea」から「Todo」に上げた。承認：{approval}"
        );
        // 状態は先に読んで錠を放す（`post_milestone` が `inner` を取る）。
        let state = lock(&self.inner).store.state();
        let thread = state.map_err(ApiError::from).and_then(|state| {
            self.post_milestone(&state, &track, &line, &format!("adopt:{}", now.unix_secs()))
        });
        let body = adopt_comment(&track.title, agent, &approval, now);
        let mut written = Vec::new();
        let mut failed = Vec::new();
        for link in &track.links {
            let TrackItem::Issue(item) = &link.item else {
                continue;
            };
            match self.issues.comment(item.repo(), item.number(), &body) {
                Ok(comment) => {
                    written.push(json!({ "issue": item.to_string(), "url": comment.url }))
                }
                Err(error) => {
                    failed.push(json!({ "issue": item.to_string(), "error": error.to_string() }))
                }
            }
        }
        Ok(json!({
            "status": "adopted",
            "track": track.id.0,
            "title": track.title,
            "column": "todo",
            "thread": match thread {
                Ok(()) => json!("written"),
                Err(error) => json!({ "error": error.message }),
            },
            "comments": written,
            "failed": failed,
            "note": "Todo に上げた。bot が拾えるようになる。作業を頼むときは send_to_dot で bot に送る。Todo より先へは動かさない（Deck が作業と PR から動かす）。",
        }))
    }
}

fn session_argument(arguments: &Value) -> Result<SessionId, ApiError> {
    arguments["session"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| SessionId(s.into()))
        .ok_or_else(|| invalid("session を指定する"))
}

/// 窓口から送る文（`text`）。空と長すぎるものは断る。
pub(crate) fn gateway_text(arguments: &Value) -> Result<&str, ApiError> {
    let text = arguments["text"].as_str().unwrap_or_default();
    if text.trim().is_empty() {
        return Err(invalid("text が空"));
    }
    if text.chars().count() > SEND_MAX_CHARS {
        return Err(invalid(format!(
            "text は {SEND_MAX_CHARS} 文字まで。長い資料は Issue や文書に置いて、場所を送る"
        )));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn gateway() -> (tempfile::TempDir, Gateway) {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path().join("gateway.json")).unwrap();
        (dir, gateway)
    }

    #[test]
    fn tokens_name_the_sender_and_can_be_replaced_or_revoked() {
        let (dir, gateway) = gateway();
        let duet = gateway.new_token("duet", at(100)).unwrap();
        let muse = gateway.new_token("muse", at(100)).unwrap();
        assert!(duet.starts_with(AGENT_TOKEN_PREFIX));
        assert_eq!(gateway.agent_of(&duet, at(200)).as_deref(), Some("duet"));
        assert_eq!(gateway.agent_of(&muse, at(200)).as_deref(), Some("muse"));
        assert_eq!(gateway.agent_of("pda_wrong", at(200)), None);
        // 作り直すと前のものは通らない。
        let again = gateway.new_token("duet", at(300)).unwrap();
        assert_eq!(gateway.agent_of(&duet, at(400)), None);
        assert_eq!(gateway.agent_of(&again, at(400)).as_deref(), Some("duet"));
        // 保存したものを読み直しても同じ。値は残さない。
        let text = fs::read_to_string(dir.path().join("gateway.json")).unwrap();
        assert!(!text.contains(&again));
        let reopened = Gateway::open(dir.path().join("gateway.json")).unwrap();
        assert_eq!(reopened.agent_of(&again, at(500)).as_deref(), Some("duet"));
        assert!(gateway.revoke("duet").unwrap());
        assert!(!gateway.revoke("duet").unwrap());
        assert_eq!(gateway.agent_of(&again, at(600)), None);
        assert!(gateway.new_token("Duet", at(700)).is_err());
        assert!(gateway.new_token("", at(700)).is_err());
    }

    #[test]
    fn each_sender_reads_the_mail_it_has_not_read() {
        let (_dir, gateway) = gateway();
        for n in 0..3 {
            gateway
                .post("global", "question", &format!("問い{n}"), None, at(n))
                .unwrap();
        }
        let open = |_: &str| (Vec::new(), false);
        let first = gateway.read("duet", None, Some(2), open).unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), 2);
        assert_eq!(first["has_more"], true);
        let rest = gateway.read("duet", None, None, open).unwrap();
        assert_eq!(rest["items"][0]["text"], "問い2");
        assert_eq!(
            gateway.read("duet", None, None, open).unwrap()["items"],
            json!([])
        );
        // ほかの送り手は、自分の読んだところから。
        assert_eq!(
            gateway.read("muse", None, None, open).unwrap()["items"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        // after を渡せば読み直せる。
        assert_eq!(
            gateway.read("duet", Some(0), Some(1), open).unwrap()["items"][0]["id"],
            1
        );
    }

    #[test]
    fn old_mail_is_dropped() {
        let (_dir, gateway) = gateway();
        for n in 0..(MAIL_KEPT as i64 + 5) {
            gateway.post("global", "report", "r", None, at(n)).unwrap();
        }
        let state = lock(&gateway.state);
        assert_eq!(state.mailbox.len(), MAIL_KEPT);
        assert_eq!(state.mailbox[0].id, 6);
    }
}
