//! The Hub area: one place in the sidebar for what the hub holds, in four sections. Overview
//! is the Hub page; Devices yours; Machines every machine; Providers their accounts. The pages
//! that had entries of their own (All machines, Providers, a machine's and an account's page,
//! adding a machine) open inside it, under their section's tab.

use leptos::prelude::*;

/// A section of the Hub area, as its tabs name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubSection {
    Overview,
    Devices,
    Machines,
    Providers,
}

impl HubSection {
    pub const ALL: [Self; 4] = [
        Self::Overview,
        Self::Devices,
        Self::Machines,
        Self::Providers,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Devices => "Devices",
            Self::Machines => "Machines",
            Self::Providers => "Providers",
        }
    }

    /// Its `data-section`, for tests and the stylesheet.
    pub fn key(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Devices => "devices",
            Self::Machines => "machines",
            Self::Providers => "providers",
        }
    }
}

/// The Hub area's tabs, over the section shown; `open` opens a section's first page. Each
/// opens a page, so they're a navigation with the current one marked, not an ARIA tab list.
#[component]
pub fn HubTabs(
    #[prop(into)] current: Signal<Option<HubSection>>,
    open: Callback<HubSection>,
) -> impl IntoView {
    let tabs = HubSection::ALL.map(|section| {
        view! {
            <button
                class="segment"
                data-section=section.key()
                aria-current=move || (current.get() == Some(section)).then_some("page")
                on:click=move |_| open.run(section)
            >
                {section.title()}
            </button>
        }
    });
    view! {
        <nav class="segmented hub-tabs" aria-label="Hub">
            {tabs}
        </nav>
    }
}
