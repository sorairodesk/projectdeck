//! [`ClientRequest`] と HTTP の要求・応答の変換。native と WASM の実装が共有する。

use deck_api::{
    ApiError, ApiErrorKind, AttentionRoute, EventEnvelope, Method, ProjectRoute, StateRoute,
    percent_encode,
};

use crate::{ClientError, ClientRequest, ClientResponse, StateFetch};

/// 送る HTTP の要求。`path` はサーバーの根からのパス（問い合わせを含む）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: Method,
    pub path: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<String>,
}

pub fn build(request: &ClientRequest) -> HttpRequest {
    let get = |path: String| HttpRequest {
        method: Method::Get,
        path,
        headers: Vec::new(),
        body: None,
    };
    match request {
        ClientRequest::GetState { if_none_match } => {
            let mut http = get(StateRoute::GetState.path().to_owned());
            if let Some(rev) = if_none_match {
                http.headers.push(("If-None-Match", rev.etag()));
            }
            http
        }
        // 差分を読む画面なので、PR の patch も受け取る（detail=full）。
        ClientRequest::GetWorkDetail { work } => get(format!(
            "{}?detail=full",
            StateRoute::GetWorkDetail
                .path()
                .replace("{project}", &percent_encode(&work.project.0))
                .replace("{owner}", &percent_encode(&work.repo.owner))
                .replace("{repo}", &percent_encode(&work.repo.name))
                .replace("{issue}", &work.issue.0.to_string())
        )),
        ClientRequest::AnswerAttention { id, request } => HttpRequest {
            method: Method::Post,
            path: AttentionRoute::AnswerAttention
                .path()
                .replace("{attention}", &percent_encode(&id.0)),
            headers: vec![("Content-Type", "application/json".to_owned())],
            // deck-api の型は文字列のキーだけを持つので、JSON への変換は失敗しない。
            body: Some(serde_json::to_string(request).expect("AnswerRequest は JSON にできる")),
        },
        // 版を付けると、サービスは長く保存してよい応答を返し、ブラウザが取り直さない。
        ClientRequest::GetProjectIcon { project, version } => get(format!(
            "{}?v={}",
            ProjectRoute::GetProjectIcon
                .path()
                .replace("{project}", &percent_encode(&project.0)),
            percent_encode(version)
        )),
        ClientRequest::RefreshSources => HttpRequest {
            method: Method::Post,
            path: StateRoute::RefreshSources.path().to_owned(),
            headers: Vec::new(),
            body: None,
        },
        ClientRequest::Subscribe { since } => {
            get(format!("{}?since={since}", StateRoute::StreamEvents.path()))
        }
    }
}

/// HTTP の応答を [`ClientResponse`] にする。購読の出来事は [`parse_event`] で読む。
pub fn parse(
    request: &ClientRequest,
    status: u16,
    body: &[u8],
) -> Result<ClientResponse, ClientError> {
    if status == 304 && matches!(request, ClientRequest::GetState { .. }) {
        return Ok(ClientResponse::State(StateFetch::NotModified));
    }
    if !(200..300).contains(&status) {
        return Err(ClientError::Api(
            serde_json::from_slice(body).unwrap_or_else(|_| ApiError {
                hint: None,
                kind: ApiErrorKind::Upstream,
                message: format!("HTTP {status}"),
                approval_kind: None,
            }),
        ));
    }
    let decode = |error: serde_json::Error| ClientError::Decode(error.to_string());
    match request {
        ClientRequest::GetState { .. } => serde_json::from_slice(body)
            .map(|state| ClientResponse::State(StateFetch::Changed(Box::new(state))))
            .map_err(decode),
        ClientRequest::GetWorkDetail { .. } => serde_json::from_slice(body)
            .map(|detail| ClientResponse::WorkDetail(Box::new(detail)))
            .map_err(decode),
        ClientRequest::AnswerAttention { .. } => serde_json::from_slice(body)
            .map(|item| ClientResponse::AttentionAnswered(Box::new(item)))
            .map_err(decode),
        ClientRequest::RefreshSources => serde_json::from_slice(body)
            .map(|status| ClientResponse::SourcesRefreshed(Box::new(status)))
            .map_err(decode),
        ClientRequest::GetProjectIcon { .. } => Ok(ClientResponse::ProjectIcon(body.to_vec())),
        ClientRequest::Subscribe { .. } => Err(ClientError::Decode(
            "出来事のストリームは1つの応答として読まない".to_owned(),
        )),
    }
}

/// SSE の `data:` を読む。知らない `kind` などで読めないものは `None`（読み飛ばす）。
pub fn parse_event(data: &str) -> Option<EventEnvelope> {
    serde_json::from_str::<EventEnvelope>(data).ok()
}

/// SSE の行を読み、1件の `data` と最後の `id` を組み立てる（native 用。ブラウザは EventSource が行う）。
#[derive(Debug, Default)]
pub struct SseParser {
    data: String,
    pub last_event_id: Option<String>,
}

impl SseParser {
    /// 改行を除いた1行を渡す。空行で1件がそろったら `data` を返す。
    pub fn push_line(&mut self, line: &str) -> Option<String> {
        if line.is_empty() {
            let data = std::mem::take(&mut self.data);
            return (!data.is_empty()).then_some(data);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
            }
            "id" => self.last_event_id = Some(value.to_owned()),
            // 空の field はコメント行（keep-alive）。
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{IssueNumber, ProjectId, RepoRef, Rev, WorkRef};

    use super::*;

    const STATE: &str = include_str!("../tests/fixtures/api/state_snapshot.json");
    const DETAIL: &str = include_str!("../tests/fixtures/api/work_detail.json");
    const FORBIDDEN: &str = include_str!("../tests/fixtures/api/api_error_forbidden.json");

    fn work() -> WorkRef {
        WorkRef {
            project: ProjectId("my deck".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(7),
        }
    }

    #[test]
    fn state_sends_etag_and_reads_304_and_200() {
        let request = ClientRequest::GetState {
            if_none_match: Some(Rev(5)),
        };
        assert_eq!(
            build(&request).headers,
            vec![("If-None-Match", "\"5\"".to_owned())]
        );
        assert_eq!(
            parse(&request, 304, b""),
            Ok(ClientResponse::State(StateFetch::NotModified))
        );
        let response = parse(&request, 200, STATE.as_bytes()).unwrap();
        assert!(
            matches!(response, ClientResponse::State(StateFetch::Changed(state)) if state.rev == Rev(1204))
        );
    }

    #[test]
    fn work_detail_path_is_encoded_and_reads_fixture() {
        let request = ClientRequest::GetWorkDetail { work: work() };
        assert_eq!(
            build(&request).path,
            "/v2/projects/my%20deck/works/o/r/7?detail=full"
        );
        assert!(matches!(
            parse(&request, 200, DETAIL.as_bytes()),
            Ok(ClientResponse::WorkDetail(_))
        ));
    }

    #[test]
    fn project_icon_path_has_the_version_and_keeps_the_bytes() {
        let request = ClientRequest::GetProjectIcon {
            project: deck_api::ProjectId("my deck".into()),
            version: "abc".into(),
        };
        assert_eq!(build(&request).path, "/v2/projects/my%20deck/icon?v=abc");
        assert_eq!(
            parse(&request, 200, &[0x89, 0xff]),
            Ok(ClientResponse::ProjectIcon(vec![0x89, 0xff]))
        );
        assert!(matches!(
            parse(&request, 404, b""),
            Err(ClientError::Api(_))
        ));
    }

    #[test]
    fn errors_are_api_or_decode() {
        let request = ClientRequest::GetState {
            if_none_match: None,
        };
        assert!(matches!(
            parse(&request, 403, FORBIDDEN.as_bytes()),
            Err(ClientError::Api(error)) if error.kind == ApiErrorKind::Forbidden
        ));
        assert!(matches!(
            parse(&request, 502, b"<html>"),
            Err(ClientError::Api(error)) if error.message == "HTTP 502"
        ));
        assert!(matches!(
            parse(&request, 200, b"{}"),
            Err(ClientError::Decode(_))
        ));
    }

    #[test]
    fn sse_lines_make_events_and_ignore_comments() {
        let mut parser = SseParser::default();
        for line in [": keep-alive", "", "id: 12", "data: {\"a\":", "data: 1}"] {
            assert_eq!(parser.push_line(line), None);
        }
        assert_eq!(parser.push_line(""), Some("{\"a\":\n1}".to_owned()));
        assert_eq!(parser.last_event_id.as_deref(), Some("12"));
        assert_eq!(parse_event("{\"rev\":1}"), None);
        let fixture = include_str!("../tests/fixtures/api/event_attention_opened.json");
        assert!(parse_event(fixture).is_some());
    }
}
