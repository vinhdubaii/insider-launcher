//! Connects the Slint window to `theseus`, the Modrinth launcher core.
//!
//! Slint callbacks run on the UI thread, so each one hands its work to the
//! tokio runtime. Results go back to the UI thread through
//! `Weak::upgrade_in_event_loop`. The state the UI shows is kept in `Data`
//! and redrawn as a whole by `render`, which keeps every event handler tiny.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, anyhow};
use chrono::{DateTime, Utc};
use minecraft_meta_manifest::minecraft::VersionType;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use theseus::install::{InstallJobSnapshot, InstallJobStatus};
use theseus::instance::InstallProjectWithDependenciesRequest;
use theseus::logs::LogType;
use theseus::minecraft_skins::{Cape, Skin, SkinSource};
use theseus::pack::install_from::CreatePackLocation;
use theseus::server_address::ServerAddress;
use theseus::worlds::{SingleplayerGameMode, WorldDetails};
use theseus::prelude::{
    AccountType, ContentItem, ContentType, EditInstance, ElyByLogin,
    InstanceLink, InstanceMetadata, MinecraftLoginFlow, MinecraftSkinVariant,
    ModLoader,
    ProjectType, ResolutionPreferences, instance, minecraft_auth, process,
};
use theseus::{
    AppEvent, EventState, InstancePayloadType, ProcessPayloadType, State,
};
use tokio::runtime::Handle;
use tokio::sync::broadcast::Receiver;
use tokio::sync::{Semaphore, oneshot};
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::markdown::{self, Block};
use crate::modrinth_auth::{self, AuthSeal};
use crate::editor::{self, Canvas};
use crate::skins;
use crate::view::{
    self, AccountData, Bitmap, BrowseData, CapeData, ContentData, DocData,
    InstanceData,
    InstancePage, LogData, ProjectData, ShotData, SkinData, SkinsPage,
    Snapshot, VersionData, WorldData,
};
use crate::{APP_ID, AppWindow, Prefs, VERSION, format, login};

/// How many instances the Home page lists under "Jump back in".
const RECENT_LIMIT: usize = 6;

/// The parts of an instance the UI cares about.
#[derive(Clone, Debug)]
struct InstanceItem {
    id: String,
    name: String,
    detail: String,
    game_version: String,
    loader: String,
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
            game_version: content.game_version.clone(),
            loader: content.loader.as_str().to_string(),
            played_secs: inst
                .submitted_time_played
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

/// Everything the Settings page edits, as the page holds it.
#[derive(Clone, Debug)]
struct SettingsForm {
    theme: i32,
    default_page: i32,
    show_play_time: bool,
    show_jump_in: bool,
    show_skins: bool,
    show_worlds_tab: bool,
    show_screenshots_tab: bool,
    memory: String,
    java_args: String,
    env_vars: String,
    fullscreen: bool,
    width: String,
    height: String,
    hide_on_start: bool,
    refocus: bool,
    pre_launch: String,
    wrapper: String,
    post_exit: String,
    downloads: String,
    writes: String,
    telemetry: bool,
    discord_rpc: bool,
}

impl SettingsForm {
    /// What theseus stores, in the shape of the page.
    fn from_settings(settings: &theseus::settings::Settings) -> Self {
        use theseus::prelude::{DefaultPage, Theme};

        Self {
            theme: match settings.theme {
                Theme::Light => 1,
                Theme::Oled => 2,
                _ => 0,
            },
            default_page: match settings.default_page {
                DefaultPage::Home => 0,
                DefaultPage::Library => 1,
            },
            show_play_time: settings.show_play_time,
            show_jump_in: settings.show_jump_in,
            show_skins: settings.show_skin_selector_in_sidebar,
            show_worlds_tab: settings.show_worlds_tab_in_instances,
            show_screenshots_tab: settings.show_screenshots_tab_in_instances,
            memory: settings.memory.maximum.to_string(),
            java_args: settings.extra_launch_args.join(" "),
            env_vars: format::join_env_vars(&settings.custom_env_vars),
            fullscreen: settings.force_fullscreen,
            width: settings.game_resolution.0.to_string(),
            height: settings.game_resolution.1.to_string(),
            hide_on_start: settings.hide_on_process_start,
            refocus: settings.refocus_on_game_close,
            pre_launch: settings.hooks.pre_launch.clone().unwrap_or_default(),
            wrapper: settings.hooks.wrapper.clone().unwrap_or_default(),
            post_exit: settings.hooks.post_exit.clone().unwrap_or_default(),
            downloads: settings.max_concurrent_downloads.to_string(),
            writes: settings.max_concurrent_writes.to_string(),
            telemetry: settings.telemetry,
            discord_rpc: settings.discord_rpc,
        }
    }

    /// Puts the values on the page. Must run on the UI thread.
    fn write(&self, ui: &AppWindow) {
        let prefs = ui.global::<Prefs>();
        prefs.set_theme(self.theme);
        prefs.set_default_page(self.default_page);
        prefs.set_show_play_time(self.show_play_time);
        prefs.set_show_jump_in(self.show_jump_in);
        prefs.set_show_skins(self.show_skins);
        prefs.set_show_worlds_tab(self.show_worlds_tab);
        prefs.set_show_screenshots_tab(self.show_screenshots_tab);
        prefs.set_memory(self.memory.clone().into());
        prefs.set_java_args(self.java_args.clone().into());
        prefs.set_env_vars(self.env_vars.clone().into());
        prefs.set_fullscreen(self.fullscreen);
        prefs.set_width(self.width.clone().into());
        prefs.set_height(self.height.clone().into());
        prefs.set_hide_on_start(self.hide_on_start);
        prefs.set_refocus(self.refocus);
        prefs.set_pre_launch(self.pre_launch.clone().into());
        prefs.set_wrapper(self.wrapper.clone().into());
        prefs.set_post_exit(self.post_exit.clone().into());
        prefs.set_downloads(self.downloads.clone().into());
        prefs.set_writes(self.writes.clone().into());
        prefs.set_telemetry(self.telemetry);
        prefs.set_discord_rpc(self.discord_rpc);
    }

    /// Reads the values from the page. Must run on the UI thread.
    fn read(ui: &AppWindow) -> Self {
        let prefs = ui.global::<Prefs>();
        Self {
            theme: prefs.get_theme(),
            default_page: prefs.get_default_page(),
            show_play_time: prefs.get_show_play_time(),
            show_jump_in: prefs.get_show_jump_in(),
            show_skins: prefs.get_show_skins(),
            show_worlds_tab: prefs.get_show_worlds_tab(),
            show_screenshots_tab: prefs.get_show_screenshots_tab(),
            memory: prefs.get_memory().to_string(),
            java_args: prefs.get_java_args().to_string(),
            env_vars: prefs.get_env_vars().to_string(),
            fullscreen: prefs.get_fullscreen(),
            width: prefs.get_width().to_string(),
            height: prefs.get_height().to_string(),
            hide_on_start: prefs.get_hide_on_start(),
            refocus: prefs.get_refocus(),
            pre_launch: prefs.get_pre_launch().to_string(),
            wrapper: prefs.get_wrapper().to_string(),
            post_exit: prefs.get_post_exit().to_string(),
            downloads: prefs.get_downloads().to_string(),
            writes: prefs.get_writes().to_string(),
            telemetry: prefs.get_telemetry(),
            discord_rpc: prefs.get_discord_rpc(),
        }
    }

    /// The numbers of the form, or what is wrong with them.
    fn numbers(&self) -> Result<(u32, usize, usize, u16, u16), String> {
        let memory = self
            .memory
            .trim()
            .parse::<u32>()
            .map_err(|_| "Memory must be a number of MB.".to_string())?;
        if !(512..=65_536).contains(&memory) {
            return Err("Memory must be between 512 and 65536 MB.".to_string());
        }
        let downloads = self
            .downloads
            .trim()
            .parse::<usize>()
            .map_err(|_| "Parallel downloads must be a number.".to_string())?;
        if !(1..=32).contains(&downloads) {
            return Err("Parallel downloads must be between 1 and 32.".to_string());
        }
        let writes = self
            .writes
            .trim()
            .parse::<usize>()
            .map_err(|_| "Parallel disk writes must be a number.".to_string())?;
        if !(1..=32).contains(&writes) {
            return Err("Parallel disk writes must be between 1 and 32.".to_string());
        }
        let size = |text: &str, name: &str| {
            text.trim()
                .parse::<u16>()
                .ok()
                .filter(|value| (100..=10_000).contains(value))
                .ok_or_else(|| {
                    format!("The window {name} must be between 100 and 10000.")
                })
        };
        let width = size(&self.width, "width")?;
        let height = size(&self.height, "height")?;
        Ok((memory, downloads, writes, width, height))
    }

    /// Says what is wrong with the form, if anything.
    fn check(&self) -> Result<(), String> {
        self.numbers().map(|_| ())
    }

    /// Copies the form into theseus settings. Call [`Self::check`] first.
    fn apply(&self, settings: &mut theseus::settings::Settings) {
        use theseus::prelude::{DefaultPage, Hooks, Theme, WindowSize};

        let Ok((memory, downloads, writes, width, height)) = self.numbers()
        else {
            return;
        };

        settings.theme = match self.theme {
            1 => Theme::Light,
            2 => Theme::Oled,
            _ => Theme::Dark,
        };
        settings.default_page = if self.default_page == 1 {
            DefaultPage::Library
        } else {
            DefaultPage::Home
        };
        settings.show_play_time = self.show_play_time;
        settings.show_jump_in = self.show_jump_in;
        settings.show_skin_selector_in_sidebar = self.show_skins;
        settings.show_worlds_tab_in_instances = self.show_worlds_tab;
        settings.show_screenshots_tab_in_instances = self.show_screenshots_tab;

        settings.memory.maximum = memory;
        settings.extra_launch_args = self
            .java_args
            .split_whitespace()
            .map(str::to_string)
            .collect();
        settings.custom_env_vars = format::parse_env_vars(&self.env_vars);
        settings.force_fullscreen = self.fullscreen;
        settings.game_resolution = WindowSize(width, height);
        settings.hide_on_process_start = self.hide_on_start;
        settings.refocus_on_game_close = self.refocus;
        settings.hooks = Hooks {
            pre_launch: format::optional_text(&self.pre_launch),
            wrapper: format::optional_text(&self.wrapper),
            post_exit: format::optional_text(&self.post_exit),
        };

        settings.max_concurrent_downloads = downloads;
        settings.max_concurrent_writes = writes;
        settings.telemetry = self.telemetry;
        settings.discord_rpc = self.discord_rpc;
        // ISL shows no ads.
        settings.personalized_ads = false;
    }
}

/// One search result from Modrinth.
#[derive(Clone, Debug)]
struct BrowseItem {
    id: String,
    name: String,
    summary: String,
    author: String,
    downloads: i64,
    icon_url: Option<String>,
    /// Downloaded copy of the icon, filled in after the search shows up.
    icon: Option<PathBuf>,
    /// Latest version, which is what gets installed for a modpack.
    version_id: Option<String>,
}

impl BrowseItem {
    fn from_hit(hit: &serde_json::Value) -> Option<Self> {
        let text = |key: &str| {
            hit.get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        };

        Some(Self {
            id: text("project_id")?,
            name: text("name")?,
            summary: text("summary").unwrap_or_default(),
            author: text("author").unwrap_or_default(),
            downloads: hit
                .get("downloads")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0),
            icon_url: text("icon_url").filter(|url| !url.is_empty()),
            icon: None,
            version_id: text("version_id"),
        })
    }
}

/// A project waiting for the user to pick the instance it goes into.
#[derive(Clone, Debug)]
struct PendingInstall {
    project_id: String,
    /// A version picked by the user, `None` lets theseus choose.
    version_id: Option<String>,
    /// Browse tab of the project (see `format::project_type`).
    kind: i32,
}

/// The project page, with what is needed to install from it.
#[derive(Clone, Debug, Default)]
struct ProjectState {
    view: ProjectData,
    icon_url: Option<String>,
    /// Address of the picture of each block, in the order of `view.blocks`.
    image_urls: Vec<Option<String>>,
    /// Newest version, installed by the modpack button.
    latest_version: Option<String>,
}

/// A skin of the signed-in account, with the original for equipping it.
#[derive(Clone, Debug)]
struct SkinItem {
    skin: Skin,
    /// Identifies the skin on the page, built from its texture and model.
    key: String,
    name: String,
    slim: bool,
    custom: bool,
    equipped: bool,
}

/// A cape of the signed-in account.
#[derive(Clone, Debug)]
struct CapeItem {
    cape: Cape,
    id: String,
    name: String,
    equipped: bool,
}

/// The skin being drawn in the editor.
struct EditorSession {
    canvas: Canvas,
    slim: bool,
    /// Where the pencil was a moment ago, to join it to the next spot.
    last: Option<(usize, usize)>,
}

/// A skin picture the user picked, waiting for the model to be chosen.
#[derive(Clone, Debug)]
struct PendingSkin {
    bytes: Vec<u8>,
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
    /// Newest release, used when the version box was left empty.
    latest_release: String,
    browse: Vec<BrowseItem>,
    /// Which tab the current results belong to (see `format::project_type`).
    browse_kind: i32,
    pending_install: Option<PendingInstall>,
    project: ProjectState,
    /// The instance whose page is open.
    current_instance: Option<String>,
    instance_content: Vec<ContentData>,
    instance_logs: Vec<LogData>,
    instance_worlds: Vec<WorldData>,
    instance_shots: Vec<ShotData>,
    log_text: String,
    instance_busy: bool,
    instance_error: String,
    skins: Vec<SkinItem>,
    /// Finished previews by `SkinItem::key`.
    skin_previews: HashMap<String, Arc<Bitmap>>,
    capes: Vec<CapeItem>,
    cape_previews: HashMap<String, Arc<Bitmap>>,
    editor: Option<EditorSession>,
    skins_busy: bool,
    skins_message: String,
    pending_skin: Option<PendingSkin>,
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
    /// Bumped when the Ely.by dialog opens or closes, so that a late answer
    /// from an abandoned sign-in cannot reopen it.
    ely_attempt: Arc<AtomicU64>,
    /// Bumped by every search, so slow answers of old searches are dropped.
    browse_seq: Arc<AtomicU64>,
    /// Same idea for the project page.
    project_seq: Arc<AtomicU64>,
    /// Stops the Modrinth sign-in that is waiting for the browser.
    mr_cancel: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    http: reqwest::Client,
}

impl Controller {
    pub fn new(rt: Handle, ui: Weak<AppWindow>) -> Self {
        Self {
            rt,
            ui,
            data: Arc::new(Mutex::new(Data::default())),
            login_flow: Arc::new(tokio::sync::Mutex::new(None)),
            ely_attempt: Arc::new(AtomicU64::new(0)),
            browse_seq: Arc::new(AtomicU64::new(0)),
            project_seq: Arc::new(AtomicU64::new(0)),
            mr_cancel: Arc::new(Mutex::new(None)),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .user_agent(format!("ISL/{VERSION}"))
                .build()
                .unwrap_or_default(),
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
        window.on_browse_search(move |query, kind, page| {
            this.browse_search(
                query.to_string(),
                kind,
                u32::try_from(page).unwrap_or(1).max(1),
            );
        });

        let this = self.clone();
        window.on_browse_install(move |id| this.browse_install(id.to_string()));

        let this = self.clone();
        window.on_settings_save(move || this.settings_save());

        let this = self.clone();
        window.on_modrinth_sign_in(move || this.modrinth_sign_in());

        let this = self.clone();
        window.on_modrinth_cancel(move || this.modrinth_cancel());

        let this = self.clone();
        window.on_modrinth_sign_out(move || this.modrinth_sign_out());

        let this = self.clone();
        window.on_open_data_folder(move || this.open_data_folder());

        let this = self.clone();
        window.on_instance_open(move |id| this.instance_open(id.to_string()));

        let this = self.clone();
        window.on_instance_toggle(move |path| {
            this.instance_toggle(path.to_string());
        });

        let this = self.clone();
        window.on_instance_remove(move |path| {
            this.instance_remove(path.to_string());
        });

        let this = self.clone();
        window.on_instance_update(move |path| {
            this.instance_update(path.to_string());
        });

        let this = self.clone();
        window.on_instance_update_all(move || this.instance_update_all());

        let this = self.clone();
        window.on_instance_play_world(move |id, server| {
            this.instance_play_world(id.to_string(), server);
        });

        let this = self.clone();
        window.on_instance_open_shot(move |path| {
            this.instance_open_shot(path.to_string());
        });

        let this = self.clone();
        window.on_instance_delete_shot(move |path| {
            this.instance_delete_shot(path.to_string());
        });

        let this = self.clone();
        window.on_instance_open_shots_folder(move || {
            this.instance_open_shots_folder();
        });

        let this = self.clone();
        window.on_instance_export(move |name, version, description| {
            this.instance_export(
                name.to_string(),
                version.to_string(),
                description.to_string(),
            );
        });

        let this = self.clone();
        window.on_cape_equip(move |id| this.cape_equip(id.to_string()));

        let this = self.clone();
        window.on_editor_new(move || this.editor_new());

        let this = self.clone();
        window.on_editor_open(move |key| this.editor_open(key.to_string()));

        let this = self.clone();
        window.on_editor_pointer(move |x, y, phase, tool, color| {
            this.editor_pointer(x, y, phase, tool, color);
        });

        let this = self.clone();
        window.on_editor_undo(move || this.editor_undo(false));

        let this = self.clone();
        window.on_editor_redo(move || this.editor_undo(true));

        let this = self.clone();
        window.on_editor_hex(move |text| this.editor_hex(text.as_str()));

        let this = self.clone();
        window.on_editor_slim_changed(move |slim| this.editor_slim(slim));

        let this = self.clone();
        window.on_editor_save(move || this.editor_save());

        let this = self.clone();
        window.on_editor_export(move || this.editor_export());

        let this = self.clone();
        window.on_skins_open(move || this.skins_open());

        let this = self.clone();
        window.on_skin_add(move || this.skin_add());

        let this = self.clone();
        window.on_skin_add_submit(move |slim| this.skin_add_submit(slim));

        let this = self.clone();
        window.on_skin_add_cancel(move || this.skin_add_cancel());

        let this = self.clone();
        window.on_skin_equip(move |key| this.skin_equip(key.to_string()));

        let this = self.clone();
        window.on_skin_remove(move |key| this.skin_remove(key.to_string()));

        let this = self.clone();
        window.on_instance_select_log(move |name, crash| {
            this.instance_select_log(name.to_string(), crash);
        });

        let this = self.clone();
        window.on_instance_rename(move |name| {
            this.instance_rename(name.to_string());
        });

        let this = self.clone();
        window.on_instance_delete(move || this.instance_delete());

        let this = self.clone();
        window.on_project_open(move |id| this.project_open(id.to_string()));

        let this = self.clone();
        window.on_project_install(move |version| {
            this.project_install(version.to_string());
        });

        let this = self.clone();
        window.on_open_link(move |url| this.open_link(url.as_str()));

        let this = self.clone();
        window.on_pick_choose(move |id| this.pick_choose(id.to_string()));

        let this = self.clone();
        window.on_pick_cancel(move || this.pick_cancel());

        let this = self.clone();
        window.on_create_start(move || this.create_start());

        let this = self.clone();
        window.on_create_submit(move |name, version, loader| {
            this.create_submit(
                name.to_string(),
                version.to_string(),
                loader.to_string(),
            );
        });

        let this = self.clone();
        window.on_create_cancel(move || this.set_create(false, "", false));

        let this = self.clone();
        window.on_import_pack(move || this.import_pack());

        let this = self.clone();
        window.on_ely_start(move || this.ely_start());

        let this = self.clone();
        window.on_ely_submit(move |username, password, code| {
            this.ely_submit(
                username.to_string(),
                password.to_string(),
                code.to_string(),
            );
        });

        let this = self.clone();
        window.on_ely_cancel(move || this.ely_cancel());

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
        self.reload_settings().await;

        // This asks the Modrinth server, which must not hold up the start.
        let this = self.clone();
        tokio::spawn(async move {
            this.reload_modrinth_account().await;
        });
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

        let browse = data
            .browse
            .iter()
            .map(|item| BrowseData {
                id: item.id.clone(),
                name: item.name.clone(),
                summary: item.summary.clone(),
                author: item.author.clone(),
                downloads: format::compact_count(item.downloads),
                icon: item.icon.clone(),
            })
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
            browse,
            skins: SkinsPage {
                supported: active
                    .is_some_and(|account| account.provider == "Microsoft"),
                busy: data.skins_busy,
                message: data.skins_message.clone(),
                capes: data
                    .capes
                    .iter()
                    .map(|item| CapeData {
                        id: item.id.clone(),
                        name: item.name.clone(),
                        equipped: item.equipped,
                        preview: data.cape_previews.get(&item.id).cloned(),
                    })
                    .collect(),
                items: data
                    .skins
                    .iter()
                    .map(|item| SkinData {
                        key: item.key.clone(),
                        name: item.name.clone(),
                        detail: if item.slim {
                            "Slim model".to_string()
                        } else {
                            "Classic model".to_string()
                        },
                        equipped: item.equipped,
                        custom: item.custom,
                        preview: data.skin_previews.get(&item.key).cloned(),
                    })
                    .collect(),
            },
            project: data.project.view.clone(),
            instance_page: InstancePage {
                info: data
                    .current_instance
                    .as_ref()
                    .and_then(|id| {
                        data.instances.iter().find(|item| item.id == *id)
                    })
                    .map(|item| data.row_for(item)),
                content: data.instance_content.clone(),
                logs: data.instance_logs.clone(),
                worlds: data.instance_worlds.clone(),
                shots: data.instance_shots.clone(),
                log_text: data.log_text.clone(),
                busy: data.instance_busy,
                error: data.instance_error.clone(),
            },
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
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            ui.set_status_text(message.into())
        });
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

    /// `needs_code` of `None` leaves the two-factor field as it is.
    fn set_ely_login(&self, step: i32, error: &str, needs_code: Option<bool>) {
        let error = error.to_string();
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            ui.set_ely_step(step);
            ui.set_ely_error(error.into());
            if let Some(needs_code) = needs_code {
                ui.set_ely_needs_code(needs_code);
            }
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
                        provider: match credentials.account_type {
                            AccountType::Microsoft => "Microsoft",
                            AccountType::ElyBy => "Ely.by",
                        },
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
                // Boxed so the size of this loop does not include every future
                // an event can lead to.
                Ok(event) => Box::pin(self.handle_event(event)).await,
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
                let launched =
                    matches!(payload.event, ProcessPayloadType::Launched);
                let finished =
                    matches!(payload.event, ProcessPayloadType::Finished);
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
                if launched {
                    self.on_game_started().await;
                } else if finished {
                    self.on_game_stopped().await;
                }
            }
            AppEvent::Instance(payload) => {
                let id = payload.instance_id;
                let content_changed = matches!(
                    payload.event,
                    InstancePayloadType::Edited
                        | InstancePayloadType::ContentInstallFinished { .. }
                );

                match payload.event {
                    InstancePayloadType::Created
                    | InstancePayloadType::Edited
                    | InstancePayloadType::Removed
                    | InstancePayloadType::Synced => {
                        self.reload_instances().await;
                    }
                    InstancePayloadType::ContentInstallFinished { .. } => {
                        self.set_status("Installed.");
                    }
                    InstancePayloadType::ContentInstallFailed {
                        message, ..
                    } => self.set_status(format!("Install failed: {message}")),
                    _ => {}
                }

                // Keep the open instance page up to date.
                if content_changed && self.is_current(&id) {
                    self.reload_content(&id).await;
                }
            }
            AppEvent::InstallJob(job) => self.on_install_job(&job).await,
            AppEvent::Warning(warning) => self.set_status(warning.message),
            _ => {}
        }
    }

    async fn on_install_job(&self, job: &InstallJobSnapshot) {
        // A failed install of a brand new instance has no id to show it on, so
        // report it in the status bar.
        if matches!(job.status, InstallJobStatus::Failed) {
            let reason = job
                .error
                .as_ref()
                .map_or("unknown error", |error| error.message.as_str());
            self.set_status(format!("Install failed: {reason}"));
        } else if matches!(job.status, InstallJobStatus::Succeeded) {
            self.set_status("");
        }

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
                                .clamp(0.0, 1.0)
                                as f32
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
        self.launch(id, instance::QuickPlayType::None);
    }

    /// Starts the game, straight into a world or server when asked to.
    fn launch(&self, id: String, quick_play: instance::QuickPlayType) {
        let this = self.clone();
        self.rt.spawn(async move {
            this.set_status("");
            this.data().launching.insert(id.clone());
            this.render();

            let result = instance::run(&id, quick_play).await;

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

    // ------------------------------------------------------------- browse

    fn set_browse_busy(&self, busy: bool) {
        let _ = self
            .ui
            .upgrade_in_event_loop(move |ui| ui.set_browse_busy(busy));
    }

    fn set_pick(&self, open: bool) {
        let _ = self.ui.upgrade_in_event_loop(move |ui| ui.set_pick_open(open));
    }

    /// Shows which page of the results is open and how many there are.
    fn set_browse_pages(&self, page: u32, pages: u32) {
        let items = format::pager_items(page, pages);
        let page = i32::try_from(page).unwrap_or(1);
        let pages = i32::try_from(pages).unwrap_or(1);
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            ui.set_browse_page(page);
            ui.set_browse_pages(pages);
            ui.set_browse_pager(ModelRc::new(VecModel::from(items)));
        });
    }

    fn browse_search(&self, query: String, kind: i32, page: u32) {
        let seq = self.browse_seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.set_browse_busy(true);

        let this = self.clone();
        self.rt.spawn(async move {
            this.run_search(&query, kind, page, seq).await;
        });
    }

    async fn run_search(&self, query: &str, kind: i32, page: u32, seq: u64) {
        let key = format::search_key(query, kind, page);
        let result = theseus::cache::get_search_results_v3(&key, None).await;

        // A newer search started while this one was loading.
        if self.browse_seq.load(Ordering::SeqCst) != seq {
            return;
        }

        match result {
            Ok(found) => {
                // Modrinth says how many results exist, which gives the
                // number of pages for the page bar.
                let pages = found.as_ref().map_or(1, |found| {
                    format::page_count(
                        found.result.total_hits,
                        format::SEARCH_PAGE_SIZE,
                    )
                });
                let items: Vec<BrowseItem> = found
                    .map(|found| {
                        found
                            .result
                            .hits
                            .iter()
                            .filter_map(BrowseItem::from_hit)
                            .collect()
                    })
                    .unwrap_or_default();

                {
                    let mut data = self.data();
                    data.browse = items;
                    data.browse_kind = kind;
                }
                self.set_browse_pages(page.min(pages), pages);
                self.set_browse_busy(false);
                self.render();
                self.fetch_icons(seq).await;
            }
            Err(error) => {
                tracing::warn!("Search failed: {error}");
                self.set_browse_busy(false);
                self.set_status(format!("Search failed: {error}"));
            }
        }
    }

    /// Downloads the icons of the current results, a few at a time.
    async fn fetch_icons(&self, seq: u64) {
        let targets: Vec<(String, String)> = self
            .data()
            .browse
            .iter()
            .filter_map(|item| {
                item.icon_url.clone().map(|url| (item.id.clone(), url))
            })
            .collect();

        let dir = std::env::temp_dir().join("isl-icons");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }

        let mut tasks = JoinSet::new();
        for (id, url) in targets {
            let this = self.clone();
            let dir = dir.clone();
            tasks.spawn(async move {
                if this.browse_seq.load(Ordering::SeqCst) != seq {
                    return;
                }
                let Some(path) = download_icon(&this.http, &url, &dir).await
                else {
                    return;
                };

                let found = {
                    let mut data = this.data();
                    match data.browse.iter_mut().find(|item| item.id == id) {
                        Some(item) => {
                            item.icon = Some(path);
                            true
                        }
                        None => false,
                    }
                };
                if found && this.browse_seq.load(Ordering::SeqCst) == seq {
                    this.render();
                }
            });
        }
        while tasks.join_next().await.is_some() {}
    }

    /// Modpacks become a new instance, everything else asks for a target.
    fn browse_install(&self, project_id: String) {
        let (kind, item) = {
            let data = self.data();
            let item = data.browse.iter().find(|item| item.id == project_id);
            (data.browse_kind, item.cloned())
        };

        if kind == 1 {
            let Some(item) = item else {
                return;
            };
            let Some(version_id) = item.version_id else {
                self.set_status("This modpack has no version to install.");
                return;
            };
            self.install_modpack_version(
                item.id,
                version_id,
                item.name,
                item.icon_url,
            );
        } else {
            self.ask_instance(PendingInstall {
                project_id,
                version_id: None,
                kind,
            });
        }
    }

    /// Shows the "which instance" window for a project.
    fn ask_instance(&self, pending: PendingInstall) {
        self.data().pending_install = Some(pending);
        self.set_pick(true);
    }

    fn install_modpack_version(
        &self,
        project_id: String,
        version_id: String,
        title: String,
        icon_url: Option<String>,
    ) {
        let this = self.clone();
        self.rt.spawn(async move {
            this.set_status(format!("Installing {title}..."));
            let location = CreatePackLocation::FromVersionId {
                project_id,
                version_id,
                title,
                icon_url,
            };
            if let Err(error) =
                theseus::install::create_modpack_instance(location, None).await
            {
                tracing::warn!("Could not install the modpack: {error}");
                this.set_status(format!("Could not install the modpack: {error}"));
            }
        });
    }

    fn pick_cancel(&self) {
        self.data().pending_install = None;
        self.set_pick(false);
    }

    /// Installs the waiting project into the instance the user picked.
    fn pick_choose(&self, instance_id: String) {
        self.set_pick(false);

        let (pending, target) = {
            let mut data = self.data();
            let pending = data.pending_install.take();
            let target = data
                .instances
                .iter()
                .find(|item| item.id == instance_id)
                .cloned();
            (pending, target)
        };
        let (Some(pending), Some(target)) = (pending, target) else {
            return;
        };

        let this = self.clone();
        self.rt.spawn(async move {
            let content_type = match pending.kind {
                2 => ContentType::ResourcePack,
                3 => ContentType::Shader,
                _ => ContentType::Mod,
            };
            // Only mods depend on the loader of the instance.
            let loaders = if matches!(content_type, ContentType::Mod) {
                vec![target.loader.clone()]
            } else {
                Vec::new()
            };
            let request = InstallProjectWithDependenciesRequest {
                project_id: pending.project_id,
                version_id: pending.version_id,
                content_type,
                selected: ResolutionPreferences {
                    game_versions: vec![target.game_version.clone()],
                    loaders,
                },
            };

            this.set_status(format!("Installing into {}...", target.name));
            if let Err(error) =
                instance::install_project_with_dependencies(&target.id, request)
                    .await
            {
                tracing::warn!("Could not install the project: {error}");
                this.set_status(format!("Could not install it: {error}"));
            }
        });
    }

    // ----------------------------------------------------- Modrinth account

    fn set_modrinth(&self, step: i32, error: &str) {
        let error = error.to_string();
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            ui.set_modrinth_step(step);
            ui.set_modrinth_error(error.into());
        });
    }

    fn set_modrinth_user(&self, name: String) {
        let _ = self
            .ui
            .upgrade_in_event_loop(move |ui| ui.set_modrinth_user(name.into()));
    }

    /// Looks up who is signed in to Modrinth.
    async fn reload_modrinth_account(&self) {
        let name = match theseus::mr_auth::get_credentials().await {
            Ok(Some(credentials)) => {
                let user =
                    theseus::cache::get_user(&credentials.user_id, None)
                        .await
                        .ok()
                        .flatten();
                user.map_or(credentials.user_id, |user| user.username)
            }
            Ok(None) => String::new(),
            Err(error) => {
                tracing::warn!("Could not read the Modrinth account: {error}");
                String::new()
            }
        };
        self.set_modrinth_user(name);
    }

    fn modrinth_sign_in(&self) {
        self.set_modrinth(1, "");

        let (cancel_tx, cancel_rx) = oneshot::channel();
        let previous = self
            .mr_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(cancel_tx);
        if let Some(previous) = previous {
            let _ = previous.send(());
        }

        let this = self.clone();
        self.rt.spawn(async move {
            match this.run_modrinth_sign_in(cancel_rx).await {
                Ok(true) => {
                    this.set_modrinth(0, "");
                    this.reload_modrinth_account().await;
                    this.set_status("Signed in to Modrinth.");
                }
                // Cancelled by the user.
                Ok(false) => this.set_modrinth(0, ""),
                Err(error) => {
                    tracing::warn!("Modrinth sign-in failed: {error:#}");
                    this.set_modrinth(0, &format!("Sign-in failed: {error:#}"));
                }
            }
        });
    }

    /// Opens modrinth.com in the browser and waits for it to hand back a
    /// session. Returns false when the user cancelled.
    async fn run_modrinth_sign_in(
        &self,
        cancel: oneshot::Receiver<()>,
    ) -> anyhow::Result<bool> {
        let seal = AuthSeal::generate();
        let listener = theseus::prelude::tcp_listen_any_loopback()
            .await
            .context("could not open a local port for the sign-in reply")?;
        let socket = listener
            .local_addr()
            .context("could not read the local sign-in port")?;

        let begin = theseus::mr_auth::authenticate_begin_flow(
            theseus::mr_auth::ModrinthAuthFlow::SignIn,
        )
        .await
        .map_err(|error| anyhow!("{error}"))?;
        let address = modrinth_auth::auth_request_url(
            begin,
            &socket,
            &seal.public_key()?,
            seal.nonce(),
        )?;
        open::that_detached(&address)
            .context("could not open your browser")?;

        let waited = tokio::time::timeout(
            std::time::Duration::from_secs(300),
            modrinth_auth::wait_for_code(listener, seal.nonce(), cancel),
        )
        .await
        .map_err(|_| anyhow!("the sign-in took too long, please try again"))?;
        let Some(sealed) = waited else {
            return Ok(false);
        };

        let token = seal.open(&sealed)?;
        theseus::mr_auth::authenticate_finish_flow(&token)
            .await
            .map_err(|error| anyhow!("{error}"))?;
        Ok(true)
    }

    fn modrinth_cancel(&self) {
        let sender = self
            .mr_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(sender) = sender {
            let _ = sender.send(());
        }
        self.set_modrinth(0, "");
    }

    fn modrinth_sign_out(&self) {
        let this = self.clone();
        self.rt.spawn(async move {
            if let Err(error) = theseus::mr_auth::logout().await {
                tracing::warn!("Could not sign out of Modrinth: {error}");
                this.set_modrinth(0, &format!("Could not sign out: {error}"));
                return;
            }
            this.set_modrinth_user(String::new());
        });
    }

    // ------------------------------------------------------------ settings

    fn set_settings_message(&self, message: &str) {
        let message = message.to_string();
        let _ = self
            .ui
            .upgrade_in_event_loop(move |ui| ui.set_settings_message(message.into()));
    }

    /// Fills the Settings page with what theseus has stored. Runs once, when
    /// the launcher starts.
    async fn reload_settings(&self) {
        let data_dir = theseus::settings::default_app_directory()
            .await
            .map(|path| path.display().to_string())
            .unwrap_or_default();

        match theseus::settings::get().await {
            Ok(settings) => {
                let form = SettingsForm::from_settings(&settings);
                // The page ISL opens on; only when nobody moved away already.
                let library_first = matches!(
                    settings.default_page,
                    theseus::prelude::DefaultPage::Library
                );

                let _ = self.ui.upgrade_in_event_loop(move |ui| {
                    form.write(&ui);
                    ui.set_settings_data_dir(data_dir.into());
                    if library_first && ui.get_page() == 0 {
                        ui.set_page(1);
                    }
                });
            }
            Err(error) => {
                tracing::warn!("Could not load the settings: {error}");
                self.set_status(format!("Could not load the settings: {error}"));
            }
        }
    }

    /// Saves what the Settings page holds.
    fn settings_save(&self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let form = SettingsForm::read(&ui);
        if let Err(message) = form.check() {
            self.set_settings_message(&message);
            return;
        }

        let this = self.clone();
        self.rt.spawn(async move {
            let result = async {
                let mut settings = theseus::settings::get().await?;
                form.apply(&mut settings);
                theseus::settings::set(settings).await
            }
            .await;

            match result {
                Ok(()) => this.set_settings_message("Saved."),
                Err(error) => {
                    tracing::warn!("Could not save the settings: {error}");
                    this.set_settings_message(&format!("Could not save: {error}"));
                }
            }
        });
    }

    /// Minimizes the launcher when a game starts, if Settings ask for it.
    async fn on_game_started(&self) {
        let hide = theseus::settings::get()
            .await
            .is_ok_and(|settings| settings.hide_on_process_start);
        if hide {
            let _ = self
                .ui
                .upgrade_in_event_loop(|ui| ui.window().set_minimized(true));
        }
    }

    /// Brings the launcher back when the last game closes, if Settings ask
    /// for it.
    async fn on_game_stopped(&self) {
        if !self.data().running.is_empty() {
            return;
        }
        let refocus = theseus::settings::get()
            .await
            .is_ok_and(|settings| settings.refocus_on_game_close);
        if refocus {
            let _ = self.ui.upgrade_in_event_loop(|ui| {
                ui.window().set_minimized(false);
                let _ = ui.window().show();
            });
        }
    }

    fn open_data_folder(&self) {
        let this = self.clone();
        self.rt.spawn(async move {
            match theseus::settings::default_app_directory().await {
                Ok(path) => {
                    if let Err(error) = open::that_detached(&path) {
                        this.set_status(format!("Could not open the folder: {error}"));
                    }
                }
                Err(error) => {
                    this.set_status(format!("Could not find the data folder: {error}"));
                }
            }
        });
    }

    // ------------------------------------------------------------ instance

    fn is_current(&self, id: &str) -> bool {
        self.data().current_instance.as_deref() == Some(id)
    }

    fn current_id(&self) -> Option<String> {
        self.data().current_instance.clone()
    }

    fn set_instance_error(&self, message: String) {
        self.data().instance_error = message;
        self.render();
    }

    fn instance_open(&self, id: String) {
        {
            let mut data = self.data();
            data.current_instance = Some(id.clone());
            data.instance_content.clear();
            data.instance_logs.clear();
            data.instance_worlds.clear();
            data.instance_shots.clear();
            data.log_text.clear();
            data.instance_error.clear();
            data.instance_busy = true;
        }
        self.render();

        let this = self.clone();
        self.rt.spawn(async move {
            this.reload_content(&id).await;
            this.reload_worlds(&id).await;
            this.reload_shots(&id).await;
            this.reload_logs(&id).await;
            this.data().instance_busy = false;
            this.render();
        });
    }

    async fn reload_content(&self, id: &str) {
        match instance::get_content_items(id, None).await {
            Ok(items) => {
                let mut rows: Vec<ContentData> =
                    items.iter().map(content_row).collect();
                rows.sort_by_key(|row| row.title.to_lowercase());
                if self.is_current(id) {
                    self.data().instance_content = rows;
                }
            }
            Err(error) => {
                tracing::warn!("Could not list the content: {error}");
                self.data().instance_error =
                    format!("Could not list the content: {error}");
            }
        }
        self.render();
    }

    async fn reload_logs(&self, id: &str) {
        let logs = match theseus::logs::get_logs(id, Some(true)).await {
            Ok(logs) => logs,
            Err(error) => {
                tracing::warn!("Could not list the logs: {error}");
                return;
            }
        };

        let rows: Vec<LogData> = logs
            .iter()
            .take(30)
            .map(|log| LogData {
                name: log.filename.clone(),
                crash: matches!(log.log_type, LogType::CrashReport),
            })
            .collect();
        let first = rows.first().cloned();
        if self.is_current(id) {
            self.data().instance_logs = rows;
        }
        self.render();

        if let Some(first) = first {
            self.load_log_text(id, &first.name, first.crash).await;
        }
    }

    async fn load_log_text(&self, id: &str, name: &str, crash: bool) {
        let log_type = if crash {
            LogType::CrashReport
        } else {
            LogType::InfoLog
        };

        let text = match theseus::logs::get_output_by_filename(id, log_type, name)
            .await
        {
            // The text comes back wrapped in a type that can only be
            // serialized, which gives it back as a plain JSON string.
            Ok(output) => serde_json::to_value(&output)
                .ok()
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_default(),
            Err(error) => format!("Could not read the log: {error}"),
        };

        if self.is_current(id) {
            // Logs get huge, the end is what matters.
            self.data().log_text = format::tail(&text, 200_000).to_string();
        }
        self.render();
    }

    async fn reload_worlds(&self, id: &str) {
        match theseus::worlds::get_instance_worlds(id).await {
            Ok(worlds) => {
                let mut rows: Vec<WorldData> =
                    worlds.iter().map(world_row).collect();
                // Newest first is what people look for.
                rows.sort_by_key(|row| std::cmp::Reverse(row.detail.clone()));
                if self.is_current(id) {
                    self.data().instance_worlds = rows;
                }
            }
            Err(error) => {
                tracing::warn!("Could not list the worlds: {error}");
            }
        }
        self.render();
    }

    fn instance_play_world(&self, world: String, server: bool) {
        let Some(id) = self.current_id() else {
            return;
        };
        let quick_play = if server {
            instance::QuickPlayType::Server(ServerAddress::Unresolved(world))
        } else {
            instance::QuickPlayType::Singleplayer(world)
        };
        self.launch(id, quick_play);
    }

    fn instance_update(&self, path: String) {
        let Some(id) = self.current_id() else {
            return;
        };
        let this = self.clone();
        self.rt.spawn(async move {
            this.set_status("Updating...");
            match instance::update_project(&id, &path, None).await {
                Ok(_) => this.set_status("Updated."),
                Err(error) => {
                    tracing::warn!("Could not update {path}: {error}");
                    this.set_instance_error(format!("Could not update it: {error}"));
                }
            }
            this.reload_content(&id).await;
        });
    }

    /// Updates every file that has a newer version.
    fn instance_update_all(&self) {
        let Some(id) = self.current_id() else {
            return;
        };
        let paths: Vec<String> = self
            .data()
            .instance_content
            .iter()
            .filter(|item| item.has_update)
            .map(|item| item.path.clone())
            .collect();
        if paths.is_empty() {
            self.set_status("Everything is up to date.");
            return;
        }

        let this = self.clone();
        self.rt.spawn(async move {
            let total = paths.len();
            let mut failed = 0;
            for (index, path) in paths.iter().enumerate() {
                this.set_status(format!("Updating {} of {total}...", index + 1));
                if let Err(error) =
                    instance::update_project(&id, path, Some(true)).await
                {
                    tracing::warn!("Could not update {path}: {error}");
                    failed += 1;
                }
            }

            if failed == 0 {
                this.set_status(format!("Updated {total} files."));
            } else {
                this.set_status(format!("{failed} of {total} updates failed."));
            }
            this.reload_content(&id).await;
        });
    }

    // ------------------------------------------------------- screenshots

    /// The folder where the game saves screenshots of an instance.
    async fn screenshots_dir(id: &str) -> Option<PathBuf> {
        let base = instance::get_full_path(id).await.ok()?;
        Some(base.join("screenshots"))
    }

    async fn reload_shots(&self, id: &str) {
        let Some(dir) = Self::screenshots_dir(id).await else {
            return;
        };

        let shots = list_screenshots(&dir);
        let paths: Vec<String> =
            shots.iter().map(|shot| shot.path.clone()).collect();
        if self.is_current(id) {
            self.data().instance_shots = shots;
        }
        self.render();

        // Decoding big screenshots is heavy, so only a few at a time.
        let permits = Arc::new(Semaphore::new(3));
        let mut tasks = JoinSet::new();
        for path in paths {
            let this = self.clone();
            let id = id.to_string();
            let permits = permits.clone();
            tasks.spawn(async move {
                let Ok(_permit) = permits.acquire().await else {
                    return;
                };
                if !this.is_current(&id) {
                    return;
                }

                let file = PathBuf::from(&path);
                let thumb =
                    tokio::task::spawn_blocking(move || make_thumbnail(&file))
                        .await
                        .ok()
                        .flatten();
                let Some(thumb) = thumb else {
                    return;
                };

                {
                    let mut data = this.data();
                    if let Some(shot) = data
                        .instance_shots
                        .iter_mut()
                        .find(|shot| shot.path == path)
                    {
                        shot.thumb = Some(Arc::new(thumb));
                    }
                }
                this.render();
            });
        }
        while tasks.join_next().await.is_some() {}
    }

    /// Makes sure `path` is a screenshot of the open instance, never any
    /// other file on the computer.
    async fn checked_screenshot(&self, path: &str) -> Option<PathBuf> {
        let id = self.current_id()?;
        let dir = std::fs::canonicalize(Self::screenshots_dir(&id).await?).ok()?;
        let file = std::fs::canonicalize(path).ok()?;
        (file.starts_with(&dir) && file.is_file()).then_some(file)
    }

    fn instance_open_shot(&self, path: String) {
        let this = self.clone();
        self.rt.spawn(async move {
            let Some(file) = this.checked_screenshot(&path).await else {
                return;
            };
            if let Err(error) = open::that_detached(&file) {
                this.set_instance_error(format!(
                    "Could not open the screenshot: {error}"
                ));
            }
        });
    }

    fn instance_delete_shot(&self, path: String) {
        let this = self.clone();
        self.rt.spawn(async move {
            let Some(file) = this.checked_screenshot(&path).await else {
                return;
            };
            if let Err(error) = std::fs::remove_file(&file) {
                this.set_instance_error(format!(
                    "Could not delete the screenshot: {error}"
                ));
                return;
            }
            if let Some(id) = this.current_id() {
                this.reload_shots(&id).await;
            }
        });
    }

    fn instance_open_shots_folder(&self) {
        let Some(id) = self.current_id() else {
            return;
        };
        let this = self.clone();
        self.rt.spawn(async move {
            let Some(dir) = Self::screenshots_dir(&id).await else {
                return;
            };
            // The game creates the folder with the first screenshot.
            let _ = std::fs::create_dir_all(&dir);
            if let Err(error) = open::that_detached(&dir) {
                this.set_status(format!("Could not open the folder: {error}"));
            }
        });
    }

    // ------------------------------------------------------------- export

    /// Saves the instance as a `.mrpack` file.
    fn instance_export(&self, name: String, version: String, description: String) {
        let Some(id) = self.current_id() else {
            return;
        };

        let this = self.clone();
        self.rt.spawn(async move {
            let candidates =
                match instance::get_pack_export_candidates(&id).await {
                    Ok(candidates) => candidates,
                    Err(error) => {
                        this.set_instance_error(format!(
                            "Could not look at the files to export: {error}"
                        ));
                        return;
                    }
                };
            // What the Modrinth app ticks by default is what gets exported.
            let (included, excluded): (Vec<_>, Vec<_>) = candidates
                .iter()
                .partition(|candidate| candidate.default_selected);
            let included: Vec<String> = included
                .iter()
                .map(|candidate| candidate.path.as_str().to_string())
                .collect();
            let excluded: Vec<String> = excluded
                .iter()
                .map(|candidate| candidate.path.as_str().to_string())
                .collect();

            let file_name = format!(
                "{}-{}.mrpack",
                format::file_name_part(&name),
                format::file_name_part(&version)
            );
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Export modpack")
                .set_file_name(file_name)
                .add_filter("Modrinth modpack", &["mrpack"])
                .save_file()
                .await;
            let Some(file) = picked else {
                return;
            };
            let path = file.path().with_extension("mrpack");

            this.set_status("Exporting the modpack...");
            let description = description.trim();
            let result = instance::export_mrpack(
                &id,
                path.clone(),
                included,
                excluded,
                Some(version.trim().to_string()),
                (!description.is_empty()).then(|| description.to_string()),
                Some(name.trim().to_string()),
            )
            .await;

            match result {
                Ok(()) => {
                    this.set_status(format!("Exported to {}", path.display()));
                }
                Err(error) => {
                    tracing::warn!("Could not export: {error}");
                    this.set_status(format!("Could not export: {error}"));
                }
            }
        });
    }

    // -------------------------------------------------------------- skins

    fn set_skins_message(&self, message: impl Into<String>) {
        self.data().skins_message = message.into();
        self.render();
    }

    fn skins_open(&self) {
        let this = self.clone();
        self.rt.spawn(async move {
            this.reload_skins().await;
        });
    }

    async fn reload_skins(&self) {
        let supported = {
            let mut data = self.data();
            data.skins_message.clear();
            let active = data
                .accounts
                .iter()
                .find(|account| account.active)
                .or_else(|| data.accounts.first());
            let supported =
                active.is_some_and(|account| account.provider == "Microsoft");
            data.skins_busy = supported;
            supported
        };
        self.render();
        if !supported {
            return;
        }

        match theseus::minecraft_skins::get_available_skins().await {
            Ok(list) => {
                let items: Vec<SkinItem> = list
                    .into_iter()
                    .map(|skin| {
                        let slim =
                            matches!(skin.variant, MinecraftSkinVariant::Slim);
                        SkinItem {
                            key: format!("{}:{slim}", skin.texture_key),
                            name: skin
                                .name
                                .as_deref()
                                .unwrap_or("Skin")
                                .to_string(),
                            slim,
                            custom: matches!(skin.source, SkinSource::Custom),
                            equipped: skin.is_equipped,
                            skin,
                        }
                    })
                    .collect();
                {
                    let mut data = self.data();
                    data.skins = items;
                    data.skins_busy = false;
                }
                self.render();
                self.reload_capes().await;
                self.load_skin_previews().await;
                self.load_cape_previews().await;
            }
            Err(error) => {
                tracing::warn!("Could not load the skins: {error}");
                self.data().skins_busy = false;
                self.set_skins_message(format!(
                    "Could not load your skins: {error}"
                ));
            }
        }
    }

    /// Draws a preview for every skin that does not have one yet.
    async fn load_skin_previews(&self) {
        let targets: Vec<(String, String, bool)> = {
            let data = self.data();
            data.skins
                .iter()
                .filter(|item| !data.skin_previews.contains_key(&item.key))
                .map(|item| {
                    (item.key.clone(), item.skin.texture.to_string(), item.slim)
                })
                .collect()
        };

        let mut tasks = JoinSet::new();
        for (key, texture, slim) in targets {
            let this = self.clone();
            tasks.spawn(async move {
                let Some(bytes) = fetch_texture(&this.http, &texture).await
                else {
                    return;
                };
                let preview = tokio::task::spawn_blocking(move || {
                    make_skin_preview(&bytes, slim)
                })
                .await
                .ok()
                .flatten();
                let Some(preview) = preview else {
                    return;
                };

                this.data().skin_previews.insert(key, Arc::new(preview));
                this.render();
            });
        }
        while tasks.join_next().await.is_some() {}
    }

    async fn reload_capes(&self) {
        match theseus::minecraft_skins::get_available_capes().await {
            Ok(list) => {
                let items: Vec<CapeItem> = list
                    .into_iter()
                    .map(|cape| CapeItem {
                        id: cape.id.to_string(),
                        name: cape.name.to_string(),
                        equipped: cape.is_equipped,
                        cape,
                    })
                    .collect();
                self.data().capes = items;
            }
            Err(error) => {
                tracing::warn!("Could not load the capes: {error}");
                self.data().capes.clear();
            }
        }
        self.render();
    }

    /// Draws a preview for every cape that does not have one yet.
    async fn load_cape_previews(&self) {
        let targets: Vec<(String, String)> = {
            let data = self.data();
            data.capes
                .iter()
                .filter(|item| !data.cape_previews.contains_key(&item.id))
                .map(|item| (item.id.clone(), item.cape.texture.to_string()))
                .collect()
        };

        let mut tasks = JoinSet::new();
        for (id, texture) in targets {
            let this = self.clone();
            tasks.spawn(async move {
                let Some(bytes) = fetch_texture(&this.http, &texture).await
                else {
                    return;
                };
                let preview = tokio::task::spawn_blocking(move || {
                    make_cape_preview(&bytes)
                })
                .await
                .ok()
                .flatten();
                let Some(preview) = preview else {
                    return;
                };

                this.data().cape_previews.insert(id, Arc::new(preview));
                this.render();
            });
        }
        while tasks.join_next().await.is_some() {}
    }

    /// Capes belong to the skin that is worn, so changing the cape means
    /// putting on the same skin again with another cape.
    fn cape_equip(&self, id: String) {
        let cape_id = if id.is_empty() {
            None
        } else {
            Uuid::parse_str(&id).ok()
        };
        let worn = self
            .data()
            .skins
            .iter()
            .find(|item| item.equipped)
            .map(|item| item.skin.clone());
        let Some(mut skin) = worn else {
            self.set_skins_message("Equip a skin first, the cape goes with it.");
            return;
        };
        skin.cape_id = cape_id;

        let this = self.clone();
        self.rt.spawn(async move {
            this.data().skins_busy = true;
            this.render();

            match theseus::minecraft_skins::equip_skin(skin).await {
                Ok(()) => this.data().skins_message.clear(),
                Err(error) => {
                    tracing::warn!("Could not change the cape: {error}");
                    this.data().skins_message =
                        format!("Could not change the cape: {error}");
                }
            }
            this.reload_skins().await;
        });
    }

    // ------------------------------------------------------ skin editor

    /// Runs `action` with the window, when it still exists. UI thread only.
    fn with_ui(&self, action: impl FnOnce(&AppWindow)) {
        if let Some(ui) = self.ui.upgrade() {
            action(&ui);
        }
    }

    fn set_editor_message(&self, message: &str) {
        let message = message.to_string();
        let _ = self
            .ui
            .upgrade_in_event_loop(move |ui| ui.set_editor_message(message.into()));
    }

    /// Shows the canvas, the figure and the undo buttons. UI thread only.
    fn editor_refresh(&self, ui: &AppWindow) {
        let (rgba, slim, can_undo, can_redo) = {
            let data = self.data();
            let Some(session) = data.editor.as_ref() else {
                return;
            };
            (
                session.canvas.rgba().to_vec(),
                session.slim,
                session.canvas.can_undo(),
                session.canvas.can_redo(),
            )
        };

        let size = editor::SIZE as u32;
        ui.set_editor_canvas(rgba_image(&rgba, size, size));
        if let Some(figure) = skins::preview(&rgba, size, size, slim) {
            ui.set_editor_preview(rgba_image(
                &figure,
                skins::PREVIEW_WIDTH,
                skins::PREVIEW_HEIGHT,
            ));
        }
        ui.set_editor_can_undo(can_undo);
        ui.set_editor_can_redo(can_redo);
    }

    fn editor_new(&self) {
        self.data().editor = Some(EditorSession {
            canvas: Canvas::blank(),
            slim: false,
            last: None,
        });
        self.with_ui(|ui| {
            ui.set_editor_loading(false);
            ui.set_editor_slim(false);
            ui.set_editor_message("".into());
            self.editor_refresh(ui);
        });
    }

    /// Opens an existing skin in the editor.
    fn editor_open(&self, key: String) {
        let skin = self
            .data()
            .skins
            .iter()
            .find(|item| item.key == key)
            .map(|item| (item.skin.texture.to_string(), item.slim));
        let Some((texture, slim)) = skin else {
            return;
        };

        self.data().editor = None;
        self.with_ui(|ui| {
            ui.set_editor_loading(true);
            ui.set_editor_slim(slim);
            ui.set_editor_message("".into());
        });

        let this = self.clone();
        self.rt.spawn(async move {
            let canvas = match fetch_texture(&this.http, &texture).await {
                Some(bytes) => tokio::task::spawn_blocking(move || {
                    let picture = image::load_from_memory(&bytes).ok()?.to_rgba8();
                    let (width, height) = picture.dimensions();
                    Canvas::from_texture(picture.as_raw(), width, height)
                })
                .await
                .ok()
                .flatten(),
                None => None,
            };

            let loaded = canvas.is_some();
            this.data().editor = Some(EditorSession {
                canvas: canvas.unwrap_or_else(Canvas::blank),
                slim,
                last: None,
            });

            let again = this.clone();
            let _ = this.ui.upgrade_in_event_loop(move |ui| {
                ui.set_editor_loading(false);
                if !loaded {
                    ui.set_editor_message(
                        "Could not load that skin, starting with an empty one.".into(),
                    );
                }
                again.editor_refresh(&ui);
            });
        });
    }

    /// One mouse event on the picture. `phase`: 0 pressed, 1 moved while
    /// pressed, 2 released. `x` and `y` go from 0 to 1 over the picture.
    fn editor_pointer(&self, x: f32, y: f32, phase: i32, tool: i32, color: slint::Color) {
        const PENCIL: i32 = 0;
        const FILL: i32 = 2;
        const PICKER: i32 = 3;

        let inside = (0.0..1.0).contains(&x) && (0.0..1.0).contains(&y);
        let cell = |value: f32| (value * editor::SIZE as f32) as usize;
        let paint = if tool == PENCIL {
            [color.red(), color.green(), color.blue(), color.alpha()]
        } else {
            // The eraser makes pixels see-through again.
            [0, 0, 0, 0]
        };

        let mut picked = None;
        {
            let mut data = self.data();
            let Some(session) = data.editor.as_mut() else {
                return;
            };

            match phase {
                0 if inside => {
                    let at = (cell(x), cell(y));
                    match tool {
                        PICKER => picked = Some(session.canvas.pixel(at.0, at.1)),
                        FILL => {
                            session.canvas.begin_stroke();
                            session.canvas.fill(at.0, at.1, [color.red(), color.green(), color.blue(), color.alpha()]);
                        }
                        _ => {
                            session.canvas.begin_stroke();
                            session.canvas.set(at.0, at.1, paint);
                            session.last = Some(at);
                        }
                    }
                }
                1 if inside => {
                    let at = (cell(x), cell(y));
                    match tool {
                        PICKER => picked = Some(session.canvas.pixel(at.0, at.1)),
                        FILL => {}
                        _ => {
                            let from = session.last.unwrap_or(at);
                            session.canvas.line(from, at, paint);
                            session.last = Some(at);
                        }
                    }
                }
                // Left the picture or let go of the button.
                _ => session.last = None,
            }
        }

        self.with_ui(|ui| {
            if let Some([red, green, blue, alpha]) = picked {
                ui.set_editor_color(slint::Color::from_argb_u8(alpha, red, green, blue));
            }
            self.editor_refresh(ui);
        });
    }

    fn editor_undo(&self, redo: bool) {
        {
            let mut data = self.data();
            let Some(session) = data.editor.as_mut() else {
                return;
            };
            if redo {
                session.canvas.redo();
            } else {
                session.canvas.undo();
            }
        }
        self.with_ui(|ui| self.editor_refresh(ui));
    }

    fn editor_hex(&self, text: &str) {
        match editor::parse_hex(text) {
            Some([red, green, blue, _]) => self.with_ui(|ui| {
                ui.set_editor_color(slint::Color::from_rgb_u8(red, green, blue));
                ui.set_editor_message("".into());
            }),
            None => self.with_ui(|ui| {
                ui.set_editor_message("Use a colour like #ff8000.".into());
            }),
        }
    }

    fn editor_slim(&self, slim: bool) {
        if let Some(session) = self.data().editor.as_mut() {
            session.slim = slim;
        }
        self.with_ui(|ui| self.editor_refresh(ui));
    }

    /// The picture and model of the skin in the editor, as a PNG.
    fn editor_png(&self) -> Option<(Vec<u8>, bool)> {
        let data = self.data();
        let session = data.editor.as_ref()?;
        Some((encode_png(session.canvas.rgba())?, session.slim))
    }

    fn editor_save(&self) {
        let Some((png, slim)) = self.editor_png() else {
            return;
        };

        self.with_ui(|ui| {
            ui.set_editor_busy(true);
            ui.set_editor_message("".into());
        });
        let this = self.clone();
        self.rt.spawn(async move {
            let variant = if slim {
                MinecraftSkinVariant::Slim
            } else {
                MinecraftSkinVariant::Classic
            };
            let result = theseus::minecraft_skins::add_and_equip_custom_skin(
                bytes::Bytes::from(png),
                variant,
                None,
            )
            .await;

            match result {
                Ok(_) => {
                    let _ = this.ui.upgrade_in_event_loop(|ui| {
                        ui.set_editor_busy(false);
                        ui.set_page(7);
                    });
                    this.reload_skins().await;
                }
                Err(error) => {
                    tracing::warn!("Could not save the skin: {error}");
                    let message = format!("Could not save the skin: {error}");
                    let _ = this.ui.upgrade_in_event_loop(move |ui| {
                        ui.set_editor_busy(false);
                        ui.set_editor_message(message.into());
                    });
                }
            }
        });
    }

    fn editor_export(&self) {
        let Some((png, _)) = self.editor_png() else {
            return;
        };

        let this = self.clone();
        self.rt.spawn(async move {
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Export the skin")
                .set_file_name("skin.png")
                .add_filter("Skin picture", &["png"])
                .save_file()
                .await;
            let Some(file) = picked else {
                return;
            };

            let path = file.path().with_extension("png");
            match std::fs::write(&path, png) {
                Ok(()) => this.set_editor_message(&format!("Saved {}", path.display())),
                Err(error) => this.set_editor_message(&format!("Could not save it: {error}")),
            }
        });
    }

    fn skin_by_key(&self, key: &str) -> Option<Skin> {
        self.data()
            .skins
            .iter()
            .find(|item| item.key == key)
            .map(|item| item.skin.clone())
    }

    fn skin_equip(&self, key: String) {
        let Some(skin) = self.skin_by_key(&key) else {
            return;
        };
        let this = self.clone();
        self.rt.spawn(async move {
            this.data().skins_busy = true;
            this.render();

            match theseus::minecraft_skins::equip_skin(skin).await {
                Ok(()) => this.data().skins_message.clear(),
                Err(error) => {
                    tracing::warn!("Could not equip the skin: {error}");
                    this.data().skins_message =
                        format!("Could not equip the skin: {error}");
                }
            }
            this.reload_skins().await;
        });
    }

    fn skin_remove(&self, key: String) {
        let Some(skin) = self.skin_by_key(&key) else {
            return;
        };
        let this = self.clone();
        self.rt.spawn(async move {
            match theseus::minecraft_skins::remove_custom_skin(skin).await {
                Ok(()) => this.data().skins_message.clear(),
                Err(error) => {
                    tracing::warn!("Could not remove the skin: {error}");
                    this.data().skins_message =
                        format!("Could not remove the skin: {error}");
                }
            }
            this.reload_skins().await;
        });
    }

    fn set_add_skin(&self, open: bool, error: &str, busy: bool) {
        let error = error.to_string();
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            ui.set_add_skin_open(open);
            ui.set_add_skin_error(error.into());
            ui.set_add_skin_busy(busy);
        });
    }

    /// Asks for a skin picture, then asks which model it is for.
    fn skin_add(&self) {
        let this = self.clone();
        self.rt.spawn(async move {
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Pick a skin")
                .add_filter("Skin picture", &["png"])
                .pick_file()
                .await;
            let Some(file) = picked else {
                return;
            };

            let bytes = match std::fs::read(file.path()) {
                Ok(bytes) if bytes.len() <= 1024 * 1024 => bytes,
                Ok(_) => {
                    this.set_skins_message("That picture is too big for a skin.");
                    return;
                }
                Err(error) => {
                    this.set_skins_message(format!("Could not read it: {error}"));
                    return;
                }
            };
            let Some(slim) = guess_slim(&bytes) else {
                this.set_skins_message(
                    "A skin must be a 64x64 (or 64x32) PNG picture.",
                );
                return;
            };

            this.data().pending_skin = Some(PendingSkin { bytes });
            let name = file.file_name();
            let _ = this.ui.upgrade_in_event_loop(move |ui| {
                ui.set_add_skin_name(name.into());
                ui.set_add_skin_slim(slim);
            });
            this.set_add_skin(true, "", false);
        });
    }

    fn skin_add_cancel(&self) {
        self.data().pending_skin = None;
        self.set_add_skin(false, "", false);
    }

    fn skin_add_submit(&self, slim: bool) {
        let pending = self.data().pending_skin.clone();
        let Some(pending) = pending else {
            return;
        };

        self.set_add_skin(true, "", true);
        let this = self.clone();
        self.rt.spawn(async move {
            let variant = if slim {
                MinecraftSkinVariant::Slim
            } else {
                MinecraftSkinVariant::Classic
            };
            let result = theseus::minecraft_skins::add_and_equip_custom_skin(
                bytes::Bytes::from(pending.bytes),
                variant,
                None,
            )
            .await;

            match result {
                Ok(_) => {
                    this.data().pending_skin = None;
                    this.set_add_skin(false, "", false);
                    this.reload_skins().await;
                }
                Err(error) => {
                    tracing::warn!("Could not add the skin: {error}");
                    // Keep the picture so the user can try again.
                    this.set_add_skin(
                        true,
                        &format!("Could not add the skin: {error}"),
                        false,
                    );
                }
            }
        });
    }

    fn instance_select_log(&self, name: String, crash: bool) {
        let Some(id) = self.current_id() else {
            return;
        };
        let this = self.clone();
        self.rt.spawn(async move {
            this.load_log_text(&id, &name, crash).await;
        });
    }

    fn instance_toggle(&self, path: String) {
        let Some(id) = self.current_id() else {
            return;
        };
        let this = self.clone();
        self.rt.spawn(async move {
            if let Err(error) =
                instance::toggle_disable_project(&id, &path, None).await
            {
                tracing::warn!("Could not toggle {path}: {error}");
                this.set_instance_error(format!("Could not change it: {error}"));
            }
            this.reload_content(&id).await;
        });
    }

    fn instance_remove(&self, path: String) {
        let Some(id) = self.current_id() else {
            return;
        };
        let this = self.clone();
        self.rt.spawn(async move {
            if let Err(error) = instance::remove_project(&id, &path).await {
                tracing::warn!("Could not remove {path}: {error}");
                this.set_instance_error(format!("Could not remove it: {error}"));
            }
            this.reload_content(&id).await;
        });
    }

    fn instance_rename(&self, name: String) {
        let name = name.trim().to_string();
        let Some(id) = self.current_id() else {
            return;
        };
        if name.is_empty() {
            return;
        }

        let this = self.clone();
        self.rt.spawn(async move {
            let patch = EditInstance {
                name: Some(name),
                ..EditInstance::default()
            };
            if let Err(error) = instance::edit(&id, patch).await {
                tracing::warn!("Could not rename: {error}");
                this.set_instance_error(format!("Could not rename it: {error}"));
            }
        });
    }

    fn instance_delete(&self) {
        let Some(id) = self.current_id() else {
            return;
        };
        let this = self.clone();
        self.rt.spawn(async move {
            match instance::remove(&id).await {
                Ok(()) => {
                    this.data().current_instance = None;
                    this.set_status("Instance deleted.");
                }
                Err(error) => {
                    tracing::warn!("Could not delete {id}: {error}");
                    this.set_status(format!("Could not delete it: {error}"));
                }
            }
            this.reload_instances().await;
        });
    }

    // ------------------------------------------------------------- project

    /// Opens a project from the Browse page.
    fn project_open(&self, id: String) {
        let seq = self.project_seq.fetch_add(1, Ordering::SeqCst) + 1;

        // Show what the search already knows while the rest loads.
        {
            let mut data = self.data();
            let known = data.browse.iter().find(|item| item.id == id).cloned();
            let mut state = ProjectState::default();
            state.view.id = id.clone();
            state.view.kind = -1;
            state.view.loading = true;
            if let Some(item) = known {
                state.view.title = item.name;
                state.view.summary = item.summary;
                state.view.author = item.author;
                state.view.downloads = format::compact_count(item.downloads);
                state.view.icon = item.icon;
                state.view.kind = data.browse_kind;
                state.icon_url = item.icon_url;
            }
            data.project = state;
        }
        self.render();

        let this = self.clone();
        self.rt.spawn(async move {
            this.load_project(id, seq).await;
        });
    }

    fn set_project_error(&self, message: String) {
        {
            let mut data = self.data();
            data.project.view.loading = false;
            data.project.view.error = message;
        }
        self.render();
    }

    async fn load_project(&self, id: String, seq: u64) {
        let (project, versions) = tokio::join!(
            theseus::cache::get_project(&id, None),
            theseus::cache::get_project_versions(&id, None),
        );
        if self.project_seq.load(Ordering::SeqCst) != seq {
            return;
        }

        let project = match project {
            Ok(Some(project)) => project,
            Ok(None) => {
                self.set_project_error("This project was not found.".into());
                return;
            }
            Err(error) => {
                tracing::warn!("Could not load the project: {error}");
                self.set_project_error(format!(
                    "Could not load the project: {error}"
                ));
                return;
            }
        };

        // Newest first.
        let mut versions = match versions {
            Ok(Some(list)) => list,
            Ok(None) => Vec::new(),
            Err(error) => {
                tracing::warn!("Could not load the versions: {error}");
                Vec::new()
            }
        };
        versions.sort_by(|a, b| b.date_published.cmp(&a.date_published));
        let latest_version = versions.first().map(|version| version.id.clone());
        let version_rows: Vec<VersionData> = versions
            .iter()
            .take(50)
            .map(|version| {
                let games = if version.game_versions.len() > 3 {
                    format!("{} ...", version.game_versions[..3].join(", "))
                } else {
                    version.game_versions.join(", ")
                };
                let loaders: Vec<String> = version
                    .loaders
                    .iter()
                    .map(|loader| format::capitalize(loader))
                    .collect();
                VersionData {
                    id: version.id.clone(),
                    name: version.name.clone(),
                    number: version.version_number.clone(),
                    channel: version.version_type.clone(),
                    meta: format!("{games}  /  {}", loaders.join(", ")),
                    published: version
                        .date_published
                        .format("%Y-%m-%d")
                        .to_string(),
                    downloads: format::compact_count(i64::from(
                        version.downloads,
                    )),
                }
            })
            .collect();

        let mut blocks = Vec::new();
        let mut image_urls = Vec::new();
        for block in markdown::parse(&project.body) {
            let (doc, url) = doc_from_block(block);
            blocks.push(doc);
            image_urls.push(url);
        }

        let categories: Vec<String> = project
            .categories
            .iter()
            .map(|category| format::capitalize(category))
            .collect();

        {
            let mut data = self.data();
            let state = &mut data.project;
            state.view.title = project.title;
            state.view.summary = project.description;
            state.view.downloads =
                format::compact_count(i64::from(project.downloads));
            state.view.followers =
                format::compact_count(i64::from(project.followers));
            state.view.details = categories.join(", ");
            state.view.license = project.license.name;
            state.view.kind = kind_for_type(&project.project_type);
            state.view.blocks = blocks;
            state.view.versions = version_rows;
            state.view.loading = false;
            state.view.error = String::new();
            state.icon_url = project.icon_url.or(state.icon_url.take());
            state.image_urls = image_urls;
            state.latest_version = latest_version;
        }
        self.render();
        self.fetch_project_images(seq).await;
    }

    /// Downloads the icon and the pictures of the open project.
    async fn fetch_project_images(&self, seq: u64) {
        let (icon_url, pictures) = {
            let data = self.data();
            let state = &data.project;
            let pictures: Vec<(usize, String)> = state
                .image_urls
                .iter()
                .enumerate()
                .filter_map(|(index, url)| {
                    url.clone().map(|url| (index, url))
                })
                .collect();
            let icon_url = state
                .view
                .icon
                .is_none()
                .then(|| state.icon_url.clone())
                .flatten();
            (icon_url, pictures)
        };

        let dir = std::env::temp_dir().join("isl-icons");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }

        let mut tasks = JoinSet::new();
        if let Some(url) = icon_url {
            let this = self.clone();
            let dir = dir.clone();
            tasks.spawn(async move {
                let Some(path) = download_icon(&this.http, &url, &dir).await
                else {
                    return;
                };
                if this.project_seq.load(Ordering::SeqCst) == seq {
                    this.data().project.view.icon = Some(path);
                    this.render();
                }
            });
        }
        for (index, url) in pictures {
            let this = self.clone();
            let dir = dir.clone();
            tasks.spawn(async move {
                let Some(path) = download_icon(&this.http, &url, &dir).await
                else {
                    return;
                };
                if this.project_seq.load(Ordering::SeqCst) != seq {
                    return;
                }
                {
                    let mut data = this.data();
                    if let Some(block) = data.project.view.blocks.get_mut(index)
                    {
                        block.image = Some(path);
                    }
                }
                this.render();
            });
        }
        while tasks.join_next().await.is_some() {}
    }

    /// Installs the open project. An empty version means "the best one".
    fn project_install(&self, version_id: String) {
        let version_id = (!version_id.is_empty()).then_some(version_id);
        let (project_id, kind, title, icon_url, latest) = {
            let data = self.data();
            let state = &data.project;
            (
                state.view.id.clone(),
                state.view.kind,
                state.view.title.clone(),
                state.icon_url.clone(),
                state.latest_version.clone(),
            )
        };

        if kind < 0 {
            self.set_status("ISL cannot install this kind of project yet.");
        } else if kind == 1 {
            match version_id.or(latest) {
                Some(version) => self.install_modpack_version(
                    project_id, version, title, icon_url,
                ),
                None => self.set_status("This modpack has no version to install."),
            }
        } else {
            self.ask_instance(PendingInstall {
                project_id,
                version_id,
                kind,
            });
        }
    }

    /// Opens a link of a project description in the browser.
    fn open_link(&self, address: &str) {
        let Ok(url) = url::Url::parse(address) else {
            return;
        };
        // Descriptions are written by other people, never open anything but
        // web pages.
        if !matches!(url.scheme(), "http" | "https") {
            return;
        }
        if let Err(error) = open::that_detached(url.as_str()) {
            self.set_status(format!("Could not open the link: {error}"));
        }
    }

    // ------------------------------------------------- create and import

    fn set_create(&self, open: bool, error: &str, busy: bool) {
        let error = error.to_string();
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            ui.set_create_open(open);
            ui.set_create_error(error.into());
            ui.set_create_busy(busy);
        });
    }

    /// Opens the "New instance" dialog and loads the Minecraft versions.
    fn create_start(&self) {
        self.set_create(true, "", false);
        let this = self.clone();
        self.rt.spawn(async move {
            this.load_game_versions().await;
        });
    }

    async fn load_game_versions(&self) {
        match theseus::metadata::get_minecraft_versions().await {
            Ok(catalog) => {
                let releases: Vec<String> = catalog
                    .versions
                    .iter()
                    .filter(|version| version.ty == VersionType::Release)
                    .map(|version| version.id.0.clone())
                    .collect();
                self.data().latest_release = catalog.latest.release.0.clone();

                let _ = self.ui.upgrade_in_event_loop(move |ui| {
                    let names: Vec<SharedString> =
                        releases.into_iter().map(SharedString::from).collect();
                    ui.set_game_versions(ModelRc::new(VecModel::from(names)));
                });
            }
            Err(error) => {
                tracing::warn!("Could not load Minecraft versions: {error}");
                self.set_create(
                    true,
                    &format!("Could not load Minecraft versions: {error}"),
                    false,
                );
            }
        }
    }

    fn create_submit(&self, name: String, version: String, loader: String) {
        let name = name.trim().to_string();
        if name.is_empty() {
            self.set_create(true, "Give the instance a name.", false);
            return;
        }

        self.set_create(true, "", true);
        let this = self.clone();
        self.rt.spawn(async move {
            let version = if version.is_empty() {
                this.data().latest_release.clone()
            } else {
                version
            };
            if version.is_empty() {
                this.set_create(true, "Pick a Minecraft version.", false);
                return;
            }

            let loader = parse_loader(&loader);
            // Loaders need a version too, "stable" lets theseus pick it.
            let loader_version = (!matches!(loader, ModLoader::Vanilla))
                .then(|| "stable".to_string());

            let result = theseus::install::create_instance(
                name,
                version,
                loader,
                loader_version,
                None,
                None,
                InstanceLink::Unmanaged,
            )
            .await;

            match result {
                // The install runs in the background, the new instance shows
                // up in the library with a progress bar.
                Ok(_) => this.set_create(false, "", false),
                Err(error) => {
                    tracing::warn!("Could not create the instance: {error}");
                    this.set_create(
                        true,
                        &format!("Could not create the instance: {error}"),
                        false,
                    );
                }
            }
        });
    }

    /// Asks for a `.mrpack` file and installs it as a new instance.
    fn import_pack(&self) {
        let this = self.clone();
        self.rt.spawn(async move {
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Import a Modrinth modpack")
                .add_filter("Modrinth modpack", &["mrpack"])
                .pick_file()
                .await;
            let Some(file) = picked else {
                return;
            };

            this.set_status("Importing the modpack...");
            let location = CreatePackLocation::FromFile {
                path: file.path().to_path_buf(),
            };
            if let Err(error) =
                theseus::install::create_modpack_instance(location, None).await
            {
                tracing::warn!("Could not import the modpack: {error}");
                this.set_status(format!("Could not import the modpack: {error}"));
            }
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

    // ---------------------------------------------------------- Ely.by login

    fn ely_start(&self) {
        self.ely_attempt.fetch_add(1, Ordering::SeqCst);
        self.set_ely_login(1, "", Some(false));
    }

    fn ely_submit(&self, username: String, password: String, code: String) {
        let attempt = self.ely_attempt.load(Ordering::SeqCst);
        self.set_ely_login(2, "", None);
        let this = self.clone();
        self.rt.spawn(async move {
            let result = minecraft_auth::login_elyby(
                &username,
                &password,
                Some(code.as_str()),
            )
            .await;
            let abandoned = this.ely_attempt.load(Ordering::SeqCst) != attempt;

            match result {
                Ok(ElyByLogin::SignedIn(_)) => {
                    if !abandoned {
                        this.set_ely_login(0, "", Some(false));
                    }
                    this.reload_accounts().await;
                }
                Ok(ElyByLogin::TwoFactorRequired) if !abandoned => {
                    this.set_ely_login(1, "", Some(true));
                }
                Err(error) if !abandoned => {
                    tracing::warn!("Ely.by sign-in failed: {error}");
                    this.set_ely_login(
                        1,
                        &format!("Sign-in failed: {error}"),
                        None,
                    );
                }
                _ => {}
            }
        });
    }

    fn ely_cancel(&self) {
        self.ely_attempt.fetch_add(1, Ordering::SeqCst);
        self.set_ely_login(0, "", Some(false));
    }
}

/// Maps the text of the loader box to a loader. Unknown text means vanilla.
fn parse_loader(text: &str) -> ModLoader {
    match text.to_lowercase().as_str() {
        "fabric" => ModLoader::Fabric,
        "quilt" => ModLoader::Quilt,
        "neoforge" => ModLoader::NeoForge,
        "forge" => ModLoader::Forge,
        _ => ModLoader::Vanilla,
    }
}

/// Saves a search result icon in `dir` and returns where it is. Icons that
/// were downloaded before are reused.
async fn download_icon(
    http: &reqwest::Client,
    address: &str,
    dir: &Path,
) -> Option<PathBuf> {
    use std::hash::{DefaultHasher, Hash, Hasher};

    // Only pictures served over HTTPS are fetched.
    let parsed = url::Url::parse(address).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }

    let extension = Path::new(parsed.path())
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| {
            extension.len() <= 5
                && extension.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .unwrap_or("png");

    let mut hasher = DefaultHasher::new();
    address.hash(&mut hasher);
    let path = dir.join(format!("{:016x}.{extension}", hasher.finish()));
    if path.exists() {
        return Some(path);
    }

    let bytes = http
        .get(address)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .bytes()
        .await
        .ok()?;
    // An icon is a small picture, anything bigger is not worth keeping.
    if bytes.len() > 5 * 1024 * 1024 {
        return None;
    }

    std::fs::write(&path, &bytes).ok()?;
    Some(path)
}

/// The Browse tab of a Modrinth project type, -1 when ISL cannot install it.
fn kind_for_type(project_type: &str) -> i32 {
    match project_type {
        "mod" => 0,
        "modpack" => 1,
        "resourcepack" => 2,
        "shader" => 3,
        _ => -1,
    }
}

/// Turns a markdown block into what the UI shows, plus the address of its
/// picture when it has one.
fn doc_from_block(block: Block) -> (DocData, Option<String>) {
    let mut doc = DocData::default();
    let mut image_url = None;

    match block {
        Block::Heading { level, text } => {
            doc.kind = 1;
            doc.level = i32::from(level);
            doc.text = text;
        }
        Block::Text(markdown) => {
            doc.kind = 0;
            doc.markdown = markdown;
        }
        Block::Quote(markdown) => {
            doc.kind = 2;
            doc.markdown = markdown;
        }
        Block::Code(text) => {
            doc.kind = 3;
            doc.text = text;
        }
        Block::Image { url, alt } => {
            doc.kind = 4;
            doc.text = alt;
            image_url = Some(url);
        }
        Block::Rule => doc.kind = 5,
    }
    (doc, image_url)
}

/// One installed file of an instance, as the instance page lists it.
fn content_row(item: &ContentItem) -> ContentData {
    let title = item
        .project
        .as_ref()
        .map(|project| project.title.clone())
        .or_else(|| {
            item.embedded_metadata
                .as_ref()
                .and_then(|metadata| metadata.name.clone())
        })
        .unwrap_or_else(|| item.file_name.clone());

    let version = item
        .version
        .as_ref()
        .map(|version| version.version_number.clone())
        .or_else(|| {
            item.embedded_metadata
                .as_ref()
                .and_then(|metadata| metadata.version.clone())
        });

    let kind = match item.project_type {
        ProjectType::Mod => "Mod",
        ProjectType::DataPack => "Data pack",
        ProjectType::ResourcePack => "Resource pack",
        ProjectType::ShaderPack => "Shader",
    };
    let detail = match version {
        Some(version) => format!("{version}  •  {kind}"),
        None => kind.to_string(),
    };

    ContentData {
        path: item.file_path.clone(),
        title,
        detail,
        enabled: item.enabled,
        has_update: item.has_update,
        locked: item.locked,
    }
}

/// One world or server of an instance, as the instance page lists it.
fn world_row(world: &theseus::worlds::World) -> WorldData {
    let played = world
        .last_played
        .map(|time| format!("  •  last played {}", time.format("%Y-%m-%d")))
        .unwrap_or_default();

    match &world.details {
        WorldDetails::Singleplayer {
            path,
            game_mode,
            hardcore,
            locked,
        } => {
            let mode = match game_mode {
                SingleplayerGameMode::Survival => "Survival",
                SingleplayerGameMode::Creative => "Creative",
                SingleplayerGameMode::Adventure => "Adventure",
                SingleplayerGameMode::Spectator => "Spectator",
            };
            let hardcore = if *hardcore { "  •  Hardcore" } else { "" };
            WorldData {
                id: path.clone(),
                name: world.name.clone(),
                detail: format!("Singleplayer  •  {mode}{hardcore}{played}"),
                server: false,
                locked: *locked,
            }
        }
        WorldDetails::Server { address, .. } => WorldData {
            id: address.clone(),
            name: world.name.clone(),
            detail: format!("Server  •  {address}{played}"),
            server: true,
            locked: false,
        },
    }
}

/// The picture files in a screenshots folder, newest first.
fn list_screenshots(dir: &Path) -> Vec<ShotData> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut files: Vec<(PathBuf, std::time::SystemTime)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let extension = path.extension()?.to_str()?.to_ascii_lowercase();
            if !matches!(extension.as_str(), "png" | "jpg" | "jpeg") {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((path, modified))
        })
        .collect();
    files.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    files.truncate(60);

    files
        .into_iter()
        .map(|(path, modified)| ShotData {
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            taken: DateTime::<chrono::Local>::from(modified)
                .format("%Y-%m-%d %H:%M")
                .to_string(),
            path: path.display().to_string(),
            thumb: None,
        })
        .collect()
}

/// A small copy of a screenshot, for the list.
fn make_thumbnail(path: &Path) -> Option<Bitmap> {
    let thumb = image::open(path).ok()?.thumbnail(320, 180).to_rgba8();
    let (width, height) = thumb.dimensions();
    Some(Bitmap {
        width,
        height,
        rgba: thumb.into_raw(),
    })
}

/// Reads a skin picture and tells whether it was made for the slim model.
/// `None` when the picture is not a valid skin.
fn guess_slim(bytes: &[u8]) -> Option<bool> {
    let picture = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = picture.dimensions();
    let valid = width == 64 && (height == 32 || height == 64);
    valid.then(|| skins::is_slim(picture.as_raw(), width, height))
}

/// Draws the standing figure of a skin picture.
fn make_skin_preview(bytes: &[u8], slim: bool) -> Option<Bitmap> {
    let picture = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = picture.dimensions();
    let rgba = skins::preview(picture.as_raw(), width, height, slim)?;
    Some(Bitmap {
        width: skins::PREVIEW_WIDTH,
        height: skins::PREVIEW_HEIGHT,
        rgba,
    })
}

/// Gets the bytes of a skin texture, from a data address or from Mojang.
async fn fetch_texture(http: &reqwest::Client, address: &str) -> Option<Vec<u8>> {
    let parsed = url::Url::parse(address).ok()?;

    match parsed.scheme() {
        "data" => skins::decode_data_url(address),
        "https" | "http" => {
            // Mojang hands out plain http addresses for textures, the same
            // server also speaks https.
            if parsed.host_str() != Some("textures.minecraft.net") {
                return None;
            }
            let secure = address.replacen("http://", "https://", 1);

            let bytes = http
                .get(secure)
                .send()
                .await
                .ok()?
                .error_for_status()
                .ok()?
                .bytes()
                .await
                .ok()?;
            (bytes.len() <= 1024 * 1024).then(|| bytes.to_vec())
        }
        _ => None,
    }
}

/// A Slint picture from raw RGBA bytes.
fn rgba_image(rgba: &[u8], width: u32, height: u32) -> slint::Image {
    slint::Image::from_rgba8(
        slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            rgba, width, height,
        ),
    )
}

/// Draws the back of a cape picture.
fn make_cape_preview(bytes: &[u8]) -> Option<Bitmap> {
    let picture = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = picture.dimensions();
    let rgba = skins::cape_preview(picture.as_raw(), width, height)?;
    Some(Bitmap {
        width: skins::CAPE_PREVIEW_WIDTH,
        height: skins::CAPE_PREVIEW_HEIGHT,
        rgba,
    })
}

/// A 64x64 skin picture as PNG bytes.
fn encode_png(rgba: &[u8]) -> Option<Vec<u8>> {
    let size = editor::SIZE as u32;
    let picture = image::RgbaImage::from_raw(size, size, rgba.to_vec())?;

    let mut bytes = Vec::new();
    picture
        .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .ok()?;
    Some(bytes)
}
