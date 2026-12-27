//! `State` の区画の HTTP の振り分け。

use super::*;

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: StateRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        params,
        uri,
        headers,
        ..
    } = *req;
    // ひな形の `{…}` の数だけ値がある。
    let param = |index: usize| params[index].clone();
    match route {
        StateRoute::GetState => state_response(service, headers),
        StateRoute::StreamEvents => unreachable!("stream_events は router で分ける"),
        StateRoute::ListTimeline => json(service.timeline(query(uri)?)?),
        StateRoute::GetWorkDetail => {
            let issue = param(3)
                .parse()
                .map_err(|_| invalid("Issue の番号が正しくない".into()))?;
            let work = WorkRef {
                project: ProjectId(param(0)),
                repo: RepoRef {
                    owner: param(1),
                    name: param(2),
                },
                issue: IssueNumber(issue),
            };
            let query: WorkDetailQuery = query(uri)?;
            json(service.work_detail(&work, query.detail)?)
        }
        StateRoute::RefreshSources => json(service.refresh_works()?),
    }
}

/// コメント行を送る間隔。iPhone・Mac のアプリは45秒なにも届かなければつなぎ直す（`DeckEventStream.swift`）ので、延ばす
/// ときはアプリの秒数も直す。
const KEEP_ALIVE: Duration = Duration::from_secs(30);
/// `ping=true` のストリームに `event: ping` を送る間隔。Web 版はこの数倍の間なにも届かなければ開き直す。
const PING: Duration = Duration::from_secs(15);

fn state_response(service: &Service, headers: &HeaderMap) -> Result<Response, ApiError> {
    let known: Vec<Rev> = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(',').filter_map(Rev::from_etag).collect())
        .unwrap_or_default();
    let (rev, mut response) = match service.unchanged_rev(&known)? {
        Some(rev) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            (rev, response)
        }
        None => {
            let mut snapshot = service.snapshot()?;
            view::snapshot(&mut snapshot);
            (snapshot.rev, json(snapshot)?)
        }
    };
    let etag = HeaderValue::from_str(&rev.etag()).map_err(|error| invalid(error.to_string()))?;
    response.headers_mut().insert(header::ETAG, etag);
    response
        .headers_mut()
        .insert(REV_HEADER, HeaderValue::from(rev.0));
    Ok(response)
}

/// SSE の1件。送らない出来事は `None`。`columns` は、同じ接続で続けて送る間に使い回す。
fn sse_event(
    service: &Service,
    envelope: &EventEnvelope,
    detail: Detail,
    columns: &mut HeldWorkColumns,
) -> Option<Event> {
    let mut event = envelope.event.clone();
    // 写真つきの発言は、本文に添えたパスを外して `attachments` に直してから送る。
    if let DeckEvent::MessageAppended(appended) = &mut event {
        service.restore_attachments(appended);
    }
    let mut event = view::event(event, detail)?;
    // 新しく開いた判断待ちにも、一覧と同じ正式対象の印を付ける（`view::event` は保存先を見ない）。
    // 印の照会に失敗したら、普通の質問として送らず、代わりに Gap を送って画面に状態を取り直させる
    // （一覧の道で印が付く）。
    if let DeckEvent::AttentionOpened(item) = &mut event
        && let Err(error) = service.mark_explained(std::slice::from_mut(item))
    {
        eprintln!("deck-service: 判断待ちの正式対象の印を付けられない: {error}");
        event = DeckEvent::Gap(Gap {
            since: Rev((envelope.rev.0 - 1).max(0)),
            reason: "判断待ちの印を確かめられなかったので、状態を取り直してください".into(),
        });
    }
    // 作業の列は、状態の全体と同じく Track の列で送る。読めなければ、看板の古い列を送らずに取り直させる。
    if let DeckEvent::WorkUpdated(work) = &mut event
        && let Err(error) = service.show_work_column(columns, work)
    {
        eprintln!("deck-service: 作業の列を Track の列にそろえられない: {error}");
        event = DeckEvent::Gap(Gap {
            since: Rev((envelope.rev.0 - 1).max(0)),
            reason: "作業の列を確かめられなかったので、状態を取り直してください".into(),
        });
    }
    let envelope = EventEnvelope {
        rev: envelope.rev,
        at: envelope.at,
        event,
    };
    // 記録しない出来事には id を付けない（Last-Event-ID を進めないため）。
    let recorded = !matches!(
        envelope.event,
        DeckEvent::MessageDelta(_) | DeckEvent::Gap(_)
    );
    let event = Event::default();
    let event = if recorded {
        event.id(envelope.rev.to_string())
    } else {
        event
    };
    match event.json_data(&envelope) {
        Ok(event) => Some(event),
        Err(error) => {
            eprintln!("deck-service: 出来事を JSON にできない: {error}");
            None
        }
    }
}

pub(super) fn stream_events(
    service: Arc<Service>,
    uri: &Uri,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let query: EventsQuery = query(uri)?;
    // 自動の再接続は URL の since が古いままなので、Last-Event-ID を優先する。
    let since = match headers.get("last-event-id") {
        Some(value) => Some(Rev(value
            .to_str()
            .ok()
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| invalid("Last-Event-ID が正しくない".into()))?)),
        None => query.since,
    };
    // ヘッダーを送る前に断る。版番号は 54 ビット（`I54`）の範囲。
    if since.is_some_and(|rev| !(0..1 << 53).contains(&rev.0)) {
        return Err(invalid("since が範囲の外".into()));
    }
    let detail = query.detail;
    let keep_alive = if query.ping {
        KeepAlive::new()
            .interval(PING)
            .event(Event::default().event("ping").data("1"))
    } else {
        KeepAlive::new().interval(KEEP_ALIVE).text("keep-alive")
    };
    let (sender, receiver) = mpsc::channel::<Result<Event, Infallible>>(64);
    tokio::spawn(async move {
        let subscription = {
            let service = service.clone();
            spawn_blocking(move || service.subscribe(since))
        }
        .await;
        let Subscription { backlog, mut live } = match subscription {
            Ok(Ok(subscription)) => subscription,
            // ヘッダーは送ったあとなので、閉じて再接続に任せる。
            Ok(Err(error)) => return eprintln!("deck-service: 購読できない: {}", error.message),
            Err(error) => return eprintln!("deck-service: 購読できない: {error}"),
        };
        let mut columns = HeldWorkColumns::default();
        for envelope in &backlog {
            if let Some(event) = sse_event(&service, envelope, detail, &mut columns)
                && sender.send(Ok(event)).await.is_err()
            {
                return;
            }
        }
        loop {
            let received = tokio::select! {
                received = live.recv() => received,
                () = sender.closed() => return,
            };
            match received {
                Ok(envelope) => {
                    if let Some(event) = sse_event(&service, &envelope, detail, &mut columns)
                        && sender.send(Ok(event)).await.is_err()
                    {
                        return;
                    }
                }
                // 取りこぼしたら閉じる。クライアントは Last-Event-ID で続きから受け直す。
                Err(RecvError::Lagged(_) | RecvError::Closed) => return,
            }
        }
    });
    Ok(Sse::new(ReceiverStream::new(receiver))
        .keep_alive(keep_alive)
        .into_response())
}
