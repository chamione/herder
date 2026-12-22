//! A session's artifacts: a card in the transcript for each, and the viewer. The web app
//! renders none itself. A public link opens the hub's own preview page of it, which the
//! viewer shows; without one, its machine's bytes show as a picture or as text (the source of
//! a Markdown or React artifact, as the Linux app shows it), and download.

use herder_protocol::Timestamp;
use leptos::prelude::*;

use crate::fetch::{self, Fetched};
use crate::session::Artifact;
use crate::session_view::Here;
use crate::transcript::{self, ArtifactKind};

/// The artifact's public link while it works.
fn link(artifact: &Artifact) -> Option<String> {
    let live = artifact
        .expires_at
        .is_none_or(|expires| expires > Timestamp::now());
    artifact.url.clone().filter(|_| live)
}

/// How the artifact can be shared, in words.
fn sharing(artifact: &Artifact) -> &'static str {
    match (&artifact.url, link(artifact)) {
        (None, _) => "No public link",
        (Some(_), None) => "Link expired",
        (Some(_), Some(_)) => "Public link",
    }
}

/// What the artifact is: "MD · 3.4 KB".
fn meta(artifact: &Artifact) -> String {
    let ext = transcript::extension(&artifact.name).to_uppercase();
    let size = transcript::size(artifact.attachment.size);
    if ext.is_empty() {
        size
    } else {
        format!("{ext} · {size}")
    }
}

fn icon(kind: ArtifactKind) -> &'static str {
    match kind {
        ArtifactKind::Image => "▨",
        ArtifactKind::Video => "▶",
        ArtifactKind::Page => "◧",
        ArtifactKind::Pdf => "▤",
        ArtifactKind::Text => "≣",
        ArtifactKind::File => "▢",
    }
}

/// An artifact the agent published, as a card in the transcript that opens the viewer.
// screen: artifacts
#[component]
pub fn ArtifactCard(here: Here, at: usize, artifact: Artifact) -> impl IntoView {
    let kind = transcript::artifact_kind(&artifact.name);
    let id = artifact.attachment.attachment_id.clone();
    let title = if artifact.title.trim().is_empty() {
        "Artifact".to_owned()
    } else {
        artifact.title.clone()
    };
    view! {
        <button
            class="entry artifact-card"
            data-entry=at
            data-artifact=id.to_string()
            title=format!("Open {title}")
            on:click=move |_| here.ui.viewer.set(Some(id.clone()))
        >
            <span class="artifact-icon" aria-hidden="true">{icon(kind)}</span>
            <span class="child-text">
                <span class="child-title">{title.clone()}</span>
                <span class="child-caption secondary-text">{format!("{} · {}", meta(&artifact), sharing(&artifact))}</span>
            </span>
            <span class="chevron" aria-hidden="true">"›"</span>
        </button>
    }
}

/// The viewer: the artifact, with the session's others a step away, and its link and file.
#[component]
pub fn ArtifactViewer(here: Here) -> impl IntoView {
    let (ui, artifacts) = (here.ui, here.live.artifacts);
    let close = move || ui.viewer.set(None);
    move || {
        let id = ui.viewer.get()?;
        let all = artifacts.get();
        let at = all.iter().position(|a| a.attachment.attachment_id == id)?;
        let artifact = all[at].clone();
        let kind = transcript::artifact_kind(&artifact.name);
        let link = link(&artifact);
        let step = |to: Option<usize>| {
            let target = to
                .and_then(|to| all.get(to))
                .map(|a| a.attachment.attachment_id.clone());
            move |_| {
                if let Some(target) = target.clone() {
                    ui.viewer.set(Some(target));
                }
            }
        };
        let stepping = (all.len() > 1).then(|| {
            view! {
                <button class="icon-button" title="Previous artifact" aria-label="Previous artifact" prop:disabled=at == 0 on:click=step(at.checked_sub(1))>
                    "‹"
                </button>
                <button class="icon-button" title="Next artifact" aria-label="Next artifact" prop:disabled=at + 1 == all.len() on:click=step(Some(at + 1))>
                    "›"
                </button>
            }
        });
        let file = here.files.get(&artifact.attachment.attachment_id);
        let shown = file.clone();
        let name = artifact.name.clone();
        let download = move || {
            match file.get() {
            Fetched::Ready { url, .. } => view! {
                <a class="button secondary" href=url download=name.clone() data-action="download">"Download"</a>
            }
            .into_any(),
            _ => view! { <button class="secondary" disabled=true>"Download"</button> }.into_any(),
        }
        };
        let copy = {
            let link = link.clone();
            let tip = match (&artifact.url, &link) {
                (_, Some(_)) => "Copy link",
                (Some(_), None) => "The link expired",
                (None, None) => "Private: no public link",
            };
            view! {
                <button class="secondary" title=tip prop:disabled=link.is_none() on:click=move |_| {
                    if let Some(link) = &link {
                        fetch::copy(link);
                    }
                }>
                    "Copy link"
                </button>
            }
        };
        let open = link.clone().map(|url| view! {
            <a class="button primary" href=url target="_blank" rel="noopener" data-action="open-link">"Open in a new tab"</a>
        });
        let body = match (&link, kind) {
            // The hub's preview page, which renders it as anyone with the link sees it.
            (Some(url), ArtifactKind::Page | ArtifactKind::Pdf) => view! {
                <iframe class="artifact-frame" src=url.clone() title=artifact.title.clone() sandbox="allow-scripts allow-same-origin allow-popups"></iframe>
            }
            .into_any(),
            _ => view! { <Shown file=shown.clone() kind=kind name=artifact.name.clone() /> }.into_any(),
        };
        let title = if artifact.title.trim().is_empty() {
            "Artifact".to_owned()
        } else {
            artifact.title.clone()
        };
        Some(view! {
            <div class="sheet-backdrop" on:click=move |_| close()></div>
            <div class="viewer artifact-viewer" role="dialog" aria-label=title.clone()>
                <header class="viewer-head">
                    {stepping}
                    <div class="viewer-title">
                        <h2>{title.clone()}</h2>
                        <p class="secondary-text">{format!("{} · {}", meta(&artifact), sharing(&artifact))}</p>
                    </div>
                    <div class="viewer-actions">
                        {open}
                        {copy}
                        {download}
                    </div>
                    <button class="icon-button" aria-label="Close" title="Close" on:click=move |_| close()>"×"</button>
                </header>
                <div class="viewer-body">{body}</div>
            </div>
        })
    }
}

/// The artifact's own bytes: a picture, a recording, text, or what it is with Download.
#[component]
fn Shown(file: ArcRwSignal<Fetched>, kind: ArtifactKind, name: String) -> impl IntoView {
    move || {
        match file.get() {
        Fetched::Loading => view! { <p class="status"><span class="spinner" aria-hidden="true"></span>"Loading…"</p> }.into_any(),
        Fetched::Missing(why) => view! {
            <div class="empty">
                <p><strong>"This artifact cannot be shown"</strong></p>
                <p class="secondary-text">{why}</p>
            </div>
        }
        .into_any(),
        Fetched::Ready { url, text, .. } => match (kind, text) {
            (ArtifactKind::Image, _) => view! { <img class="artifact-image" src=url alt=name.clone() /> }.into_any(),
            (ArtifactKind::Video, _) => view! { <video class="artifact-video" src=url controls=true></video> }.into_any(),
            (_, Some(text)) => view! { <pre class="artifact-text mono">{text}</pre> }.into_any(),
            _ => view! {
                <div class="empty">
                    <p class="artifact-icon big" aria-hidden="true">{icon(kind)}</p>
                    <p><strong>{name.clone()}</strong></p>
                    <p class="secondary-text">"This project's artifacts get no public link: download it to open it."</p>
                </div>
            }
            .into_any(),
        },
    }
    }
}
