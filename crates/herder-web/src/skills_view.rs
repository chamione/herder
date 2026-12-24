//! Skills, in three tabs, as the Mac app's and the Linux app's: the library with a switch per
//! machine, or one for every machine on the hub's library; each account's own skills; and the
//! skills a project checks in. Owners write a skill, replace one, import a folder or a git
//! repository, and delete one ([`crate::skills`]); members only look.

use herder_protocol::{Bytes, CommandBody, HostId, SessionSkill, SkillFile};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use crate::app::Ctx;
use crate::sheet::{Confirm, Sheet};
use crate::skills::{
    AccountSkills, Change, Library, ProjectSkills, Skill, Tab, folder_files, folder_name,
    is_valid_name, provider_name, skill_markdown,
};

/// What the page has open over it.
#[derive(Clone, Debug, PartialEq)]
enum Open {
    /// Writing a new skill, or replacing the one named with its description.
    Editor(Option<(String, String)>),
    Import,
    /// A change to confirm before it is written: the command, and what it loses.
    Confirm(CommandBody, Change),
}

/// Sends a change of the library to the machines it goes to, one after the other.
async fn write(ctx: &Ctx, writers: Vec<HostId>, command: CommandBody) -> Result<(), String> {
    if writers.is_empty() {
        return Err("No machine you own is connected.".to_owned());
    }
    for host_id in writers {
        ctx.client
            .send(host_id, command.clone())
            .await
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// Skills, in three tabs.
// screen: skills
#[component]
pub fn SkillsPage(ctx: Ctx) -> impl IntoView {
    let machines = ctx.machines;
    let library = Memo::new(move |_| machines.with(|m| Library::new(m)));
    let accounts = Memo::new(move |_| machines.with(|m| AccountSkills::all(m)));
    let projects = Memo::new(move |_| machines.with(|m| ProjectSkills::all(m)));
    let tab = RwSignal::new(Tab::Library);
    let open = RwSignal::new(None::<Open>);
    let toast = RwSignal::new(None::<String>);
    let writable = move || library.with(|l| l.writer().is_some());
    let count = move |each: Tab| match each {
        Tab::Library => library.with(|l| l.skills.len()),
        Tab::Account => accounts.with(|a| a.iter().map(|a| a.skills.len()).sum()),
        Tab::Project => projects.with(|p| p.iter().map(|p| p.skills.len()).sum()),
    };
    let tabs = Tab::ALL
        .into_iter()
        .map(|each| {
            view! {
                <button
                    role="tab"
                    class="tab"
                    data-tab=each.name()
                    aria-selected=move || (tab.get() == each).to_string()
                    on:click=move |_| tab.set(each)
                >
                    {each.title()}
                    " "
                    <span class="count">{move || count(each)}</span>
                </button>
            }
        })
        .collect_view();
    let run = {
        let ctx = ctx.clone();
        Callback::new(move |command: CommandBody| {
            let (ctx, writers) = (ctx.clone(), library.with_untracked(Library::writers));
            spawn_local(async move {
                if let Err(err) = write(&ctx, writers, command).await {
                    toast.set(Some(err));
                }
            });
        })
    };
    let toggle = {
        let ctx = ctx.clone();
        Callback::new(move |(host_id, name, enabled): (HostId, String, bool)| {
            let ctx = ctx.clone();
            spawn_local(async move {
                let command = CommandBody::SetSkillEnabled {
                    name: name.clone(),
                    enabled,
                };
                if let Err(err) = ctx.client.send(host_id, command).await {
                    let on = if enabled { "on" } else { "off" };
                    toast.set(Some(format!("Could not turn {name} {on}: {err}")));
                }
            });
        })
    };
    let body = move || match tab.get() {
        Tab::Library => view! { <LibraryTab library=library open=open toggle=toggle /> }.into_any(),
        Tab::Account => {
            let groups = accounts.get();
            if groups.is_empty() {
                return view! { <Empty title="No account skills" text=Tab::Account.about() /> }
                    .into_any();
            }
            groups
                .into_iter()
                .map(|group| {
                    view! {
                        <section class="group">
                            <h2 class="group-title">{group.title}</h2>
                            <ul class="list">
                                {group.skills.iter().map(|s| view! { <Sourced skill=s.clone() place=s.path.clone().unwrap_or_default() /> }).collect_view()}
                            </ul>
                        </section>
                    }
                })
                .collect_view()
                .into_any()
        }
        Tab::Project => view! { <ProjectTab projects=projects /> }.into_any(),
    };
    let sheet = {
        let ctx = ctx.clone();
        move || {
            let close = Callback::new(move |()| open.set(None));
            match open.get()? {
                Open::Editor(editing) => Some(
                    view! { <SkillEditor ctx=ctx.clone() library=library editing=editing open=open /> }
                        .into_any(),
                ),
                Open::Import => Some(
                    view! { <SkillImport ctx=ctx.clone() library=library open=open /> }.into_any(),
                ),
                Open::Confirm(command, change) => {
                    let confirm = Callback::new(move |()| {
                        open.set(None);
                        run.run(command.clone());
                    });
                    Some(
                        view! {
                            <Confirm
                                title=change.title
                                verb=change.verb
                                scope=change.scope
                                consequences=change.consequences
                                irreversible=change.irreversible
                                confirm=confirm
                                close=close
                            />
                        }
                        .into_any(),
                    )
                }
            }
        }
    };
    view! {
        <div class="skills">
            <header class="page-head">
                <p class="secondary-text">{move || library.with(Library::status)}</p>
                <Show when=writable>
                    <button class="secondary" data-action="import-skill" on:click=move |_| open.set(Some(Open::Import))>
                        "Import"
                    </button>
                    <button class="primary" data-action="new-skill" on:click=move |_| open.set(Some(Open::Editor(None)))>
                        "New skill"
                    </button>
                </Show>
            </header>
            <div class="tabs" role="tablist">{tabs}</div>
            <p class="footnote">{move || tab.get().about()}</p>
            {move || toast.get().map(|text| view! {
                <p class="error" role="alert">
                    {text}
                    " "
                    <button class="link" on:click=move |_| toast.set(None)>"Dismiss"</button>
                </p>
            })}
            {body}
        </div>
        {sheet}
    }
}

/// A tab with nothing to list: what it would list, and where that comes from.
#[component]
fn Empty(#[prop(into)] title: String, #[prop(into)] text: String) -> impl IntoView {
    view! {
        <div class="empty-state">
            <h2>{title}</h2>
            <p class="secondary-text">{text}</p>
        </div>
    }
}

/// The library: each skill, with its switches.
#[component]
fn LibraryTab(
    library: Memo<Library>,
    open: RwSignal<Option<Open>>,
    toggle: Callback<(HostId, String, bool)>,
) -> impl IntoView {
    move || {
        let library = library.get();
        if library.checkouts.is_empty() {
            return view! { <Empty title="No machine yet" text="Skills live on your machines; add one first." /> }
                .into_any();
        }
        let lead = if library.writer().is_some() {
            "Write one with New skill, or import a folder or a git repository."
        } else {
            ""
        };
        let skills = if library.skills.is_empty() {
            view! { <Empty title="No skills yet" text=lead /> }.into_any()
        } else {
            let rows = library
                .skills
                .iter()
                .map(|skill| {
                    view! { <SkillRow library=library.clone() skill=skill.clone() open=open toggle=toggle /> }
                })
                .collect_view();
            view! { <ul class="list skills-list">{rows}</ul> }.into_any()
        };
        let hub = library.hub().then(|| {
            view! { <p class="list-row note">"Synced through your hub"</p> }
        });
        let fixed = library.writer().is_none().then(|| {
            let text = if library.checkouts.iter().any(|c| c.owner) {
                "Connect a machine you own to change the library."
            } else {
                "Only a machine's owners can change its library."
            };
            view! { <p class="list-row note">{text}</p> }
        });
        view! {
            {skills}
            {hub}
            {fixed}
        }
        .into_any()
    }
}

/// A skill with the providers it reaches and its actions; open, its switch per machine.
#[component]
fn SkillRow(
    library: Library,
    skill: Skill,
    open: RwSignal<Option<Open>>,
    toggle: Callback<(HostId, String, bool)>,
) -> impl IntoView {
    let providers = skill.providers();
    let reaches = if providers.is_empty() {
        "None".to_owned()
    } else {
        providers
            .iter()
            .map(provider_name)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let actions = library.writer().is_some().then(|| {
        let editing = (skill.name.clone(), skill.description.clone());
        let name = skill.name.clone();
        let delete = library.destructive(
            "Delete",
            &name,
            vec!["Its folder and every file in it are deleted.".to_owned()],
        );
        view! {
            <button
                class="secondary small"
                data-action="edit-skill"
                title=format!("Replace {}…", skill.name)
                on:click=move |_| open.set(Some(Open::Editor(Some(editing.clone()))))
            >
                "Edit"
            </button>
            <button
                class="secondary small"
                data-action="delete-skill"
                title=format!("Delete {}", skill.name)
                on:click=move |_| open.set(Some(Open::Confirm(
                    CommandBody::DeleteSkill { name: name.clone() },
                    delete.clone(),
                )))
            >
                "Delete"
            </button>
        }
    });
    let mut switches = Vec::new();
    if library.hub() {
        let hub: Vec<_> = library.checkouts.iter().filter(|c| c.hub).collect();
        let enabled = skill
            .machines
            .iter()
            .find(|p| hub.iter().any(|c| c.host_id == p.host_id))
            .is_some_and(|p| p.enabled);
        let reason = hub.first().and_then(|c| c.read_only_reason());
        switches.push(switch_row(
            "Every machine linked to your hub".to_owned(),
            library.hub_writer().cloned(),
            reason,
            enabled,
            skill.name.clone(),
            toggle,
        ));
    }
    for checkout in library.checkouts.iter().filter(|c| !c.hub) {
        let row = match skill
            .machines
            .iter()
            .find(|p| p.host_id == checkout.host_id)
        {
            Some(presence) => switch_row(
                checkout.name.clone(),
                presence.changeable.then(|| checkout.host_id.clone()),
                checkout.read_only_reason(),
                presence.enabled,
                skill.name.clone(),
                toggle,
            ),
            None => view! {
                <li class="list-row">
                    <span class="list-row-title">{checkout.name.clone()}</span>
                    <span class="secondary-text">"Not on this machine"</span>
                </li>
            }
            .into_any(),
        };
        switches.push(row);
    }
    view! {
        <li class="skill" data-skill=skill.name.clone()>
            <details>
                <summary class="list-row">
                    <span class="list-row-text">
                        <span class="list-row-title skill-name">{skill.name.clone()}</span>
                        <span class="list-row-detail skill-description">{skill.description.clone()}</span>
                    </span>
                    <span class="secondary-text" title="The provider CLIs it reaches">{reaches}</span>
                    {actions}
                </summary>
                <ul class="list nested">{switches}</ul>
            </details>
        </li>
    }
}

/// A skill's switch on a machine, or on the hub's library; with no machine to write through,
/// the state as a word and why it can't change, not a greyed switch.
fn switch_row(
    title: String,
    writer: Option<HostId>,
    reason: Option<String>,
    enabled: bool,
    name: String,
    toggle: Callback<(HostId, String, bool)>,
) -> AnyView {
    match writer {
        Some(host_id) => view! {
            <li class="list-row">
                <label class="switch-row">
                    <span class="list-row-title">{title}</span>
                    <input
                        type="checkbox"
                        role="switch"
                        checked=enabled
                        on:change=move |ev| {
                            let on = event_target_checked(&ev);
                            toggle.run((host_id.clone(), name.clone(), on));
                        }
                    />
                </label>
            </li>
        }
        .into_any(),
        None => view! {
            <li class="list-row">
                <span class="list-row-text">
                    <span class="list-row-title">{title}</span>
                    <span class="list-row-detail">{reason.unwrap_or_default()}</span>
                </span>
                <span class="secondary-text">{if enabled { "On" } else { "Off" }}</span>
            </li>
        }
        .into_any(),
    }
}

/// An account or project skill, with where it is.
#[component]
fn Sourced(skill: SessionSkill, place: String) -> impl IntoView {
    view! {
        <li class="list-row">
            <span class="list-row-text">
                <span class="list-row-title">{skill.name.clone()}</span>
                <span class="list-row-detail">{skill.description.clone()}</span>
            </span>
            <span class="secondary-text mono">{place}</span>
        </li>
    }
}

/// The project skills of one project: the one picked, else the first.
#[component]
fn ProjectTab(projects: Memo<Vec<ProjectSkills>>) -> impl IntoView {
    let picked = RwSignal::new(None::<String>);
    move || {
        let all = projects.get();
        let wanted = picked.get();
        let shown = wanted
            .and_then(|name| all.iter().find(|p| p.name == name))
            .or_else(|| all.first())
            .cloned();
        let Some(shown) = shown else {
            return view! { <Empty title="No project skills" text=Tab::Project.about() /> }
                .into_any();
        };
        let chooser = (all.len() > 1).then(|| {
            let options = all
                .iter()
                .map(|p| {
                    view! { <option value=p.name.clone() selected=p.name == shown.name>{p.name.clone()}</option> }
                })
                .collect_view();
            view! {
                <select aria-label="Project" on:change=move |ev| picked.set(Some(event_target_value(&ev)))>
                    {options}
                </select>
            }
        });
        let rows = shown
            .skills
            .iter()
            .map(|skill| {
                let place = skill.path.clone().unwrap_or_else(|| skill.name.clone());
                view! { <Sourced skill=skill.clone() place=place /> }
            })
            .collect_view();
        view! {
            <section class="group">
                <h2 class="group-title">{shown.name.clone()}</h2>
                {chooser}
                <ul class="list">{rows}</ul>
            </section>
        }
        .into_any()
    }
}

/// What the editor says when it writes over a skill of the library.
const REPLACE_HINT: &str = "herder can't read a skill's files back, so its current instructions \
                            aren't shown. Saving writes a new SKILL.md with only what is here and \
                            deletes the skill's other files.";

/// Writes a skill's `SKILL.md`: its name, description and instructions. A name the library
/// has replaces that skill, once confirmed.
// screen: skill-editor
#[component]
fn SkillEditor(
    ctx: Ctx,
    library: Memo<Library>,
    editing: Option<(String, String)>,
    open: RwSignal<Option<Open>>,
) -> impl IntoView {
    let is_new = editing.is_none();
    let (start_name, start_description) = editing.unwrap_or_default();
    let title = if is_new {
        "New skill".to_owned()
    } else {
        format!("Replace {start_name}")
    };
    let name = RwSignal::new(start_name);
    let description = RwSignal::new(start_description);
    let body = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    let replaces = move || name.with(|name| library.with(|l| l.has(name)));
    let ready =
        move || name.with(|n| is_valid_name(n)) && description.with(|d| !d.trim().is_empty());
    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let name = name.get_untracked();
        let markdown = skill_markdown(&name, &description.get_untracked(), &body.get_untracked());
        let files = vec![SkillFile {
            path: "SKILL.md".to_owned(),
            data: Bytes(markdown.into_bytes()),
            executable: false,
        }];
        let command = CommandBody::PutSkill {
            name: name.clone(),
            files,
        };
        if library.with_untracked(|l| l.has(&name)) {
            let change = library.with_untracked(|l| {
                l.destructive(
                    "Replace",
                    &name,
                    vec![
                        "Its instructions become the ones written here.".to_owned(),
                        "Its other files are deleted.".to_owned(),
                    ],
                )
            });
            open.set(Some(Open::Confirm(command, change)));
            return;
        }
        saving.set(true);
        let (ctx, writers) = (ctx.clone(), library.with_untracked(Library::writers));
        spawn_local(async move {
            let written = write(&ctx, writers, command).await;
            // Gone once the person closed this sheet or opened another, which stays.
            if saving.try_set(false).is_some() {
                return;
            }
            match written {
                Ok(()) => open.set(None),
                Err(err) => error.set(Some(err)),
            }
        });
    };
    view! {
        <Sheet title=Signal::stored(title) close=Callback::new(move |()| open.set(None)) kind="skill-editor">
            <p class="secondary-text">"Saved to the library on your machines"</p>
            <Show when=replaces>
                <div class="callout warning">
                    <strong>"Saving replaces the skill on every machine it reaches"</strong>
                    <p>{REPLACE_HINT}</p>
                </div>
            </Show>
            <form class="form-fields" on:submit=save>
                <label for="skill-name">"Name"</label>
                <input
                    id="skill-name"
                    class="mono"
                    autocomplete="off"
                    readonly=!is_new
                    placeholder="review-pr"
                    prop:value=move || name.get()
                    on:input=move |ev| name.set(event_target_value(&ev))
                />
                <label for="skill-description">"Description"</label>
                <input
                    id="skill-description"
                    autocomplete="off"
                    placeholder="When the agent should use it"
                    prop:value=move || description.get()
                    on:input=move |ev| description.set(event_target_value(&ev))
                />
                <label for="skill-instructions">"Instructions"</label>
                <textarea
                    id="skill-instructions"
                    class="mono"
                    rows="10"
                    placeholder="In Markdown"
                    prop:value=move || body.get()
                    on:input=move |ev| body.set(event_target_value(&ev))
                ></textarea>
                {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
                <div class="actions">
                    <button
                        class="primary"
                        type="submit"
                        data-action="save-skill"
                        disabled=move || !ready() || saving.get()
                    >
                        {move || if replaces() { "Replace…" } else { "Save" }}
                    </button>
                </div>
            </form>
        </Sheet>
    }
}

/// Imports a skill: a folder picked on this device, or one in a git repository.
// screen: skill-import
#[component]
fn SkillImport(ctx: Ctx, library: Memo<Library>, open: RwSignal<Option<Open>>) -> impl IntoView {
    const FOLDER_HINT: &str = "A folder with a SKILL.md at its top; all of it is copied.";
    const GIT_HINT: &str = "The machine clones it with its own git access. A skill of the same \
                            name already in the library is replaced.";
    let from_git = RwSignal::new(false);
    let files = RwSignal::new(Vec::<SkillFile>::new());
    let picked = RwSignal::new(None::<String>);
    let name = RwSignal::new(String::new());
    let url = RwSignal::new(String::new());
    let path = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    let replaces = move || !from_git.get() && name.with(|n| library.with(|l| l.has(n)));
    let ready = move || {
        if from_git.get() {
            url.with(|u| !u.trim().is_empty())
        } else {
            files.with(|f| !f.is_empty()) && name.with(|n| is_valid_name(n))
        }
    };
    let choose = move |ev: leptos::ev::Event| {
        let Some(input) = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
        else {
            return;
        };
        let Some(list) = input.files() else { return };
        let all: Vec<web_sys::File> = (0..list.length()).filter_map(|at| list.item(at)).collect();
        spawn_local(async move {
            let mut read = Vec::new();
            for file in all {
                // Its path from the folder picked: `folder/scripts/run.sh`.
                let path = js_sys::Reflect::get(&file, &"webkitRelativePath".into())
                    .ok()
                    .and_then(|path| path.as_string())
                    .unwrap_or_else(|| file.name());
                let Ok(buffer) = JsFuture::from(file.array_buffer()).await else {
                    error.set(Some(format!("{path} cannot be read.")));
                    return;
                };
                read.push((path, js_sys::Uint8Array::new(&buffer).to_vec()));
            }
            match folder_files(read) {
                Ok(folder) => {
                    let count = folder.files.len();
                    picked.set(Some(format!(
                        "{} · {count} file{}",
                        folder.name,
                        if count == 1 { "" } else { "s" }
                    )));
                    name.set(folder_name(&folder.name));
                    files.set(folder.files);
                    error.set(None);
                }
                Err(err) => {
                    picked.set(None);
                    files.set(Vec::new());
                    error.set(Some(err));
                }
            }
        });
    };
    let import = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let command = if from_git.get_untracked() {
            let path = path.get_untracked().trim().to_owned();
            CommandBody::ImportSkill {
                git_url: url.get_untracked().trim().to_owned(),
                path: (!path.is_empty()).then_some(path),
            }
        } else {
            let name = name.get_untracked();
            let files = files.get_untracked();
            let command = CommandBody::PutSkill {
                name: name.clone(),
                files: files.clone(),
            };
            if library.with_untracked(|l| l.has(&name)) {
                let count = files.len();
                let change = library.with_untracked(|l| {
                    l.destructive(
                        "Replace",
                        &name,
                        vec![format!(
                            "Its files become the {count} in the folder; the others are deleted."
                        )],
                    )
                });
                open.set(Some(Open::Confirm(command, change)));
                return;
            }
            command
        };
        saving.set(true);
        let (ctx, writers) = (ctx.clone(), library.with_untracked(Library::writers));
        spawn_local(async move {
            let written = write(&ctx, writers, command).await;
            // Gone once the person closed this sheet or opened another, which stays.
            if saving.try_set(false).is_some() {
                return;
            }
            match written {
                Ok(()) => open.set(None),
                Err(err) => error.set(Some(err)),
            }
        });
    };
    view! {
        <Sheet title=Signal::stored("Import skill".to_owned()) close=Callback::new(move |()| open.set(None)) kind="skill-import">
            <p class="secondary-text">"Copied into the library on your machines"</p>
            <div class="segmented" role="radiogroup" aria-label="From">
                <button
                    role="radio"
                    aria-checked=move || (!from_git.get()).to_string()
                    data-from="folder"
                    on:click=move |_| from_git.set(false)
                >
                    "Folder"
                </button>
                <button
                    role="radio"
                    aria-checked=move || from_git.get().to_string()
                    data-from="git"
                    on:click=move |_| from_git.set(true)
                >
                    "Git"
                </button>
            </div>
            <form class="form-fields" on:submit=import>
                <Show
                    when=move || from_git.get()
                    fallback=move || view! {
                        <label for="skill-folder">"Folder"</label>
                        <input id="skill-folder" type="file" prop:webkitdirectory=true multiple=true on:change=choose />
                        {move || picked.get().map(|p| view! { <p class="secondary-text">{p}</p> })}
                        <Show when=move || picked.with(Option::is_some)>
                            <label for="import-name">"Name"</label>
                            <input
                                id="import-name"
                                class="mono"
                                prop:value=move || name.get()
                                on:input=move |ev| name.set(event_target_value(&ev))
                            />
                        </Show>
                        <Show when=replaces>
                            <div class="callout warning">
                                <strong>"The library has a skill of this name"</strong>
                                <p>"Importing replaces it, with all of its files, on every machine it reaches."</p>
                            </div>
                        </Show>
                    }
                >
                    <label for="import-url">"Repository"</label>
                    <input
                        id="import-url"
                        class="mono"
                        placeholder="https://github.com/you/skills.git"
                        prop:value=move || url.get()
                        on:input=move |ev| url.set(event_target_value(&ev))
                    />
                    <label for="import-path">"Path"</label>
                    <input
                        id="import-path"
                        class="mono"
                        placeholder="skills/review-pr, or empty for the whole repository"
                        prop:value=move || path.get()
                        on:input=move |ev| path.set(event_target_value(&ev))
                    />
                </Show>
                <p class="footnote">{move || if from_git.get() { GIT_HINT } else { FOLDER_HINT }}</p>
                {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
                <div class="actions">
                    <button
                        class="primary"
                        type="submit"
                        data-action="import"
                        disabled=move || !ready() || saving.get()
                    >
                        {move || if replaces() { "Replace…" } else { "Import" }}
                    </button>
                </div>
            </form>
        </Sheet>
    }
}
