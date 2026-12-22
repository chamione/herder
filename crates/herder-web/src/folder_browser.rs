//! Adding a project to start a session in, as the Linux app's: a machine, and its folders
//! browsed through its daemon (`FolderBrowser`), git repositories first and marked. Picking a
//! repository sets the path, picking a folder opens it, and typing a path browses too. The
//! machine registers the folder as a project, and the draft opens in it.

use herder_client_core::ConnectionState;
use herder_protocol::{CommandBody, CommandResult, DirectoryEntry, HostId};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::fleet::Target;
use crate::starting;

/// Add a project: the machine, the folder's path and the browser under it. `added` runs with
/// the draft of a session in the new project.
#[component]
pub fn AddProject(ctx: Ctx, added: Callback<Target>) -> impl IntoView {
    let machines = ctx.machines;
    // The connected machines that run sessions: a hub runs none.
    let hosts = Memo::new(move |_| {
        machines.with(|machines| {
            machines
                .iter()
                .filter(|m| m.hosts.is_empty() && m.connection == ConnectionState::Connected)
                .map(|m| (m.host_id.clone(), m.name.clone()))
                .collect::<Vec<_>>()
        })
    });
    let host = RwSignal::new(hosts.with_untracked(|hosts| hosts.first().map(|(id, _)| id.clone())));
    let path = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let adding = RwSignal::new(false);
    let client = ctx.client.clone();
    let add = move || {
        let (Some(host_id), typed) = (host.get_untracked(), path.get_untracked().trim().to_owned())
        else {
            return;
        };
        if !starting::is_path(&typed) || adding.get_untracked() {
            return;
        }
        adding.set(true);
        error.set(None);
        let client = client.clone();
        let machine = hosts.with_untracked(|hosts| {
            hosts
                .iter()
                .find(|(id, _)| *id == host_id)
                .map(|(_, name)| name.clone())
                .unwrap_or_default()
        });
        spawn_local(async move {
            let done = client
                .send(
                    host_id.clone(),
                    CommandBody::AddProject {
                        path: typed.clone(),
                    },
                )
                .await;
            adding.set(false);
            match done {
                Ok(CommandResult::ProjectAdded { project_id }) => added.run(Target {
                    title: typed
                        .trim_end_matches('/')
                        .rsplit('/')
                        .next()
                        .unwrap_or(&typed)
                        .to_owned(),
                    host_id,
                    machine,
                    project_id: Some(project_id),
                }),
                Ok(_) => error.set(Some("The machine did not add the project.".to_owned())),
                Err(err) => error.set(Some(err.to_string())),
            }
        });
    };
    let add_click = add.clone();
    let options = move || {
        hosts
            .get()
            .into_iter()
            .map(|(id, name)| view! { <option value=id.to_string()>{name}</option> })
            .collect_view()
    };
    let browser = move || {
        host.get().map(|host_id| {
            path.set(String::new());
            view! { <FolderBrowser ctx=ctx.clone() host_id=host_id picked=path /> }
        })
    };
    view! {
        <div class="column add-project">
            <Show
                when=move || hosts.with(|hosts| !hosts.is_empty())
                fallback=|| view! { <p class="empty">"Connect a machine to add a project."</p> }
            >
                <label class="field">
                    <span class="field-label">"Machine"</span>
                    <select
                        id="project-machine"
                        prop:value=move || host.get().map(|h| h.to_string()).unwrap_or_default()
                        on:change=move |ev| host.set(Some(HostId::new(event_target_value(&ev))))
                    >
                        {options}
                    </select>
                </label>
                <label class="field">
                    <span class="field-label">"Repository"</span>
                    <input
                        id="project-path"
                        class="mono"
                        placeholder="~/Projects/project"
                        autocomplete="off"
                        spellcheck="false"
                        prop:value=move || path.get()
                        class:error=move || error.with(Option::is_some)
                        on:input=move |ev| {
                            path.set(event_target_value(&ev));
                            error.set(None);
                        }
                        on:keydown={
                            let add = add.clone();
                            move |ev: web_sys::KeyboardEvent| {
                                if ev.key() == "Enter" {
                                    add();
                                }
                            }
                        }
                    />
                    {move || match error.get() {
                        Some(why) => view! { <span class="footnote error">{why}</span> }.into_any(),
                        None => view! { <span class="footnote">"Type its path or pick it below."</span> }
                            .into_any(),
                    }}
                </label>
                {browser.clone()}
                <div class="form-actions">
                    <button
                        class="primary"
                        data-action="add-project"
                        disabled=move || adding.get() || !path.with(|p| starting::is_path(p))
                        on:click={
                            let add = add_click.clone();
                            move |_| add()
                        }
                    >
                        {move || if adding.get() { "Adding…" } else { "Add project" }}
                    </button>
                </div>
            </Show>
        </div>
    }
}

/// What the browser lists.
#[derive(Clone, Debug, Default, PartialEq)]
struct Listing {
    path: String,
    entries: Vec<DirectoryEntry>,
    error: Option<String>,
}

/// The folders of `host_id`, from the path in `picked` or the home folder, picking into
/// `picked`: a repository's path when one is picked, else the folder open.
// screen: folder-browser
#[component]
pub fn FolderBrowser(ctx: Ctx, host_id: HostId, picked: RwSignal<String>) -> impl IntoView {
    let listing = RwSignal::new(Listing::default());
    let loading = RwSignal::new(false);
    // Counts what was asked, so only the last listing shows.
    let asked = StoredValue::new(0_u64);
    let client = ctx.client.clone();
    // Lists `path`; unless `quiet`, makes it the picked path, and says why it failed.
    let load = Callback::new(move |(path, quiet): (String, bool)| {
        asked.update_value(|n| *n += 1);
        let generation = asked.get_value();
        loading.set(true);
        let (client, host_id) = (client.clone(), host_id.clone());
        spawn_local(async move {
            let listed = client
                .send(host_id, CommandBody::ListDirectory { path })
                .await;
            if asked.get_value() != generation {
                return;
            }
            loading.set(false);
            match listed {
                Ok(CommandResult::Directory { path, entries }) => {
                    if !quiet {
                        picked.set(path.clone());
                    }
                    listing.set(Listing {
                        path,
                        entries,
                        error: None,
                    });
                }
                Ok(_) if !quiet => listing.update(|l| {
                    l.error = Some("The machine did not list the folder.".to_owned());
                }),
                Err(err) if !quiet => listing.update(|l| l.error = Some(err.to_string())),
                _ => {}
            }
        });
    });
    let start = picked.get_untracked().trim().to_owned();
    load.run((
        if start.is_empty() {
            "~".to_owned()
        } else {
            start
        },
        false,
    ));

    // Typing browses: a path ending in "/" opens that folder; otherwise its folder shows,
    // filtered to names starting with what follows the last "/".
    let typed = Memo::new(move |_| picked.get().trim().to_owned());
    let filter = Memo::new(move |_| {
        let typed = typed.get();
        listing.with(|l| {
            let picked_entry = l
                .entries
                .iter()
                .any(|e| starting::join(&l.path, &e.name) == typed);
            if !(typed.starts_with('/') || typed.starts_with('~'))
                || typed == l.path
                || picked_entry
            {
                String::new()
            } else {
                starting::split(&typed).1
            }
        })
    });
    Effect::new(move |_| {
        let typed = typed.get();
        let shown = listing.with_untracked(|l| l.path.clone());
        let picked_entry = listing.with_untracked(|l| {
            l.entries
                .iter()
                .any(|e| starting::join(&l.path, &e.name) == typed)
        });
        if !(typed.starts_with('/') || typed.starts_with('~')) || typed == shown || picked_entry {
            return;
        }
        let (folder, _) = starting::split(&typed);
        if folder != shown {
            load.run((folder, true));
        }
    });

    let rows = move || {
        let (path, entries) = listing.with(|l| (l.path.clone(), l.entries.clone()));
        let chosen = typed.get();
        starting::folders(&entries, &filter.get())
            .into_iter()
            .map(|entry| {
                let full = starting::join(&path, &entry.name);
                let is_picked = chosen == full;
                let repo = entry.is_repo;
                let pick = {
                    let full = full.clone();
                    move |_| {
                        if repo {
                            picked.set(full.clone());
                        } else {
                            load.run((full.clone(), false));
                        }
                    }
                };
                let inside = full.clone();
                view! {
                    <li class="folder-row" class:picked=is_picked class:repo=repo data-folder=entry.name.clone()>
                        <button class="folder-pick" on:click=pick>
                            <span class="folder-icon" aria-hidden="true">{if repo { "▣" } else { "▢" }}</span>
                            <span class="folder-name">{entry.name.clone()}</span>
                            {repo.then(|| view! { <span class="secondary-text folder-kind">"repository"</span> })}
                            {is_picked.then(|| view! { <span class="folder-check" aria-label="Picked">"✓"</span> })}
                        </button>
                        {repo.then(|| view! {
                            <button
                                class="icon-button folder-open"
                                title="Open the folder"
                                aria-label="Open the folder"
                                on:click=move |_| load.run((inside.clone(), false))
                            >
                                "›"
                            </button>
                        })}
                    </li>
                }
            })
            .collect_view()
    };
    view! {
        <div class="folder-browser card">
            <div class="folder-bar">
                <button
                    class="icon-button"
                    data-action="parent-folder"
                    title="Parent folder"
                    aria-label="Parent folder"
                    disabled=move || listing.with(|l| l.path == "/" || l.path.is_empty())
                    on:click=move |_| {
                        let up = listing.with_untracked(|l| starting::parent(&l.path));
                        load.run((up, false));
                    }
                >
                    "↑"
                </button>
                <span class="folder-path mono secondary-text"><bdi dir="ltr">{move || listing.with(|l| l.path.clone())}</bdi></span>
                <Show when=move || loading.get()>
                    <span class="spinner" aria-hidden="true"></span>
                </Show>
            </div>
            {move || match listing.with(|l| l.error.clone()) {
                Some(why) => view! { <p class="folder-error error">{why}</p> }.into_any(),
                None => view! { <ul class="folder-list">{rows}</ul> }.into_any(),
            }}
        </div>
    }
}
