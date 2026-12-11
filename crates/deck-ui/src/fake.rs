//! テスト用の API のクライアント。サービスなしで画面の状態の遷移を確かめるために使う。

use std::collections::VecDeque;

use crate::{ClientError, ClientRequest, ClientResponse, DeckClient, RequestId};

/// 送られた要求を記録し、`responses` に積んだ結果を、要求の順に1つずつ返す。
#[derive(Debug, Default)]
pub struct FakeDeckClient {
    pub sent: Vec<(RequestId, ClientRequest)>,
    /// 次の要求に返す結果。足りなければ、その要求には何も返さない（応答待ちのまま）。
    pub responses: VecDeque<Result<ClientResponse, ClientError>>,
    ready: VecDeque<(RequestId, Result<ClientResponse, ClientError>)>,
}

impl FakeDeckClient {
    /// 要求 `id` の結果を1つ足す。購読の出来事のように、1つの要求に何度も返すときに使う。
    pub fn push(&mut self, id: RequestId, result: Result<ClientResponse, ClientError>) {
        self.ready.push_back((id, result));
    }
}

impl DeckClient for FakeDeckClient {
    fn send(&mut self, request: ClientRequest) -> RequestId {
        let id = RequestId(self.sent.len() as u32 + 1);
        self.sent.push((id, request));
        if let Some(response) = self.responses.pop_front() {
            self.ready.push_back((id, response));
        }
        id
    }

    fn poll(&mut self) -> Option<(RequestId, Result<ClientResponse, ClientError>)> {
        self.ready.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StateFetch;

    #[test]
    fn returns_queued_responses_in_order() {
        let mut client = FakeDeckClient {
            responses: [
                Ok(ClientResponse::State(StateFetch::NotModified)),
                Err(ClientError::Offline("接続できない".into())),
            ]
            .into(),
            ..Default::default()
        };
        let first = client.send(ClientRequest::GetState {
            if_none_match: None,
        });
        let second = client.send(ClientRequest::GetState {
            if_none_match: None,
        });
        assert_eq!(
            client.poll(),
            Some((first, Ok(ClientResponse::State(StateFetch::NotModified))))
        );
        assert!(matches!(client.poll(), Some((id, Err(ClientError::Offline(_)))) if id == second));
        assert_eq!(client.poll(), None);
    }
}
