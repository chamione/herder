//! The web app's entry point, which `trunk` builds into the page.

fn main() {
    #[cfg(target_arch = "wasm32")]
    herder_web::start();
}
