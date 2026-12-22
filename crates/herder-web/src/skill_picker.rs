//! `$` skill mentions in the prompt, as the Mac's `SkillPicker`: typing `$` at the end of the
//! prompt opens a list of the session's skills above it, and the one chosen goes in as
//! `$name`. Return or Tab chooses the first, Escape closes the list.

use herder_protocol::SessionSkill;
use leptos::prelude::*;

use crate::starting;

/// The skills the mention at the end of `text` picks from `skills`, none once Escape closed
/// the list at that very text.
pub fn shown(
    text: RwSignal<String>,
    skills: Signal<Vec<SessionSkill>>,
    closed: RwSignal<Option<String>>,
) -> Memo<Vec<SessionSkill>> {
    Memo::new(move |_| {
        text.with(|text| {
            if closed.with(|closed| closed.as_deref() == Some(text.as_str())) {
                return Vec::new();
            }
            starting::query(text)
                .map(|query| skills.with(|skills| starting::matches(query, skills)))
                .unwrap_or_default()
        })
    })
}

/// The list of skills a `$` mention being typed picks, above the prompt; the first is what
/// Return chooses, and `choose` takes the one picked.
// screen: skill-picker
#[component]
pub fn SkillPicker(shown: Memo<Vec<SessionSkill>>, choose: Callback<String>) -> impl IntoView {
    let rows = move || {
        shown
            .get()
            .into_iter()
            .enumerate()
            .map(|(at, skill)| {
                let name = skill.name.clone();
                view! {
                    <li>
                        <button
                            class="skill-row"
                            class:first=at == 0
                            data-skill=skill.name.clone()
                            // Keeps the prompt focused, so typing carries on after the pick.
                            on:mousedown=|ev| ev.prevent_default()
                            on:click=move |_| choose.run(name.clone())
                        >
                            <span class="skill-name mono">{format!("${}", skill.name)}</span>
                            <span class="skill-description secondary-text">{skill.description.clone()}</span>
                            <span class="skill-source secondary-text">{starting::source(&skill)}</span>
                        </button>
                    </li>
                }
            })
            .collect_view()
    };
    view! {
        <Show when=move || shown.with(|shown| !shown.is_empty())>
            <ul class="skill-picker card" role="listbox" aria-label="Skills">{rows}</ul>
        </Show>
    }
}
