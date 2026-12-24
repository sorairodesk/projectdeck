//! 企画の端末（AI を動かす PC とデータの PC）の画面の値と文。ブラウザなしで試験する。

use deck_api::{
    BotFallbackReason, BotHost, DataHostChoice, DeviceList, FallbackReason, HostId, PlanError,
    PlanNote, ProjectId, WorkHostChoice,
};

/// `<select>` の値。`auto`、`service`、`device:<ID>`。
pub fn work_value(choice: &WorkHostChoice) -> String {
    match choice {
        WorkHostChoice::Auto => "auto".into(),
        WorkHostChoice::Service => "service".into(),
        WorkHostChoice::Device(id) => format!("device:{}", id.0),
    }
}

pub fn parse_work(value: &str) -> WorkHostChoice {
    match value.strip_prefix("device:") {
        Some(id) => WorkHostChoice::Device(HostId(id.into())),
        None if value == "service" => WorkHostChoice::Service,
        None => WorkHostChoice::Auto,
    }
}

pub fn data_value(choice: &DataHostChoice) -> String {
    match choice {
        DataHostChoice::Auto => "auto".into(),
        DataHostChoice::Service => "service".into(),
        DataHostChoice::Device(id) => format!("device:{}", id.0),
    }
}

pub fn parse_data(value: &str) -> DataHostChoice {
    match value.strip_prefix("device:") {
        Some(id) => DataHostChoice::Device(HostId(id.into())),
        None if value == "service" => DataHostChoice::Service,
        None => DataHostChoice::Auto,
    }
}

/// 画面に出す PC の名前。`None` はサービスの PC。
///
/// サービスの PC は、稼働状況（`GET /v2/host-capacity`）と同じ名前（`service_name`）で出す。まだ取れて
/// いなければ設定の `host_id` で出す。どの画面でも同じ PC が同じ名前で出るようにする（#362）。
pub fn host_name(list: &DeviceList, host: Option<&HostId>, service_name: Option<&str>) -> String {
    let service = || service_name.map_or_else(|| list.service_host.0.clone(), str::to_owned);
    match host {
        None => service(),
        Some(id) if id == &list.service_host => service(),
        Some(id) => list
            .devices
            .iter()
            .find(|device| &device.id == id)
            .map_or_else(|| id.0.clone(), |device| device.name.clone()),
    }
}

/// 選べる端末（SSH の接続先があるもの）。`(値, 名前)`。
pub fn device_options(list: &DeviceList) -> Vec<(String, String)> {
    list.devices
        .iter()
        .filter(|device| device.runs_sessions)
        .map(|device| (format!("device:{}", device.id.0), device.name.clone()))
        .collect()
}

/// 選ぶ欄に出す、サービスの PC の名前。
pub fn service_option(list: &DeviceList, service_name: Option<&str>) -> String {
    format!("{}（サービスの PC）", host_name(list, None, service_name))
}

/// 今どこで動き、どこに置くか。決めたとおりにならないときは、その理由も足す。
/// PC は名前だけで書き、「サービスの PC」は選ぶ欄にだけ添える（同じ言い回しを何度も繰り返さない）。
pub fn plan_lines(
    list: &DeviceList,
    project: &ProjectId,
    service_name: Option<&str>,
) -> Vec<String> {
    let name = |host: Option<&HostId>| host_name(list, host, service_name);
    let mut lines = work_lines(list, project, service_name);
    let bot = list.bot_host_for(project);
    lines.push(format!("統括 bot は {} で動く", name(bot.host())));
    if let BotHost::Fallback {
        chosen,
        reason: BotFallbackReason::ServiceFilesUnseen,
    } = bot
    {
        lines.push(format!(
            "{} から {} のフォルダが見えない（設定の mounts）ので、統括 bot はサービスの PC で動かす",
            name(Some(&chosen)),
            name(None)
        ));
    }
    lines
}

fn work_lines(list: &DeviceList, project: &ProjectId, service_name: Option<&str>) -> Vec<String> {
    let name = |host: Option<&HostId>| host_name(list, host, service_name);
    match list.plan_for(project) {
        Ok(plan) => {
            let mut lines = vec![format!(
                "新しい作業は {} で動き、作業フォルダは {} に置く",
                name(plan.run.as_ref()),
                name(plan.data.as_ref())
            )];
            for note in plan.notes {
                lines.push(match note {
                    PlanNote::WorkFallback {
                        chosen,
                        reason: FallbackReason::NotAvailable,
                    } => format!(
                        "{} の「開発に使える」が OFF なので、サービスの PC に戻している",
                        name(Some(&chosen))
                    ),
                    PlanNote::WorkFallback {
                        chosen,
                        reason: FallbackReason::Missing,
                    } => format!(
                        "{} が設定にないので、サービスの PC に戻している",
                        name(Some(&chosen))
                    ),
                    PlanNote::RunOnData { work, data } => format!(
                        "{} から {} のフォルダが見えない（設定の mounts）ので、{} で動かす",
                        name(work.as_ref()),
                        name(data.as_ref()),
                        name(data.as_ref())
                    ),
                });
            }
            lines
        }
        Err(PlanError::DataMissing(host)) => vec![format!(
            "データの PC（{}）が設定にないか SSH の接続先がないので、新しい作業を始められない",
            name(Some(&host))
        )],
        Err(PlanError::DataUnreachable { work, data }) => vec![format!(
            "{} から {} のフォルダが見えず、{} の「開発に使える」も OFF なので、新しい作業を始められない",
            name(work.as_ref()),
            name(Some(&data)),
            name(Some(&data))
        )],
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{Device, DeviceKind, ProjectHosts, Timestamp};

    use super::*;

    fn list() -> DeviceList {
        let device = |id: &str, name: &str, available: bool| Device {
            id: HostId(id.into()),
            name: name.into(),
            kind: DeviceKind::Mac,
            runs_sessions: true,
            available,
            changed_at: None,
            off_at: None,
            mounts: Vec::new(),
        };
        DeviceList {
            generated_at: Timestamp::from_unix_secs(0).unwrap(),
            devices: vec![device("mac", "MacBook", false), device("nas", "NAS", true)],
            work_host: Some(HostId("nas".into())),
            go_ahead: false,
            project_hosts: Vec::new(),
            service_host: HostId("deck-server".into()),
            service_mounts: Vec::new(),
        }
    }

    #[test]
    fn select_values_round_trip() {
        for choice in [
            WorkHostChoice::Auto,
            WorkHostChoice::Service,
            WorkHostChoice::Device(HostId("mac".into())),
        ] {
            assert_eq!(parse_work(&work_value(&choice)), choice);
        }
        for choice in [
            DataHostChoice::Auto,
            DataHostChoice::Service,
            DataHostChoice::Device(HostId("nas".into())),
        ] {
            assert_eq!(parse_data(&data_value(&choice)), choice);
        }
    }

    #[test]
    fn plan_lines_explain_fallbacks() {
        let project = ProjectId("deck".into());
        let mut list = list();
        assert_eq!(
            plan_lines(&list, &project, None),
            [
                "新しい作業は NAS で動き、作業フォルダは NAS に置く",
                "統括 bot は deck-server で動く",
            ]
        );
        list.put_project_hosts(ProjectHosts {
            work: WorkHostChoice::Device(HostId("mac".into())),
            data: DataHostChoice::Device(HostId("nas".into())),
            ..ProjectHosts::unset(project.clone())
        });
        assert_eq!(
            plan_lines(&list, &project, None),
            [
                "新しい作業は NAS で動き、作業フォルダは NAS に置く",
                "MacBook の「開発に使える」が OFF なので、サービスの PC に戻している",
                "deck-server から NAS のフォルダが見えない（設定の mounts）ので、NAS で動かす",
                "統括 bot は deck-server で動く",
            ]
        );
        // NAS を選ぶと、NAS からサービスの PC のフォルダが見えるときだけ、統括 bot も NAS で動く。
        list.put_project_hosts(ProjectHosts {
            work: WorkHostChoice::Device(HostId("nas".into())),
            ..ProjectHosts::unset(project.clone())
        });
        assert_eq!(
            plan_lines(&list, &project, None)[1..],
            [
                "統括 bot は deck-server で動く",
                "NAS から deck-server のフォルダが見えない（設定の mounts）ので、統括 bot はサービスの PC で動かす",
            ]
        );
        list.devices[1].mounts = vec![HostId("deck-server".into())];
        assert_eq!(
            plan_lines(&list, &project, None)[1..],
            ["統括 bot は NAS で動く"]
        );
    }

    #[test]
    fn the_service_pc_uses_the_same_name_as_the_capacity_page() {
        let project = ProjectId("deck".into());
        let list = list();
        assert_eq!(host_name(&list, None, Some("htch-runtime")), "htch-runtime");
        assert_eq!(
            host_name(
                &list,
                Some(&HostId("deck-server".into())),
                Some("htch-runtime")
            ),
            "htch-runtime"
        );
        assert_eq!(host_name(&list, None, None), "deck-server");
        assert_eq!(
            service_option(&list, Some("htch-runtime")),
            "htch-runtime（サービスの PC）"
        );
        assert_eq!(
            plan_lines(&list, &project, Some("htch-runtime"))[1],
            "統括 bot は htch-runtime で動く"
        );
    }
}
