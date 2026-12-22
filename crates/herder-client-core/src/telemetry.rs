//! Diagnostics as the client core records them: through `herder-telemetry` on a native device,
//! and not at all in a browser, which `herder-telemetry`'s Sentry and PostHog clients do not
//! run in. Spans still name what they do there, for whatever collects `tracing` in the page.

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use herder_telemetry::{
    Component, Measure, Telemetry, measure, sentry_trace, set, traceparent, variant,
};

#[cfg(target_arch = "wasm32")]
pub(crate) use web::*;

#[cfg(target_arch = "wasm32")]
mod web {
    use std::time::Duration;

    /// Who records: the app, as on a native device.
    pub(crate) enum Component {
        App,
    }

    /// What diagnostics would be on with; nothing is sent from a browser.
    #[expect(
        dead_code,
        reason = "a browser sends no diagnostics, so nothing reads them"
    )]
    pub(crate) struct Telemetry {
        pub(crate) install_id: String,
        pub(crate) sentry_dsn: Option<String>,
        pub(crate) posthog_token: Option<String>,
        pub(crate) component: Component,
    }

    /// Diagnostics stay off in a browser.
    pub(crate) fn set(telemetry: Option<Telemetry>) {
        drop(telemetry);
    }

    /// No trace is recorded in a browser, so none is continued.
    pub(crate) fn traceparent() -> Option<String> {
        None
    }

    /// No trace is recorded in a browser, so none is continued.
    pub(crate) fn sentry_trace(_: &str) -> Option<String> {
        None
    }

    /// A value of a measurement, which a browser never sends.
    #[expect(
        dead_code,
        reason = "a browser sends no measurements, so nothing reads them"
    )]
    pub(crate) enum Measure {
        Number(u64),
        Flag(bool),
        Word(String),
    }

    impl From<u64> for Measure {
        fn from(number: u64) -> Self {
            Self::Number(number)
        }
    }

    impl From<u32> for Measure {
        fn from(number: u32) -> Self {
            Self::Number(number.into())
        }
    }

    impl From<usize> for Measure {
        fn from(number: usize) -> Self {
            Self::Number(u64::try_from(number).unwrap_or(u64::MAX))
        }
    }

    impl From<Duration> for Measure {
        fn from(duration: Duration) -> Self {
            Self::Number(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        }
    }

    impl From<bool> for Measure {
        fn from(flag: bool) -> Self {
            Self::Flag(flag)
        }
    }

    impl From<&str> for Measure {
        fn from(word: &str) -> Self {
            Self::Word(word.to_owned())
        }
    }

    impl From<String> for Measure {
        fn from(word: String) -> Self {
            Self::Word(word)
        }
    }

    /// Measurements are not sent from a browser.
    pub(crate) fn measure(_: &'static str, _: &[(&'static str, Measure)]) {}

    /// The name of `value`'s enum variant, in snake case, as `herder-telemetry` names it.
    pub(crate) fn variant(value: &impl std::fmt::Debug) -> String {
        let text = format!("{value:?}");
        let mut name = String::new();
        for c in text.chars().take_while(char::is_ascii_alphanumeric) {
            if c.is_ascii_uppercase() && !name.is_empty() {
                name.push('_');
            }
            name.push(c.to_ascii_lowercase());
        }
        name
    }
}
