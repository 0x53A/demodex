use crate::model::{array, text};
use demodex_protocol::Operation;
use serde_json::Value;
use std::collections::BTreeMap;
use yew::prelude::*;

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Sort {
    #[default]
    LastUserMessage,
    Name,
    Manual,
}

impl Sort {
    pub fn from_saved(value: &str) -> Self {
        match value {
            "name" => Self::Name,
            "manual" => Self::Manual,
            _ => Self::LastUserMessage,
        }
    }

    fn compare(self, a: &Value, b: &Value) -> std::cmp::Ordering {
        (a["starred"] != true).cmp(&(b["starred"] != true))
            .then_with(|| match self {
                Self::LastUserMessage => text(b, "last_user_message_at").cmp(text(a, "last_user_message_at")),
                Self::Name => title(a).to_lowercase().cmp(&title(b).to_lowercase()),
                Self::Manual => std::cmp::Ordering::Equal,
            })
            .then_with(|| a["sort_order"].as_i64().unwrap_or(0).cmp(&b["sort_order"].as_i64().unwrap_or(0)))
            .then_with(|| text(a, "id").cmp(text(b, "id")))
    }
}

#[derive(Default)]
pub struct Folder {
    children: BTreeMap<String, Folder>,
    sessions: Vec<Value>,
}

pub fn locations(session: &Value) -> Vec<(String, String, bool)> {
    let terminal = &session["terminal"];
    if terminal.is_object() {
        return vec![(format!("vm-{}", text(terminal, "environment_id")), text(terminal, "cwd").into(), true)];
    }
    let acp = &session["acp"];
    if acp.is_object() {
        return vec![(format!("vm-{}", text(acp, "environment_id")), text(acp, "cwd").into(), true)];
    }
    let context = &session["presentation"]["context"];
    let environment = text(context, "environment_id");
    let targets = array(&session["targets"]);
    if !environment.is_empty()
        && targets.iter().any(|t| text(t, "id") == environment)
        && text(context, "path").starts_with('/')
    {
        return vec![(environment.into(), text(context, "path").into(), true)];
    }
    let preferred = demodex_protocol::location::preferred(targets.iter().map(|t|text(t,"id")), None);
    targets.iter().filter(|t|Some(text(t,"id")) == preferred)
        .map(|t| (text(t,"id").into(), text(t,"cwd").into(), false)).collect()
}

pub fn project(session: &Value) -> (String, String) {
    locations(session).first().map(|(id,path,_)|(demodex_protocol::location::target_id(id).into(), format!("/{}",path.split('/').filter(|p|!p.is_empty()).collect::<Vec<_>>().join("/")))).unwrap_or_default()
}

pub fn forest(sessions: &[Value], sort: Sort) -> Folder {
    let mut root = Folder::default();
    let mut ordered: Vec<_> = sessions.iter().collect();
    ordered.sort_by(|a, b| sort.compare(a, b));
    for session in ordered {
        // Target grouping is handled by view; forest builds one target's paths.
        let mut folder = &mut root;
        if let Some((_, path, _)) = locations(session).first() {
            for part in path.split('/').filter(|part| !part.is_empty()) {
                folder = folder.children.entry(part.into()).or_default();
            }
        }
        folder.sessions.push(session.clone());
    }
    root
}

pub fn title(session: &Value) -> &str {
    session["name"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or("Untitled session")
}

pub fn identity(session: &Value) -> String {
    let name = text(&session["presentation"], "name");
    if name.is_empty() {
        text(session, "name").into()
    } else {
        name.into()
    }
}

pub fn status_class(status: &str) -> &'static str {
    match status {
        "working" | "active" | "running" => "working",
        "waiting" => "waiting",
        "error" | "systemError" => "failed",
        "disconnected" | "notLoaded" => "disconnected",
        _ => "idle",
    }
}

pub fn environment_label(id: &str, environments: &[Value]) -> String {
    if id.is_empty() {
        return "No execution environment".into();
    }
    if id == "host" || id.starts_with("host-") {
        return "Host".into();
    }
    for environment in environments {
        if id == text(environment, "id") || id.starts_with(&format!("{}-", text(environment, "id")))
        {
            return format!(
                "{} · {}",
                text(environment, "kind"),
                text(environment, "name")
            );
        }
        if id.starts_with(&format!("vm-{}-", text(environment, "id"))) {
            return format!("VM · {}", text(environment, "name"));
        }
    }
    id.into()
}

fn session_view(
    session: &Value,
    siblings: &[Value],
    environments: &[Value],
    selected: &str,
    select: &Callback<String>,
    edit: &Callback<String>,
    run: &Callback<Operation>,
    disabled: bool,
    reorder_mode: bool,
) -> Html {
    let id = text(session, "id").to_owned();
    let chosen = id == selected;
    let archive_id = id.clone();
    let archived = session["archived"] == true;
    let unavailable = !archived
        && !matches!(
            text(session, "status"),
            "idle" | "connected" | "disconnected"
        );
    let action = if archived { "Restore" } else { "Archive" };
    let label = format!("{action} {}", identity(session));
    let action_title = if unavailable {
        "Stop the turn and resolve pending work in Session controls before archiving."
    } else if archived {
        "Restore session without resuming work"
    } else {
        "Archive session; keep its history. Pending work must be resolved first."
    };
    let starred = session["starred"] == true;
    let star_id = id.clone();
    let star_run = run.clone();
    let edit_id = id.clone();
    let edit = edit.clone();
    let peers = siblings.iter().filter(|s| (s["starred"] == true) == starred).map(|s|(text(s,"id").to_owned(),title(s).to_owned())).collect::<Vec<_>>();
    let handle = if reorder_mode {html!{<crate::reorder::Handle id={id.clone()} name={title(session).to_owned()} {peers} {disabled} onrun={run.clone()}/>}}else{Html::default()};
    let run = run.clone();
    let select = select.clone();
    let terminal = &session["terminal"];
    let acp = &session["acp"];
    let non_codex = terminal.is_object() || acp.is_object();
    let terminal_state = terminal.is_object().then(|| match (text(terminal, "state"), text(terminal, "activity")) {
        ("running", "working") => "agy working",
        ("running", "idle") => "agy idle",
        ("running", _) => "agy running",
        ("exited", _) => "agy exited",
        ("missing", _) => "not running",
        ("stopped", _) => "stopped",
        _ => "VM not running",
    });
    let status = terminal_state.unwrap_or(text(session, "status"));
    let executors = if terminal.is_object() {
        environment_label(&format!("vm-{}", text(terminal, "environment_id")), environments)
    } else if acp.is_object() {
        format!("ACP · {}", environment_label(&format!("vm-{}", text(acp, "environment_id")), environments))
    } else if array(&session["targets"]).is_empty() {
        "No executors".into()
    } else {
        array(&session["targets"]).iter().map(|target|environment_label(text(target,"id"),environments)).collect::<Vec<_>>().join(" · ")
    };
    let status_style = match terminal_state { Some("agy working") => "working", Some("agy running" | "agy idle") => "idle", Some(_) => "disconnected", None => status_class(status) };
    html! {<li class="tree-agent" key={id.clone()} data-session-id={id.clone()}><button class={classes!("session",chosen.then_some("chosen"))} aria-current={chosen.then_some("page")} onclick={Callback::from(move |_|select.emit(id.clone()))}>
        <strong class={classes!("session-title",status_style)}>{title(session)}</strong>
        <small class="agent-identity"><span class="agent-icon" aria-hidden="true">{text(&session["presentation"],"icon")}</span>{identity(session)}</small>
        <small class="session-state"><span class={classes!("agent-status",status_style)}>{status}</span>{if non_codex{Html::default()}else{crate::usage::cache_indicator(session,false)}}
        {" · "}<span class="session-executors">{executors}</span></small>
        {if non_codex{Html::default()}else{crate::usage::context(session,false)}}
        <span class="session-activity-slots"><span>
        {if session["goal"].is_object(){html!{<small class="goal-indicator" title={text(&session["goal"],"objective").to_owned()}>{format!("Goal · {}",text(&session["goal"],"status"))}</small>}}else{Html::default()}}
        </span><span>
        {match session["background_count"].as_u64(){
            _ if non_codex=>Html::default(),
            Some(0)=>Html::default(),
            Some(n)=>html!{<small class="background-count">{format!("{n} background terminal{} running",if n==1{""}else{"s"})}</small>},
            None=>html!{<small class="muted background-unknown">{"Background terminals unknown"}</small>},
        }}
        </span><span>{if let Some(n)=session["active_subagents"].as_u64().filter(|n|*n>0){html!{<small class="subagent-count" title="Latest subagent activity reported by Codex">{format!("{n} active subagent{}",if n==1{""}else{"s"})}</small>}}else{Html::default()}}</span></span>
    </button><crate::ui::IconButton class="session-archive-action" label={label} title={action_title} disabled={disabled||unavailable} onclick={Callback::from(move |_|run.emit(Operation::Archive{id:archive_id.clone(),archived:!archived}))} destructive={!archived}>{if archived {"↶"} else {"×"}}</crate::ui::IconButton>
    <crate::ui::IconButton class={classes!("session-star-action",starred.then_some("starred"))} label={format!("{} {}",if starred {"Unstar"}else{"Star"},title(session))} pressed={starred.to_string()} title={if starred {"Unstar session"}else{"Star session"}} disabled={disabled} onclick={Callback::from(move |_|star_run.emit(Operation::StarSession{id:star_id.clone(),starred:!starred}))}>{if starred {"★"}else{"☆"}}</crate::ui::IconButton>
    <crate::ui::IconButton class="session-edit-action" label={format!("Edit {}",title(session))} title="Session controls" onclick={Callback::from(move |_|edit.emit(edit_id.clone()))}>{"✎"}</crate::ui::IconButton>
    {handle}</li>}
}

fn parent_marker(levels: u64) -> String {
    match levels {
        0 => String::new(),
        1 | 2 => "../".repeat(levels as usize),
        n => format!("../ × {n}"),
    }
}

fn git_view(sessions: &[Value], git: &[Value], connected: bool) -> Html {
    let Some(session) = sessions.first() else { return Html::default(); };
    let (target,path) = project(session);
    let row = git.iter().find(|r|text(r,"target")==target && text(r,"path")==path
        && (target=="host" || sessions.iter().any(|s|locations(s).iter().any(|(id,_,_)|id==text(r,"executor")))));
    if !connected {
        return html!{<small class="project-git unavailable" title="Connection lost; Git status is unavailable">{"Git unavailable"}</small>};
    }
    let Some(row) = row else {
        return html!{<small class="project-git muted">{"Git …"}</small>};
    };
    if text(row,"state")=="not_repository" { return Html::default(); }
    if text(row,"state")!="repository" {
        return html!{<small class="project-git failed" role="status">{format!("⚠ Git refresh failed: {}",text(row,"error"))}</small>};
    }
    let status = &row["status"];
    let levels = status["parent_levels"].as_u64().unwrap_or(0);
    let branch = match text(status,"branch") {
        "(detached)" => format!("detached {}",text(status,"oid").chars().take(8).collect::<String>()),
        branch if text(status,"oid")=="(initial)" => format!("{branch} (new)"),
        branch => branch.to_owned(),
    };
    let changes = [("staged","staged"),("unstaged","modified"),("untracked","untracked"),("conflicts","conflicts")].iter()
        .filter_map(|(key,label)|status[*key].as_u64().filter(|n|*n>0).map(|n|format!("{n} {label}"))).collect::<Vec<_>>();
    let dirty = !changes.is_empty();
    let stale = row["checked_at_ms"].as_f64().is_none_or(|at|js_sys::Date::now()-at>90000.0);
    let mut label = format!("Git {}{branch} · {}",if levels==0 {String::new()}else{format!("{} · ",parent_marker(levels))},if dirty {changes.join(" · ")}else{"clean".into()});
    for (key,arrow) in [("ahead","↑"),("behind","↓")] {
        if let Some(n) = status[key].as_u64().filter(|n|*n>0) { label.push_str(&format!(" · {arrow}{n}")); }
    }
    if stale {label.push_str(" · stale");}
    let title = format!("Repository: {}\nRepository root is {levels} parent directories above this folder.\nStatus covers the whole repository; untracked counts include directories. Submodule contents are not scanned.\nAhead/behind compares local tracking refs; no fetch is performed.",text(status,"root"));
    html!{<small class={classes!("project-git",if stale {"unavailable"}else if dirty {"dirty"}else{"clean"})} {title}>{label}</small>}
}

fn folder_view(
    mut name: String,
    mut folder: &Folder,
    environments: &[Value],
    selected: &str,
    select: &Callback<String>,
    edit: &Callback<String>,
    run: &Callback<Operation>,
    create: &Callback<(String, String)>,
    disabled: bool,
    reorder_mode: bool,
    git: &[Value],
    connected: bool,
) -> Html {
    // Collapse empty ancestry, but retain every folder with an attached agent.
    while folder.sessions.is_empty() && folder.children.len() == 1 {
        let (child, next) = folder.children.first_key_value().unwrap();
        if !name.ends_with('/') {
            name.push('/');
        }
        name.push_str(child);
        folder = next;
    }
    let create_here = { let create = create.clone(); let location = folder.sessions.first().map(project).unwrap_or_default(); Callback::from(move |_|create.emit(location.clone())) };
    html! {<li class="tree-folder"><div class="folder-name"><span aria-hidden="true">{"▱ "}</span>{name}</div>{git_view(&folder.sessions,git,connected)}<ul>
        {if !folder.sessions.is_empty(){html!{<li class="folder-add-session"><crate::ui::AddButton onclick={create_here} {disabled}>{"+ Session"}</crate::ui::AddButton></li>}}else{Html::default()}}
        {for folder.sessions.iter().map(|s|session_view(s,&folder.sessions,environments,selected,select,edit,run,disabled,reorder_mode))}
        {for folder.children.iter().map(|(name,child)|folder_view(name.clone(),child,environments,selected,select,edit,run,create,disabled,reorder_mode,git,connected))}
    </ul></li>}
}

pub fn view(
    sessions: &[Value],
    environments: &[Value],
    selected: &str,
    select: Callback<String>,
    edit: Callback<String>,
    run: Callback<Operation>,
    disabled: bool,
    reorder_mode: bool,
    flat: bool,
    sort: Sort,
    git: &[Value],
    connected: bool,
    create: Callback<(String, String)>,
) -> Html {
    let mut targets: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for session in sessions { targets.entry(project(session).0).or_default().push(session.clone()); }
    if flat {
        let mut ordered=sessions.to_vec();
        ordered.sort_by(|a,b| {
            let group = if sort == Sort::Manual { project(a).cmp(&project(b)) } else { std::cmp::Ordering::Equal };
            group.then_with(|| sort.compare(a,b))
        });
        return html!{<nav class="session-tree session-list" aria-label="Sessions as list"><ul>
            {for ordered.iter().map(|session|{
                let path=project(session);
                let peers=ordered.iter().filter(|other|project(other)==path).cloned().collect::<Vec<_>>();
                session_view(session,&peers,environments,selected,&select,&edit,&run,disabled,reorder_mode)
            })}
        </ul>{if sessions.is_empty(){html!{<p class="muted">{"No sessions on this server yet. Choose New Session to start one."}</p>}}else{Html::default()}}</nav>};
    }
    html! {<nav class="session-tree" aria-label="Sessions by project">
        {if sessions.is_empty(){html!{<p class="muted">{"No sessions on this server yet. Choose New Session to start one."}</p>}}else{html!{<ul>{for targets.iter().map(|(target,sessions)|html!{<li class="target-folder" data-target-id={target.clone()}><div class="folder-name">{environment_label(target,environments)}</div><ul>{folder_view("/".into(),&forest(sessions, sort),environments,selected,&select,&edit,&run,&create,disabled,reorder_mode,git,connected)}</ul></li>})}</ul>}}}
    </nav>}
}

pub fn context_view(session: &Value, environments: &[Value]) -> Html {
    let locations = locations(session);
    let reported = locations.iter().any(|(_, _, reported)| *reported);
    html! {<section class="session-context" aria-label="Session identity and project">
        <div class="context-project"><span class="eyebrow">{if reported{"AGENT-REPORTED PROJECT"}else{"EXECUTOR DIRECTORY"}}</span>
            {for locations.iter().map(|(environment,path,_)|html!{<p><span class="environment-label">{environment_label(environment,environments)}</span><code>{path}</code></p>})}
            {if !reported{html!{<p class="muted">{if session["presentation"]["context_reporting"]==true{"The agent has not reported a project for this execution environment yet."}else{"Project reporting is unavailable for this imported or older thread. Showing its configured executor directory."}}</p>}}else{Html::default()}}
        </div>
        <div class="session-identifiers">
            <label>{"Codex thread UUID"}<input class="session-uuid" aria-label="Codex thread UUID" readonly=true value={text(session,"thread_id").to_owned()} placeholder="Assigned when connected" onclick={Callback::from(|e:MouseEvent|e.target_unchecked_into::<web_sys::HtmlInputElement>().select())}/></label>
            <label>{"Demodex session UUID"}<input class="session-uuid" aria-label="Demodex session UUID" readonly=true value={text(session,"id").to_owned()} onclick={Callback::from(|e:MouseEvent|e.target_unchecked_into::<web_sys::HtmlInputElement>().select())}/></label>
        </div>
    </section>}
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn parent_repository_marker_is_explicit_and_compact() {
        assert_eq!(parent_marker(0), "");
        assert_eq!(parent_marker(1), "../");
        assert_eq!(parent_marker(2), "../../");
        assert_eq!(parent_marker(3), "../ × 3");
        assert_eq!(parent_marker(100), "../ × 100");
    }

    #[test]
    fn recent_user_messages_sort_newest_first_after_stars_with_unknowns_last() {
        let sessions = vec![
            json!({"id":"unknown","name":"Alpha","sort_order":0}),
            json!({"id":"old","name":"Beta","sort_order":1,"last_user_message_at":"2026-10-01T10:00:00.000Z"}),
            json!({"id":"new","name":"zeta","sort_order":2,"last_user_message_at":"2026-10-02T10:00:00.000Z"}),
            json!({"id":"star","name":"Star","starred":true,"sort_order":3}),
        ];
        let ids = |sort| forest(&sessions, sort).sessions.iter().map(|s|text(s,"id").to_owned()).collect::<Vec<_>>();
        assert_eq!(ids(Sort::from_saved("")), ["star","new","old","unknown"]);
        assert_eq!(ids(Sort::from_saved("name")), ["star","unknown","old","new"]);
        assert_eq!(ids(Sort::from_saved("manual")), ["star","unknown","old","new"]);
        assert_eq!(ids(Sort::from_saved("invalid")), ids(Sort::LastUserMessage));
    }

    #[test]
    fn old_and_new_host_sessions_share_one_target_and_project_group() {
        let mut groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for generation in 0..100 {
            let environment = if generation == 0 { "host".to_owned() } else { format!("host-{generation:032x}") };
            let session = json!({
                "id":format!("session-{generation}"),
                "targets":[{"id":environment,"cwd":"/workspace/project"}],
                "presentation":{"context":{"environment_id":environment,"path":"/workspace/project"}}
            });
            let (target, path) = project(&session);
            assert_eq!(path, "/workspace/project");
            groups.entry(target).or_default().push(session);
        }
        assert_eq!(groups.len(), 1);
        let tree = forest(&groups["host"], Sort::Manual);
        assert_eq!(tree.children["workspace"].children["project"].sessions.len(), 100);
    }

    #[test]
    fn remote_generations_share_project_groups_but_distinct_targets_do_not() {
        let mut groups: BTreeMap<(String, String), usize> = BTreeMap::new();
        for kind in ["ssh", "vm", "container", "external"] {
            for target in ["76b8efe0-c965-4dce-811b-c3b76389813f", "769c319a-e739-4cf8-ba39-28fe564f46d3"] {
                for generation in 0..100 {
                    let environment = format!("{kind}-{target}-00000000-0000-0000-0000-{generation:012x}");
                    let session = json!({"targets":[{"id":environment,"cwd":"/workspace/project"}]});
                    *groups.entry(project(&session)).or_default() += 1;
                }
            }
        }
        assert_eq!(groups.len(), 8);
        assert!(groups.values().all(|count| *count == 100));
    }

    #[test]
    fn project_uses_reported_target_then_host_then_first() {
        let mut session = json!({"targets":[{"id":"ssh-first","cwd":"/project"},{"id":"host-old","cwd":"/project"}],"presentation":{}});
        assert_eq!(project(&session), ("host".into(), "/project".into()));
        session["presentation"]["context"] = json!({"environment_id":"ssh-first","path":"/project/sub"});
        assert_eq!(project(&session), ("ssh-first".into(), "/project/sub".into()));
        session["targets"][1]["id"] = json!("ssh-second");
        session["presentation"]["context"]["environment_id"] = json!("gone");
        assert_eq!(project(&session), ("ssh-first".into(), "/project".into()));
    }

    #[test]
    fn stars_sort_first_and_keep_their_own_manual_order() {
        let tree = forest(&[
            json!({"id":"plain-later","starred":false,"sort_order":4}),
            json!({"id":"star-later","starred":true,"sort_order":3}),
            json!({"id":"plain-first","starred":false,"sort_order":1}),
            json!({"id":"star-first","starred":true,"sort_order":2}),
        ], Sort::Manual);
        assert_eq!(tree.sessions.iter().map(|s|text(s,"id")).collect::<Vec<_>>(),vec!["star-first","star-later","plain-first","plain-later"]);
    }

    #[test]
    fn reported_project_replaces_fallback_only_in_its_attached_environment() {
        let mut session = json!({"id":"one","targets":[{"id":"host","cwd":"/home/lukas/src"}],"presentation":{"context":{"environment_id":"host","path":"/home/lukas/src/cairn"}}});
        assert_eq!(
            locations(&session),
            vec![("host".into(), "/home/lukas/src/cairn".into(), true)]
        );
        session["targets"][0]["id"] = json!("replacement");
        assert_eq!(
            locations(&session),
            vec![("replacement".into(), "/home/lukas/src".into(), false)]
        );
    }
    #[test]
    fn folder_tree_merges_host_generations_and_shows_each_session_once() {
        let sessions = vec![
            json!({"id":"a","targets":[{"id":"host-old","cwd":"/workspace/a"}]}),
            json!({"id":"b","targets":[{"id":"host-new","cwd":"/workspace/a"}]}),
            json!({"id":"c","targets":[{"id":"vm","cwd":"/workspace/a"},{"id":"host-third","cwd":"/workspace/a"}]}),
            json!({"id":"d","targets":[{"id":"host-third","cwd":"/workspace/b"}]}),
        ];
        let tree = forest(&sessions, Sort::Manual);
        assert_eq!(tree.children["workspace"].children.len(), 2);
        assert_eq!(tree.children["workspace"].children["a"].sessions.len(), 3);
        assert_eq!(tree.children["workspace"].children["b"].sessions.len(), 1);
    }
}

/// Fast search is deliberately limited to the visible title and working/project paths.
pub fn matches_search(session: &Value, query: &str) -> bool {
    title(session).to_lowercase().contains(query)
        || locations(session).iter().any(|(_, path, _)| path.to_lowercase().contains(query))
        || array(&session["targets"]).iter().any(|target| text(target, "cwd").to_lowercase().contains(query))
}

#[cfg(test)]
mod search_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn search_matches_title_and_all_working_paths_only() {
        let s = json!({"name":"Rover Control", "presentation":{"name":"Hidden identity","context":{"environment_id":"host-1","path":"/Projects/FRoST"}},"targets":[{"id":"host-1","cwd":"/home/Operator"},{"id":"ssh-other","cwd":"/Remote/firmware"}]});
        for q in ["rover", "control", "frost", "operator", "firmware", ""] { assert!(matches_search(&s,q), "{q}"); }
        assert!(!matches_search(&s,"hidden identity"));
        assert!(!matches_search(&s,"ssh-other"));
        assert!(!matches_search(&s,"missing"));
    }
}
