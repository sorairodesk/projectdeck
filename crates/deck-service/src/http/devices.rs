//! `Devices` の区画の HTTP の振り分け。

use super::*;

pub(super) fn dispatch(
    service: &Arc<Service>,
    route: DeviceRoute,
    req: &Req,
) -> Result<Response, ApiError> {
    let Req {
        params,
        headers,
        payload,
        uri,
        ..
    } = *req;
    // ひな形の `{…}` の数だけ値がある。
    let param = |index: usize| params[index].clone();
    match route {
        DeviceRoute::ListDevices => json(service.devices()),
        DeviceRoute::GetHostStatus => json(service.host_status()?),
        DeviceRoute::GetHostCapacity => json(service.host_capacity()?),
        DeviceRoute::GetCostLedger => json(service.cost_ledger(query(uri)?)?),
        DeviceRoute::SetDeviceAvailable => {
            let request: SetDeviceAvailableRequest = body(headers, payload)?;
            json(service.set_device_available(&HostId(param(0)), request.available)?)
        }
        DeviceRoute::SetProjectHosts => {
            let request: SetProjectHostsRequest = body(headers, payload)?;
            json(service.set_project_hosts(&ProjectId(param(0)), request)?)
        }
    }
}
