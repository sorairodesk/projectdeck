//! Slack の読み取り。利用者のユーザートークン（読み取りの権限だけ）で、設定で決めたチャンネル
//! だけを読む。
//!
//! - 呼ぶ API は読むものだけ（`auth.test`・`conversations.history`・`conversations.replies`・
//!   `users.info`）。投稿や変更の API はこの crate に書かない。
//! - トークンはこの crate も deck-service も持たない。`Authorization: Bearer xoxp-…` の1行を書いた
//!   ファイルを `curl -H @<ファイル>` に渡し、curl が読む。引数に出さないので、プロセスの一覧・ログ・
//!   会話に出ない。
//! - 決めていないチャンネルと DM は、Slack を呼ぶ前に断る（[`SlackReader::channel`]）。
//! - トークンの権限（`x-oauth-scopes`）に、書き込み（`chat:write` など `:write` で終わるもの）か、
//!   DM を読むもの（`im:history`・`mpim:history`）が入っていれば、使わずに断る。
//! - 自分へのメンションは、決めたチャンネルの発言（とその返信）から探す。`search:read` は DM も
//!   探せてしまうので使わない。

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use deck_api::Timestamp;
use serde_json::Value;

use crate::{CommandRunner, SourceError};

/// Slack の Web API の入口。
pub const SLACK_API: &str = "https://slack.com/api";

/// 1回の読み取りで返す発言の上限。
pub const SLACK_MAX_MESSAGES: usize = 200;
/// `conversations.history` と `conversations.replies` の1ページの件数。
const PAGE: usize = 200;
/// メンションを探すときに返信を読むスレッドの、チャンネルごとの上限。
const MENTION_THREADS: usize = 20;

/// 使わせないトークンの権限。書き込みは `:write` で終わるもの全部も断る。
const FORBIDDEN_SCOPES: [&str; 3] = ["im:history", "mpim:history", "search:read"];

/// 設定で決めた、読んでよいチャンネル。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackChannel {
    /// チャンネルの ID（`C…`、古い非公開チャンネルは `G…`）。
    pub id: String,
    /// 会話で呼ぶ名前（`#` なし）。省けば ID で呼ぶ。
    pub name: Option<String>,
}

impl SlackChannel {
    /// ID の形を確かめる。DM（`D…`）は断る。
    pub fn check_id(id: &str) -> Result<(), String> {
        let shaped = id.len() >= 9
            && id.len() <= 24
            && id
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        if !shaped {
            return Err(format!(
                "Slack のチャンネル {id} は ID（C から始まる英大文字と数字）で書く"
            ));
        }
        match id.chars().next() {
            Some('C' | 'G') => Ok(()),
            Some('D') => Err(format!("{id} は DM。DM は読まない")),
            _ => Err(format!(
                "{id} はチャンネルの ID ではない（C か G から始まる）"
            )),
        }
    }

    /// 会話に出す名前。
    pub fn label(&self) -> String {
        match &self.name {
            Some(name) => format!("#{name}"),
            None => self.id.clone(),
        }
    }
}

/// Slack の発言の時刻（`1700000000.000100` の形）。並べるときは数で比べる。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SlackTs(pub String);

impl SlackTs {
    fn parts(&self) -> (i64, u32) {
        let (secs, micros) = self.0.split_once('.').unwrap_or((&self.0, "0"));
        (secs.parse().unwrap_or(0), micros.parse().unwrap_or(0))
    }

    /// その時刻ちょうどの ts。
    pub fn from_timestamp(at: Timestamp) -> Self {
        SlackTs(format!("{}.000000", at.unix_secs()))
    }

    pub fn at(&self) -> Option<Timestamp> {
        Timestamp::from_unix_secs(self.parts().0)
    }
}

impl Ord for SlackTs {
    fn cmp(&self, other: &Self) -> Ordering {
        self.parts().cmp(&other.parts())
    }
}

impl PartialOrd for SlackTs {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 読む期間。どちらも含まない（`oldest` より後、`latest` より前）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlackWindow {
    pub oldest: Option<SlackTs>,
    pub latest: Option<SlackTs>,
}

/// 発言1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackMessage {
    pub channel: String,
    pub ts: SlackTs,
    /// 書いた人の ID。bot の発言などで分からなければ `None`。
    pub user: Option<String>,
    /// 書いた人の名前（表示名）。
    pub user_name: Option<String>,
    /// 本文。`<@U…>` は `@名前` に置き換える。
    pub text: String,
    /// スレッドの返信なら親の ts。親の発言なら自分の ts。
    pub thread_ts: Option<SlackTs>,
    pub reply_count: u32,
    /// 最後の返信の ts（親の発言だけ）。
    pub latest_reply: Option<SlackTs>,
    /// 自分へのメンションを含む。
    pub mentions_me: bool,
    /// 自分の発言。
    pub mine: bool,
}

/// 読んだ発言の並び（古い順）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackPage {
    pub messages: Vec<SlackMessage>,
    /// 上限で切って、期間の中にまだ発言がある。
    pub has_more: bool,
    /// Slack から来た生の発言（参加・退出などの読まない知らせも含む）のうち、一番古い ts。古いほうへ
    /// さかのぼるときの境目に使う（読まない知らせだけのページでも進めるように）。発言がなければ `None`。
    pub oldest_raw: Option<SlackTs>,
}

/// 生の発言のうち一番古い ts。
fn oldest_raw(raw: &[Value]) -> Option<SlackTs> {
    raw.iter()
        .filter_map(|item| item["ts"].as_str())
        .map(|ts| SlackTs(ts.into()))
        .min()
}

/// Web API の応答。
#[derive(Debug, Clone, PartialEq)]
pub struct SlackResponse {
    pub body: Value,
    /// トークンの権限（`x-oauth-scopes`）。応答になければ `None`。
    pub scopes: Option<Vec<String>>,
}

/// Slack の Web API を読むもの。本物は [`SlackWeb`]、テストは [`crate::fake::FakeSlack`]。
pub trait SlackApi: Send + Sync {
    /// method を GET で呼ぶ。`ok` が false の応答は失敗にする。
    fn call(&self, method: &str, params: &[(&str, String)]) -> Result<SlackResponse, SourceError>;
}

/// `curl` で Web API を呼ぶ [`SlackApi`]。
pub struct SlackWeb {
    runner: Arc<dyn CommandRunner>,
    /// `Authorization: Bearer xoxp-…` の1行を書いたファイル。
    token_file: PathBuf,
    base: String,
}

impl SlackWeb {
    pub fn new(runner: Arc<dyn CommandRunner>, token_file: PathBuf) -> Self {
        Self {
            runner,
            token_file,
            base: SLACK_API.into(),
        }
    }

    /// `curl` に渡す引数。トークンはファイルの場所だけで、値は入らない。
    pub fn args(&self, method: &str, params: &[(&str, String)]) -> Vec<String> {
        let mut args: Vec<String> = ["-q", "-sS", "-i", "--max-time", "20", "--get"]
            .map(String::from)
            .into();
        args.push("-H".into());
        args.push(format!("@{}", self.token_file.display()));
        for (key, value) in params {
            // `name=…` の形なら、`@` で始まる値もファイルとして読まない。
            args.push("--data-urlencode".into());
            args.push(format!("{key}={value}"));
        }
        args.push(format!("{}/{method}", self.base));
        args
    }
}

impl SlackApi for SlackWeb {
    fn call(&self, method: &str, params: &[(&str, String)]) -> Result<SlackResponse, SourceError> {
        let args = self.args(method, params);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = self.runner.run("curl", &args)?;
        match output.code {
            Some(0) => parse_response(&output.stdout),
            Some(code) => Err(SourceError::Failed(format!(
                "Slack の {method} を読めない（curl が {code} で終わった: {}）",
                output.stderr.trim()
            ))),
            None => Err(SourceError::Failed("curl がシグナルで終わった".into())),
        }
    }
}

/// `curl -i` の出力（ヘッダと本文）を読む。プロキシの `200 Connection established` や
/// `100 Continue` のヘッダが先に来ても、最後のものを使う。
pub fn parse_response(text: &str) -> Result<SlackResponse, SourceError> {
    let mut rest = text;
    let mut headers = "";
    while rest.starts_with("HTTP/") {
        let (block, after) = match (rest.find("\r\n\r\n"), rest.find("\n\n")) {
            (Some(crlf), _) => (&rest[..crlf], &rest[crlf + 4..]),
            (None, Some(lf)) => (&rest[..lf], &rest[lf + 2..]),
            (None, None) => (rest, ""),
        };
        headers = block;
        rest = after;
    }
    let mut lines = headers.lines();
    let status: u16 = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(200);
    let header = |name: &str| {
        headers.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    };
    if status == 429 {
        let wait = header("retry-after").unwrap_or_else(|| "?".into());
        return Err(SourceError::Failed(format!(
            "Slack の利用枠を超えた。{wait} 秒たってから読み直す"
        )));
    }
    if !(200..300).contains(&status) {
        return Err(SourceError::Failed(format!(
            "Slack が HTTP {status} を返した"
        )));
    }
    let body: Value = serde_json::from_str(rest.trim())
        .map_err(|_| SourceError::Failed("Slack の応答が JSON ではない".into()))?;
    if body["ok"] != Value::Bool(true) {
        let error = body["error"].as_str().unwrap_or("unknown");
        return Err(slack_error(error, &body));
    }
    let scopes = header("x-oauth-scopes").map(|list| {
        list.split(',')
            .map(|scope| scope.trim().to_string())
            .filter(|scope| !scope.is_empty())
            .collect()
    });
    Ok(SlackResponse { body, scopes })
}

fn slack_error(error: &str, body: &Value) -> SourceError {
    match error {
        "not_authed" | "invalid_auth" | "token_revoked" | "token_expired" | "account_inactive" => {
            SourceError::Unauthorized(format!(
                "Slack のトークンが使えない（{error}）。トークンを作り直して設定のファイルに書く"
            ))
        }
        "missing_scope" => {
            let needed = body["needed"].as_str().unwrap_or("?");
            SourceError::Failed(format!(
                "Slack のトークンに権限 {needed} がない。Slack アプリの User Token Scopes に足して入れ直す"
            ))
        }
        "not_in_channel" | "channel_not_found" => SourceError::Failed(format!(
            "Slack のチャンネルを読めない（{error}）。ID が正しいか、自分がそのチャンネルに入っているかを確かめる"
        )),
        "ratelimited" => SourceError::Failed("Slack の利用枠を超えた".into()),
        other => SourceError::Failed(format!("Slack がエラーを返した（{other}）")),
    }
}

/// トークンの権限を確かめる。使わせない権限があれば、その名前を並べて断る。
pub fn check_scopes(scopes: &[String]) -> Result<(), SourceError> {
    let bad: Vec<&str> = scopes
        .iter()
        .map(String::as_str)
        .filter(|scope| scope.ends_with(":write") || FORBIDDEN_SCOPES.contains(scope))
        .collect();
    if bad.is_empty() {
        return Ok(());
    }
    Err(SourceError::Failed(format!(
        "Slack のトークンに、読み取りに要らない権限（{}）が入っているので使わない。読み取りの権限だけで作り直す",
        bad.join(", ")
    )))
}

/// トークンの持ち主。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackMe {
    pub user: String,
    pub team: Option<String>,
}

/// 設定で決めたチャンネルだけを読む。
pub struct SlackReader {
    api: Arc<dyn SlackApi>,
    channels: Vec<SlackChannel>,
    me: Mutex<Option<SlackMe>>,
    names: Mutex<HashMap<String, Option<String>>>,
}

impl SlackReader {
    pub fn new(api: Arc<dyn SlackApi>, channels: Vec<SlackChannel>) -> Self {
        Self {
            api,
            channels,
            me: Mutex::new(None),
            names: Mutex::new(HashMap::new()),
        }
    }

    pub fn channels(&self) -> &[SlackChannel] {
        &self.channels
    }

    /// ID か名前（`#` はあってもなくてもよい）で、決めたチャンネルを探す。決めていなければ断る。
    pub fn channel(&self, key: &str) -> Result<&SlackChannel, SourceError> {
        let key = key.trim();
        let bare = key.trim_start_matches('#');
        self.channels
            .iter()
            .find(|channel| channel.id == key || channel.name.as_deref() == Some(bare))
            .ok_or_else(|| {
                let known: Vec<String> = self.channels.iter().map(SlackChannel::label).collect();
                SourceError::Failed(format!(
                    "{key} は読んでよいチャンネルに入っていない（読めるのは {}）。DM と、設定で決めていないチャンネルは読まない",
                    known.join("、")
                ))
            })
    }

    /// トークンの持ち主。初めて呼んだときに `auth.test` で確かめ、権限も見る。
    pub fn me(&self) -> Result<SlackMe, SourceError> {
        if let Some(me) = self.me.lock().expect("Slack の持ち主のロック").clone() {
            return Ok(me);
        }
        let response = self.api.call("auth.test", &[])?;
        if let Some(scopes) = &response.scopes {
            check_scopes(scopes)?;
        }
        let user = response.body["user_id"]
            .as_str()
            .ok_or_else(|| SourceError::Failed("auth.test に user_id がない".into()))?
            .to_string();
        let me = SlackMe {
            user,
            team: response.body["team"].as_str().map(String::from),
        };
        *self.me.lock().expect("Slack の持ち主のロック") = Some(me.clone());
        Ok(me)
    }

    /// チャンネルの発言（スレッドの返信は含まない）を、期間の中で古い順に最大 `limit` 件返す。
    /// 件数が上限を超えるときは、新しいほうの `limit` 件を返す。
    pub fn history(
        &self,
        channel: &str,
        window: &SlackWindow,
        limit: usize,
    ) -> Result<SlackPage, SourceError> {
        let channel = self.channel(channel)?.id.clone();
        let me = self.me()?;
        let limit = limit.clamp(1, SLACK_MAX_MESSAGES);
        let mut params = vec![
            ("channel", channel.clone()),
            ("limit", PAGE.min(limit).to_string()),
        ];
        if let Some(oldest) = &window.oldest {
            params.push(("oldest", oldest.0.clone()));
        }
        if let Some(latest) = &window.latest {
            params.push(("latest", latest.0.clone()));
        }
        let (raw, has_more) = self.pages("conversations.history", params, limit)?;
        let mut messages = self.messages(&channel, &me, &raw)?;
        // 新しい順に来るので、古い順にする。
        messages.sort_by(|a, b| a.ts.cmp(&b.ts));
        Ok(SlackPage {
            messages,
            has_more,
            oldest_raw: oldest_raw(&raw),
        })
    }

    /// スレッドの親と返信を、古い順に最大 `limit` 件返す。
    pub fn replies(
        &self,
        channel: &str,
        thread: &SlackTs,
        limit: usize,
    ) -> Result<SlackPage, SourceError> {
        let channel = self.channel(channel)?.id.clone();
        let me = self.me()?;
        let limit = limit.clamp(1, SLACK_MAX_MESSAGES);
        let params = vec![
            ("channel", channel.clone()),
            ("ts", thread.0.clone()),
            ("limit", PAGE.min(limit).to_string()),
        ];
        let (raw, has_more) = self.pages("conversations.replies", params, limit)?;
        let mut messages = self.messages(&channel, &me, &raw)?;
        messages.sort_by(|a, b| a.ts.cmp(&b.ts));
        Ok(SlackPage {
            messages,
            has_more,
            oldest_raw: oldest_raw(&raw),
        })
    }

    /// 決めたチャンネルの、期間の中の自分へのメンション（スレッドの返信も含む）を古い順に返す。
    /// 返信は、期間の中に返信のあったスレッドだけを、チャンネルごとに新しい順に
    /// [`MENTION_THREADS`] 件まで読む。
    pub fn mentions(&self, window: &SlackWindow, limit: usize) -> Result<SlackPage, SourceError> {
        let mut found = Vec::new();
        let mut has_more = false;
        let ids: Vec<String> = self.channels.iter().map(|c| c.id.clone()).collect();
        for channel in &ids {
            let page = self.history(channel, window, SLACK_MAX_MESSAGES)?;
            has_more |= page.has_more;
            let mut threads: Vec<&SlackMessage> =
                page.messages
                    .iter()
                    .filter(|message| {
                        message.reply_count > 0
                            && message.latest_reply.as_ref().is_some_and(|latest| {
                                window.oldest.as_ref().is_none_or(|o| latest > o)
                            })
                    })
                    .collect();
            threads.sort_by(|a, b| b.latest_reply.cmp(&a.latest_reply));
            has_more |= threads.len() > MENTION_THREADS;
            for parent in threads.into_iter().take(MENTION_THREADS) {
                let replies = self.replies(channel, &parent.ts, SLACK_MAX_MESSAGES)?;
                found.extend(
                    replies
                        .messages
                        .into_iter()
                        .filter(|reply| reply.ts != parent.ts && in_window(&reply.ts, window)),
                );
            }
            found.extend(page.messages);
        }
        let mut messages: Vec<SlackMessage> = found
            .into_iter()
            .filter(|message| message.mentions_me && !message.mine)
            .collect();
        messages.sort_by(|a, b| a.ts.cmp(&b.ts));
        messages.dedup_by(|a, b| a.channel == b.channel && a.ts == b.ts);
        let limit = limit.clamp(1, SLACK_MAX_MESSAGES);
        if messages.len() > limit {
            has_more = true;
            messages.drain(..messages.len() - limit);
        }
        let oldest_raw = messages.first().map(|message| message.ts.clone());
        Ok(SlackPage {
            messages,
            has_more,
            oldest_raw,
        })
    }

    /// ページをたどって、最大 `limit` 件の生の発言を返す。
    fn pages(
        &self,
        method: &str,
        params: Vec<(&str, String)>,
        limit: usize,
    ) -> Result<(Vec<Value>, bool), SourceError> {
        let mut raw = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut call = params.clone();
            if let Some(cursor) = &cursor {
                call.push(("cursor", cursor.clone()));
            }
            let response = self.api.call(method, &call)?;
            let body = response.body;
            raw.extend(body["messages"].as_array().cloned().unwrap_or_default());
            let next = body["response_metadata"]["next_cursor"]
                .as_str()
                .filter(|next| !next.is_empty())
                .map(String::from);
            let more = next.is_some() || body["has_more"] == Value::Bool(true);
            if raw.len() >= limit {
                let over = raw.len() > limit;
                raw.truncate(limit);
                return Ok((raw, more || over));
            }
            match next {
                Some(next) => cursor = Some(next),
                None => return Ok((raw, false)),
            }
        }
    }

    fn messages(
        &self,
        channel: &str,
        me: &SlackMe,
        raw: &[Value],
    ) -> Result<Vec<SlackMessage>, SourceError> {
        let mut messages = Vec::new();
        for item in raw {
            let Some(ts) = item["ts"].as_str() else {
                continue;
            };
            // 参加・退出などの知らせは読まない。
            if matches!(
                item["subtype"].as_str(),
                Some("channel_join" | "channel_leave" | "group_join" | "group_leave")
            ) {
                continue;
            }
            let user = item["user"].as_str().map(String::from);
            let user_name = match &user {
                Some(id) => self.user_name(id),
                None => item["username"]
                    .as_str()
                    .or_else(|| item["bot_profile"]["name"].as_str())
                    .map(String::from),
            };
            let raw_text = item["text"].as_str().unwrap_or_default();
            let mention = format!("<@{}>", me.user);
            messages.push(SlackMessage {
                channel: channel.to_string(),
                ts: SlackTs(ts.into()),
                mine: user.as_deref() == Some(me.user.as_str()),
                user,
                user_name,
                mentions_me: raw_text.contains(&mention),
                text: self.readable(raw_text),
                thread_ts: item["thread_ts"].as_str().map(|t| SlackTs(t.into())),
                reply_count: item["reply_count"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0),
                latest_reply: item["latest_reply"].as_str().map(|t| SlackTs(t.into())),
            });
        }
        Ok(messages)
    }

    /// `<@U…>` を `@名前` に、`<#C…|名前>` を `#名前` に、`<https://…|文>` を `文 (https://…)` にする。
    fn readable(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find('<') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            let Some(end) = after.find('>') else {
                out.push_str(&rest[start..]);
                rest = "";
                break;
            };
            let inner = &after[..end];
            let (target, label) = match inner.split_once('|') {
                Some((target, label)) => (target, Some(label)),
                None => (inner, None),
            };
            if let Some(user) = target.strip_prefix('@') {
                let name = label
                    .map(String::from)
                    .or_else(|| self.user_name(user))
                    .unwrap_or_else(|| user.to_string());
                out.push('@');
                out.push_str(&name);
            } else if let Some(channel) = target.strip_prefix('#') {
                out.push('#');
                out.push_str(label.unwrap_or(channel));
            } else if let Some(special) = target.strip_prefix('!') {
                out.push('@');
                out.push_str(label.unwrap_or(special));
            } else {
                match label {
                    Some(label) => out.push_str(&format!("{label} ({target})")),
                    None => out.push_str(target),
                }
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        out.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    }

    /// 人の表示名。読めなければ `None`（一度読めなかった人は、もう読まない）。
    fn user_name(&self, user: &str) -> Option<String> {
        if let Some(name) = self.names.lock().expect("Slack の名前のロック").get(user) {
            return name.clone();
        }
        let name = self
            .api
            .call("users.info", &[("user", user.to_string())])
            .ok()
            .and_then(|response| {
                let profile = &response.body["user"]["profile"];
                [
                    profile["display_name"].as_str(),
                    profile["real_name"].as_str(),
                    response.body["user"]["name"].as_str(),
                ]
                .into_iter()
                .flatten()
                .find(|name| !name.is_empty())
                .map(String::from)
            });
        self.names
            .lock()
            .expect("Slack の名前のロック")
            .insert(user.to_string(), name.clone());
        name
    }
}

fn in_window(ts: &SlackTs, window: &SlackWindow) -> bool {
    window.oldest.as_ref().is_none_or(|oldest| ts > oldest)
        && window.latest.as_ref().is_none_or(|latest| ts < latest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeSlack;
    use crate::testing::FakeRunner;
    use serde_json::json;

    fn channels() -> Vec<SlackChannel> {
        vec![
            SlackChannel {
                id: "C0GENE00001".into(),
                name: Some("general".into()),
            },
            SlackChannel {
                id: "C0DEV000002".into(),
                name: None,
            },
        ]
    }

    fn make_reader(fake: FakeSlack) -> (Arc<FakeSlack>, SlackReader) {
        let fake = Arc::new(fake);
        (fake.clone(), SlackReader::new(fake, channels()))
    }

    fn me() -> FakeSlack {
        FakeSlack::default()
            .respond("auth.test", json!({ "ok": true, "user_id": "UME", "team": "example" }))
            .respond(
                "users.info user=UTA",
                json!({ "ok": true, "user": { "name": "ta", "profile": { "display_name": "相手" } } }),
            )
            .respond(
                "users.info user=UME",
                json!({ "ok": true, "user": { "name": "me", "profile": { "display_name": "自分" } } }),
            )
    }

    #[test]
    fn refuses_channels_not_in_the_settings_and_dms_without_calling_slack() {
        let (fake, reader) = make_reader(me());
        for key in ["C0OTHER003", "D0DM000004", "#random"] {
            let error = reader
                .history(key, &SlackWindow::default(), 10)
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("読んでよいチャンネルに入っていない"),
                "{error}"
            );
            assert!(reader.replies(key, &SlackTs("1.0".into()), 10).is_err());
        }
        assert!(fake.calls().is_empty(), "断るときは Slack を呼ばない");
        assert_eq!(reader.channel("#general").unwrap().id, "C0GENE00001");
        assert_eq!(reader.channel("general").unwrap().id, "C0GENE00001");
        assert_eq!(
            reader.channel("C0DEV000002").unwrap().label(),
            "C0DEV000002"
        );
    }

    #[test]
    fn channel_ids_must_be_channels() {
        assert!(SlackChannel::check_id("C0GENE00001").is_ok());
        assert!(SlackChannel::check_id("G0PRIV0001").is_ok());
        assert!(
            SlackChannel::check_id("D0DM000004")
                .unwrap_err()
                .contains("DM")
        );
        assert!(SlackChannel::check_id("general").is_err());
        assert!(SlackChannel::check_id("C0GENE00001&x=1").is_err());
    }

    #[test]
    fn history_reads_pages_oldest_first_and_names_people() {
        let fake = me()
            .respond(
                "conversations.history channel=C0GENE00001 limit=50 oldest=1700000000.000000",
                json!({
                    "ok": true,
                    "messages": [
                        { "ts": "1700000300.000200", "user": "UTA", "text": "<@UME> 資料は 12/14 までに <https://x.example/a|ここ> へ", "reply_count": 2, "latest_reply": "1700000400.000000", "thread_ts": "1700000300.000200" },
                        { "ts": "1700000200.000100", "subtype": "channel_join", "user": "UTA", "text": "joined" },
                    ],
                    "has_more": true,
                    "response_metadata": { "next_cursor": "abc" },
                }),
            )
            .respond(
                "conversations.history channel=C0GENE00001 limit=50 oldest=1700000000.000000 cursor=abc",
                json!({
                    "ok": true,
                    "messages": [ { "ts": "1700000100.000000", "bot_profile": { "name": "リマインダー" }, "text": "&lt;締切&gt; 定例会" } ],
                    "has_more": false,
                }),
            );
        let (_, reader) = make_reader(fake);
        let window = SlackWindow {
            oldest: Some(SlackTs("1700000000.000000".into())),
            latest: None,
        };
        let page = reader.history("general", &window, 50).unwrap();
        assert!(!page.has_more);
        let texts: Vec<&str> = page.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "<締切> 定例会",
                "@自分 資料は 12/14 までに ここ (https://x.example/a) へ"
            ]
        );
        assert_eq!(page.messages[0].user_name.as_deref(), Some("リマインダー"));
        assert_eq!(page.messages[1].user_name.as_deref(), Some("相手"));
        assert!(page.messages[1].mentions_me);
        assert_eq!(page.messages[1].reply_count, 2);
    }

    #[test]
    fn history_stops_at_the_limit() {
        let fake = me().respond(
            "conversations.history channel=C0DEV000002 limit=1",
            json!({
                "ok": true,
                "messages": [ { "ts": "5.000000", "user": "UTA", "text": "a" } ],
                "has_more": true,
                "response_metadata": { "next_cursor": "next" },
            }),
        );
        let (fake, reader) = make_reader(fake);
        let page = reader
            .history("C0DEV000002", &SlackWindow::default(), 1)
            .unwrap();
        assert!(page.has_more);
        assert_eq!(page.messages.len(), 1);
        assert!(
            !fake.calls().iter().any(|call| call.contains("cursor=")),
            "上限に届いたら次のページは読まない"
        );
    }

    #[test]
    fn mentions_include_thread_replies_in_the_set_channels_only() {
        let window = SlackWindow {
            oldest: Some(SlackTs("100.000000".into())),
            latest: None,
        };
        let fake = me()
            .respond(
                "conversations.history channel=C0GENE00001 limit=200 oldest=100.000000",
                json!({ "ok": true, "messages": [
                    { "ts": "150.000000", "user": "UTA", "text": "スレッドで相談", "reply_count": 2, "latest_reply": "170.000000", "thread_ts": "150.000000" },
                    { "ts": "120.000000", "user": "UTA", "text": "<@UME> 確認お願いします" },
                    { "ts": "110.000000", "user": "UME", "text": "<@UME> 自分宛てのメモ" },
                ] }),
            )
            .respond(
                "conversations.replies channel=C0GENE00001 ts=150.000000 limit=200",
                json!({ "ok": true, "messages": [
                    { "ts": "150.000000", "user": "UTA", "text": "スレッドで相談", "thread_ts": "150.000000" },
                    { "ts": "160.000000", "user": "UTA", "text": "<@UME> これ見てください", "thread_ts": "150.000000" },
                    { "ts": "170.000000", "user": "UTA", "text": "ほかの人へ", "thread_ts": "150.000000" },
                ] }),
            )
            .respond(
                "conversations.history channel=C0DEV000002 limit=200 oldest=100.000000",
                json!({ "ok": true, "messages": [] }),
            );
        let (_, reader) = make_reader(fake);
        let page = reader.mentions(&window, 50).unwrap();
        let texts: Vec<&str> = page.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["@自分 確認お願いします", "@自分 これ見てください"]);
        assert_eq!(
            page.messages[1].thread_ts,
            Some(SlackTs("150.000000".into()))
        );
    }

    #[test]
    fn refuses_tokens_that_can_write_or_read_dms() {
        let fake = FakeSlack::default().respond_with_scopes(
            "auth.test",
            json!({ "ok": true, "user_id": "UME" }),
            &["channels:history", "users:read", "chat:write", "im:history"],
        );
        let (_, reader) = make_reader(fake);
        let error = reader
            .history("general", &SlackWindow::default(), 10)
            .unwrap_err()
            .to_string();
        assert!(error.contains("chat:write, im:history"), "{error}");

        let fake = FakeSlack::default()
            .respond_with_scopes(
                "auth.test",
                json!({ "ok": true, "user_id": "UME" }),
                &["channels:history", "groups:history", "users:read"],
            )
            .respond(
                "conversations.history channel=C0GENE00001 limit=10",
                json!({ "ok": true, "messages": [] }),
            );
        let (_, reader) = make_reader(fake);
        assert!(
            reader
                .history("general", &SlackWindow::default(), 10)
                .is_ok()
        );
    }

    #[test]
    fn web_passes_the_token_file_not_the_token() {
        let runner = Arc::new(FakeRunner::default().ok(
            "curl -q -sS -i --max-time 20 --get -H @/etc/deck/slack-token --data-urlencode channel=C0GENE00001 https://slack.com/api/conversations.history",
            "HTTP/1.1 200 Connection established\r\n\r\nHTTP/2 200 \r\ncontent-type: application/json\r\nx-oauth-scopes: channels:history,users:read\r\n\r\n{\"ok\":true,\"messages\":[]}",
        ));
        let web = SlackWeb::new(runner.clone(), PathBuf::from("/etc/deck/slack-token"));
        let response = web
            .call(
                "conversations.history",
                &[("channel", "C0GENE00001".to_string())],
            )
            .unwrap();
        assert_eq!(
            response.scopes,
            Some(vec![
                "channels:history".to_string(),
                "users:read".to_string()
            ])
        );
        assert_eq!(response.body["ok"], true);
    }

    #[test]
    fn web_errors_explain_what_to_do() {
        let parse = |text: &str| parse_response(text).unwrap_err().to_string();
        assert!(parse("HTTP/2 429\r\nretry-after: 30\r\n\r\n").contains("30 秒"));
        assert!(
            parse("HTTP/2 200\r\n\r\n{\"ok\":false,\"error\":\"invalid_auth\"}")
                .contains("トークンが使えない")
        );
        assert!(
            parse("HTTP/2 200\r\n\r\n{\"ok\":false,\"error\":\"missing_scope\",\"needed\":\"groups:history\"}")
                .contains("groups:history")
        );
        assert!(
            parse("HTTP/2 200\r\n\r\n{\"ok\":false,\"error\":\"not_in_channel\"}")
                .contains("入っているか")
        );
    }

    #[test]
    fn ts_compares_as_numbers() {
        assert!(SlackTs("1700000000.000100".into()) > SlackTs("999999999.999999".into()));
        assert!(SlackTs("10.000020".into()) > SlackTs("10.000003".into()));
        assert_eq!(
            SlackTs::from_timestamp(Timestamp::from_unix_secs(42).unwrap()).0,
            "42.000000"
        );
    }
}
