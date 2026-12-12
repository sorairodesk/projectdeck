//! `Settings` の区画の HTTP の振り分け。

use super::*;

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: SettingsRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        headers, payload, ..
    } = *req;
    match route {
        SettingsRoute::SetAgentSettings => {
            json(service.set_agent_settings(body(headers, payload)?)?)
        }
        SettingsRoute::GetAgentDefaults => with_etag(headers, &service.agent_defaults()),
        SettingsRoute::GetHarnesses => with_etag(headers, &service.harnesses()?),
        SettingsRoute::SetProjectHarness => {
            json(service.set_project_harness(body(headers, payload)?)?)
        }
    }
}
