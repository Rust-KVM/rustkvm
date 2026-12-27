use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};

use crate::i18n::{tr, use_i18n};
use crate::rpc::RpcClient;
use crate::settings_nav::SettingsNav;
use crate::util::{Rpc, as_string, fire, fire_revert, fire_status, json_str};

/// Extensions the device knows how to mount (`setActiveExtension`).
const EXTENSIONS: &[(&str, &str, &str)] = &[
    ("", "无", "None"),
    ("atx-power", "ATX 电源板", "ATX power board"),
    ("dc-power", "DC 电源板", "DC power board"),
];

#[component]
pub fn AdvancedSettings(open: RwSignal<bool>, rpc: Rpc, nav: SettingsNav) -> impl IntoView {
    let i = use_i18n();
    let dc_enabled = RwSignal::new(false);
    let dc_restore = RwSignal::new(String::new());
    let dc_reading = RwSignal::new(String::new());
    // (power LED, HDD LED), or the error from the last read.
    let atx_state = RwSignal::new(Ok::<(bool, bool), String>((false, false)));
    // "dc-power", "atx-power" or "" (no power extension mounted).
    let power_ext = RwSignal::new(String::new());
    let cloud = RwSignal::new(CloudState::default());
    let cloud_api = RwSignal::new(String::new());
    let cloud_app = RwSignal::new(String::new());
    let cloud_msg = RwSignal::new(String::new());
    let ts = RwSignal::new(TailscaleView::default());
    let active_ext = RwSignal::new(String::new());
    let ext_msg = RwSignal::new(String::new());
    let dev_mode = RwSignal::new(false);
    let dev_channel = RwSignal::new(false);
    let tls_mode = RwSignal::new(String::new());
    let tls_cert = RwSignal::new(String::new());
    let tls_key = RwSignal::new(String::new());
    let tls_msg = RwSignal::new(String::new());
    let macros = RwSignal::new(Vec::<MacroItem>::new());
    let edit_id = RwSignal::new(Option::<String>::None);
    let edit_name = RwSignal::new(String::new());
    let edit_steps = RwSignal::new(String::new());
    let macro_msg = RwSignal::new(String::new());

    // Power controls depend on which extension is mounted. Asking for ATX
    // state while it is not mounted only logs an error on the device.
    let load_power = move |c: Rc<RpcClient>, ext: String| async move {
        match ext.as_str() {
            "dc-power" => {
                if let Ok(v) = c.call("getDCPowerState", Value::Null).await {
                    dc_enabled.set(v.get("isOn").and_then(Value::as_bool).unwrap_or(false));
                    dc_restore.set(
                        v.get("restoreState")
                            .and_then(Value::as_i64)
                            .map(|s| s.to_string())
                            .unwrap_or_default(),
                    );
                    let num = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                    dc_reading.set(format!(
                        "{:.2} V · {:.2} A · {:.2} W",
                        num("voltage"),
                        num("current"),
                        num("power")
                    ));
                }
            }
            "atx-power" => match c.call("getATXState", Value::Null).await {
                Ok(v) => {
                    let on = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
                    atx_state.set(Ok((on("power"), on("hdd"))));
                }
                Err(e) => atx_state.set(Err(e.to_string())),
            },
            _ => {}
        }
        power_ext.set(ext);
    };

    Effect::new(move |_| {
        if !open.get() {
            return;
        }
        let Some(c) = rpc.get_value() else { return };
        spawn_local(async move {
            let ext = match c.call("getActiveExtension", Value::Null).await {
                Ok(v) => as_string(&v),
                Err(_) => String::new(),
            };
            active_ext.set(ext.clone());
            load_power(c.clone(), ext).await;
            if let Ok(v) = c.call("getCloudState", Value::Null).await {
                let state = CloudState::from_value(&v);
                cloud_api.set(state.api_url.clone());
                cloud_app.set(state.app_url.clone());
                cloud.set(state);
            }
            if let Ok(v) = c.call("getTailscaleStatus", Value::Null).await {
                ts.set(TailscaleView::from_value(&v));
            }
            if let Ok(v) = c.call("getDevModeState", Value::Null).await {
                dev_mode.set(v.get("enabled").and_then(Value::as_bool).unwrap_or(false));
            }
            if let Ok(v) = c.call("getDevChannelState", Value::Null).await {
                dev_channel.set(v.as_bool().unwrap_or(false));
            }
            if let Ok(v) = c.call("getTLSState", Value::Null).await {
                tls_mode.set(v.get("mode").and_then(Value::as_str).unwrap_or_default().to_string());
            }
            if let Ok(v) = c.call("getKeyboardMacros", Value::Null).await {
                macros.set(MacroItem::list_from(&v));
            }
        });
    });

    let toggle_dc = move |ev: web_sys::Event| {
        let on = event_target_checked(&ev);
        dc_enabled.set(on);
        fire_revert(rpc, "setDCPowerState", json!({ "enabled": on }), move || dc_enabled.set(!on));
    };
    let set_restore = move |ev: web_sys::Event| {
        let value = event_target_value(&ev);
        let s: i32 = value.parse().unwrap_or(0);
        let before = dc_restore.get_untracked();
        dc_restore.set(value);
        fire_revert(rpc, "setDCRestoreState", json!({ "state": s }), move || {
            dc_restore.set(before)
        });
    };
    let atx =
        move |action: &'static str| fire(rpc, "setATXPowerAction", json!({ "action": action }));

    let save_cloud_url = move |_| {
        let Some(c) = rpc.get_value() else { return };
        let (api, app) = (cloud_api.get().trim().to_string(), cloud_app.get().trim().to_string());
        cloud_msg.set(tr("正在保存…", "Saving…").to_string());
        spawn_local(async move {
            match c.call("setCloudUrl", json!({ "apiUrl": api, "appUrl": app })).await {
                Ok(_) => {
                    cloud_msg.set(tr("云服务地址已保存", "Cloud URLs saved").to_string());
                    if let Ok(v) = c.call("getCloudState", Value::Null).await {
                        cloud.set(CloudState::from_value(&v));
                    }
                }
                Err(e) => cloud_msg.set(format!("{}{e}", tr("失败：", "Failed: "))),
            }
        });
    };
    let deregister = move |_| {
        if !confirm(tr(
            "要从云账号中移除这台设备吗？",
            "Remove this device from the cloud account?",
        )) {
            return;
        }
        let Some(c) = rpc.get_value() else { return };
        spawn_local(async move {
            match c.call("deregisterDevice", Value::Null).await {
                Ok(_) => {
                    cloud_msg
                        .set(tr("设备已从云服务移除", "Device removed from the cloud").to_string());
                    if let Ok(v) = c.call("getCloudState", Value::Null).await {
                        cloud.set(CloudState::from_value(&v));
                    }
                }
                Err(e) => cloud_msg.set(format!("{}{e}", tr("失败：", "Failed: "))),
            }
        });
    };
    let save_ext = move |_| {
        let Some(c) = rpc.get_value() else { return };
        let ext = active_ext.get();
        ext_msg.set(tr("正在应用…", "Applying…").to_string());
        spawn_local(async move {
            match c.call("setActiveExtension", json!({ "extensionId": ext })).await {
                Ok(_) => {
                    ext_msg.set(tr("扩展已应用", "Extension applied").to_string());
                    load_power(c, ext).await;
                }
                Err(e) => ext_msg.set(format!("{}{e}", tr("失败：", "Failed: "))),
            }
        });
    };
    let toggle_dev = move |ev: web_sys::Event| {
        let on = event_target_checked(&ev);
        dev_mode.set(on);
        fire_revert(rpc, "setDevModeState", json!({ "enabled": on }), move || dev_mode.set(!on));
    };
    let toggle_devchan = move |ev: web_sys::Event| {
        let on = event_target_checked(&ev);
        dev_channel.set(on);
        fire_revert(rpc, "setDevChannelState", json!({ "enabled": on }), move || {
            dev_channel.set(!on)
        });
    };
    let save_tls = move |_| {
        let mode = tls_mode.get();
        let mut state = json!({ "mode": mode });
        if mode == "custom" {
            state["certificate"] = json!(tls_cert.get());
            state["privateKey"] = json!(tls_key.get());
        }
        fire_status(
            rpc,
            "setTLSState",
            json!({ "state": state }),
            tls_msg,
            tr("HTTPS 设置已应用", "HTTPS settings applied"),
        );
    };

    let new_macro = move |_| {
        edit_id.set(None);
        edit_name.set(String::new());
        edit_steps.set(String::new());
    };
    let load_macro = move |m: MacroItem| {
        edit_id.set(Some(m.id.clone()));
        edit_name.set(m.name.clone());
        edit_steps.set(m.steps_text.clone());
        macro_msg.set(String::new());
    };
    let delete_macro = move |id: String, name: String| {
        if !confirm(&match crate::i18n::lang_now() {
            crate::i18n::Lang::Zh => format!("删除宏“{name}”？"),
            crate::i18n::Lang::En => format!("Delete macro \"{name}\"?"),
        }) {
            return;
        }
        let kept: Vec<Value> = macros
            .get_untracked()
            .into_iter()
            .filter(|m| m.id != id)
            .map(|m| m.to_value())
            .collect();
        fire_status(
            rpc,
            "setKeyboardMacros",
            json!({ "macros": kept }),
            macro_msg,
            tr("宏已删除", "Macro deleted"),
        );
        macros.update(|list| list.retain(|m| m.id != id));
    };
    let save_macro = move |_| {
        let name = edit_name.get().trim().to_string();
        if name.is_empty() {
            macro_msg.set(tr("请先给宏起个名字", "Give the macro a name first").to_string());
            return;
        }
        let id = edit_id.get().unwrap_or_else(|| format!("macro-{}", js_now()));
        let item = MacroItem { id: id.clone(), name, steps_text: edit_steps.get() };
        let mut list = macros.get_untracked();
        if let Some(slot) = list.iter_mut().find(|m| m.id == id) {
            *slot = item.clone();
        } else {
            list.push(item.clone());
        }
        let payload: Vec<Value> = list.iter().map(MacroItem::to_value).collect();
        fire_status(
            rpc,
            "setKeyboardMacros",
            json!({ "macros": payload }),
            macro_msg,
            tr("宏已保存", "Macro saved"),
        );
        macros.set(list);
        edit_id.set(None);
        edit_name.set(String::new());
        edit_steps.set(String::new());
    };

    view! {
        <section class:off=nav.off("power")>
            <h3>{move || i.t("电源", "Power")}</h3>
            <Show when=move || power_ext.get() == "dc-power">
                <label class="toggle">
                    <input type="checkbox" prop:checked=move || dc_enabled.get() on:change=toggle_dc />
                    {move || i.t("DC 电源输出", "DC power output")}
                </label>
                <div class="hint">{move || dc_reading.get()}</div>
                <div class="set-row">
                    <div><h3>{move || i.t("来电后", "After a power loss")}</h3></div>
                    <select on:change=set_restore aria-label=move || i.t("来电后", "After a power loss")>
                        <option value="0" prop:selected=move || dc_restore.get() == "0">{move || i.t("保持关闭", "Stay off")}</option>
                        <option value="1" prop:selected=move || dc_restore.get() == "1">{move || i.t("自动开机", "Turn on")}</option>
                        <option value="2" prop:selected=move || dc_restore.get() == "2">{move || i.t("恢复断电前的状态", "Restore last state")}</option>
                    </select>
                </div>
            </Show>
            <Show when=move || power_ext.get() == "atx-power">
                <div class="hint">
                    {move || match atx_state.get() {
                        Ok((power, hdd)) => {
                            let led = |on: bool| if on { i.t("亮", "on") } else { i.t("灭", "off") };
                            format!(
                                "{} {} · {} {}",
                                i.t("电源灯", "Power LED"),
                                led(power),
                                i.t("硬盘灯", "HDD LED"),
                                led(hdd)
                            )
                        }
                        Err(e) => format!("{}{e}", i.t("无法读取状态：", "State unavailable: ")),
                    }}
                </div>
                <div class="actions">
                    <button on:click=move |_| atx("power-short")>{move || i.t("按电源键", "Power button")}</button>
                    <button on:click=move |_| atx("power-long")>{move || i.t("强制关机", "Force off")}</button>
                    <button on:click=move |_| atx("reset")>{move || i.t("复位", "Reset")}</button>
                </div>
            </Show>
            <Show when=move || power_ext.get().is_empty()>
                <div class="hint">
                    {move || i.t("没有启用电源扩展板。在「扩展」里选择 ATX 或 DC 电源板后，就能在这里控制主机电源。", "No power board is active. Pick the ATX or DC power board under Extension to control host power from here.")}
                </div>
            </Show>
        </section>

        <section class:off=nav.off("cloud")>
            <div class="set-row">
                <div>
                    <h3>{move || i.t("云服务", "Cloud")}</h3>
                    <div class="hint">{move || i.t("通过云端中转，在外网也能打开这台设备。", "Reach this device from outside your network through the cloud relay.")}</div>
                </div>
                <span class="status">
                    <span class="dot" class:on=move || cloud.get().connected></span>
                    {move || {
                        if cloud.get().connected {
                            i.t("已连接", "Connected")
                        } else {
                            i.t("未连接", "Not connected")
                        }
                    }}
                </span>
            </div>
            <label class="field">
                <span>{move || i.t("API 地址", "API URL")}</span>
                <input
                    type="url"
                    placeholder="https://api.example.com"
                    prop:value=move || cloud_api.get()
                    on:input=move |ev| cloud_api.set(event_target_value(&ev))
                />
            </label>
            <label class="field">
                <span>{move || i.t("应用地址", "App URL")}</span>
                <input
                    type="url"
                    placeholder="https://app.example.com"
                    prop:value=move || cloud_app.get()
                    on:input=move |ev| cloud_app.set(event_target_value(&ev))
                />
            </label>
            <div class="actions">
                <button class="primary" on:click=save_cloud_url>{move || i.t("保存", "Save")}</button>
                <Show when=move || cloud.get().connected>
                    <button class="tb-danger" on:click=deregister>{move || i.t("解除绑定", "Deregister")}</button>
                </Show>
                <span class="status">{move || cloud_msg.get()}</span>
            </div>
        </section>

        <section class:off=nav.off("tailscale")>
            <h3>"Tailscale"</h3>
            <dl class="kv">
                <dt>{move || i.t("状态", "Status")}</dt>
                <dd>
                    <span class="dot" class:on=move || ts.get().online></span>
                    {move || {
                        if ts.get().online {
                            i.t("在线", "Online")
                        } else {
                            i.t("未运行或未安装", "Not running or not installed")
                        }
                    }}
                </dd>
                <dt>{move || i.t("主机名", "Hostname")}</dt>
                <dd>{move || ts.get().hostname}</dd>
                <dt>{move || i.t("地址", "Addresses")}</dt>
                <dd>{move || ts.get().addresses}</dd>
            </dl>
            <div class="hint">{move || i.t("默认镜像不带 Tailscale。要用自建控制服务器（如 Headscale），请在设备上运行 tailscale up --login-server <地址>。", "Tailscale is not in the default image. To use your own control server, such as Headscale, run tailscale up --login-server <URL> on the device.")}</div>
        </section>

        <section class:off=nav.off("extension")>
            <div class="set-row">
                <div>
                    <h3>{move || i.t("硬件扩展", "Hardware extension")}</h3>
                    <div class="hint">
                        {move || {
                            let msg = ext_msg.get();
                            if msg.is_empty() {
                                i.t("接了电源板时选择它，控制项会出现在上面的「电源」里。", "Pick the power board you attached; its controls appear under Power above.").to_string()
                            } else {
                                msg
                            }
                        }}
                    </div>
                </div>
                <select
                    aria-label=move || i.t("硬件扩展", "Hardware extension")
                    on:change=move |ev| {
                        active_ext.set(event_target_value(&ev));
                        save_ext(());
                    }
                >
                    {EXTENSIONS
                        .iter()
                        .map(|(id, zh, en)| {
                        view! {
                            <option value=*id prop:selected=move || active_ext.get() == *id>
                                {move || i.t(zh, en)}
                            </option>
                        }
                    })
                        .collect_view()}
                </select>
            </div>
        </section>

        <section class:off=nav.off("developer")>
            <div class="set-row">
                <div>
                    <h3>{move || i.t("开发者模式", "Developer mode")}</h3>
                    <div class="hint">{move || i.t("打开设备的 SSH 登录（公钥在 访问与安全 → SSH 访问 中设置）。", "Turns on SSH to the device (set the key under Access & security → SSH access).")}</div>
                </div>
                <label class="toggle">
                    <input
                        type="checkbox"
                        aria-label=move || i.t("开发者模式", "Developer mode")
                        prop:checked=move || dev_mode.get()
                        on:change=toggle_dev
                    />
                </label>
            </div>
            <div class="set-row">
                <div>
                    <h3>{move || i.t("接收预发布更新", "Pre-release updates")}</h3>
                    <div class="hint">{move || i.t("检查更新时也包括测试版。", "Check for updates includes test builds.")}</div>
                </div>
                <label class="toggle">
                    <input
                        type="checkbox"
                        aria-label=move || i.t("接收预发布更新", "Pre-release updates")
                        prop:checked=move || dev_channel.get()
                        on:change=toggle_devchan
                    />
                </label>
            </div>
        </section>

        <section class:off=nav.off("https")>
            <div class="set-row">
                <div>
                    <h3>"HTTPS"</h3>
                    <div class="hint">
                        {move || {
                            let msg = tls_msg.get();
                            if msg.is_empty() {
                                i.t("用 https:// 打开网页。自签名证书会让浏览器先显示一次警告。", "Serve the page over https://. A self-signed certificate makes the browser warn once.").to_string()
                            } else {
                                msg
                            }
                        }}
                    </div>
                </div>
                <select
                    aria-label="HTTPS"
                    on:change=move |ev| {
                        let mode = event_target_value(&ev);
                        let custom = mode == "custom";
                        tls_mode.set(mode);
                        // A custom certificate is applied with the button below,
                        // once both PEM blocks are pasted.
                        if !custom {
                            save_tls(());
                        }
                    }
                >
                    <option value="" prop:selected=move || tls_mode.get() == "">{move || i.t("关闭（使用 HTTP）", "Off (plain HTTP)")}</option>
                    <option value="self-signed" prop:selected=move || tls_mode.get() == "self-signed">{move || i.t("自签名证书", "Self-signed")}</option>
                    <option value="custom" prop:selected=move || tls_mode.get() == "custom">{move || i.t("自定义证书", "Custom certificate")}</option>
                </select>
            </div>
            <Show when=move || tls_mode.get() == "custom">
                <label class="field">
                    <span>{move || i.t("证书（PEM）", "Certificate (PEM)")}</span>
                    <textarea
                        rows="3"
                        placeholder="-----BEGIN CERTIFICATE-----"
                        on:input=move |ev| tls_cert.set(event_target_value(&ev))
                    ></textarea>
                </label>
                <label class="field">
                    <span>{move || i.t("私钥（PEM）", "Private key (PEM)")}</span>
                    <textarea
                        rows="3"
                        placeholder="-----BEGIN PRIVATE KEY-----"
                        on:input=move |ev| tls_key.set(event_target_value(&ev))
                    ></textarea>
                </label>
                <div class="actions">
                    <button class="primary" on:click=move |_| save_tls(())>{move || i.t("应用", "Apply")}</button>
                </div>
            </Show>
        </section>

        <section class:off=nav.off("macros")>
            <h3>{move || i.t("键盘宏", "Keyboard macros")}</h3>
            <Show when=move || macros.get().is_empty()>
                <div class="hint">{move || i.t("还没有宏。宏可以一键发送一串按键，比如登录或进入 BIOS。", "No macros yet. A macro sends a sequence of keys in one click, e.g. to sign in or enter the BIOS.")}</div>
            </Show>
            <For
                each=move || macros.get()
                // The whole macro: a row holds a copy of its name and steps, so
                // an edited macro needs a new row or Run sends the old steps.
                key=|m| (m.id.clone(), m.name.clone(), m.steps_text.clone())
                children=move |m: MacroItem| {
                    let (m_edit, m_run) = (m.clone(), m.clone());
                    let (del_id, del_name) = (m.id.clone(), m.name.clone());
                    view! {
                        <div class="row macro-row">
                            <span>{m.name.clone()}</span>
                            <button on:click=move |_| {
                                let steps = m_run.to_value().get("steps").cloned().unwrap_or(json!([]));
                                fire(rpc, "executeKeyboardMacro", steps);
                            }>{move || i.t("运行", "Run")}</button>
                            <button on:click=move |_| load_macro(m_edit.clone())>{move || i.t("编辑", "Edit")}</button>
                            <button class="tb-danger" on:click=move |_| {
                                delete_macro(del_id.clone(), del_name.clone())
                            }>{move || i.t("删除", "Delete")}</button>
                        </div>
                    }
                }
            />
            <label class="field">
                <span>{move || {
                    if edit_id.get().is_some() {
                        i.t("编辑宏：名称", "Edit macro: name")
                    } else {
                        i.t("新建宏：名称", "New macro: name")
                    }
                }}</span>
                <input
                    type="text"
                    placeholder=move || i.t("例如：登录 Windows", "e.g. Sign in to Windows")
                    prop:value=move || edit_name.get()
                    on:input=move |ev| edit_name.set(event_target_value(&ev))
                />
            </label>
            <label class="field">
                <span>{move || i.t("步骤", "Steps")}</span>
                <textarea
                    rows="4"
                    placeholder="ControlLeft,AltLeft | Delete | 50"
                    prop:value=move || edit_steps.get()
                    on:input=move |ev| edit_steps.set(event_target_value(&ev))
                ></textarea>
            </label>
            <div class="hint">{move || i.t("每行一步：修饰键 | 按键 | 延迟毫秒。例如 ControlLeft,AltLeft | Delete | 50 就是 Ctrl+Alt+Del。", "One step per line: modifiers | keys | delay in ms. ControlLeft,AltLeft | Delete | 50 is Ctrl+Alt+Del.")}</div>
            <div class="actions">
                <button class="primary" on:click=save_macro>{move || i.t("保存", "Save")}</button>
                <Show when=move || edit_id.get().is_some()>
                    <button on:click=move |_| new_macro(())>{move || i.t("取消编辑", "Cancel edit")}</button>
                </Show>
                <span class="status">{move || macro_msg.get()}</span>
            </div>
        </section>

    }
}

/// `getCloudState` reply: `{ connected, url, appUrl }`.
#[derive(Clone, Default, PartialEq)]
struct CloudState {
    connected: bool,
    api_url: String,
    app_url: String,
}

impl CloudState {
    fn from_value(v: &Value) -> Self {
        Self {
            connected: v.get("connected").and_then(Value::as_bool).unwrap_or(false),
            api_url: json_str(v, "url"),
            app_url: json_str(v, "appUrl"),
        }
    }
}

/// `getTailscaleStatus` reduced to what the settings page shows.
#[derive(Clone, Default)]
struct TailscaleView {
    online: bool,
    hostname: String,
    addresses: String,
}

impl TailscaleView {
    fn from_value(v: &Value) -> Self {
        let addresses = v
            .get("ip_addresses")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        Self {
            online: v.get("online").and_then(Value::as_bool).unwrap_or(false),
            hostname: or_dash(json_str(v, "hostname")),
            addresses: or_dash(addresses),
        }
    }
}

fn or_dash(s: String) -> String {
    if s.is_empty() { "—".to_string() } else { s }
}

#[derive(Clone, PartialEq)]
struct MacroItem {
    id: String,
    name: String,
    steps_text: String,
}

impl MacroItem {
    fn list_from(v: &Value) -> Vec<Self> {
        v.as_array()
            .map(|arr| {
                arr.iter()
                    .map(|m| {
                        let steps = m
                            .get("steps")
                            .and_then(Value::as_array)
                            .map(|steps| {
                                steps
                                    .iter()
                                    .map(|s| {
                                        let mods = join_strs(s.get("modifiers"));
                                        let keys = join_strs(s.get("keys"));
                                        let delay =
                                            s.get("delay").and_then(Value::as_u64).unwrap_or(0);
                                        format!("{mods} | {keys} | {delay}")
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default();
                        MacroItem {
                            id: json_str(m, "id"),
                            name: json_str(m, "name"),
                            steps_text: steps,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn to_value(&self) -> Value {
        let steps: Vec<Value> = self
            .steps_text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|line| {
                let parts: Vec<&str> = line.split('|').collect();
                let mods = split_csv(parts.first().copied().unwrap_or(""));
                let keys = split_csv(parts.get(1).copied().unwrap_or(""));
                let delay: u64 = parts.get(2).and_then(|d| d.trim().parse().ok()).unwrap_or(50);
                json!({ "keys": keys, "modifiers": mods, "delay": delay })
            })
            .collect();
        json!({ "id": self.id, "name": self.name, "steps": steps })
    }
}

fn split_csv(s: &str) -> Vec<String> {
    s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

fn join_strs(v: Option<&Value>) -> String {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(","))
        .unwrap_or_default()
}

fn confirm(msg: &str) -> bool {
    web_sys::window().and_then(|w| w.confirm_with_message(msg).ok()).unwrap_or(false)
}

fn js_now() -> f64 {
    js_sys::Date::now()
}
