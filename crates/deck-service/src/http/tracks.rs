//! `Tracks` の区画の HTTP の振り分け。

use super::*;

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: TrackRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        params,
        headers,
        payload,
        ..
    } = *req;
    // ひな形の `{…}` の数だけ値がある。
    let param = |index: usize| params[index].clone();
    match route {
        TrackRoute::CreateTrack => json(service.create_track(body(headers, payload)?)?),
        TrackRoute::UpdateTrack => {
            let track = TrackId(param(0));
            json(service.update_track(&track, body(headers, payload)?)?)
        }
        TrackRoute::AddTrackLink => {
            let track = TrackId(param(0));
            json(service.add_track_link(&track, body(headers, payload)?)?)
        }
        TrackRoute::RemoveTrackLink => {
            let track = TrackId(param(0));
            json(service.remove_track_link(&track, body(headers, payload)?)?)
        }
        TrackRoute::SetTrackAfter => {
            let track = TrackId(param(0));
            json(service.set_track_after(&track, body(headers, payload)?)?)
        }
        // 保留と見送りの書き込みは #163 の実装の PR で入れる。それまでは受け付けない。
        TrackRoute::TriageTrack => Err(ApiError {
            kind: ApiErrorKind::Conflict,
            message: "Idea の保留と見送りは、まだこの版の Deck では使えない（#163）".into(),
            hint: None,
        }),
    }
}
