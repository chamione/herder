//! What shows while the app opens with nothing to show yet, as the Mac's launch splash:
//! herder.sh's pixel wordmark etched in row by row in its colour bands, then its tagline,
//! until the machines have answered or the Board has sessions, and never longer than a moment.

use std::time::Duration;

use leptos::prelude::*;

/// The splash's longest stay: one asleep machine must not hold an empty Board.
const LONGEST: Duration = Duration::from_millis(1500);

/// site/index.html's `.wordmark` path, in its 600 × 140 units: each pixel run a rectangle.
const WORDMARK: &str = "M10 0h50v10h-50zM390 0h20v10h-20zM0 10h60v10h-60zM390 10h20v10h-20zM0 20h20v10h-20zM40 20h20v10h-20zM390 20h20v10h-20zM0 30h20v10h-20zM40 30h20v10h-20zM390 30h20v10h-20zM40 40h70v10h-70zM150 40h60v10h-60zM240 40h20v10h-20zM270 40h40v10h-40zM340 40h70v10h-70zM440 40h60v10h-60zM530 40h20v10h-20zM560 40h40v10h-40zM40 50h80v10h-80zM140 50h80v10h-80zM240 50h70v10h-70zM330 50h80v10h-80zM430 50h80v10h-80zM530 50h70v10h-70zM40 60h20v10h-20zM100 60h20v10h-20zM140 60h20v10h-20zM200 60h20v10h-20zM240 60h30v10h-30zM290 60h20v10h-20zM330 60h20v10h-20zM390 60h20v10h-20zM430 60h20v10h-20zM490 60h20v10h-20zM530 60h30v10h-30zM580 60h20v10h-20zM40 70h20v10h-20zM100 70h20v10h-20zM140 70h20v10h-20zM200 70h20v10h-20zM240 70h20v10h-20zM330 70h20v10h-20zM390 70h20v10h-20zM430 70h20v10h-20zM490 70h20v10h-20zM530 70h20v10h-20zM40 80h20v10h-20zM100 80h20v10h-20zM140 80h80v10h-80zM240 80h20v10h-20zM330 80h20v10h-20zM390 80h20v10h-20zM430 80h80v10h-80zM530 80h20v10h-20zM40 90h20v10h-20zM100 90h20v10h-20zM140 90h80v10h-80zM240 90h20v10h-20zM330 90h20v10h-20zM390 90h20v10h-20zM430 90h80v10h-80zM530 90h20v10h-20zM40 100h20v10h-20zM100 100h20v10h-20zM140 100h20v10h-20zM240 100h20v10h-20zM330 100h20v10h-20zM390 100h20v10h-20zM430 100h20v10h-20zM530 100h20v10h-20zM40 110h20v10h-20zM100 110h20v10h-20zM140 110h20v10h-20zM240 110h20v10h-20zM330 110h20v10h-20zM390 110h20v10h-20zM430 110h20v10h-20zM530 110h20v10h-20zM40 120h20v10h-20zM100 120h20v10h-20zM140 120h80v10h-80zM240 120h20v10h-20zM330 120h80v10h-80zM430 120h80v10h-80zM530 120h20v10h-20zM40 130h20v10h-20zM100 130h20v10h-20zM150 130h70v10h-70zM240 130h20v10h-20zM340 130h70v10h-70zM440 130h70v10h-70zM530 130h20v10h-20z";

/// The splash over the window, until `ready` or a moment passes. The wordmark's rows etch in
/// with the stylesheet's animation, which a person who asked for less motion does not get.
// screen: splash
#[component]
pub fn Splash(#[prop(into)] ready: Signal<bool>) -> impl IntoView {
    let timed_out = RwSignal::new(false);
    set_timeout(move || timed_out.set(true), LONGEST);
    // Once gone, it stays gone.
    let gone = Memo::new(move |was: Option<&bool>| {
        was.copied().unwrap_or(false) || ready.get() || timed_out.get()
    });
    view! {
        <Show when=move || !gone.get()>
            <div class="splash" role="img" aria-label="herder">
                <svg class="splash-wordmark" viewBox="0 0 600 140" aria-hidden="true" focusable="false">
                    <defs>
                        <linearGradient id="splash-bands" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="0" y2="140">
                            <stop offset="0" stop-color="#bb9af7" />
                            <stop offset=".2857" stop-color="#bb9af7" />
                            <stop offset=".2857" stop-color="#7aa2f7" />
                            <stop offset=".4286" stop-color="#7aa2f7" />
                            <stop offset=".4286" stop-color="#7dcfff" />
                            <stop offset=".6429" stop-color="#7dcfff" />
                            <stop offset=".6429" stop-color="#9ece6a" />
                            <stop offset=".7857" stop-color="#9ece6a" />
                            <stop offset=".7857" stop-color="#e0af68" />
                            <stop offset="1" stop-color="#e0af68" />
                        </linearGradient>
                    </defs>
                    <path fill="url(#splash-bands)" shape-rendering="crispEdges" d=WORDMARK />
                </svg>
                <p class="splash-tagline secondary-text">"Every coding agent. Every account. Every machine."</p>
            </div>
        </Show>
    }
}
