//! A project's settings (`ProjectSettingsPage`), as the Mac app's and the Linux app's: its
//! icon, name and background, sent to every machine this browser owns that has it; what new
//! sessions start with on each machine; where it is cloned and where it could be; its
//! checked-in skills; and removing it from a machine. Each machine's owners change its
//! settings, a member sees them read-only; changes apply as they are made. The machine's page
//! lists its projects (`ProjectList`), each opening its settings.

use base64::Engine as _;
use herder_client_core::Machine;
use herder_protocol::{
    AccountId, Bytes, CommandBody, CommandResult, HostId, Image, PermissionMode, Project,
    ProjectId, Role,
};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;

use crate::app::Ctx;
use crate::composer::provider_name;
use crate::integrations_view::send;
use crate::project_settings::{self as settings, BACKGROUNDS, Reach};
use crate::session::{MODES, mode_label};
use crate::sheet::Confirm;
use crate::skills::ProjectSkills;

/// A machine's projects, each opening its settings.
#[component]
pub fn ProjectList(ctx: Ctx, host_id: HostId, open: Callback<ProjectId>) -> impl IntoView {
    let machines = ctx.machines;
    let projects = Memo::new(move |_| {
        machines.with(|m| {
            m.iter()
                .find(|m| m.host_id == host_id)
                .map(|m| {
                    let mut projects: Vec<(ProjectId, String, usize)> = m
                        .projects
                        .iter()
                        .map(|p| (p.project_id.clone(), p.name.clone(), p.paths.len()))
                        .collect();
                    projects.sort_by_key(|a| a.1.to_lowercase());
                    projects
                })
                .unwrap_or_default()
        })
    });
    move || {
        let list = projects.get();
        (!list.is_empty()).then(|| {
            let rows = list
                .into_iter()
                .map(|(id, name, _)| {
                    let shown = id.to_string();
                    let key = shown.clone();
                    view! {
                        <li>
                            <button class="list-row" data-project=key on:click=move |_| open.run(id.clone())>
                                <span class="list-row-text">
                                    <span class="list-row-title">{name}</span>
                                    <span class="list-row-detail mono">{shown}</span>
                                </span>
                                <span class="chevron" aria-hidden="true">"›"</span>
                            </button>
                        </li>
                    }
                })
                .collect_view();
            view! {
                <section class="card padded projects-card">
                    <h2 class="sub-heading">"Projects"</h2>
                    <ul class="list">{rows}</ul>
                </section>
            }
        })
    }
}

/// A project's settings page.
// screen: project-settings
#[component]
pub fn ProjectSettingsPage(
    ctx: Ctx,
    project_id: ProjectId,
    open_skills: Callback<()>,
) -> impl IntoView {
    let machines = ctx.machines;
    // The machine whose new-session settings show.
    let shown = RwSignal::new(None::<HostId>);
    let error = RwSignal::new(None::<String>);
    // The machines a clone is running on.
    let cloning = RwSignal::new(Vec::<HostId>::new());
    let removing = RwSignal::new(None::<settings::Clone>);
    let run = {
        let ctx = ctx.clone();
        Callback::new(move |(host_id, command): (HostId, CommandBody)| {
            let ctx = ctx.clone();
            spawn_local(async move {
                error.set(send(&ctx, &host_id, command).await.err());
            });
        })
    };
    let with_project = {
        let project_id = project_id.clone();
        Memo::new(move |_| {
            machines.with(|all| {
                all.iter()
                    .filter(|m| m.projects.iter().any(|p| p.project_id == project_id))
                    .cloned()
                    .collect::<Vec<Machine>>()
            })
        })
    };
    let current = {
        let project_id = project_id.clone();
        Memo::new(move |_| {
            let list = with_project.get();
            let wanted = shown.get();
            let machine = list
                .iter()
                .find(|m| Some(&m.host_id) == wanted.as_ref())
                .or(list.first())
                .cloned()?;
            let project = machine
                .projects
                .iter()
                .find(|p| p.project_id == project_id)
                .cloned()?;
            Some((machine, project))
        })
    };
    let reach = {
        let project_id = project_id.clone();
        Memo::new(move |_| machines.with(|m| Reach::new(&project_id, m)))
    };
    let head = {
        let (ctx, project_id) = (ctx.clone(), project_id.clone());
        move || {
            let name = current.with(|c| c.as_ref().map(|(_, p)| p.name.clone()));
            let name = name.unwrap_or_else(|| settings::default_name(&project_id));
            let count = with_project.with(Vec::len);
            view! {
                <header class="page-head project-head">
                    <ProjectTile ctx=ctx.clone() current=current />
                    <div>
                        <h2>{name}</h2>
                        <p class="secondary-text">{settings::status(&project_id, count)}</p>
                    </div>
                </header>
            }
        }
    };
    let form = {
        let (ctx, project_id) = (ctx.clone(), project_id.clone());
        move || {
            let Some((machine, project)) = current.get() else {
                return view! {
                    <section class="group">
                        <div class="list">
                            <div class="list-row empty">
                                "No connected machine has this project. Connect to one of its machines to change its settings."
                            </div>
                        </div>
                    </section>
                }
                .into_any();
            };
            let notice = settings::owners_only(&machine).map(|notice| {
                view! { <div class="callout info" data-notice="owners-only">{notice}</div> }
            });
            let others = with_project.get();
            view! {
                {notice}
                <Appearance ctx=ctx.clone() project_id=project_id.clone() machine=machine.clone() project=project.clone() run=run error=error />
                <NewSessions machine=machine project=project machines=others shown=shown run=run />
            }
            .into_any()
        }
    };
    let clone_ctx = ctx.clone();
    let machines_group = move || {
        let ctx_clone = clone_ctx.clone();
        let reach = reach.get();
        let busy = cloning.get();
        let clones = reach
            .clones
            .iter()
            .map(|clone| {
                view! {
                    <div class="list-row" data-clone=clone.host_id.to_string()>
                        <span class="list-row-text">
                            <span class="list-row-title">{clone.name.clone()}</span>
                            <span class="list-row-detail mono">{clone.paths.join("\n")}</span>
                        </span>
                        <span class="secondary-text">{clone.sessions_label()}</span>
                    </div>
                }
            })
            .collect_view();
        let missing = reach.remote.clone().map(|remote| {
            reach
                .missing
                .iter()
                .map(|m| {
                    let busy = busy.contains(&m.host_id);
                    let detail = m.detail(&remote, busy);
                    let can = m.owner && m.connected && !busy;
                    let (host_id, url) = (m.host_id.clone(), remote.clone());
                    let ctx_clone = ctx_clone.clone();
                    let clone = move |_| {
                        let (host_id, url) = (host_id.clone(), url.clone());
                        cloning.update(|c| c.push(host_id.clone()));
                        let ctx = ctx_clone.clone();
                        spawn_local(async move {
                            let command = CommandBody::CloneProject { url, path: None };
                            let failed = match send(&ctx, &host_id, command).await {
                                Ok(CommandResult::ProjectAdded { .. }) => None,
                                Ok(_) => Some("The machine did not clone the project.".to_owned()),
                                Err(err) => Some(err),
                            };
                            cloning.update(|c| c.retain(|each| each != &host_id));
                            error.set(failed);
                        });
                    };
                    view! {
                        <div class="list-row" data-missing=m.host_id.to_string()>
                            <span class="list-row-text">
                                <span class="list-row-title">{m.name.clone()}</span>
                                <span class="list-row-detail">{detail}</span>
                            </span>
                            <button class="secondary small" data-action="clone-project" disabled=!can on:click=clone>
                                "Clone"
                            </button>
                        </div>
                    }
                })
                .collect_view()
        });
        view! {
            <section class="group">
                <h2 class="group-title">"Machines"</h2>
                <div class="list">{clones}{missing}</div>
            </section>
        }
    };
    let skills = {
        let project_id = project_id.clone();
        move || {
            let count = machines.with(|m| {
                ProjectSkills::all(m)
                    .iter()
                    .find(|p| p.project_id.as_ref() == Some(&project_id))
                    .map_or(0, |p| p.skills.len())
            });
            match count {
                0 => "No checked-in skills".to_owned(),
                1 => "1 checked-in skill".to_owned(),
                n => format!("{n} checked-in skills"),
            }
        }
    };
    let danger = move || {
        let clones = reach.with(|r| r.clones.clone());
        (!clones.is_empty()).then(|| {
            let rows = clones
                .into_iter()
                .map(|clone| {
                    let blocked = clone.removal_blocked();
                    let detail = blocked
                        .clone()
                        .unwrap_or_else(|| "The clones stay on disk; you can add it again".to_owned());
                    let picked = clone.clone();
                    view! {
                        <div class="list-row" data-remove-from=clone.host_id.to_string()>
                            <span class="list-row-text">
                                <span class="list-row-title">{format!("Remove from {}", clone.name)}</span>
                                <span class="list-row-detail">{detail}</span>
                            </span>
                            <button
                                class="destructive small"
                                data-action="remove-project"
                                disabled=blocked.is_some()
                                on:click=move |_| removing.set(Some(picked.clone()))
                            >
                                "Remove…"
                            </button>
                        </div>
                    }
                })
                .collect_view();
            view! {
                <section class="group">
                    <h2 class="group-title">"Danger zone"</h2>
                    <div class="list">{rows}</div>
                </section>
            }
        })
    };
    let confirm = {
        let project_id = project_id.clone();
        move || {
            removing.get().map(|clone| {
                let name = current
                    .with(|c| c.as_ref().map(|(_, p)| p.name.clone()))
                    .unwrap_or_else(|| settings::default_name(&project_id));
                let (host_id, project_id) = (clone.host_id.clone(), project_id.clone());
                view! {
                    <Confirm
                        title=format!("Remove {name}?")
                        verb="Remove"
                        scope=format!("Removes the project {name} from {}.", clone.name)
                        consequences=vec!["Its clones stay on disk. Archived sessions keep their history.".to_owned()]
                        irreversible=format!("To undo, add the project to {} again.", clone.name)
                        confirm=Callback::new(move |()| {
                            removing.set(None);
                            run.run((host_id.clone(), CommandBody::RemoveProject { project_id: project_id.clone() }));
                        })
                        close=Callback::new(move |()| removing.set(None))
                    />
                }
            })
        }
    };
    view! {
        <div class="project-settings" data-project=project_id.to_string()>
            {head}
            {form}
            {machines_group}
            <section class="group">
                <h2 class="group-title">"MCP servers & skills"</h2>
                <div class="list">
                    <button class="list-row" data-action="open-skills" on:click=move |_| open_skills.run(())>
                        <span class="list-row-text">
                            <span class="list-row-title">{skills}</span>
                            <span class="list-row-detail">"The library and MCP servers are set per machine"</span>
                        </span>
                        <span class="chevron" aria-hidden="true">"›"</span>
                    </button>
                </div>
            </section>
            {move || error.get().map(|why| view! {
                <div class="callout danger" role="alert">
                    <strong>"That didn’t work"</strong>
                    <p>{why}</p>
                </div>
            })}
            {danger}
        </div>
        {confirm}
    }
}

/// The project's icon on its background: the image the shown machine has, fetched once per
/// image, else its first letter.
#[component]
fn ProjectTile(ctx: Ctx, current: Memo<Option<(Machine, Project)>>) -> impl IntoView {
    let fetched = RwSignal::new(None::<(String, String)>);
    Effect::new(move |_| {
        let Some((host_id, project_id, Some(icon))) = current.with(|c| {
            c.as_ref()
                .map(|(m, p)| (m.host_id.clone(), p.project_id.clone(), p.icon.clone()))
        }) else {
            fetched.set(None);
            return;
        };
        if fetched.with_untracked(|f| f.as_ref().is_some_and(|(seen, _)| seen == &icon)) {
            return;
        }
        let ctx = ctx.clone();
        spawn_local(async move {
            if let Ok(CommandResult::ProjectIcon {
                media_type, data, ..
            }) = send(&ctx, &host_id, CommandBody::GetProjectIcon { project_id }).await
            {
                let encoded = base64::engine::general_purpose::STANDARD.encode(&data.0);
                fetched.set(Some((icon, format!("data:{media_type};base64,{encoded}"))));
            }
        });
    });
    let background = move || {
        current.with(|c| {
            c.as_ref()
                .and_then(|(_, p)| p.icon_background.clone())
                .map(|colour| format!("background: {colour}"))
        })
    };
    let letter = move || {
        current.with(|c| {
            c.as_ref()
                .and_then(|(_, p)| p.name.chars().next())
                .map(|ch| ch.to_uppercase().to_string())
                .unwrap_or_default()
        })
    };
    view! {
        <span class="project-tile" style=background aria-hidden="true">
            {move || match fetched.get() {
                Some((_, url)) => view! { <img src=url alt="" /> }.into_any(),
                None => view! { <span>{letter}</span> }.into_any(),
            }}
        </span>
    }
}

/// The icon, name and background, sent to every connected machine this browser owns that
/// lists the project.
#[component]
fn Appearance(
    ctx: Ctx,
    project_id: ProjectId,
    machine: Machine,
    project: Project,
    run: Callback<(HostId, CommandBody)>,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let owner = machine.role == Some(Role::Owner);
    let machines = ctx.machines;
    let apply = {
        let project_id = project_id.clone();
        move |name: Option<String>, background: Option<Option<String>>| {
            let owned = machines.with_untracked(|m| settings::owned_with(&project_id, m));
            for (host_id, project) in owned {
                if let Some(command) =
                    settings::appearance(&project, name.as_deref(), background.clone())
                {
                    run.run((host_id, command));
                }
            }
        }
    };
    let name = RwSignal::new(project.name.clone());
    let rename = {
        let apply = apply.clone();
        move |ev: leptos::ev::SubmitEvent| {
            ev.prevent_default();
            apply(Some(name.get_untracked()), None);
        }
    };
    let custom = project
        .icon_background
        .clone()
        .filter(|c| !BACKGROUNDS.iter().any(|(_, b)| *b == Some(c.as_str())));
    let backgrounds = BACKGROUNDS
        .iter()
        .map(|(label, colour)| {
            let selected = project.icon_background.as_deref() == *colour;
            view! { <option value=colour.unwrap_or("") selected=selected>{*label}</option> }
        })
        .collect_view();
    let custom_option = custom
        .clone()
        .map(|c| view! { <option value=c.clone() selected=true>{c.clone()}</option> });
    let pick_background = {
        let apply = apply.clone();
        move |ev| {
            let picked = event_target_value(&ev);
            apply(None, Some((!picked.is_empty()).then_some(picked)));
        }
    };
    // Sends the picked image, or clears the uploads with `None`.
    let upload = {
        let project_id = project_id.clone();
        move |icon: Option<Image>| {
            let owned = machines.with_untracked(|m| settings::owned_with(&project_id, m));
            for (host_id, _) in owned {
                run.run((
                    host_id,
                    CommandBody::SetProjectIcon {
                        project_id: project_id.clone(),
                        icon: icon.clone(),
                    },
                ));
            }
        }
    };
    let choose = {
        let upload = upload.clone();
        move |ev: leptos::ev::Event| {
            let Some(input) = ev
                .target()
                .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
            else {
                return;
            };
            let Some(file) = input.files().and_then(|list| list.get(0)) else {
                return;
            };
            input.set_value("");
            let upload = upload.clone();
            spawn_local(async move {
                let media_type = file.type_();
                if let Some(why) = settings::icon_problem(&media_type, file.size() as usize) {
                    error.set(Some(why));
                    return;
                }
                match wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await {
                    Ok(buffer) => upload(Some(Image {
                        media_type,
                        data: Bytes(js_sys::Uint8Array::new(&buffer).to_vec()),
                    })),
                    Err(_) => error.set(Some(format!("Cannot read {}.", file.name()))),
                }
            });
        }
    };
    let uploaded = project.icon_uploaded;
    view! {
        <section class="group" class:read-only=!owner>
            <h2 class="group-title">"Appearance"</h2>
            <div class="list form">
                <div class="list-row field">
                    <span class="list-row-text">
                        <span class="list-row-title">"Icon"</span>
                        <span class="list-row-detail">{settings::icon_source(&project)}</span>
                    </span>
                    {uploaded.then(|| {
                        let upload = upload.clone();
                        view! {
                            <button class="secondary small" disabled=!owner data-action="reset-icon" on:click=move |_| upload(None)>
                                "Reset"
                            </button>
                        }
                    })}
                    <label class="secondary small file-button" class:disabled=!owner>
                        "Choose image…"
                        <input
                            type="file"
                            accept="image/png,image/jpeg,image/svg+xml,image/x-icon"
                            disabled=!owner
                            on:change=choose
                        />
                    </label>
                </div>
                <form class="list-row field" on:submit=rename>
                    <span class="list-row-text">
                        <span class="list-row-title">"Name"</span>
                        <span class="list-row-detail">"Blank goes back to the repository’s"</span>
                    </span>
                    <input
                        name="project-name"
                        aria-label="Name"
                        disabled=!owner
                        prop:value=move || name.get()
                        on:input=move |ev| name.set(event_target_value(&ev))
                    />
                    <button class="secondary small" type="submit" disabled=!owner data-action="save-name">"Save"</button>
                </form>
                <label class="list-row field">
                    <span class="list-row-text">
                        <span class="list-row-title">"Background"</span>
                        <span class="list-row-detail">"Fills the tile behind the icon"</span>
                    </span>
                    <select name="background" disabled=!owner on:change=pick_background>
                        {backgrounds}
                        {custom_option}
                    </select>
                </label>
            </div>
        </section>
    }
}

/// The settings new sessions start with on the shown one of `machines`, each machine keeping
/// its own.
#[component]
fn NewSessions(
    machine: Machine,
    project: Project,
    machines: Vec<Machine>,
    shown: RwSignal<Option<HostId>>,
    run: Callback<(HostId, CommandBody)>,
) -> impl IntoView {
    let owner = machine.role == Some(Role::Owner);
    let on = (machines.len() > 1).then(|| {
        let options = machines
            .iter()
            .map(|m| {
                let selected = m.host_id == machine.host_id;
                view! { <option value=m.host_id.to_string() selected=selected>{m.name.clone()}</option> }
            })
            .collect_view();
        view! {
            <label class="list-row field">
                <span class="list-row-text">
                    <span class="list-row-title">"On"</span>
                    <span class="list-row-detail">"Each machine keeps its own"</span>
                </span>
                <select name="machine" on:change=move |ev| shown.set(Some(HostId::new(event_target_value(&ev))))>
                    {options}
                </select>
            </label>
        }
    });
    let save = {
        let (host_id, project) = (machine.host_id.clone(), project.clone());
        move |change: Box<dyn FnOnce(&mut Project)>| {
            let mut changed = project.clone();
            change(&mut changed);
            if let Some(command) = settings::new_sessions(&project, &changed) {
                run.run((host_id.clone(), command));
            }
        }
    };
    // No mode set starts sessions asking, as Ask does.
    let mode = project
        .default_permission_mode
        .unwrap_or(PermissionMode::Ask);
    let modes = MODES
        .iter()
        .map(|m| view! { <option value=mode_label(*m) selected=*m == mode>{mode_label(*m)}</option> })
        .collect_view();
    let pick_mode = {
        let save = save.clone();
        move |ev| {
            let picked = event_target_value(&ev);
            let mode = MODES.into_iter().find(|m| mode_label(*m) == picked);
            save(Box::new(move |p| p.default_permission_mode = mode));
        }
    };
    let accounts = machine
        .accounts
        .iter()
        .map(|a| {
            let selected = project.default_account.as_ref() == Some(&a.account_id);
            let label = format!("{} · {}", a.label, provider_name(&a.provider));
            view! { <option value=a.account_id.to_string() selected=selected>{label}</option> }
        })
        .collect_view();
    let pick_account = {
        let save = save.clone();
        move |ev| {
            let picked = event_target_value(&ev);
            let id = (!picked.is_empty()).then(|| AccountId::new(picked));
            save(Box::new(move |p| p.default_account = id));
        }
    };
    let setup = RwSignal::new(project.setup_command.clone().unwrap_or_default());
    let save_setup = {
        let save = save.clone();
        move |ev: leptos::ev::SubmitEvent| {
            ev.prevent_default();
            let command = setup.get_untracked().trim().to_owned();
            save(Box::new(move |p| {
                p.setup_command = (!command.is_empty()).then_some(command);
            }));
        }
    };
    let private = project.private_artifacts;
    view! {
        <section class="group" class:read-only=!owner>
            <h2 class="group-title">"New sessions"</h2>
            <div class="list form">
                {on}
                <label class="list-row field">
                    <span class="list-row-text">
                        <span class="list-row-title">"Permissions"</span>
                        <span class="list-row-detail">"What agents may do without asking"</span>
                    </span>
                    <select name="permissions" disabled=!owner on:change=pick_mode>{modes}</select>
                </label>
                <label class="list-row field">
                    <span class="list-row-text">
                        <span class="list-row-title">"Account"</span>
                        <span class="list-row-detail">"Rotates to another when it runs out"</span>
                    </span>
                    <select name="account" disabled=!owner on:change=pick_account>
                        <option value="" selected=project.default_account.is_none()>"Most room left"</option>
                        {accounts}
                    </select>
                </label>
                <form class="list-row field" on:submit=save_setup>
                    <span class="list-row-text">
                        <span class="list-row-title">"Setup command"</span>
                        <span class="list-row-detail">"Runs once in each new worktree"</span>
                    </span>
                    <input
                        class="mono"
                        name="setup-command"
                        data-saved=project.setup_command.clone()
                        aria-label="Setup command"
                        placeholder="None"
                        disabled=!owner
                        prop:value=move || setup.get()
                        on:input=move |ev| setup.set(event_target_value(&ev))
                    />
                    <button class="secondary small" type="submit" disabled=!owner data-action="save-setup">"Save"</button>
                </form>
                <label class="list-row field">
                    <span class="list-row-text">
                        <span class="list-row-title">"Keep artifacts private"</span>
                        <span class="list-row-detail">"Shown in the thread, never uploaded for a public link"</span>
                    </span>
                    <input
                        type="checkbox"
                        role="switch"
                        name="private-artifacts"
                        disabled=!owner
                        prop:checked=private
                        on:change=move |ev| {
                            let on = event_target_checked(&ev);
                            save(Box::new(move |p| p.private_artifacts = on));
                        }
                    />
                </label>
            </div>
        </section>
    }
}
