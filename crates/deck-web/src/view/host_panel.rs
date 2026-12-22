//! 企画の端末：AI（作業用のセッション）を動かす PC と、作業フォルダと書類の置き場所を置く PC。
//! 選ぶたびにサービスへ保存し、今どこで動くかを下に出す。決めた PC が使えないときは、その理由も出す。

use crate::view::small::{change_fn, memo, spawn_local};
use deck_api::{DataHostChoice, ProjectId, WorkHostChoice};
use leptos::prelude::*;

use crate::client;
use crate::hosts::{
    data_value, device_options, parse_data, parse_work, plan_lines, service_option, work_value,
};
use crate::view::load::load;

#[component]
pub fn HostPanel(project: ProjectId) -> impl IntoView {
    let devices = load(client::fetch_devices);
    // サービスの PC の名前は、稼働状況の画面と同じ値を使う（#362）。取れなければ設定の ID で出す。
    let capacity = load(client::fetch_host_capacity);
    let service_name = memo(move |_| {
        capacity.data.with(|list| {
            list.as_ref()
                .and_then(|list| list.hosts.iter().find(|h| h.service))
                .map(|host| host.name.clone())
        })
    });
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    // 選ぶたびに保存するので、保存できたことを文字で返す（#360）。
    let saved = RwSignal::new(false);
    let project = StoredValue::new(project);
    let save = move |work: Option<WorkHostChoice>, data: Option<DataHostChoice>| {
        let id = project.get_value();
        busy.set(true);
        error.set(None);
        saved.set(false);
        spawn_local(async move {
            match client::set_project_hosts(&id, work, data).await {
                Ok(updated) => {
                    devices.data.update(|list| {
                        if let Some(list) = list {
                            list.put_project_hosts(updated);
                        }
                    });
                    saved.set(true);
                }
                Err(failure) => {
                    error.set(Some(failure.to_string()));
                    if let Ok(list) = client::fetch_devices().await {
                        devices.data.set(Some(list));
                    }
                }
            }
            busy.set(false);
        });
    };
    let hosts = memo(move |_| {
        devices.data.with(|list| {
            list.as_ref()
                .map(|list| list.hosts_for(&project.get_value()))
        })
    });
    let options = memo(move |_| {
        devices.data.with(|list| {
            list.as_ref().map(|list| {
                let service = service_name.with(|name| service_option(list, name.as_deref()));
                (service, device_options(list))
            })
        })
    });
    let select = move |current: String, auto: &'static str| {
        options.get().map(|(service, devices)| {
            let option = |value: String, label: String| {
                let on = value == current;
                view! { <option value=value prop:selected=on>{label}</option> }
            };
            view! {
                {option("auto".into(), auto.into())}
                {option("service".into(), service)}
                {devices
                    .into_iter()
                    .map(|(value, label)| option(value, label))
                    .collect_view()}
            }
        })
    };
    view! {
        <details class="fold" open=true data-ui="host-panel">
            <summary>"動かす PC とデータの PC"</summary>
            <label>
                "AI（作業用のセッション）を動かす PC "
                <select
                    aria-label="AI を動かす PC"
                    disabled=move || busy.get() || hosts.get().is_none()
                    on:change=change_fn(move |ev| save(Some(parse_work(&event_target_value(&ev))), None))
                >
                    {move || {
                        let current = hosts.get().map(|h| work_value(&h.work)).unwrap_or_default();
                        select(current, "自動（ON の端末、なければサービスの PC）")
                    }}
                </select>
            </label>
            <label>
                "作業フォルダと書類を置く PC "
                <select
                    aria-label="データを置く PC"
                    disabled=move || busy.get() || hosts.get().is_none()
                    on:change=change_fn(move |ev| save(None, Some(parse_data(&event_target_value(&ev)))))
                >
                    {move || {
                        let current = hosts.get().map(|h| data_value(&h.data)).unwrap_or_default();
                        select(current, "自動（AI を動かす PC）")
                    }}
                </select>
            </label>
            {move || {
                devices.data.with(|list| {
                    list.as_ref().map(|list| {
                        let service = service_name.get();
                        plan_lines(list, &project.get_value(), service.as_deref())
                            .into_iter()
                            .map(|line| view! { <p class="hint">{line}</p> })
                            .collect_view()
                    })
                })
            }}
            {move || saved.get().then(|| view! { <p class="hint" role="status">"保存しました"</p> })}
            <p class="hint">
                "AI を動かす PC とデータの PC が違うときは、AI の PC からデータの PC のフォルダが同じパスで見えている必要がある（設定の mounts）"
            </p>
            {move || devices.error.get().or_else(|| error.get()).map(|message| view! {
                <p class="notice notice-error" role="alert">{message}</p>
            })}
        </details>
    }
}
