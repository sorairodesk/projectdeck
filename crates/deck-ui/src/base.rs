//! deck-ui の trait と値の型。

use deck_api::{
    AnswerRequest, ApiError, AttentionId, AttentionItem, EventEnvelope, ProjectId, Rev,
    SourceStatus, StateSnapshot, Timestamp, WorkDetail, WorkRef,
};

/// 送った要求の番号。応答と対応づける。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(pub u32);

/// API への要求。
#[derive(Debug, Clone, PartialEq)]
pub enum ClientRequest {
    /// 全体のスナップショット。`if_none_match` が今の版と同じなら [`StateFetch::NotModified`]。
    GetState {
        if_none_match: Option<Rev>,
    },
    GetWorkDetail {
        work: WorkRef,
    },
    AnswerAttention {
        id: AttentionId,
        request: AnswerRequest,
    },
    /// 企画のアイコンの画像。`version` は `ProjectSummary::icon_version`。
    GetProjectIcon {
        project: ProjectId,
        version: String,
    },
    /// 取得元（GitHub）を取り直させる。取得が終わるまで応答は返らない。
    RefreshSources,
    /// 出来事のストリーム（SSE）を `since` より後から受ける。1つの要求に対して、結果が何度も届く。
    /// 切れたら実装が続きからつなぎ直し、そのたびに [`ClientError::Offline`] を1回返す。
    /// [`ClientError::Offline`] 以外の失敗が届いたら、ストリームは終わっている。
    Subscribe {
        since: Rev,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum StateFetch {
    Changed(Box<StateSnapshot>),
    NotModified,
}

/// 要求の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum ClientResponse {
    State(StateFetch),
    WorkDetail(Box<WorkDetail>),
    AttentionAnswered(Box<AttentionItem>),
    SourcesRefreshed(Box<SourceStatus>),
    /// PNG か JPEG のバイト列。
    ProjectIcon(Vec<u8>),
    /// [`ClientRequest::Subscribe`] の出来事。読めない `kind` は実装が読み飛ばす。
    Event(Box<EventEnvelope>),
}

/// 要求の失敗。
#[derive(Debug, Clone, PartialEq)]
pub enum ClientError {
    /// サービスに届かない。前回の表示を残し、オフラインと出す。
    Offline(String),
    /// サービスが失敗を返した。
    Api(ApiError),
    /// 応答を deck-api の型として読めない。
    Decode(String),
}

/// サービスとの接続の状態。画面の上に出す。
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectionState {
    Online {
        fetched_at: Timestamp,
    },
    /// 届かない。`last_fetched_at` は前回の表示を取った時刻。
    Offline {
        last_fetched_at: Option<Timestamp>,
        reason: String,
    },
}

/// API のクライアント。native（スレッド）と WASM（ブラウザの fetch）で実装が分かれ、
/// テストでは偽物に差し替える。
///
/// egui の画面はフレームごとに [`DeckClient::poll`] を呼んで結果を受け取り、待たずに描き続ける。
/// 非同期の実行環境を画面に持ち込まないための形。
pub trait DeckClient {
    fn send(&mut self, request: ClientRequest) -> RequestId;
    /// 届いた結果を1つ取り出す。なければ `None`。
    fn poll(&mut self) -> Option<(RequestId, Result<ClientResponse, ClientError>)>;
}
