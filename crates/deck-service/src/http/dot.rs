//! `Dot` の区画の HTTP の振り分け。

use super::*;

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: DotRoute,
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
        DotRoute::ListCoordinators => json(service.coordinators()?),
        DotRoute::GetCoordinator => json(service.coordinator(&CoordinatorId(param(0)))?),
        DotRoute::CreateCoordinator => json(service.create_coordinator(body(headers, payload)?)?),
        DotRoute::SendCoordinatorMessage => {
            let id = CoordinatorId(param(0));
            json(service.send_coordinator_message(&id, body(headers, payload)?)?)
        }
        DotRoute::SetDotApproval => json(service.set_dot_approval(body(headers, payload)?)?),
        DotRoute::GetDotReport => json(service.dot_report(&ProjectId(param(0)))?),
    }
}
