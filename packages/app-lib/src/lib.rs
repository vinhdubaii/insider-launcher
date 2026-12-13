/*!
# Theseus

Theseus is a library which provides utilities for launching minecraft, creating Modrinth mod packs,
and launching Modrinth mod packs
*/
#![warn(unused_import_braces)]
#![deny(unused_must_use)]

#[macro_use]
mod util;

mod api;
mod error;
mod event;
pub mod install;
mod launcher;
mod logger;
mod state;

pub use api::*;
pub use error::*;
#[cfg(feature = "export-ts")]
pub use event::export_app_event_bindings;
pub use event::{
    AppEvent, EventState, InstancePayload, InstancePayloadType, LoadingBar,
    LoadingBarType, LoadingPayload, ProcessPayload, ProcessPayloadType,
    WarningPayload, emit::emit_loading, emit::emit_warning, emit::init_loading,
};
pub use logger::start_logger;
pub use state::State;
pub use util::fetch::DownloadReason;

/// Installs `ring` as the process-wide rustls crypto provider.
///
/// Must be called before any TLS connection is made: reqwest is built with
/// `rustls-no-provider` and the friends socket relies on the process default.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// How this launcher introduces itself to Modrinth and other services.
///
/// ISL is not the Modrinth app, so it must not use the Modrinth app's name or
/// support address: Modrinth counts requests by this name.
pub fn launcher_user_agent() -> String {
    const VERSION: &str = match option_env!("ISL_VERSION") {
        Some(version) => version,
        None => env!("CARGO_PKG_VERSION"),
    };

    format!(
        "ISL/{VERSION} ({}; https://github.com/vinhdubaii/insider-launcher)",
        std::env::consts::OS
    )
}
