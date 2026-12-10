//! Session creation is independent of server administration and the open conversation.
use super::*;

impl App {
    pub(super) fn initialize_new_sandbox(&mut self) {
        if self.runtime.get("default_sandbox").is_some() {
            self.saved.fields.entry("new_sandbox".into())
                .or_insert_with(|| text(&self.runtime, "default_sandbox").to_owned());
        }
    }

    /// Preselect the server's quota-aware default unless the user picked a
    /// model in this dialog. Clear an earlier automatic selection when it is no longer available.
    pub(super) fn apply_default_model(&mut self) {
        if self.saved.field("new_model_choice") == "manual" || !self.new_models["data"].is_array() { return; }
        let Ok(settings) = serde_json::from_value::<demodex_protocol::DefaultModels>(self.runtime["default_models"].clone()) else { return };
        let models = array(&self.new_models["data"]);
        let codex = crate::default_models::exhausted(&crate::default_models::codex_windows(&self.runtime));
        let claude = self.claude_usage["connected"] == true && crate::default_models::exhausted(&array(&self.claude_usage["windows"]));
        let Some((choice, note)) = crate::default_models::choose(&settings, &models, codex, claude) else {
            if self.saved.fields.remove("new_model_note").is_some() {
                for field in ["new_model", "new_effort", "new_tier"] {
                    self.saved.fields.remove(field);
                }
            }
            return;
        };
        self.saved.fields.insert("new_model".into(), choice.model);
        self.saved.fields.insert("new_effort".into(), choice.effort);
        self.saved.fields.insert("new_tier".into(), choice.service_tier.unwrap_or_default());
        self.saved.fields.insert("new_model_note".into(), note);
    }

    pub(super) fn new_session_targets(&self) -> Vec<Value> {
        self.saved
            .fields
            .get("new_targets")
            .and_then(|value| serde_json::from_str(value).ok())
            .unwrap_or_default()
    }

    pub(super) fn new_session_view(&self, ctx: &Context<Self>) -> Html {
        if !self.show_new_session {
            return Html::default();
        }
        let kind = self.saved.field("new_kind");
        html! {<>
            <crate::modal::Modal title="New Session" stable_size=true onclose={ctx.link().callback(|_|Msg::NewSession(false))}>
                {self.session_kind_switch(ctx)}
                {self.modal_error(ctx)}
                {match kind.as_str() {
                    "acp" => self.new_acp_session_form(ctx),
                    "terminal" => self.new_terminal_session_form(ctx),
                    _ => self.new_codex_session_form(ctx),
                }}
            </crate::modal::Modal>
            {if self.show_saved_search && !matches!(kind.as_str(), "acp" | "terminal") {
                self.saved_session_search_view(ctx)
            } else { Html::default() }}
        </>}
    }

    fn new_codex_session_form(&self, ctx: &Context<Self>) -> Html {
        let resume = self.saved.field("resume_session") == "true";
        let ssh = self.staged_ssh.is_some();
        let chosen = self.new_session_targets();
        let unrestricted = ssh || chosen
            .iter()
            .any(|target| matches!(text(target, "id").split('-').next(), Some("ssh" | "container")));
        let ready = chosen.iter().all(|target| {
                self
                        .targets
                        .iter()
                        .any(|known| known["id"] == target["id"] && known["available"] == true)
            });
        let sandbox = self.saved.field("new_sandbox");
        let models = array(&self.new_models["data"]);
        // Empty means inherit all model settings from the runtime profile.
        let selected_model = self.saved.field("new_model");
        let selected_record = models
            .iter()
            .find(|model| text(model, "model") == selected_model);
        let selected_effort = if self.saved.field("new_effort").is_empty() {
            selected_record
                .map(|model| text(model, "defaultReasoningEffort"))
                .unwrap_or("")
                .to_owned()
        } else {
            self.saved.field("new_effort")
        };
        let selected_tier = self.saved.field("new_tier");
        let defaults = &self.new_models["defaults"];
        let default_record = models.iter().find(|m|m["model"] == defaults["model"]);
        let context_window = self.saved.field("new_context_window");
        let context_bounds = selected_record.or(default_record).map(|m|m["context_window"].clone()).unwrap_or_default();
        let inherited_label = |value: Option<&str>| match value.filter(|v|!v.is_empty()) {
            Some(value) => format!("Default ({value})"),
            None if self.new_models.is_null() && self.new_model_error.is_empty() => "Default (loading…)".into(),
            None => "Default (unavailable)".into(),
        };
        let default_model_label = inherited_label(default_record.and_then(|m|m["displayName"].as_str()).filter(|name|!name.is_empty()).or_else(||defaults["model"].as_str()));
        let default_effort_label = inherited_label(defaults["effort"].as_str());
        let tier_id = if selected_model.is_empty() { defaults["serviceTier"].as_str() } else {
            self.new_models["configured_service_tier"].as_str().or_else(||selected_record.and_then(|m|m["defaultServiceTier"].as_str()))
        };
        let tier_record = if selected_model.is_empty() { default_record } else { selected_record };
        let tier_name = tier_record.and_then(|m|m["serviceTiers"].as_array()).and_then(|tiers|tiers.iter().find(|t|t["id"].as_str() == tier_id)).and_then(|t|t["name"].as_str());
        let default_tier_label = inherited_label(if !defaults.is_object() { None } else {
            Some(if matches!(tier_id, None | Some("default")) { "Standard" } else { tier_name.or(tier_id).unwrap_or("Standard") })
        });
        let payload = sandbox_choice(&sandbox).map(|sandbox| demodex_protocol::SelectedSession {
            include_project: match self.saved.field("new_project_instructions").as_str() { "true"=>Some(true),"false"=>Some(false),_=>None },
            name: self.saved.field("new_session_name"),
            targets: chosen
                .iter()
                .map(|target| demodex_protocol::Selection {
                    id: text(target, "id").into(),
                    cwd: text(target, "cwd").into(),
                })
                .collect(),
            sandbox,
            max_subagents: if self.saved.field("new_max_subagents").is_empty() { None } else { Some(self.saved.field("new_max_subagents").parse().unwrap_or(0)) },
            context_window: if context_window.is_empty() { None } else { Some(context_window.parse().unwrap_or(0)) },
            model: (!selected_model.is_empty() && !selected_effort.is_empty()).then(|| demodex_protocol::ModelChoice {
                model: selected_model.clone(),
                effort: selected_effort.clone(),
                service_tier: nonempty(selected_tier.clone()),
            }),
        });
        let operation = if resume && self.saved.field("thread_id").trim().is_empty() {
            Err("Choose a saved session or enter its thread ID.".into())
        } else if resume {
            sandbox_choice(&self.saved.field("sandbox")).map(|sandbox|Operation::HostSession{input:demodex_protocol::HostSession {
                name:self.saved.field("session_name"), thread_id:nonempty(self.saved.field("thread_id")),
                cwd:nonempty(self.saved.field("cwd")),sandbox
            }})
        } else { payload.map(|input|Operation::CreateSession{input}) };
        html! {<>
            {if self.runtime["running"]!=true || self.runtime["account"].is_null(){html!{<p class="muted">{"Start the Codex runtime and sign in from Server Settings before creating a session."}</p>}}else{Html::default()}}
            <crate::ui::Form class="setup new-session-form" onsubmit={ctx.link().callback(move |event:SubmitEvent|{event.prevent_default();operation.clone().map_or_else(Msg::InvalidForm,Msg::Run)})} actions={html!{<button class="primary" type="submit" disabled={self.busy||!self.connected||self.runtime["running"]!=true||self.runtime["account"].is_null()||if resume{text(&self.runtime,"mode")!="host"}else{(!selected_model.is_empty()&&(selected_record.is_none()||selected_effort.is_empty()))||!ready||(unrestricted&&sandbox!="danger-full-access")}}>{if resume{"Resume session"}else{"Create session"}}</button>}}>
                <fieldset disabled={self.busy||!self.connected}>
                    <crate::ui::Group title="Session">
                    <div class="resume-actions"><label class="checkbox"><input type="checkbox" checked={resume} onchange={ctx.link().callback(|e:Event|Msg::Field("resume_session".into(),e.target_unchecked_into::<HtmlInputElement>().checked().to_string()))}/>{"Resume existing session"}</label>{if resume {html!{<button type="button" onclick={ctx.link().callback(|_|Msg::SavedSearch(true))}>{"🔍 Search sessions"}</button>}}else{Html::default()}}</div>
                    {if resume {html!{<>
                        {self.field(ctx,"session_name","Session name (optional)","Keep saved Codex name")}
                        {self.field(ctx,"thread_id","Existing Codex thread ID","Select a saved session")}
                    </>}}else{self.field(ctx,"new_session_name","Session name (optional)","Untitled session")}}
                    </crate::ui::Group>
                    {if resume {self.resume_settings(ctx)}else{html!{<>
                    <crate::ui::Group title="Executors">
                    {for self.targets.iter().filter(|target|target["owner"].is_null()).map(|target|{
                        let id=text(target,"id");
                        let vm=self.environments.iter().find(|env|env["id"]==target["environment_id"]);
                        let enabled=chosen.iter().any(|value|text(value,"id")==id);
                        let mut next=chosen.clone();
                        if enabled { next.retain(|value|text(value,"id")!=id); } else { next.push(json!({"id":id,"cwd":target["cwd"]})); }
                        let next=json!(next).to_string();
                        html!{<div class="creation-target"><label class="checkbox"><input type="checkbox" checked={enabled} onchange={ctx.link().callback(move |_|Msg::Field("new_targets".into(),next.clone()))}/>{format!("{} · {}",text(target,"name"),text(target,"kind"))}</label>
                            {if target["available"]!=true{html!{<span class="muted">{vm.map(|env|text(env,"status")).unwrap_or("Unavailable")}</span>}}else{Html::default()}}
                            {if let Some(error)=vm.and_then(|env|env["error"].as_str()){html!{<p class="error">{error}</p>}}else{Html::default()}}
                            {if target["kind"]=="vm" && target["available"]!=true && vm.is_some_and(|env|matches!(text(env,"status"),"stopped"|"error"|"created")){self.button(ctx,"Start VM",Operation::StartEnvironment{id:text(target,"environment_id").into()})}else{Html::default()}}
                            {if enabled && target["kind"]=="host" {self.new_target_directory(ctx,&chosen,chosen.iter().position(|value|text(value,"id")==id).unwrap())}else{Html::default()}}
                        </div>}
                    })}
                    {if let Some(ssh)=&self.staged_ssh{html!{<div class="staged-ssh"><span>{format!("SSH · {} · {}",ssh.name,ssh.destination)}</span><code>{&ssh.cwd}</code><crate::ui::IconButton label="Remove SSH executor" title="Remove executor" onclick={ctx.link().callback(|_|Msg::RemoveStagedSsh)}>{"×"}</crate::ui::IconButton></div>}}else{Html::default()}}
                    {for chosen.iter().enumerate().filter(|(_,target)|!self.targets.iter().any(|known|known["id"]==target["id"] && known["kind"]=="host")).map(|(index,_)|self.new_target_directory(ctx,&chosen,index))}
                    <div class="target-add-actions">
                        <crate::ui::AddButton onclick={ctx.link().callback(|_|Msg::NewTargetSetup("vm".into()))}>{"+ New VM"}</crate::ui::AddButton>
                        <crate::ui::AddButton onclick={ctx.link().callback(|_|Msg::NewTargetSetup("container".into()))}>{"+ New container"}</crate::ui::AddButton>
                        <crate::ui::AddButton onclick={ctx.link().callback(|_|Msg::NewTargetSetup("ssh".into()))}>{"+ Add SSH"}</crate::ui::AddButton>
                    </div>
                    </crate::ui::Group><crate::ui::Group title="Model settings">
                    <label>{"Model"}<select aria-label="Model" value={selected_model.clone()} onchange={ctx.link().callback(|e:Event|Msg::NewModel(e.target_unchecked_into::<HtmlSelectElement>().value()))}>
                        <option value="" selected={selected_model.is_empty()}>{default_model_label}</option>
                        {for models.iter().map(|model|html!{<option value={text(model,"model").to_owned()} selected={text(model,"model")==selected_model}>{text(model,"displayName")}</option>})}
                    </select></label>
                    {if !self.saved.field("new_model_note").is_empty() && self.saved.field("new_model_choice") != "manual" {html!{<p class="muted default-model-note" role="status">{self.saved.field("new_model_note")}</p>}}else{Html::default()}}
                    <label>{"Reasoning effort"}<select aria-label="Reasoning effort" disabled={selected_model.is_empty()} value={selected_effort.clone()} onchange={ctx.link().callback(|e:Event|Msg::Field("new_effort".into(),e.target_unchecked_into::<HtmlSelectElement>().value()))}>
                        {if selected_model.is_empty(){html!{<option value="">{default_effort_label}</option>}}else{Html::default()}}
                        {for selected_record.into_iter().flat_map(|model|array(&model["supportedReasoningEfforts"])).map(|effort|{let value=text(&effort,"reasoningEffort");html!{<option value={value.to_owned()} selected={value==selected_effort}>{value}</option>}})}
                    </select></label>
                    <label>{"Service tier"}<select aria-label="Service tier" disabled={selected_model.is_empty()} value={selected_tier.clone()} onchange={ctx.link().callback(|e:Event|Msg::Field("new_tier".into(),e.target_unchecked_into::<HtmlSelectElement>().value()))}>
                        <option value="" selected={selected_tier.is_empty()}>{default_tier_label}</option>
                        {for selected_record.into_iter().flat_map(|model|array(&model["serviceTiers"])).filter(|tier|text(tier,"id")!="default").map(|tier|html!{<option value={text(&tier,"id").to_owned()} selected={text(&tier,"id")==selected_tier}>{if text(&tier,"name").is_empty(){text(&tier,"id")}else{text(&tier,"name")}}</option>})}
                    </select></label>
                    <label>{"Max concurrent subagents"}<input type="number" min="1" max="4294967295" placeholder="Codex default" value={self.saved.field("new_max_subagents")} disabled={self.busy||!self.connected} oninput={ctx.link().callback(|e:InputEvent|Msg::Field("new_max_subagents".into(),e.target_unchecked_into::<web_sys::HtmlInputElement>().value()))}/></label>
                    <crate::context_window::ContextWindow value={context_window} bounds={context_bounds} disabled={self.busy||!self.connected}
                        onchange={ctx.link().callback(|value|Msg::Field("new_context_window".into(),value))}/>
                    {if let Some(error)=self.new_models["defaults_error"].as_str(){html!{<p class="error" role="alert">{error}</p>}}else{Html::default()}}
                    {if !self.new_model_error.is_empty(){html!{<p class="error" role="alert">{&self.new_model_error}<button type="button" onclick={ctx.link().callback(|_|Msg::LoadNewModels)}>{"Retry models"}</button></p>}}else if models.is_empty(){html!{<p role="status">{"Loading models…"}</p>}}else{Html::default()}}
                    </crate::ui::Group><crate::ui::Group title="Permissions">
                    {self.sandbox(ctx,"new_sandbox","Sandbox")}
                    {if unrestricted && sandbox!="danger-full-access"{html!{<p class="muted control-warning" role="status">{"SSH and container executors require danger-full-access."}</p>}}else{Html::default()}}
                    </crate::ui::Group>
                    <crate::ui::Group title="Instructions">
                    <label class="checkbox"><input type="checkbox" checked={self.saved.field("new_project_instructions").is_empty()} onchange={ctx.link().callback({let inherited=self.runtime["prompt_defaults"]["include_project"]!=false;move |e:Event|Msg::Field("new_project_instructions".into(),if e.target_unchecked_into::<HtmlInputElement>().checked(){String::new()}else{inherited.to_string()})})}/>{"Use server instruction default"}</label>
                    <label class="checkbox"><input type="checkbox" disabled={self.saved.field("new_project_instructions").is_empty()} checked={if self.saved.field("new_project_instructions").is_empty(){self.runtime["prompt_defaults"]["include_project"]!=false}else{self.saved.field("new_project_instructions")=="true"}} onchange={ctx.link().callback(|e:Event|Msg::Field("new_project_instructions".into(),e.target_unchecked_into::<HtmlInputElement>().checked().to_string()))}/>{"Include project instruction files"}</label>
                    {if let Some(client)=self.client.clone(){if chosen.is_empty(){html!{<crate::prompt_settings::InstructionPreview client={client} target={None::<demodex_protocol::Selection>}/>}}else{html!{<>{for chosen.iter().map(|t|html!{<div role="group" aria-label={format!("Instructions · {}",text(t,"cwd"))}><p class="muted">{text(t,"cwd")}</p><crate::prompt_settings::InstructionPreview client={client.clone()} target={Some(demodex_protocol::Selection{id:text(t,"id").into(),cwd:text(t,"cwd").into()})}/></div>})}</>}}}else{Html::default()}}
                    </crate::ui::Group></>}}}

                </fieldset>
            </crate::ui::Form>
        </>}
    }

    fn saved_session_search_view(&self, ctx: &Context<Self>) -> Html {
        html! {<crate::modal::Modal title="Search sessions" stable_size=true onclose={ctx.link().callback(|_|Msg::SavedSearch(false))}>
            {self.modal_error(ctx)}
            <crate::ui::Group label="Search filters"><form class="saved-search" onsubmit={ctx.link().callback(|e:SubmitEvent|{e.prevent_default();Msg::LoadSaved(false)})}>
                <label for="saved-session-search">{"Search saved sessions"}</label><div class="search-input"><input id="saved-session-search" type="search" value={self.saved.field("search")} placeholder="Title or session ID…" oninput={ctx.link().callback(|e|Msg::Field("search".into(),input(e)))}/><button type="submit" disabled={!self.connected||self.busy}>{"🔍 Search"}</button></div>
            </form></crate::ui::Group>
            <div class="picker-results">
            {for self.saved_threads.iter().map(|thread|{let t=thread.clone();let name=thread["name"].as_str().filter(|s|!s.is_empty()).unwrap_or_else(||text(thread,"preview"));html!{
                <button class="session saved-thread" onclick={ctx.link().callback(move |_|Msg::ChooseThread(t.clone()))}><strong>{name}</strong><small>{text(thread,"cwd")}</small><small>{text(thread,"id")}</small></button>
            }})}
            {if self.saved_search_loading{html!{<p role="status">{"Searching saved sessions…"}</p>}}else{Html::default()}}
            {if self.cursor.is_some(){html!{<button disabled={self.saved_search_loading||!self.connected} onclick={ctx.link().callback(|_|Msg::LoadSaved(true))}>{"Load more"}</button>}}else{Html::default()}}
            </div>
        </crate::modal::Modal>}
    }
    fn new_target_directory(&self, ctx: &Context<Self>, chosen: &[Value], index: usize) -> Html {
        let target=&chosen[index];
        let known=self.targets.iter().find(|known|known["id"]==target["id"]);
        let name=known.map(|known|text(known,"name")).unwrap_or("Unavailable target");
        let edited=chosen.to_vec();let mut removed=chosen.to_vec();removed.remove(index);let removed=json!(removed).to_string();
        let mut primary=chosen.to_vec();let target_entry=primary.remove(index);primary.insert(0,target_entry);let primary=json!(primary).to_string();
        html!{<div class="target-directory"><crate::ui::FieldAction><label>{format!("{}{} working directory",name,if index==0{" (primary)"}else{""})}<crate::ui::Input aria_label={format!("{}{} working directory",name,if index==0{" (primary)"}else{""})} value={text(target,"cwd").to_owned()} oninput={ctx.link().callback(move |e:InputEvent|{let mut next=edited.clone();next[index]["cwd"]=json!(input(e));Msg::Field("new_targets".into(),json!(next).to_string())})} rule={crate::ui::Rule::Path}/></label>
        <crate::directory_picker::DirectoryPicker key={format!("{}:{}",self.generation,text(target,"id"))} client={self.connected.then(||self.client.clone()).flatten()} target={text(target,"id").to_owned()} path={text(target,"cwd").to_owned()} onchoose={ctx.link().callback({let targets=chosen.to_vec();let id=text(target,"id").to_owned();move |path:String|{let mut next=targets.clone();if let Some(target)=next.iter_mut().find(|t|t["id"]==id){target["cwd"]=json!(path);}Msg::Field("new_targets".into(),json!(next).to_string())}})}/></crate::ui::FieldAction>
            {if index>0{html!{<button type="button" onclick={ctx.link().callback(move |_|Msg::Field("new_targets".into(),primary.clone()))}>{"Make primary"}</button>}}else{Html::default()}}
            {if known.is_none_or(|known|known["kind"]!="host"){html!{<crate::ui::IconButton label={format!("Remove {name}")} title="Remove executor" onclick={ctx.link().callback(move |_|Msg::Field("new_targets".into(),removed.clone()))}>{"×"}</crate::ui::IconButton>}}else{Html::default()}}
        </div>}
    }
    pub(super) fn target_setup_view(&self, ctx: &Context<Self>) -> Html {
        html!{<>        {if !self.new_target_setup.is_empty(){html!{<crate::modal::Modal title={match self.new_target_setup.as_str(){"vm"=>"New VM","container"=>"New container","shared-ssh"=>"Add SSH executor","external"=>"Register external executor","session-ssh"=>"Add session SSH executor",_=>"Add SSH"}} compact=true onclose={ctx.link().callback(|_|Msg::NewTargetSetup(String::new()))}>
            {self.modal_error(ctx)}
            {match self.new_target_setup.as_str() {
                "vm"=>self.create_vm_form(ctx),
                "container"=>self.create_container_form(ctx),
                "shared-ssh"=>self.shared_ssh_form(ctx),
                "external"=>self.external_target_form(ctx),
                "session-ssh"=>self.session_ssh_form(ctx,self.targets_locked()||active(text(&self.current,"status"))),
                _=>html!{<crate::ui::Form class="setup" onsubmit={ctx.link().callback(|e:SubmitEvent|{e.prevent_default();Msg::StageSsh})} actions={html!{<button class="primary" disabled={self.busy||!self.connected}>{"Add to session"}</button>}}>
                    <crate::ui::Group title="Executor">{self.field(ctx,"new_ssh_name","SSH executor name","Build machine")}
                    {self.field(ctx,"new_ssh_destination","SSH destination","user@host")}
                    {self.field(ctx,"new_ssh_cwd","Remote working directory","/workspace")}
                    </crate::ui::Group><crate::ui::Group title="SSH connection">{self.field(ctx,"new_ssh_port","SSH port (optional)","22")}
                    {self.field(ctx,"new_ssh_identity","Identity file on this server (optional)","/home/user/.ssh/id_ed25519")}
                    {self.field(ctx,"new_ssh_known_hosts","Known hosts file on this server (optional)","/home/user/.ssh/known_hosts")}

                    </crate::ui::Group>
                </crate::ui::Form>}
            }}
        </crate::modal::Modal>}}else{Html::default()}}
        </>}
    }
    pub(super) fn new_ssh_payload(&self) -> demodex_protocol::SshTarget {
        demodex_protocol::SshTarget {
            name:self.saved.field("new_ssh_name"),destination:self.saved.field("new_ssh_destination"),
            cwd:self.saved.field("new_ssh_cwd"),
            port:nonempty(self.saved.field("new_ssh_port")).map(|p|p.parse::<u16>().unwrap_or(0)),
            identity_file:nonempty(self.saved.field("new_ssh_identity")),
            known_hosts_file:nonempty(self.saved.field("new_ssh_known_hosts")),
        }
    }
    fn session_kind_switch(&self, ctx: &Context<Self>) -> Html {
        let kind = self.saved.field("new_kind");
        let codex = kind != "terminal" && kind != "acp";
        let acp = kind == "acp";
        let terminal = kind == "terminal";
        html! {<div class="session-view-switch session-kind" role="group" aria-label="Session kind">
            <button type="button" aria-pressed={codex.to_string()} onclick={ctx.link().callback(|_|Msg::Field("new_kind".into(),String::new()))}>{"Codex / Claude"}</button>
            <button type="button" aria-pressed={acp.to_string()} onclick={ctx.link().callback(|_|Msg::Field("new_kind".into(),"acp".into()))}>{"Antigravity (ACP)"}</button>
            <button type="button" aria-pressed={terminal.to_string()} onclick={ctx.link().callback(|_|Msg::Field("new_kind".into(),"terminal".into()))}>{"Antigravity CLI"}</button>
        </div>}
    }

    /// An Antigravity ACP session (`agy acp`) in a running VM with optional per-session MCP servers.
    fn new_acp_session_form(&self, ctx: &Context<Self>) -> Html {
        let vms: Vec<&Value> = self.environments.iter().collect();
        let chosen = {
            let field = self.saved.field("new_acp_vm");
            if vms.iter().any(|vm| text(vm, "id") == field) {
                field
            } else {
                vms.iter()
                    .find(|vm| text(vm, "status") == "running")
                    .or(vms.first())
                    .map(|vm| text(vm, "id").to_owned())
                    .unwrap_or_default()
            }
        };
        let vm = vms.iter().find(|vm| text(vm, "id") == chosen);
        let config: Option<demodex_protocol::EnvironmentConfig> =
            vm.and_then(|vm| serde_json::from_value(vm["config"].clone()).ok());
        let has_agy = config.as_ref().is_some_and(|config| config.packages.iter().any(|p| p == "antigravity-cli"));
        let running = vm.is_some_and(|vm| text(vm, "status") == "running");
        let mounted: Option<Vec<demodex_protocol::FolderShare>> =
            vm.and_then(|vm| serde_json::from_value(vm["running_shares"].clone()).ok());
        let saved_shares = config.as_ref().map_or(&[][..], |config| config.shares.as_slice());
        let share_draft = self.acp_share_draft.as_ref().filter(|(id, _)| id == &chosen);
        let share_text = share_draft.map(|(_, draft)| draft.clone())
            .unwrap_or_else(|| crate::vm_config::shares_text(saved_shares));
        let parsed_shares = if share_draft.is_some() {
            crate::vm_config::parse_shares(&share_text)
        } else {
            Ok(saved_shares.to_vec())
        };
        let shares_dirty = parsed_shares.as_deref() != Ok(saved_shares);
        let can_retry_mount = mounted.as_ref().is_some_and(|mounted| saved_shares.iter()
            .any(|share| !mounted.iter().any(|live| live.guest == share.guest)));
        let pending_shares: Vec<_> = mounted.iter().flat_map(|mounted| {
            saved_shares.iter().filter(|share| !mounted.contains(share))
                .chain(mounted.iter().filter(|share| !saved_shares.contains(share)))
        }).collect();
        let cwd = {
            let field = self.saved.field("new_acp_cwd");
            if field.is_empty() {
                saved_shares.first().map(|share| share.guest.clone())
                    .unwrap_or_else(|| "/home/worker".into())
            } else {
                field
            }
        };
        let cwd_pending = pending_shares.iter()
            .any(|share| std::path::Path::new(cwd.trim()).starts_with(&share.guest));
        let has_pending_shares = !pending_shares.is_empty();
        let disabled = self.busy || !self.connected;
        let can_start = !disabled && running && has_agy && !shares_dirty && !cwd_pending;
        let save_shares = config.and_then(|mut config| {
            config.shares = parsed_shares.clone().ok()?;
            Some(Operation::UpdateEnvironment { id: chosen.clone(), config, refresh_pin: false })
        });
        let share_editor = if vm.is_some() {
            let id = chosen.clone();
            let oninput = ctx.link().callback(move |e| Msg::AcpShareDraft(Some((id.clone(), input(e)))));
            let can_save = !disabled && save_shares.is_some() && (shares_dirty || can_retry_mount);
            html! {<div class="vm-config">
                {crate::vm_config::share_input(share_text, disabled, oninput, parsed_shares.as_ref().err().map(String::as_str))}
                <p class="muted">{"Shares apply to the entire VM. New shares can mount while it runs. Changes to existing mount points and removals take effect at the next VM start."}</p>
                <div class="environment-actions">
                    <button type="button" disabled={!can_save}
                        onclick={ctx.link().batch_callback(move |_| save_shares.clone().map(Msg::Run))}>
                        {if shares_dirty || !can_retry_mount { "Save folder shares" } else { "Retry mounting shares" }}
                    </button>
                    <button type="button" disabled={disabled || share_draft.is_none()}
                        onclick={ctx.link().callback(|_| Msg::AcpShareDraft(None))}>{"Reset folder shares"}</button>
                </div>
                {match &mounted {
                    Some(mounted) if mounted.is_empty() => html! {<p class="muted">{"No folder shares mounted."}</p>},
                    Some(mounted) => html! {<div class="muted vm-mounted-shares">{"Mounted now"}<ul>
                        {for mounted.iter().map(|share| html! {<li><code>{crate::vm_config::shares_text(std::slice::from_ref(share))}</code></li>})}
                    </ul></div>},
                    None => Html::default(),
                }}
                {if has_pending_shares { html! {<p class="error">{"Saved shares differ from the current mounts."}</p>} } else { Html::default() }}
                {if shares_dirty { html! {<p class="muted">{"Save or reset the folder share edits before starting."}</p>} } else { Html::default() }}
            </div>}
        } else { Html::default() };
        let mode = self.saved.field("new_acp_mode");
        let skip_permissions = self.saved.field("new_acp_skip_permissions") == "true";
        let mcp_servers: Vec<demodex_protocol::AcpMcpServer> = serde_json::from_str(&self.saved.field("new_acp_mcp"))
            .unwrap_or_default();
        let draft_name = self.saved.field("new_acp_mcp_name");
        let draft_transport = {
            let value = self.saved.field("new_acp_mcp_transport");
            if value == "http" { "http".to_owned() } else { "stdio".to_owned() }
        };
        let draft_target = self.saved.field("new_acp_mcp_target");
        let draft_args = self.saved.field("new_acp_mcp_args");
        let can_add_mcp = !draft_name.trim().is_empty() && !draft_target.trim().is_empty();
        let add_mcp = {
            let mut next = mcp_servers.clone();
            next.push(demodex_protocol::AcpMcpServer {
                name: draft_name.trim().to_owned(),
                transport: draft_transport.clone(),
                target: draft_target.trim().to_owned(),
                args: if draft_transport == "http" {
                    vec![]
                } else {
                    draft_args.split_whitespace().map(str::to_owned).collect()
                },
            });
            let encoded = serde_json::to_string(&next).unwrap_or_default();
            ctx.link().batch_callback(move |_| {
                vec![
                    Msg::Field("new_acp_mcp".into(), encoded.clone()),
                    Msg::Field("new_acp_mcp_name".into(), String::new()),
                    Msg::Field("new_acp_mcp_target".into(), String::new()),
                    Msg::Field("new_acp_mcp_args".into(), String::new()),
                ]
            })
        };
        let name = self.saved.field("new_session_name");
        let operation = Operation::CreateAcpSession {
            input: demodex_protocol::NewAcpSession {
                name: if name.trim().is_empty() { "Antigravity".into() } else { name },
                environment_id: chosen.clone(),
                cwd: cwd.clone(),
                mode: nonempty(mode.clone()),
                skip_permissions,
                mcp_servers: mcp_servers.clone(),
            },
        };
        html! {<crate::ui::Form key="acp" class="setup new-session-form" onsubmit={ctx.link().batch_callback(move |_: SubmitEvent| can_start.then(|| Msg::Run(operation.clone())))}
                actions={html!{<button class="primary" type="submit" disabled={!can_start}>{"Start Antigravity (ACP)"}</button>}}>
                <fieldset disabled={self.busy||!self.connected}>
                <crate::ui::Group title="Session">
                    {self.field(ctx,"new_session_name","Session name (optional)","Antigravity")}
                    <label>{"Initial mode"}<select value={mode.clone()} onchange={ctx.link().callback(|e:Event|Msg::Field("new_acp_mode".into(),e.target_unchecked_into::<HtmlSelectElement>().value()))}>
                        <option value="" selected={mode.is_empty()}>{"Agent default"}</option>
                        <option value="default" selected={mode=="default"}>{"default"}</option>
                        <option value="accept-edits" selected={mode=="accept-edits"}>{"accept-edits"}</option>
                        <option value="plan" selected={mode=="plan"}>{"plan"}</option>
                    </select></label>
                    <label class="checkbox"><input type="checkbox" checked={skip_permissions} onchange={ctx.link().callback(|e:Event|Msg::Field("new_acp_skip_permissions".into(),e.target_unchecked_into::<HtmlInputElement>().checked().to_string()))}/>{"Auto-approve actions in VM (--dangerously-skip-permissions)"}</label>
                </crate::ui::Group>
                <crate::ui::Group title="Virtual machine">
                    {if vms.is_empty() { html!{<p class="muted">{"Create a VM with the Antigravity CLI preset and Internet access in Server settings first."}</p>} } else { html!{
                        <label>{"VM"}<select onchange={ctx.link().callback(|e:Event|Msg::Field("new_acp_vm".into(),e.target_unchecked_into::<HtmlSelectElement>().value()))}>
                            {for vms.iter().map(|vm| html!{<option value={text(vm,"id").to_owned()} selected={text(vm,"id")==chosen}>{format!("{} · {}",text(vm,"name"),text(vm,"status"))}</option>})}
                        </select></label>
                    }}}
                    {if vm.is_some() && !has_agy { html!{<p class="error">{"This VM's packages do not include antigravity-cli. Add the Antigravity CLI preset in its configuration and restart it."}</p>} } else { Html::default() }}
                    {if vm.is_some() && !running { html!{<p class="muted">{"The VM must be running."}<button type="button" disabled={disabled || shares_dirty}
                        onclick={ctx.link().callback(move |_| Msg::Run(Operation::StartEnvironment { id: chosen.clone() }))}>{"Start VM"}</button></p>} } else { Html::default() }}
                    {share_editor}
                    <label>{"Working directory in the VM"}<input type="text" value={cwd} spellcheck="false" autocapitalize="off" oninput={ctx.link().callback(|e|Msg::Field("new_acp_cwd".into(),input(e)))}/></label>
                    {if cwd_pending { html! {<p class="error">{"Apply the saved mount changes or choose another working directory."}</p>} } else { Html::default() }}
                </crate::ui::Group>
                <crate::ui::Group title="Additional MCP servers (optional)">
                    {if !mcp_servers.is_empty() { html!{<ul class="acp-mcp-list">
                        {for mcp_servers.iter().enumerate().map(|(idx, srv)| {
                            let mut removed = mcp_servers.clone();
                            removed.remove(idx);
                            let encoded = serde_json::to_string(&removed).unwrap_or_default();
                            html!{<li><strong>{&srv.name}</strong>{" · "}<code>{format!("{}: {}{}", srv.transport, srv.target, if srv.args.is_empty() { String::new() } else { format!(" {}", srv.args.join(" ")) })}</code>
                                <crate::ui::IconButton label={format!("Remove MCP server {}", srv.name)} title="Remove MCP server" onclick={ctx.link().callback(move |_|Msg::Field("new_acp_mcp".into(), encoded.clone()))}>{"×"}</crate::ui::IconButton>
                            </li>}
                        })}
                    </ul>} } else { Html::default() }}
                    <div class="acp-mcp-add">
                        <label>{"Name"}<input type="text" value={draft_name} placeholder="matrix" spellcheck="false" autocapitalize="off" oninput={ctx.link().callback(|e|Msg::Field("new_acp_mcp_name".into(),input(e)))}/></label>
                        <label>{"Transport"}<select value={draft_transport.clone()} onchange={ctx.link().callback(|e:Event|Msg::Field("new_acp_mcp_transport".into(),e.target_unchecked_into::<HtmlSelectElement>().value()))}>
                            <option value="stdio" selected={draft_transport=="stdio"}>{"stdio (VM command)"}</option>
                            <option value="http" selected={draft_transport=="http"}>{"http (URL)"}</option>
                        </select></label>
                        <label>{if draft_transport=="http" {"URL"} else {"Command"}}<input type="text" value={draft_target} placeholder={if draft_transport=="http" {"http://10.0.2.100:8080/mcp"} else {"/usr/bin/matrix-mcp"}} spellcheck="false" autocapitalize="off" oninput={ctx.link().callback(|e|Msg::Field("new_acp_mcp_target".into(),input(e)))}/></label>
                        {if draft_transport=="stdio" { html!{<label>{"Args (space-separated)"}<input type="text" value={draft_args} placeholder="--room spec" spellcheck="false" autocapitalize="off" oninput={ctx.link().callback(|e|Msg::Field("new_acp_mcp_args".into(),input(e)))}/></label>} } else { Html::default() }}
                        <crate::ui::AddButton disabled={!can_add_mcp} onclick={add_mcp}>{"+ Add MCP server"}</crate::ui::AddButton>
                    </div>
                </crate::ui::Group>
                <p class="muted">{"Runs the unmodified agy acp server in the VM with Antigravity's native tools and OAuth. Use an Antigravity CLI terminal session if you need to run agy --login first."}</p>
                </fieldset>
        </crate::ui::Form>}
    }

    /// An Antigravity CLI in a tmux session of a running VM. The VM is its only executor.
    fn new_terminal_session_form(&self, ctx: &Context<Self>) -> Html {
        let vms: Vec<&Value> = self.environments.iter().collect();
        let chosen = {
            let field = self.saved.field("new_terminal_vm");
            if vms.iter().any(|vm| text(vm, "id") == field) { field } else { vms.iter().find(|vm| text(vm, "status") == "running").or(vms.first()).map(|vm| text(vm, "id").to_owned()).unwrap_or_default() }
        };
        let vm = vms.iter().find(|vm| text(vm, "id") == chosen);
        let has_agy = vm.is_some_and(|vm| array(&vm["config"]["packages"]).iter().any(|p| p == "antigravity-cli"));
        let running = vm.is_some_and(|vm| text(vm, "status") == "running");
        let cwd = {
            let field = self.saved.field("new_terminal_cwd");
            if field.is_empty() { vm.and_then(|vm| array(&vm["config"]["shares"]).first().map(|s| text(s, "guest").to_owned())).unwrap_or_else(|| "/home/worker".into()) } else { field }
        };
        let name = self.saved.field("new_session_name");
        let operation = Operation::CreateTerminalSession { input: demodex_protocol::NewTerminalSession {
            name: if name.trim().is_empty() { "Antigravity".into() } else { name },
            environment_id: chosen.clone(),
            cwd: cwd.clone(),
        }};
        html! {<crate::ui::Form key="terminal" class="setup new-session-form" onsubmit={ctx.link().callback(move |e:SubmitEvent|{e.prevent_default();Msg::Run(operation.clone())})}
                actions={html!{<button class="primary" type="submit" disabled={self.busy||!self.connected||!running||!has_agy}>{"Start Antigravity CLI"}</button>}}>
                <fieldset disabled={self.busy||!self.connected}>
                <crate::ui::Group title="Session">{self.field(ctx,"new_session_name","Session name (optional)","Antigravity")}</crate::ui::Group>
                <crate::ui::Group title="Virtual machine">
                    {if vms.is_empty() { html!{<p class="muted">{"Create a VM with the Antigravity CLI preset and Internet access in Server settings first."}</p>} } else { html!{
                        <label>{"VM"}<select onchange={ctx.link().callback(|e:Event|Msg::Field("new_terminal_vm".into(),e.target_unchecked_into::<HtmlSelectElement>().value()))}>
                            {for vms.iter().map(|vm| html!{<option value={text(vm,"id").to_owned()} selected={text(vm,"id")==chosen}>{format!("{} · {}",text(vm,"name"),text(vm,"status"))}</option>})}
                        </select></label>
                    }}}
                    {if vm.is_some() && !has_agy { html!{<p class="error">{"This VM's packages do not include antigravity-cli. Add the Antigravity CLI preset in its configuration and restart it."}</p>} } else { Html::default() }}
                    {if vm.is_some() && !running { html!{<p class="muted">{"The VM must be running."}{self.button(ctx,"Start VM",Operation::StartEnvironment{id:chosen.clone()})}</p>} } else { Html::default() }}
                    <label>{"Working directory in the VM"}<input type="text" value={cwd} spellcheck="false" autocapitalize="off" oninput={ctx.link().callback(|e|Msg::Field("new_terminal_cwd".into(),input(e)))}/></label>
                </crate::ui::Group>
                <p class="muted">{"Demodex shows the CLI's own terminal. It never types into it for you; everything sent is what you type or tap."}</p>
                </fieldset>
        </crate::ui::Form>}
    }

    fn vm_config_draft(&self) -> demodex_protocol::EnvironmentConfig {
        serde_json::from_str(&self.saved.field("vm_config")).unwrap_or_default()
    }
    pub(super) fn create_vm_form(&self, ctx: &Context<Self>) -> Html {
        let payload = demodex_protocol::NewEnvironment {
            name: self.saved.field("environment_name"),
            memory_mib: self.saved.field("memory").parse::<u32>().unwrap_or(4096),
            cpus: self.saved.field("cpus").parse::<u16>().unwrap_or(2),
            internet: self.saved.field("internet") == "true",
            config: self.vm_config_draft(),
        };
        html! {<crate::ui::Form class="setup" onsubmit={ctx.link().callback(move |e:SubmitEvent|{e.prevent_default();Msg::Run(Operation::CreateEnvironment{input:payload.clone()})})} actions={html!{<button class="primary" disabled={self.busy||!self.connected}>{"Create and start"}</button>}}><crate::ui::Group title="Environment">{self.field(ctx,"environment_name","Environment name","Scratch workspace")}</crate::ui::Group><crate::ui::Group title="Resources"><div class="resource-fields"><label>{"Memory (MiB)"}<crate::ui::Input kind="number" min="512" max="65536" step="1" placeholder="4096" value={self.saved.field("memory")} oninput={ctx.link().callback(|e|Msg::Field("memory".into(),input(e)))} aria_label="Memory (MiB)" rule={crate::ui::Rule::Text}/></label><label>{"CPUs"}<crate::ui::Input kind="number" min="1" max="32" step="1" placeholder="2" value={self.saved.field("cpus")} oninput={ctx.link().callback(|e|Msg::Field("cpus".into(),input(e)))} aria_label="CPUs" rule={crate::ui::Rule::Text}/></label></div><label class="checkbox"><input type="checkbox" checked={self.saved.field("internet")=="true"} onchange={ctx.link().callback(|e:Event|Msg::Field("internet".into(),e.target_unchecked_into::<HtmlInputElement>().checked().to_string()))}/>{"Internet and LAN access"}</label></crate::ui::Group><crate::ui::Group title="Configuration">{if self.vm_config_draft().packages.iter().any(|p|p=="antigravity-cli") && self.saved.field("internet")!="true" {html!{<p class="error">{"The Antigravity CLI needs Internet access; enable it above."}</p>}}else{Html::default()}}<crate::vm_config::Editor config={self.vm_config_draft()} disabled={self.busy||!self.connected} onchange={ctx.link().callback(|config:demodex_protocol::EnvironmentConfig|Msg::Field("vm_config".into(),serde_json::to_string(&config).unwrap_or_default()))}/></crate::ui::Group></crate::ui::Form>}
    }
    pub(super) fn rename_session_view(&self, ctx: &Context<Self>) -> Html {
        let id = self.saved.selected.clone();
        let key = format!("rename:{id}");
        let name = self.saved.fields.get(&key).cloned().unwrap_or_else(|| text(&self.current, "name").into());
        let disabled = self.busy || !self.connected;
        let operation = Operation::RenameSession { id, name: name.clone() };
        html! {<crate::ui::Group class="control-section" label="Session name" title="Session name">

            <crate::ui::Form onsubmit={ctx.link().callback(move |e:SubmitEvent|{e.prevent_default();Msg::Run(operation.clone())})} actions={html!{<button type="submit" disabled={disabled}>{"Rename session"}</button>}}>
                <label>{"Name in Demodex"}<crate::ui::Input value={name} disabled={disabled} oninput={ctx.link().callback(move |e|Msg::Field(key.clone(),input(e)))} aria_label="Name in Demodex" rule={crate::ui::Rule::Name}/></label>

            </crate::ui::Form>
        </crate::ui::Group>}
    }
    fn resume_settings(&self, ctx: &Context<Self>) -> Html {
        html!{<section class="resume-settings">
            <crate::ui::Group title="Working directory"><crate::ui::FieldAction>{self.field(ctx,"cwd","Working directory (optional)","Keep saved directory")}
            <crate::directory_picker::DirectoryPicker key={self.generation} client={self.connected.then(||self.client.clone()).flatten()} target="host" path={if self.saved.field("cwd").is_empty(){text(&self.runtime,"workspace").to_owned()}else{self.saved.field("cwd")}} onchoose={ctx.link().callback(|path:String|Msg::Field("cwd".into(),path))}/></crate::ui::FieldAction>
            </crate::ui::Group><crate::ui::Group title="Permissions">{self.sandbox(ctx,"sandbox","Resume sandbox")}</crate::ui::Group>
            {if text(&self.runtime,"mode")!="host"{html!{<p class="error">{"Resuming saved threads requires a configured host runtime."}</p>}}else{Html::default()}}
        </section>}
    }
}
