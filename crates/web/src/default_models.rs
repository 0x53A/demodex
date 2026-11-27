//! Per-provider New Session model defaults and their quota-aware preselection.
use crate::client::Client;
use crate::model::{array, text};
use demodex_protocol::{DefaultModels, ModelChoice, ModelProvider, Operation};
use serde_json::Value;
use std::rc::Rc;
use web_sys::HtmlSelectElement;
use yew::prelude::*;

fn is_claude(model: &str) -> bool { model.starts_with("claude-") }

/// A provider is exhausted only when a reported window is fully used.
/// Missing or unparseable values never count as exhausted.
pub fn exhausted(windows: &[Value]) -> bool {
    windows.iter().any(|w| w["used_percent"].as_f64().is_some_and(|n| n.is_finite() && n >= 100.0))
}

/// Codex windows as shown in the header: the `codex` limit when reported.
pub fn codex_windows(runtime: &Value) -> Vec<Value> {
    let usage = &runtime["weekly_usage"];
    let windows = if usage["all_windows"].is_array() { array(&usage["all_windows"]) } else { array(&usage["windows"]) };
    let primary: Vec<_> = windows.iter().filter(|w| w["id"] == "codex").cloned().collect();
    if primary.is_empty() { windows } else { primary }
}

fn provider_name(provider: ModelProvider) -> &'static str {
    match provider { ModelProvider::Codex => "Codex", ModelProvider::Claude => "Claude" }
}

/// Pick the New Session preselection: the preferred provider's default unless
/// its quota is exhausted while the other's is not. Defaults whose model is
/// missing from the catalogue (e.g. Claude disconnected) are skipped.
pub fn choose(settings: &DefaultModels, models: &[Value], codex_exhausted: bool, claude_exhausted: bool) -> Option<(ModelChoice, String)> {
    let usable = |provider: ModelProvider| {
        let choice = match provider { ModelProvider::Codex => settings.codex.as_ref(), ModelProvider::Claude => settings.claude.as_ref() }?;
        models.iter().any(|m| text(m, "model") == choice.model).then(|| choice.clone())
    };
    let exhausted = |provider: ModelProvider| match provider { ModelProvider::Codex => codex_exhausted, ModelProvider::Claude => claude_exhausted };
    let preferred = settings.preferred;
    let other = match preferred { ModelProvider::Codex => ModelProvider::Claude, ModelProvider::Claude => ModelProvider::Codex };
    match (usable(preferred), usable(other)) {
        (Some(choice), _) if !exhausted(preferred) => Some((choice, format!("Server default · {}", provider_name(preferred)))),
        (_, Some(choice)) if !exhausted(other) => Some((choice, format!("{} quota {} · using the {} default",
            provider_name(preferred), if usable(preferred).is_some() { "exhausted" } else { "default unavailable" }, provider_name(other)))),
        (Some(choice), _) => Some((choice, format!("Server default · {} (quota exhausted)", provider_name(preferred)))),
        (None, Some(choice)) => Some((choice, format!("Server default · {} (quota exhausted)", provider_name(other)))),
        (None, None) => None,
    }
}

#[derive(Properties)]
pub struct Props {
    pub client: Rc<Client>,
    pub saved: Value,
    pub disabled: bool,
    pub onrun: Callback<Operation>,
}
impl PartialEq for Props {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.client, &other.client) && self.saved == other.saved && self.disabled == other.disabled && self.onrun == other.onrun
    }
}

fn parse(saved: &Value) -> DefaultModels { serde_json::from_value(saved.clone()).unwrap_or_default() }

/// Server Settings editor. Saves explicitly; existing sessions are unaffected.
#[function_component(DefaultModelsEditor)]
pub fn default_models_editor(props: &Props) -> Html {
    let catalog = use_state(|| None::<Result<Value, String>>);
    let draft = use_state(|| parse(&props.saved));
    {
        let (catalog, client) = (catalog.clone(), props.client.clone());
        use_effect_with(Rc::as_ptr(&props.client) as usize, move |_| {
            wasm_bindgen_futures::spawn_local(async move {
                catalog.set(Some(client.read(Operation::RuntimeModels).await.map_err(|e| format!("{e:#}"))));
            });
        });
    }
    {
        let draft = draft.clone();
        use_effect_with(props.saved.clone(), move |saved| { draft.set(parse(saved)); });
    }
    let models = catalog.as_ref().and_then(|c| c.as_ref().ok()).map(|c| array(&c["data"])).unwrap_or_default();
    let row = |provider: ModelProvider| {
        let claude = provider == ModelProvider::Claude;
        let current = match provider { ModelProvider::Codex => draft.codex.clone(), ModelProvider::Claude => draft.claude.clone() };
        let options: Vec<_> = models.iter().filter(|m| is_claude(text(m, "model")) == claude).cloned().collect();
        let record = current.as_ref().and_then(|c| options.iter().find(|m| text(m, "model") == c.model)).cloned();
        let update = {
            let draft = draft.clone();
            move |choice: Option<ModelChoice>| {
                let mut next = (*draft).clone();
                match provider { ModelProvider::Codex => next.codex = choice, ModelProvider::Claude => next.claude = choice }
                draft.set(next);
            }
        };
        let on_model = {
            let (update, options) = (update.clone(), options.clone());
            Callback::from(move |e: Event| {
                let model = e.target_unchecked_into::<HtmlSelectElement>().value();
                update(options.iter().find(|m| text(m, "model") == model).map(|m| ModelChoice {
                    model: model.clone(), effort: text(m, "defaultReasoningEffort").into(), service_tier: None }));
            })
        };
        let on_effort = {
            let (update, current) = (update.clone(), current.clone());
            Callback::from(move |e: Event| if let Some(mut c) = current.clone() {
                c.effort = e.target_unchecked_into::<HtmlSelectElement>().value(); update(Some(c));
            })
        };
        let on_tier = {
            let (update, current) = (update.clone(), current.clone());
            Callback::from(move |e: Event| if let Some(mut c) = current.clone() {
                let tier = e.target_unchecked_into::<HtmlSelectElement>().value();
                c.service_tier = (!tier.is_empty()).then_some(tier); update(Some(c));
            })
        };
        let name = provider_name(provider);
        let missing = current.as_ref().is_some_and(|_| record.is_none() && !models.is_empty());
        html!{<div class="default-model-row" role="group" aria-label={format!("{name} default")}>
            <label>{format!("{name} model")}<select aria-label={format!("{name} default model")} disabled={props.disabled} onchange={on_model}>
                <option value="" selected={current.is_none()}>{if claude {"No default"} else {"Runtime default"}}</option>
                {if missing {html!{<option value={current.as_ref().unwrap().model.clone()} selected=true>{format!("{} (unavailable)", current.as_ref().unwrap().model)}</option>}} else {Html::default()}}
                {for options.iter().map(|m| html!{<option value={text(m,"model").to_owned()} selected={current.as_ref().is_some_and(|c| c.model == text(m,"model"))}>{text(m,"displayName")}</option>})}
            </select></label>
            <label>{"Effort"}<select aria-label={format!("{name} default effort")} disabled={props.disabled || record.is_none()} onchange={on_effort}>
                {for record.iter().flat_map(|m| array(&m["supportedReasoningEfforts"])).map(|e| { let v = text(&e,"reasoningEffort").to_owned();
                    html!{<option value={v.clone()} selected={current.as_ref().is_some_and(|c| c.effort == v)}>{v.clone()}</option>} })}
            </select></label>
            {if !claude {html!{<label>{"Service tier"}<select aria-label="Codex default service tier" disabled={props.disabled || record.is_none()} onchange={on_tier}>
                <option value="" selected={current.as_ref().is_none_or(|c| c.service_tier.is_none())}>{"Model default"}</option>
                {for record.iter().flat_map(|m| array(&m["serviceTiers"])).filter(|t| text(t,"id") != "default").map(|t| { let id = text(&t,"id").to_owned();
                    html!{<option value={id.clone()} selected={current.as_ref().is_some_and(|c| c.service_tier.as_deref() == Some(id.as_str()))}>{if text(&t,"name").is_empty() { id.clone() } else { text(&t,"name").to_owned() }}</option>} })}
            </select></label>}} else {Html::default()}}
        </div>}
    };
    let on_preferred = {
        let draft = draft.clone();
        Callback::from(move |e: Event| {
            let mut next = (*draft).clone();
            next.preferred = if e.target_unchecked_into::<HtmlSelectElement>().value() == "claude" { ModelProvider::Claude } else { ModelProvider::Codex };
            draft.set(next);
        })
    };
    let changed = *draft != parse(&props.saved);
    let save = { let (draft, onrun) = (draft.clone(), props.onrun.clone()); Callback::from(move |_| onrun.emit(Operation::SetDefaultModels { settings: (*draft).clone() })) };
    html!{<div class="default-models">
        <h3>{"Default models"}</h3>
        {row(ModelProvider::Codex)}
        {row(ModelProvider::Claude)}
        <label>{"Preferred provider"}<select aria-label="Preferred provider" disabled={props.disabled} onchange={on_preferred}>
            <option value="codex" selected={draft.preferred == ModelProvider::Codex}>{"Codex"}</option>
            <option value="claude" selected={draft.preferred == ModelProvider::Claude}>{"Claude"}</option>
        </select></label>
        <p class="muted">{"New Session preselects the preferred provider's default. If its reported 5h or weekly quota is used up and the other provider's is not, the other default is preselected instead. Unreported usage counts as available. You can still change the model before creating; existing sessions are unaffected."}</p>
        {match catalog.as_ref() {
            None => html!{<p role="status">{"Loading models…"}</p>},
            Some(Err(error)) => html!{<p class="error" role="alert">{error}</p>},
            Some(Ok(_)) => Html::default(),
        }}
        <crate::ui::Actions><button type="button" class="primary" disabled={props.disabled || !changed} onclick={save}>{"Save default models"}</button>
            {if changed {html!{<button type="button" disabled={props.disabled} onclick={{let draft = draft.clone(); let saved = props.saved.clone(); Callback::from(move |_| draft.set(parse(&saved)))}}>{"Revert"}</button>}} else {Html::default()}}
        </crate::ui::Actions>
    </div>}
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn choice(model: &str) -> Option<ModelChoice> { Some(ModelChoice { model: model.into(), effort: "high".into(), service_tier: None }) }
    #[test]
    fn quota_aware_choice_prefers_and_falls_back() {
        let models = vec![json!({"model":"gpt-5"}), json!({"model":"claude-opus"})];
        let both = DefaultModels { codex: choice("gpt-5"), claude: choice("claude-opus"), preferred: ModelProvider::Codex };
        assert_eq!(choose(&both, &models, false, false).unwrap().0.model, "gpt-5");
        let (fallback, note) = choose(&both, &models, true, false).unwrap();
        assert_eq!(fallback.model, "claude-opus");
        assert!(note.contains("Codex quota exhausted"));
        assert_eq!(choose(&both, &models, true, true).unwrap().0.model, "gpt-5", "both exhausted keeps the preference");
        let claude_first = DefaultModels { preferred: ModelProvider::Claude, ..both.clone() };
        assert_eq!(choose(&claude_first, &models, false, false).unwrap().0.model, "claude-opus");
        assert_eq!(choose(&claude_first, &models, false, true).unwrap().0.model, "gpt-5");
        // Claude disconnected: its models leave the catalogue.
        assert_eq!(choose(&claude_first, &models[..1], false, false).unwrap().0.model, "gpt-5");
        assert!(choose(&DefaultModels::default(), &models, false, false).is_none());
    }
    #[test]
    fn only_reported_full_windows_are_exhausted() {
        assert!(!exhausted(&[]));
        assert!(!exhausted(&[json!({"used_percent":99.9}), json!({})]));
        assert!(exhausted(&[json!({"used_percent":12}), json!({"used_percent":100})]));
        let runtime = json!({"weekly_usage":{"all_windows":[{"id":"codex","used_percent":100},{"id":"other","used_percent":0}]}});
        assert!(exhausted(&codex_windows(&runtime)));
        assert!(!exhausted(&codex_windows(&json!({}))));
    }
}
