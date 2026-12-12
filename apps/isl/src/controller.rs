//! Connects the Slint window to `theseus`, the Modrinth launcher core.
//!
//! Slint callbacks run on the UI thread, so each one hands its work to the
//! tokio runtime. Results go back to the UI thread through
//! `Weak::upgrade_in_event_loop`. The state the UI shows is kept in `Data`
//! and redrawn as a whole by `render`, which keeps every event handler tiny.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use slint::Weak;
use theseus::install::{InstallJobSnapshot, InstallJobStatus};
use theseus::prelude::{
    InstanceMetadata, MinecraftLoginFlow, instance, minecraft_auth, process,
};
use theseus::{AppEvent, EventState, InstancePayloadType, ProcessPayloadType, State};
use tokio::runtime::Handle;
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::view::{self, AccountData, InstanceData, Snapshot};
use crate::{APP_ID, AppWindow, format, login};

/// How many instances the Home page lists under "Jump back in".
const RECENT_LIMIT: usize = 6;

/// The parts of an instance the UI cares about.
#[derive(Clone, Debug)]
struct InstanceItem {
    id: String,
    name: String,
    detail: String,
    played_secs: u64,
    last_played: Option<DateTime<Utc>>,
    icon: Option<PathBuf>,
    /// theseus is still installing Minecraft or a modpack into it.
    installing: bool,
    /// theseus refuses to launch it (quarantined or blocked).
    blocked: bool,
}

impl InstanceItem {
    fn from_metadata(metadata: &InstanceMetadata) -> Self {
        let inst = &metadata.instance;
        let content = &metadata.applied_content_set;

        let loader = format::capitalize(content.loader.as_str());

        Self {
            id: inst.id.clone(),
            name: inst.name.clone(),
            detail: format!("{loader} {}", content.game_version),
            played_secs: inst.submitted_time_played
                .saturating_add(inst.recent_time_played),
            last_played: inst.last_played,
            icon: inst.icon_path.as_ref().map(PathBuf::from),
            installing: matches!(
                inst.install_stage.as_str(),
                "minecraft_installing" | "pack_installing"
            ),
            blocked: metadata.launch_blocked || metadata.quarantined,
        }
    }
}

/// Everything the UI shows, guarded by one mutex.
#[derive(Default)]
struct Data {
    instances: Vec<InstanceItem>,
    accounts: Vec<AccountData>,
    /// Instances with a live game process.
    running: HashSet<String>,
    /// Instances we asked to launch that have not started yet.
    launching: HashSet<String>,
    /// Install progress from 0.0 to 1.0 per instance.
    progress: HashMap<String, f32>,
}

impl Data {
    fn row_for(&self, item: &InstanceItem) -> InstanceData {
        let running = self.running.contains(&item.id);
        let busy = item.installing
            || self.launching.contains(&item.id)
            || self.progress.contains_key(&item.id);

        let state = if running {
            2
        } else if item.blocked {
            3
        } else if busy {
            1
        } else {
            0
        };

        InstanceData {
            id: item.id.clone(),
            name: item.name.clone(),
            detail: item.detail.clone(),
            played: format::played_label(item.played_secs, item.last_played),
            icon: item.icon.clone(),
            state,
            progress: self.progress.get(&item.id).copied().unwrap_or(0.0),
        }
    }
}

#[derive(Clone)]
pub struct Controller {
    rt: Handle,
    ui: Weak<AppWindow>,
    data: Arc<Mutex<Data>>,
    /// The Microsoft sign-in attempt that is waiting for its code.
    login_flow: Arc<tokio::sync::Mutex<Option<MinecraftLoginFlow>>>,
}

impl Controller {
    pub fn new(rt: Handle, ui: Weak<AppWindow>) -> Self {
        Self {
            rt,
            ui,
            data: Arc::new(Mutex::new(Data::default())),
            login_flow: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Hooks every UI callback up to the matching action.
    pub fn attach(&self, window: &AppWindow) {
        let this = self.clone();
        window.on_play(move |id| this.play(id.to_string()));

        let this = self.clone();
        window.on_stop(move |id| this.stop(id.to_string()));

        let this = self.clone();
        window.on_open_folder(move |id| this.open_folder(id.to_string()));

        let this = self.clone();
        window.on_login_start(move || this.login_start());

        let this = self.clone();
        window.on_login_submit(move |address| {
            this.login_submit(address.to_string());
        });

        let this = self.clone();
        window.on_login_cancel(move || this.login_cancel());

        let this = self.clone();
        window.on_login_open_browser(move || this.login_open_browser());

        let this = self.clone();
        window.on_account_select(move |id| {
            this.account_select(id.to_string());
        });

        let this = self.clone();
        window.on_account_remove(move |id| {
            this.account_remove(id.to_string());
        });
    }

    /// Starts theseus in the background. The window is already visible.
    pub fn start(&self) {
        let this = self.clone();
        self.rt.spawn(async move {
            if let Err(error) = this.boot().await {
                tracing::error!("Could not start the launcher: {error}");
                this.set_status(format!(
                    "Could not start the launcher: {error}"
                ));
            }
            this.set_starting(false);
        });
    }

    async fn boot(&self) -> theseus::Result<()> {
        // The event bus must exist before the state starts emitting events.
        let events = EventState::init().await?;
        let receiver = events.subscribe();
        tokio::spawn(self.clone().pump_events(receiver));

        State::init(APP_ID.to_string()).await?;

        match process::get_all().await {
            Ok(processes) => {
                let mut data = self.data();
                data.running
                    .extend(processes.into_iter().map(|p| p.instance_id));
            }
            Err(error) => {
                tracing::warn!("Could not list running games: {error}");
            }
        }

        self.reload_accounts().await;
        self.reload_instances().await;
        Ok(())
    }

    // ---------------------------------------------------------------- state

    fn data(&self) -> MutexGuard<'_, Data> {
        // A panic while holding the lock cannot leave `Data` half-written in a
        // way the UI cannot recover from, so a poisoned lock is still usable.
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn snapshot(&self) -> Snapshot {
        let data = self.data();

        let mut instances: Vec<InstanceData> = data
            .instances
            .iter()
            .map(|item| data.row_for(item))
            .collect();
        instances.sort_by_key(|row| row.name.to_lowercase());

        let mut played: Vec<&InstanceItem> = data
            .instances
            .iter()
            .filter(|item| item.last_played.is_some())
            .collect();
        played.sort_by(|a, b| b.last_played.cmp(&a.last_played));
        let recent = played
            .into_iter()
            .take(RECENT_LIMIT)
            .map(|item| data.row_for(item))
            .collect();

        let active = data
            .accounts
            .iter()
            .find(|account| account.active)
            .or_else(|| data.accounts.first());

        Snapshot {
            instances,
            recent,
            accounts: data.accounts.clone(),
            account_name: active
                .map(|account| account.name.clone())
                .unwrap_or_default(),
            signed_in: active.is_some(),
        }
    }

    /// Redraws the whole UI from the current state.
    fn render(&self) {
        let snapshot = self.snapshot();
        let _ = self
            .ui
            .upgrade_in_event_loop(move |ui| view::apply(&ui, snapshot));
    }

    fn set_status(&self, message: impl Into<String>) {
        let message = message.into();
        let _ = self
            .ui
            .upgrade_in_event_loop(move |ui| ui.set_status_text(message.into()));
    }

    fn set_starting(&self, starting: bool) {
        let _ = self
            .ui
            .upgrade_in_event_loop(move |ui| ui.set_starting(starting));
    }

    fn set_login(&self, step: i32, error: &str) {
        let error = error.to_string();
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            ui.set_login_step(step);
            ui.set_login_error(error.into());
        });
    }

    async fn reload_instances(&self) {
        match instance::list().await {
            Ok(list) => {
                let items: Vec<InstanceItem> =
                    list.iter().map(InstanceItem::from_metadata).collect();
                self.data().instances = items;
            }
            Err(error) => {
                tracing::warn!("Could not load instances: {error}");
                self.set_status(format!("Could not load instances: {error}"));
            }
        }
        self.render();
    }

    async fn reload_accounts(&self) {
        match minecraft_auth::users().await {
            Ok(users) => {
                let mut accounts: Vec<AccountData> = users
                    .iter()
                    .map(|credentials| AccountData {
                        id: credentials.offline_profile.id.to_string(),
                        name: credentials.offline_profile.name.clone(),
                        active: credentials.active,
                    })
                    .collect();
                accounts.sort_by_key(|account| account.name.to_lowercase());
                self.data().accounts = accounts;
            }
            Err(error) => {
                tracing::warn!("Could not load accounts: {error}");
                self.set_status(format!("Could not load accounts: {error}"));
            }
        }
        self.render();
    }

    // --------------------------------------------------------------- events

    async fn pump_events(self, mut receiver: Receiver<AppEvent>) {
        loop {
            match receiver.recv().await {
                Ok(event) => self.handle_event(event).await,
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!("Missed {skipped} events, reloading");
                    self.reload_instances().await;
                }
                Err(RecvError::Closed) => break,
            }
        }
    }

    async fn handle_event(&self, event: AppEvent) {
        match event {
            AppEvent::Process(payload) => {
                {
                    let mut data = self.data();
                    match payload.event {
                        ProcessPayloadType::Launched => {
                            data.launching.remove(&payload.instance_id);
                            data.running.insert(payload.instance_id);
                        }
                        ProcessPayloadType::Finished => {
                            data.running.remove(&payload.instance_id);
                        }
                    }
                }
                self.render();
            }
            AppEvent::Instance(payload) => match payload.event {
                InstancePayloadType::Created
                | InstancePayloadType::Edited
                | InstancePayloadType::Removed
                | InstancePayloadType::Synced => self.reload_instances().await,
                _ => {}
            },
            AppEvent::InstallJob(job) => self.on_install_job(&job).await,
            AppEvent::Warning(warning) => self.set_status(warning.message),
            _ => {}
        }
    }

    async fn on_install_job(&self, job: &InstallJobSnapshot) {
        let Some(instance_id) = job.instance_id.clone() else {
            return;
        };

        let (changed, finished) = {
            let mut data = self.data();
            match job.status {
                InstallJobStatus::Queued | InstallJobStatus::Running => {
                    let fraction = job
                        .progress
                        .as_ref()
                        .filter(|progress| progress.total > 0)
                        .map_or(0.0, |progress| {
                            (progress.current as f64 / progress.total as f64)
                                .clamp(0.0, 1.0) as f32
                        });
                    let previous = data.progress.insert(instance_id, fraction);
                    // Redrawing for every tiny step would be wasteful.
                    let moved = previous
                        .is_none_or(|before| (before - fraction).abs() >= 0.01);
                    (moved, false)
                }
                _ => {
                    let removed = data.progress.remove(&instance_id).is_some();
                    (removed, true)
                }
            }
        };

        if finished {
            // The install stage of the instance changed, so load it again.
            self.reload_instances().await;
        } else if changed {
            self.render();
        }
    }

    // -------------------------------------------------------------- actions

    fn play(&self, id: String) {
        let this = self.clone();
        self.rt.spawn(async move {
            this.set_status("");
            this.data().launching.insert(id.clone());
            this.render();

            let result =
                instance::run(&id, instance::QuickPlayType::None).await;

            match result {
                Ok(launched) => {
                    let mut data = this.data();
                    data.launching.remove(&id);
                    data.running.insert(launched.instance_id);
                }
                Err(error) => {
                    this.data().launching.remove(&id);
                    tracing::warn!("Could not launch {id}: {error}");
                    this.set_status(format!("Could not launch: {error}"));
                }
            }
            this.render();
        });
    }

    fn stop(&self, id: String) {
        let this = self.clone();
        self.rt.spawn(async move {
            if let Err(error) = instance::kill(&id).await {
                tracing::warn!("Could not stop {id}: {error}");
                this.set_status(format!("Could not stop the game: {error}"));
            }
        });
    }

    fn open_folder(&self, id: String) {
        let this = self.clone();
        self.rt.spawn(async move {
            match instance::get_full_path(&id).await {
                Ok(path) => {
                    if let Err(error) = open::that_detached(&path) {
                        this.set_status(format!(
                            "Could not open the folder: {error}"
                        ));
                    }
                }
                Err(error) => {
                    this.set_status(format!(
                        "Could not find the instance folder: {error}"
                    ));
                }
            }
        });
    }

    fn account_select(&self, id: String) {
        let this = self.clone();
        self.rt.spawn(async move {
            match Uuid::parse_str(&id) {
                Ok(uuid) => {
                    if let Err(error) =
                        minecraft_auth::set_default_user(uuid).await
                    {
                        this.set_status(format!(
                            "Could not change the default account: {error}"
                        ));
                    }
                }
                Err(error) => {
                    this.set_status(format!("Invalid account id: {error}"));
                }
            }
            this.reload_accounts().await;
        });
    }

    fn account_remove(&self, id: String) {
        let this = self.clone();
        self.rt.spawn(async move {
            match Uuid::parse_str(&id) {
                Ok(uuid) => {
                    if let Err(error) = minecraft_auth::remove_user(uuid).await
                    {
                        this.set_status(format!(
                            "Could not remove the account: {error}"
                        ));
                    }
                }
                Err(error) => {
                    this.set_status(format!("Invalid account id: {error}"));
                }
            }
            this.reload_accounts().await;
        });
    }

    // ------------------------------------------------------- Microsoft login

    fn login_start(&self) {
        self.set_login(1, "");
        let this = self.clone();
        self.rt.spawn(async move {
            this.begin_login_and_open().await;
        });
    }

    /// Asks Modrinth's auth service for a sign-in address and opens it.
    async fn begin_login_and_open(&self) {
        match minecraft_auth::begin_login().await {
            Ok(flow) => {
                let address = flow.auth_request_uri.clone();
                *self.login_flow.lock().await = Some(flow);
                self.set_login(1, "");

                if let Err(error) = open::that_detached(&address) {
                    self.set_login(
                        1,
                        &format!(
                            "Could not open your browser ({error}). \
                             Open this address yourself: {address}"
                        ),
                    );
                }
            }
            Err(error) => {
                tracing::warn!("Could not start sign-in: {error}");
                self.set_login(1, &format!("Could not start sign-in: {error}"));
            }
        }
    }

    fn login_open_browser(&self) {
        let this = self.clone();
        self.rt.spawn(async move {
            let address = this
                .login_flow
                .lock()
                .await
                .as_ref()
                .map(|flow| flow.auth_request_uri.clone());

            match address {
                Some(address) => {
                    if let Err(error) = open::that_detached(&address) {
                        this.set_login(
                            1,
                            &format!("Could not open your browser: {error}"),
                        );
                    }
                }
                // The previous attempt was used up, start a fresh one.
                None => this.begin_login_and_open().await,
            }
        });
    }

    fn login_submit(&self, address: String) {
        let this = self.clone();
        self.rt.spawn(async move {
            let Some(code) = login::extract_code(&address) else {
                this.set_login(
                    1,
                    "That is not the address Microsoft sent you to. It must \
                     start with https://login.live.com/oauth20_desktop.srf?code=",
                );
                return;
            };

            let flow = this.login_flow.lock().await.take();
            let Some(flow) = flow else {
                this.set_login(
                    1,
                    "This sign-in attempt expired. Press \"Open browser \
                     again\" and sign in once more.",
                );
                return;
            };

            this.set_login(2, "");
            match minecraft_auth::finish_login(&code, flow).await {
                Ok(_) => {
                    this.set_login(0, "");
                    this.reload_accounts().await;
                }
                Err(error) => {
                    tracing::warn!("Sign-in failed: {error}");
                    this.set_login(
                        1,
                        &format!(
                            "Sign-in failed: {error}. Press \"Open browser \
                             again\" to try once more."
                        ),
                    );
                }
            }
        });
    }

    fn login_cancel(&self) {
        self.set_login(0, "");
        let this = self.clone();
        self.rt.spawn(async move {
            *this.login_flow.lock().await = None;
        });
    }
}
