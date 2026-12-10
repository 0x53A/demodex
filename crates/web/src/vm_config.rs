//! VM configuration editing: packages, nixpkgs pin, host cache, keyring and
//! folder shares. Changes apply at the VM's next start.
use demodex_protocol::{EnvironmentConfig, FolderShare, Operation};
use serde_json::Value;
use web_sys::{HtmlInputElement, HtmlTextAreaElement};
use yew::prelude::*;

#[derive(Properties, PartialEq)]
pub struct EditorProps {
    pub config: EnvironmentConfig,
    pub onchange: Callback<EnvironmentConfig>,
    #[prop_or_default]
    pub disabled: bool,
}

pub(super) fn shares_text(shares: &[FolderShare]) -> String {
    shares
        .iter()
        .map(|s| format!("{} -> {}{}", s.host, s.guest, if s.writable { "" } else { " :ro" }))
        .collect::<Vec<_>>()
        .join("\n")
}

/// One share per line: `HOST -> GUEST`, with ` :ro` for read-only.
pub(super) fn parse_shares(text: &str) -> Result<Vec<FolderShare>, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (line, writable) = match line.strip_suffix(":ro") {
                Some(rest) => (rest.trim_end(), false),
                None => (line, true),
            };
            let (host, guest) = line.split_once("->").ok_or_else(|| format!("Use HOST -> GUEST: {line}"))?;
            Ok(FolderShare { host: host.trim().into(), guest: guest.trim().into(), writable })
        })
        .collect()
}

pub(super) fn share_input(
    value: String,
    disabled: bool,
    oninput: Callback<InputEvent>,
    error: Option<&str>,
) -> Html {
    html! {<>
        <label>{"Folder shares (one per line: HOST -> GUEST, append :ro for read-only)"}
            <textarea rows="2" {disabled} {value} placeholder="/home/you/src/project -> /home/worker/src/project" {oninput} spellcheck="false" autocapitalize="off"/>
        </label>
        {error.map(|message| html! {<p class="error">{message.to_owned()}</p>}).unwrap_or_default()}
    </>}
}

#[function_component]
pub fn Editor(props: &EditorProps) -> Html {
    let packages = use_state(|| props.config.packages.join(" "));
    let shares = use_state(|| shares_text(&props.config.shares));
    let share_error = use_state(String::new);
    let config = props.config.clone();
    let emit = {
        let onchange = props.onchange.clone();
        let config = config.clone();
        move |update: &dyn Fn(&mut EnvironmentConfig)| {
            let mut next = config.clone();
            update(&mut next);
            onchange.emit(next);
        }
    };
    let on_packages = {
        let emit = emit.clone();
        let packages = packages.clone();
        Callback::from(move |e: InputEvent| {
            let text = e.target_unchecked_into::<HtmlTextAreaElement>().value();
            packages.set(text.clone());
            emit(&|c| c.packages = text.split_whitespace().map(str::to_string).collect());
        })
    };
    let on_shares = {
        let emit = emit.clone();
        let shares = shares.clone();
        let share_error = share_error.clone();
        Callback::from(move |e: InputEvent| {
            let text = e.target_unchecked_into::<HtmlTextAreaElement>().value();
            shares.set(text.clone());
            match parse_shares(&text) {
                Ok(parsed) => {
                    share_error.set(String::new());
                    emit(&|c| c.shares = parsed.clone());
                }
                Err(error) => share_error.set(error),
            }
        })
    };
    let checkbox = |label: &'static str, checked: bool, set: fn(&mut EnvironmentConfig, bool)| {
        let emit = emit.clone();
        html! {<label class="checkbox"><input type="checkbox" disabled={props.disabled} checked={checked}
            onchange={Callback::from(move |e: Event| { let value = e.target_unchecked_into::<HtmlInputElement>().checked(); emit(&|c| set(c, value)); })}/>{label}</label>}
    };
    let on_nixpkgs = {
        let emit = emit.clone();
        Callback::from(move |e: InputEvent| {
            let value = e.target_unchecked_into::<HtmlInputElement>().value();
            emit(&|c| c.nixpkgs = value.clone());
        })
    };
    let antigravity = {
        let emit = emit.clone();
        let packages = packages.clone();
        Callback::from(move |_| {
            let mut list: Vec<String> = packages.split_whitespace().map(str::to_string).collect();
            if !list.iter().any(|p| p == "antigravity-cli") {
                list.push("antigravity-cli".into());
            }
            packages.set(list.join(" "));
            emit(&|c| {
                c.packages = list.clone();
                c.allow_unfree = true;
                c.keyring = true;
            });
        })
    };
    html! {<div class="vm-config">
        <label>{"Packages (nixpkgs attributes, space separated)"}
            <textarea rows="2" disabled={props.disabled} value={(*packages).clone()} placeholder="ripgrep python3 antigravity-cli" oninput={on_packages} spellcheck="false" autocapitalize="off"/></label>
        <button type="button" disabled={props.disabled} onclick={antigravity}>{"Add Antigravity CLI preset"}</button>
        {checkbox("Allow unfree packages", config.allow_unfree, |c, v| c.allow_unfree = v)}
        <label>{"Nixpkgs flake reference"}
            <input type="text" disabled={props.disabled} value={config.nixpkgs.clone()} placeholder="Host nixpkgs (default), e.g. github:NixOS/nixpkgs/nixos-unstable" oninput={on_nixpkgs} spellcheck="false" autocapitalize="off"/></label>
        {checkbox("Host store as read-only binary cache (every host store path becomes readable in the VM)", config.host_cache, |c, v| c.host_cache = v)}
        {checkbox("Secret Service keyring, auto-unlocked (needed for Antigravity CLI sign-in)", config.keyring, |c, v| c.keyring = v)}
        {share_input((*shares).clone(), props.disabled, on_shares, (!share_error.is_empty()).then_some(share_error.as_str()))}
        <p class="muted">{"Packages are built on the host from the VM's own nixpkgs pin. Shares are writable from the VM unless marked :ro."}</p>
    </div>}
}

#[derive(Properties, PartialEq)]
pub struct CardProps {
    pub environment: Value,
    pub disabled: bool,
    pub onrun: Callback<Operation>,
}

/// Configuration section of a VM card with explicit save.
#[function_component]
pub fn Card(props: &CardProps) -> Html {
    let saved: EnvironmentConfig = serde_json::from_value(props.environment["config"].clone()).unwrap_or_default();
    let draft = use_state(|| saved.clone());
    let id = props.environment["id"].as_str().unwrap_or_default().to_string();
    let pin = &props.environment["pin"];
    let summary = format!(
        "{} package(s) · {} share(s){}{}",
        saved.packages.len(),
        saved.shares.len(),
        if saved.host_cache { " · host cache" } else { "" },
        if saved.keyring { " · keyring" } else { "" }
    );
    let changed = *draft != saved;
    let running: Option<Vec<FolderShare>> = serde_json::from_value(props.environment["running_shares"].clone()).ok().flatten();
    let pending = running.as_ref().map(|running| {
        let removed = running.iter().filter(|r| !saved.shares.contains(r)).count();
        let added = saved.shares.iter().filter(|s| !running.contains(s)).count();
        removed + added
    }).unwrap_or(0);
    let save = {
        let (draft, id, onrun) = (draft.clone(), id.clone(), props.onrun.clone());
        Callback::from(move |_| onrun.emit(Operation::UpdateEnvironment { id: id.clone(), config: (*draft).clone(), refresh_pin: false }))
    };
    let refresh = {
        let (id, onrun, saved) = (id.clone(), props.onrun.clone(), saved.clone());
        Callback::from(move |_| onrun.emit(Operation::UpdateEnvironment { id: id.clone(), config: saved.clone(), refresh_pin: true }))
    };
    let onchange = {
        let draft = draft.clone();
        Callback::from(move |config| draft.set(config))
    };
    html! {<details class="vm-config-card"><summary>{"Configuration · "}{summary}</summary>
        <Editor config={(*draft).clone()} {onchange} disabled={props.disabled}/>
        {if pin.is_object() { html! {<p class="muted">{"Nixpkgs pin: "}<code>{pin["url"].as_str().filter(|u| !u.is_empty()).or(pin["path"].as_str()).unwrap_or_default().to_string()}</code></p>} } else { Html::default() }}
        <div class="environment-actions">
            <button type="button" class="primary" disabled={props.disabled || !changed} onclick={save}>{"Save configuration"}</button>
            <button type="button" disabled={props.disabled} onclick={refresh}>{"Update nixpkgs pin"}</button>
        </div>
        {match &running {
            Some(running) if !running.is_empty() => html! {<p class="muted">{"Mounted now: "}{running.iter().map(|s| format!("{} → {}{}", s.host, s.guest, if s.writable { "" } else { " (ro)" })).collect::<Vec<_>>().join(" · ")}</p>},
            _ => Html::default(),
        }}
        {if pending > 0 { html! {<p class="error">{format!("{pending} share change(s) apply at the next VM start.")}</p>} } else { Html::default() }}
        <p class="muted">{"New shares are attached to a running VM immediately. Removing or changing shares, packages and other settings apply the next time the VM starts."}</p>
    </details>}
}

#[cfg(test)]
mod tests {
    #[test]
    fn share_lines_round_trip() {
        let shares = super::parse_shares("/a/b -> /home/worker/b\n\n /c -> /home/worker/c :ro ").unwrap();
        assert_eq!(shares.len(), 2);
        assert!(shares[0].writable && !shares[1].writable);
        assert_eq!(shares[1].guest, "/home/worker/c");
        assert_eq!(super::parse_shares(&super::shares_text(&shares)).unwrap(), shares);
        assert!(super::parse_shares("/only-host").is_err());
    }
}
