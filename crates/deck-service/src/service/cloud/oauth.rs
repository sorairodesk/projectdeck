//! 窓口の OAuth（MCP の認可）。コネクタを足すときに Connect を押すだけでつながるようにする。
//!
//! # 流れ
//!
//! 1. クライアント（Claude のコネクタ）が `register` で自分を登録する（Dynamic Client Registration）。
//!    戻り先（`redirect_uri`）は [`REDIRECT_URIS`] のどれかとそのまま同じものだけ受ける。
//! 2. 利用者のブラウザが `authorize` に来ると、Deck の判断待ちに「Duet として許可／Muse として許可／
//!    断る」を出し、ブラウザには照合の番号を出して待たせる。窓口はインターネットに出ているので、だれでも
//!    Connect を押せる。利用者は、自分で押したページと同じ番号のときだけ許可する。待たせるページは、
//!    Connect を押したブラウザ（`authorize` で渡した Cookie）にだけ答える。
//! 3. 許可されたら、ブラウザを戻り先へ code つきで戻す。クライアントは `token` で code と PKCE（S256）の
//!    verifier を渡し、窓口のトークン（`pda_`、送り手は許可で選んだ名前）と更新のトークンを受け取る。
//!
//! 許可を待つ要求と code は覚えておくだけで書かない（再起動で消えたら、もう一度 Connect を押す）。
//! 登録したクライアントと渡したトークンは `gateway.json` に SHA-256 で残す。

use base64::Engine;

use super::*;

/// 戻り先として受けるもの。Claude のコネクタの戻り先そのもので、ほかのパスや query は受けない。
const REDIRECT_URIS: [&str; 2] = [
    "https://claude.ai/api/mcp/auth_callback",
    "https://claude.com/api/mcp/auth_callback",
];
/// 窓口のトークンの期限（秒）。
pub(super) const ACCESS_SECS: i64 = 60 * 60;
/// 更新のトークンの期限（秒）。使うたびに新しくする。
const REFRESH_SECS: i64 = 60 * 24 * 60 * 60;
/// 許可を待つ時間（秒）。過ぎたら判断待ちは Deck が閉じる。
const PENDING_SECS: i64 = 10 * 60;
/// code の期限（秒）。
const CODE_SECS: i64 = 5 * 60;
/// 同時に許可を待てる要求の数。
const PENDING_MAX: usize = 3;
/// 1時間に受ける `authorize` の数（`register` も別に同じ数）。
const PER_HOUR: usize = 20;
/// 残すクライアントの数。
const CLIENTS_MAX: usize = 30;
/// 更新のトークンの頭。
const REFRESH_PREFIX: &str = "pdr_";
/// code の頭。
const CODE_PREFIX: &str = "pdo_";
/// 判断待ちの ID の頭。`gateway-connect:<要求の ID>`。
const ATTENTION_PREFIX: &str = "gateway-connect:";

/// MCP 窓口の接続の許可の判断待ちか。おやすみモードの夜も、携帯に知らせるのはこれだけ（#412）。
pub(crate) fn is_connect_ask(id: &AttentionId) -> bool {
    id.0.starts_with(ATTENTION_PREFIX)
}
/// 許可の選択肢と、選んだときの送り手。最後は断る。
const CHOICES: [(&str, Option<&str>); 3] = [
    ("Duet として許可", Some("duet")),
    ("Muse として許可", Some("muse")),
    ("断る", None),
];

/// 登録したクライアント。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OAuthClient {
    pub client_id: String,
    /// クライアントが名乗った名前（相手が書いたもの。画面に出すときは引用として扱う）。
    pub name: String,
    pub redirect_uris: Vec<String>,
    pub created_at: Timestamp,
}

/// 渡したトークン。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OAuthGrant {
    /// 許可で選んだ送り手。
    pub agent: String,
    pub client_id: String,
    pub access_sha256: String,
    pub access_expires: Timestamp,
    pub refresh_sha256: String,
    pub refresh_expires: Timestamp,
    pub created_at: Timestamp,
}

/// 許可を待つ要求。
#[derive(Debug, Clone)]
struct Pending {
    id: String,
    attention: AttentionId,
    client_id: String,
    redirect_uri: String,
    state: Option<String>,
    code_challenge: String,
    pairing: String,
    /// Connect を押したブラウザに渡した Cookie の SHA-256。
    browser_sha256: String,
    created_at: Timestamp,
}

/// 渡した code（一度だけ使える）。
#[derive(Debug, Clone)]
struct IssuedCode {
    code_sha256: String,
    agent: String,
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    expires: Timestamp,
}

/// 書かずに覚えておくもの。
#[derive(Debug, Default)]
pub(crate) struct OAuthMemory {
    pending: Vec<Pending>,
    codes: Vec<IssuedCode>,
    /// `authorize` を受けた時刻（1時間の数を数える）。
    authorizes: Vec<Timestamp>,
    /// `register` を受けた時刻。
    registers: Vec<Timestamp>,
}

/// OAuth の失敗。`error` は RFC 6749 の名前。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OAuthError {
    pub status: u16,
    pub error: &'static str,
    pub description: String,
}

fn oauth_error(status: u16, error: &'static str, description: impl Into<String>) -> OAuthError {
    OAuthError {
        status,
        error,
        description: description.into(),
    }
}

impl From<ApiError> for OAuthError {
    fn from(error: ApiError) -> Self {
        oauth_error(500, "server_error", error.message)
    }
}

/// 待たせているブラウザへの答え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OAuthWait {
    /// まだ許可されていない。照合の番号を出して待たせる。
    Waiting { pairing: String, client: String },
    /// 戻り先へ戻す（code か、断られた知らせつき）。
    Redirect(String),
    /// ない要求か、期限を過ぎた。
    Gone,
}

/// 戻り先が受けられるものか。[`REDIRECT_URIS`] のどれかとそのまま同じものだけ。
fn allowed_redirect(uri: &str) -> bool {
    REDIRECT_URIS.contains(&uri)
}

/// URL の query に入れる値を逃がす。
pub(crate) fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// 戻り先に query を足す。
fn with_query(uri: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = uri.to_owned();
    for (key, value) in pairs {
        out.push(if out.contains('?') { '&' } else { '?' });
        out.push_str(key);
        out.push('=');
        out.push_str(&percent_encode(value));
    }
    out
}

/// PKCE の S256：`BASE64URL(SHA256(verifier)) == challenge`。
fn pkce_matches(verifier: &str, challenge: &str) -> bool {
    let valid = (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'));
    let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    valid && same(&computed, challenge)
}

/// 見えない書式の文字（文字の向きを変えるもの・幅のないもの・タグ文字）。名前で前後の文を隠させない。
pub(super) fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// 相手が名乗った名前を、画面に出せる形にする（制御文字と見えない文字を除き、40文字まで）。
fn shown_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control() && !invisible(*c))
        .take(40)
        .collect();
    match cleaned.trim() {
        "" => "名前のないクライアント".into(),
        name => name.to_owned(),
    }
}

/// 偏りのない数字の列（16進の2文字を1バイトにし、250 以上は捨てる）。
fn random_digits(count: usize) -> Result<String, ApiError> {
    let mut digits = String::new();
    while digits.len() < count {
        let token = new_token("").map_err(internal)?;
        for pair in token.as_bytes().chunks(2) {
            let byte = std::str::from_utf8(pair)
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .unwrap_or(u8::MAX);
            if byte < 250 && digits.len() < count {
                digits.push(char::from(b'0' + byte % 10));
            }
        }
    }
    Ok(digits)
}

fn later(now: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(now.unix_secs().saturating_add(secs)).unwrap_or(now)
}

fn param<'a>(params: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .map(String::as_str)
        .filter(|v| !v.is_empty())
}

fn count_recent(times: &mut Vec<Timestamp>, now: Timestamp) -> Result<(), OAuthError> {
    times.retain(|at| at.secs_until(now) < 60 * 60);
    if times.len() >= PER_HOUR {
        return Err(oauth_error(
            429,
            "temporarily_unavailable",
            "要求が多すぎる。しばらくしてからもう一度",
        ));
    }
    times.push(now);
    Ok(())
}

/// 閉じた判断待ちで選ばれた送り手。断った・答えずに閉じたときは `None`。
fn chosen_agent(item: &AttentionItem) -> Option<&'static str> {
    match (&item.status, &item.answer) {
        (AttentionStatus::Open, _) => None,
        (_, Some(AttentionAnswer::Choice(choice))) if choice.indexes.len() == 1 => CHOICES
            .get(choice.indexes[0] as usize)
            .and_then(|(_, agent)| *agent),
        _ => None,
    }
}

impl Service {
    fn gateway(&self) -> Result<&gateway::Gateway, OAuthError> {
        self.cloud
            .get()
            .map(|access| &access.gateway)
            .ok_or_else(|| oauth_error(404, "invalid_request", "窓口を有効にしていない"))
    }

    /// `POST .../oauth/register`：クライアントを登録する（RFC 7591）。
    pub(crate) fn oauth_register(&self, body: &Value) -> Result<Value, OAuthError> {
        let gateway = self.gateway()?;
        let now = self.clock.now();
        let uris: Vec<String> = body["redirect_uris"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if uris.is_empty() || uris.len() > 5 || !uris.iter().all(|uri| allowed_redirect(uri)) {
            return Err(oauth_error(
                400,
                "invalid_redirect_uri",
                format!("戻り先は {} だけ受ける", REDIRECT_URIS.join("・")),
            ));
        }
        count_recent(&mut lock(&gateway.oauth).registers, now)?;
        let name = shown_name(body["client_name"].as_str().unwrap_or_default());
        let client_id = format!("pdk_{}", &new_token("").map_err(internal)?[..32]);
        let client = OAuthClient {
            client_id: client_id.clone(),
            name: name.clone(),
            redirect_uris: uris.clone(),
            created_at: now,
        };
        gateway.change(|state| {
            state.clients.push(client);
            // 多すぎれば、トークンを渡していない古いものから外す。
            while state.clients.len() > CLIENTS_MAX {
                let unused = state
                    .clients
                    .iter()
                    .position(|c| !state.grants.iter().any(|g| g.client_id == c.client_id));
                match unused {
                    Some(index) => {
                        state.clients.remove(index);
                    }
                    None => {
                        return Err(invalid("登録できるクライアントがいっぱい"));
                    }
                }
            }
            Ok(())
        })?;
        Ok(json!({
            "client_id": client_id,
            "client_name": name,
            "redirect_uris": uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
            "client_id_issued_at": now.unix_secs(),
        }))
    }

    /// `GET .../oauth/authorize`：利用者の許可を Deck の判断待ちに出し、待たせる要求の ID と、
    /// Connect を押したブラウザに Cookie で渡す秘密を返す。戻り先が確かめられないうちの失敗は、
    /// 戻り先へ戻さずにページで見せる（呼ぶ側）。
    pub(crate) fn oauth_authorize(
        &self,
        params: &BTreeMap<String, String>,
    ) -> Result<(String, String), OAuthError> {
        let gateway = self.gateway()?;
        let now = self.clock.now();
        let client_id = param(params, "client_id")
            .ok_or_else(|| oauth_error(400, "invalid_request", "client_id がない"))?;
        let redirect_uri = param(params, "redirect_uri")
            .ok_or_else(|| oauth_error(400, "invalid_request", "redirect_uri がない"))?;
        let client = lock(&gateway.state)
            .clients
            .iter()
            .find(|c| c.client_id == client_id)
            .cloned()
            .ok_or_else(|| oauth_error(400, "invalid_client", "登録のないクライアント"))?;
        if !client.redirect_uris.iter().any(|uri| uri == redirect_uri) {
            return Err(oauth_error(
                400,
                "invalid_request",
                "登録した戻り先と違う redirect_uri",
            ));
        }
        if param(params, "response_type") != Some("code") {
            return Err(oauth_error(
                400,
                "unsupported_response_type",
                "response_type は code",
            ));
        }
        let challenge = param(params, "code_challenge")
            .filter(|c| (43..=128).contains(&c.len()))
            .ok_or_else(|| oauth_error(400, "invalid_request", "code_challenge（S256）がない"))?;
        if param(params, "code_challenge_method") != Some("S256") {
            return Err(oauth_error(
                400,
                "invalid_request",
                "code_challenge_method は S256",
            ));
        }
        let state = param(params, "state").map(str::to_owned);
        if state.as_ref().is_some_and(|s| s.len() > 1000) {
            return Err(oauth_error(400, "invalid_request", "state が長すぎる"));
        }
        let id = new_token("").map_err(internal)?;
        let browser = new_token("").map_err(internal)?;
        let pairing = random_digits(6)?;
        let attention = AttentionId(format!("{ATTENTION_PREFIX}{}", &id[..16]));
        // 判断待ちの今の様子。まだ記録の前（同時に来た authorize の途中）のものは見つからない。
        let waiting: Vec<AttentionId> = lock(&gateway.oauth)
            .pending
            .iter()
            .map(|p| p.attention.clone())
            .collect();
        let (open, refused): (BTreeSet<AttentionId>, BTreeSet<AttentionId>) = {
            let inner = lock(&self.inner);
            let mut open = BTreeSet::new();
            let mut refused = BTreeSet::new();
            for id in waiting {
                match inner.store.attention(&id) {
                    Ok(item) if item.status == AttentionStatus::Open => {
                        open.insert(id);
                    }
                    Ok(item) if chosen_agent(&item).is_none() => {
                        refused.insert(id);
                    }
                    _ => {}
                }
            }
            (open, refused)
        };
        {
            let mut memory = lock(&gateway.oauth);
            // 期限を過ぎたものと、断った（答えずに閉じた）ものは消す。許可したものは、ブラウザが
            // 取りに来るまで残す（ほかの authorize で消さない）が、同時に待てる数には数えない。
            memory.pending.retain(|p| {
                p.created_at.secs_until(now) < PENDING_SECS && !refused.contains(&p.attention)
            });
            let waiting_now = memory
                .pending
                .iter()
                .filter(|p| open.contains(&p.attention) || p.created_at == now)
                .count();
            if waiting_now >= PENDING_MAX {
                return Err(oauth_error(
                    429,
                    "temporarily_unavailable",
                    "許可を待つ要求が多い。Deck の判断待ちを片付けてから、もう一度",
                ));
            }
            count_recent(&mut memory.authorizes, now)?;
            memory.pending.push(Pending {
                id: id.clone(),
                attention: attention.clone(),
                client_id: client.client_id.clone(),
                redirect_uri: redirect_uri.to_owned(),
                state,
                code_challenge: challenge.to_owned(),
                pairing: pairing.clone(),
                browser_sha256: sha256_hex(browser.as_bytes()),
                created_at: now,
            });
        }
        let item = AttentionItem {
            id: attention,
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: format!(
                "照合の番号 {pairing}：Deck の MCP 窓口へのつなぎの許可です。たった今、自分でコネクタの Connect を押し、開いたページに同じ番号が出ているときだけ許可してください。人から届いたリンクで開いたページなら断ってください。（相手が名乗った名前：{}）",
                client.name
            ),
            options: CHOICES
                .iter()
                .map(|(label, _)| (*label).to_owned())
                .collect(),
            multi_select: false,
            recommended: None,
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: now,
            resolved_at: None,
            deadline: Some(later(now, PENDING_SECS)),
            on_timeout: TimeoutDefault::Cancel,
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
        let mut inner = lock(&self.inner);
        self.record(&mut inner, now, DeckEvent::AttentionOpened(item))
            .map_err(|error| oauth_error(500, "server_error", error.to_string()))?;
        Ok((id, browser))
    }

    /// `GET .../oauth/wait`：許可されたか。許可されていれば code を渡して戻り先を返す（一度だけ）。
    /// `browser` は `authorize` で渡した Cookie。違うブラウザには、ない要求として答える。
    pub(crate) fn oauth_wait(
        &self,
        id: &str,
        browser: Option<&str>,
    ) -> Result<OAuthWait, OAuthError> {
        let gateway = self.gateway()?;
        let now = self.clock.now();
        let browser = sha256_hex(browser.unwrap_or_default().as_bytes());
        let Some(pending) = lock(&gateway.oauth)
            .pending
            .iter()
            .find(|p| same(&p.id, id) && same(&p.browser_sha256, &browser))
            .cloned()
        else {
            return Ok(OAuthWait::Gone);
        };
        if pending.created_at.secs_until(now) >= PENDING_SECS {
            lock(&gateway.oauth).pending.retain(|p| p.id != pending.id);
            return Ok(OAuthWait::Gone);
        }
        let item = lock(&self.inner).store.attention(&pending.attention).ok();
        let chosen = match item.as_ref().map(|i| (&i.status, &i.answer)) {
            Some((AttentionStatus::Open, _)) | None => {
                let client = lock(&gateway.state)
                    .clients
                    .iter()
                    .find(|c| c.client_id == pending.client_id)
                    .map(|c| c.name.clone())
                    .unwrap_or_default();
                return Ok(OAuthWait::Waiting {
                    pairing: pending.pairing,
                    client,
                });
            }
            Some(_) => item.as_ref().and_then(chosen_agent),
        };
        // 取り除けた1回だけが先へ進む（同時に2回来ても、2つめは何も得ない）。
        {
            let mut memory = lock(&gateway.oauth);
            let Some(index) = memory.pending.iter().position(|p| p.id == pending.id) else {
                return Ok(OAuthWait::Gone);
            };
            memory.pending.swap_remove(index);
        }
        let mut pairs = Vec::new();
        let code;
        match chosen {
            Some(agent) => {
                code = new_token(CODE_PREFIX).map_err(internal)?;
                let mut memory = lock(&gateway.oauth);
                memory.codes.retain(|c| now < c.expires);
                memory.codes.push(IssuedCode {
                    code_sha256: sha256_hex(code.as_bytes()),
                    agent: agent.to_owned(),
                    client_id: pending.client_id.clone(),
                    redirect_uri: pending.redirect_uri.clone(),
                    code_challenge: pending.code_challenge.clone(),
                    expires: later(now, CODE_SECS),
                });
                pairs.push(("code", code.as_str()));
            }
            None => pairs.push(("error", "access_denied")),
        }
        if let Some(state) = &pending.state {
            pairs.push(("state", state.as_str()));
        }
        Ok(OAuthWait::Redirect(with_query(
            &pending.redirect_uri,
            &pairs,
        )))
    }

    /// `POST .../oauth/token`：code か更新のトークンを、窓口のトークンに換える。
    pub(crate) fn oauth_token(&self, form: &BTreeMap<String, String>) -> Result<Value, OAuthError> {
        let gateway = self.gateway()?;
        let now = self.clock.now();
        let client_id = param(form, "client_id")
            .ok_or_else(|| oauth_error(401, "invalid_client", "client_id がない"))?;
        let known = lock(&gateway.state)
            .clients
            .iter()
            .any(|c| c.client_id == client_id);
        if !known {
            return Err(oauth_error(401, "invalid_client", "登録のないクライアント"));
        }
        let (agent, replaces, fresh) = match param(form, "grant_type") {
            Some("authorization_code") => {
                let code = param(form, "code")
                    .ok_or_else(|| oauth_error(400, "invalid_request", "code がない"))?;
                let hashed = sha256_hex(code.as_bytes());
                let issued = {
                    let mut memory = lock(&gateway.oauth);
                    memory.codes.retain(|c| now < c.expires);
                    let index = memory
                        .codes
                        .iter()
                        .position(|c| same(&c.code_sha256, &hashed));
                    // 一度使った code は、合っていてもいなくても消す。
                    index.map(|index| memory.codes.remove(index))
                };
                let issued = issued
                    .ok_or_else(|| oauth_error(400, "invalid_grant", "code が違うか期限切れ"))?;
                let verifier = param(form, "code_verifier").unwrap_or_default();
                if issued.client_id != client_id
                    || param(form, "redirect_uri") != Some(issued.redirect_uri.as_str())
                    || !pkce_matches(verifier, &issued.code_challenge)
                {
                    return Err(oauth_error(
                        400,
                        "invalid_grant",
                        "code の持ち主・戻り先・verifier が合わない",
                    ));
                }
                (issued.agent, None, true)
            }
            Some("refresh_token") => {
                let refresh = param(form, "refresh_token")
                    .ok_or_else(|| oauth_error(400, "invalid_request", "refresh_token がない"))?;
                let hashed = sha256_hex(refresh.as_bytes());
                let state = lock(&gateway.state);
                let grant = state
                    .grants
                    .iter()
                    .find(|g| same(&g.refresh_sha256, &hashed))
                    .filter(|g| g.client_id == client_id && now < g.refresh_expires)
                    .cloned()
                    .ok_or_else(|| {
                        oauth_error(400, "invalid_grant", "refresh_token が違うか期限切れ")
                    })?;
                (grant.agent, Some(grant.refresh_sha256), false)
            }
            _ => {
                return Err(oauth_error(
                    400,
                    "unsupported_grant_type",
                    "grant_type は authorization_code か refresh_token",
                ));
            }
        };
        let access = new_token(gateway::AGENT_TOKEN_PREFIX).map_err(internal)?;
        let refresh = new_token(REFRESH_PREFIX).map_err(internal)?;
        let grant = OAuthGrant {
            agent: agent.clone(),
            client_id: client_id.to_owned(),
            access_sha256: sha256_hex(access.as_bytes()),
            access_expires: later(now, ACCESS_SECS),
            refresh_sha256: sha256_hex(refresh.as_bytes()),
            refresh_expires: later(now, REFRESH_SECS),
            created_at: now,
        };
        gateway
            .change(|state| {
                if let Some(old) = &replaces {
                    // 更新のトークンは使うたびに換える。同じものが同時に2回来たら、2つめは断る。
                    let before = state.grants.len();
                    state.grants.retain(|g| &g.refresh_sha256 != old);
                    if state.grants.len() == before {
                        return Err(invalid("refresh_token はもう使われた"));
                    }
                }
                state.grants.retain(|g| now < g.refresh_expires);
                if fresh {
                    // つなぎ直したら、同じクライアント・送り手の前のつなぎは使えなくする。
                    state
                        .grants
                        .retain(|g| !(g.client_id == grant.client_id && g.agent == grant.agent));
                }
                state.grants.push(grant);
                Ok(())
            })
            .map_err(|error| match replaces {
                Some(_) if error.kind == ApiErrorKind::Invalid => {
                    oauth_error(400, "invalid_grant", error.message)
                }
                _ => error.into(),
            })?;
        Ok(json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": ACCESS_SECS,
            "refresh_token": refresh,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_redirects_are_accepted() {
        assert!(allowed_redirect("https://claude.ai/api/mcp/auth_callback"));
        assert!(allowed_redirect("https://claude.com/api/mcp/auth_callback"));
        assert!(!allowed_redirect(
            "https://claude.com/api/mcp/auth_callback?x=1"
        ));
        assert!(!allowed_redirect("https://claude.ai/other"));
        assert!(!allowed_redirect("http://claude.ai/api/mcp/auth_callback"));
        assert!(!allowed_redirect("https://claude.ai.evil.example/cb"));
        assert!(!allowed_redirect("https://evil.example/claude.ai"));
        assert!(!allowed_redirect("https://claude.ai:8443/cb"));
        assert!(!allowed_redirect("https://me@claude.ai/cb"));
        assert!(!allowed_redirect("https://claude.ai/cb#x"));
    }

    #[test]
    fn pkce_uses_s256() {
        // RFC 7636 の付録 B の例。
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert!(pkce_matches(
            verifier,
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        ));
        assert!(!pkce_matches(
            verifier,
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cX"
        ));
        assert!(!pkce_matches(
            "short",
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        ));
    }

    #[test]
    fn query_values_are_escaped() {
        assert_eq!(
            with_query(
                "https://claude.ai/cb",
                &[("code", "a b"), ("state", "x&y=z")]
            ),
            "https://claude.ai/cb?code=a%20b&state=x%26y%3Dz"
        );
        assert_eq!(
            with_query("https://claude.ai/cb?k=1", &[("error", "access_denied")]),
            "https://claude.ai/cb?k=1&error=access_denied"
        );
    }

    #[test]
    fn names_cannot_hide_text() {
        assert_eq!(shown_name("Cl\u{202E}aude\u{200B}\n"), "Claude");
        assert_eq!(shown_name("\u{2066}  "), "名前のないクライアント");
    }

    #[test]
    fn pairing_numbers_are_six_digits() {
        let digits = random_digits(6).unwrap();
        assert_eq!(digits.len(), 6);
        assert!(digits.bytes().all(|b| b.is_ascii_digit()));
    }
}
