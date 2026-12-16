// The futures of theseus nest deeply, and the event loop awaits them. Without
// this, release builds stop with "queries overflow the depth limit".
#![recursion_limit = "256"]

// Hides the console window on Windows release builds.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod controller;
mod editor;
mod format;
mod login;
mod markdown;
mod modrinth_auth;
mod skins;
mod update;
mod view;

slint::include_modules!();

/// Release builds get their version from CI (format YY.MM.DD.N).
pub const VERSION: &str = match option_env!("ISL_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Identifier theseus uses to pick the data folder and the log folder.
pub const APP_ID: &str = "ISL";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Must run before any TLS connection is made.
    theseus::install_crypto_provider();
    let _logger = theseus::start_logger(APP_ID);
    tracing::info!("Starting ISL {VERSION}");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("isl-runtime")
        .build()?;

    let window = AppWindow::new()?;
    window.set_app_version(VERSION.into());

    window.on_exit_app(|| {
        let _ = slint::quit_event_loop();
    });
    window.on_minimize_app({
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                slint::ComponentHandle::window(&window).set_minimized(true);
            }
        }
    });

    let clock = slint::Timer::default();
    let tick = {
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                let now = chrono::Local::now().format("%-I:%M %p").to_string();
                window.set_clock(now.into());
            }
        }
    };
    tick();
    clock.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(1),
        tick,
    );

    let controller =
        controller::Controller::new(runtime.handle().clone(), window.as_weak());
    controller.attach(&window);
    controller.start();

    let updates =
        update::UpdateService::new(runtime.handle().clone(), window.as_weak());
    updates.attach(&window);
    updates.start();

    window.run()?;

    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    Ok(())
}
