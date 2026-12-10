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
pub fn host_name(list: &DeviceList, host: Option<&HostId>) -> String {
    let service = || format!("{}（サービスの PC）", list.service_host.0);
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

/// 今どこで動き、どこに置くか。決めたとおりにならないときは、その理由も足す。
pub fn plan_lines(list: &DeviceList, project: &ProjectId) -> Vec<String> {
    let name = |host: Option<&HostId>| host_name(list, host);
    let mut lines = work_lines(list, project);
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

fn work_lines(list: &DeviceList, project: &ProjectId) -> Vec<String> {
    let name = |host: Option<&HostId>| host_name(list, host);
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
            plan_lines(&list, &project),
            [
                "新しい作業は NAS で動き、作業フォルダは NAS に置く",
                "統括 bot は deck-server（サービスの PC） で動く",
            ]
        );
        list.put_project_hosts(ProjectHosts {
            work: WorkHostChoice::Device(HostId("mac".into())),
            data: DataHostChoice::Device(HostId("nas".into())),
            ..ProjectHosts::unset(project.clone())
        });
        assert_eq!(
            plan_lines(&list, &project),
            [
                "新しい作業は NAS で動き、作業フォルダは NAS に置く",
                "MacBook の「開発に使える」が OFF なので、サービスの PC に戻している",
                "deck-server（サービスの PC） から NAS のフォルダが見えない（設定の mounts）ので、NAS で動かす",
                "統括 bot は deck-server（サービスの PC） で動く",
            ]
        );
        // NAS を選ぶと、NAS からサービスの PC のフォルダが見えるときだけ、統括 bot も NAS で動く。
        list.put_project_hosts(ProjectHosts {
            work: WorkHostChoice::Device(HostId("nas".into())),
            ..ProjectHosts::unset(project.clone())
        });
        assert_eq!(
            plan_lines(&list, &project)[1..],
            [
                "統括 bot は deck-server（サービスの PC） で動く",
                "NAS から deck-server（サービスの PC） のフォルダが見えない（設定の mounts）ので、統括 bot はサービスの PC で動かす",
            ]
        );
        list.devices[1].mounts = vec![HostId("deck-server".into())];
        assert_eq!(plan_lines(&list, &project)[1..], ["統括 bot は NAS で動く"]);
    }
}
