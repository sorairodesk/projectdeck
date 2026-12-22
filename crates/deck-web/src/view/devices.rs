//! 上のメニューの「開発に使う端末」。端末ごとの「開発に使える」の印を切り替える。Mac の印を立てると、
//! 新しい作業用のセッションはその Mac の Claude で動く。携帯の印は「使っていいよ」の合図で、
//! 立っている間、統括 dot は承認を待たずに作業を始めてよい。

use deck_api::{Device, DeviceKind, DeviceList, HostId};
use leptos::prelude::*;

use crate::client;
use crate::view::load::load;
use crate::view::parts::{Notice, NoticeKind};
use crate::view::small::{For, Show, change_fn, spawn_local};

/// 画面に出す、端末の説明。
fn caption(device: &Device) -> &'static str {
    if device.kind == DeviceKind::Phone {
        "使っていいよ：ON の間、bot は頼まれなくても作業を進めてよい（採用した（Todo に上げた）Track の Issue の作業は、bot の承認の設定で「作業を始める」にチェックがあっても承認を待たずに始める）"
    } else if device.runs_sessions {
        "ON の間、新しい作業はこの端末の Claude で動く"
    } else {
        "印だけ（この端末では Claude を動かさない）"
    }
}

/// 一覧の下の一行。今どこで新しい作業が動くか。
fn work_line(list: &DeviceList) -> String {
    match list
        .work_host
        .as_ref()
        .and_then(|host| list.devices.iter().find(|d| &d.id == host))
    {
        Some(device) => format!("新しい作業は {} で動く", device.name),
        None => "使える Mac がないので、新しい作業はサービスの PC で動く".to_owned(),
    }
}

/// 切り替えた端末を一覧に当て、新しい作業を動かす端末を決め直す。
fn apply(list: &mut DeviceList, updated: Device) {
    if let Some(device) = list.devices.iter_mut().find(|d| d.id == updated.id) {
        *device = updated;
    }
    list.work_host = DeviceList::pick_work_host(&list.devices);
    list.go_ahead = DeviceList::pick_go_ahead(&list.devices);
}

#[component]
pub fn DeviceMenu() -> impl IntoView {
    let devices = load(client::fetch_devices);
    let error = RwSignal::new(None::<String>);
    let toggle = move |id: HostId, available: bool| {
        error.set(None);
        spawn_local(async move {
            match client::set_device_available(&id, available).await {
                Ok(updated) => devices.data.update(|list| {
                    if let Some(list) = list {
                        apply(list, updated);
                    }
                }),
                Err(failure) => {
                    error.set(Some(failure.to_string()));
                    // 失敗したら、サービスの今の値に戻す。
                    if let Ok(list) = client::fetch_devices().await {
                        devices.data.set(Some(list));
                    }
                }
            }
        });
    };
    // 端末が1台もないときも見出しを出し、足す方法を書く（#356）。
    let none = move || {
        devices
            .data
            .with(|list| list.as_ref().is_some_and(|l| l.devices.is_empty()))
            .then(|| {
                view! {
                    <section aria-label="開発に使う端末" data-ui="devices-none">
                        <h2>"開発に使う端末"</h2>
                        <p class="hint">
                            "まだありません。サービスの設定（config.json）の devices に端末を足すと、ここで開発に使うかを切り替えられます。それまで作業はサービスの PC で動きます。"
                        </p>
                    </section>
                }
            })
    };
    view! {
        <Show when=move || devices.data.with(|list| list.as_ref().is_some_and(|l| !l.devices.is_empty())) fallback=none>
            <section aria-label="開発に使う端末">
                <h2>"開発に使う端末"</h2>
                <For
                    each=move || devices.data.get().map(|list| list.devices).unwrap_or_default()
                    key=|device| (device.id.clone(), device.available)
                    children=move |device| {
                        let id = device.id.clone();
                        view! {
                            <label class="check">
                                <input
                                    type="checkbox"
                                    prop:checked=device.available
                                    on:change=change_fn(move |ev| toggle(id.clone(), event_target_checked(&ev)))
                                />
                                {device.name.clone()}
                            </label>
                            <p class="hint">{caption(&device)}</p>
                        }
                    }
                />
                <p class="weak">{move || devices.data.with(|list| list.as_ref().map(work_line))}</p>
                {move || error.get().map(|message| view! {
                    <Notice kind=NoticeKind::Error>{format!("切り替えに失敗しました：{message}")}</Notice>
                })}
            </section>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use deck_api::Timestamp;

    use super::*;

    fn device(id: &str, runs_sessions: bool, available: bool) -> Device {
        Device {
            id: HostId(id.into()),
            name: id.into(),
            kind: DeviceKind::Mac,
            runs_sessions,
            available,
            changed_at: None,
            mounts: Vec::new(),
        }
    }

    #[test]
    fn toggling_moves_new_work_to_the_device() {
        let mut list = DeviceList {
            generated_at: Timestamp::from_unix_secs(0).unwrap(),
            devices: vec![device("iphone", false, false), device("mac", true, false)],
            work_host: None,
            go_ahead: false,
            project_hosts: Vec::new(),
            service_host: HostId("pc".into()),
            service_mounts: Vec::new(),
        };
        assert_eq!(
            work_line(&list),
            "使える Mac がないので、新しい作業はサービスの PC で動く"
        );
        apply(&mut list, device("mac", true, true));
        assert_eq!(list.work_host, Some(HostId("mac".into())));
        assert_eq!(work_line(&list), "新しい作業は mac で動く");
        assert_eq!(
            caption(&list.devices[1]),
            "ON の間、新しい作業はこの端末の Claude で動く"
        );
        let mut phone = device("iphone", false, true);
        phone.kind = DeviceKind::Phone;
        assert_eq!(
            caption(&phone),
            "使っていいよ：ON の間、bot は頼まれなくても作業を進めてよい（採用した（Todo に上げた）Track の Issue の作業は、bot の承認の設定で「作業を始める」にチェックがあっても承認を待たずに始める）"
        );
        apply(&mut list, phone);
        assert!(list.go_ahead);
    }
}
