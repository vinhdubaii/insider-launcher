//! Turns plain data prepared on background threads into Slint models.
//!
//! Slint images are not `Send`, so the backend works with the plain structs
//! below and the conversion happens on the UI thread inside `apply`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use slint::{
    Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, StyledText, VecModel,
};

use crate::{
    AccountRow, AppWindow, BrowseRow, ContentRow, DocBlock, InstanceRow, LogRow,
    CapeRow, ProjectInfo, ShotRow, SkinRow, VersionRow, WorldRow, format,
};

/// An instance row that can travel between threads.
#[derive(Clone, Debug)]
pub struct InstanceData {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub played: String,
    pub icon: Option<PathBuf>,
    /// 0 = ready, 1 = starting or installing, 2 = running, 3 = unavailable.
    pub state: i32,
    pub progress: f32,
}

#[derive(Clone, Debug)]
pub struct AccountData {
    pub id: String,
    pub name: String,
    pub provider: &'static str,
    pub active: bool,
}

/// A search result row that can travel between threads.
#[derive(Clone, Debug)]
pub struct BrowseData {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub author: String,
    pub downloads: String,
    pub icon: Option<PathBuf>,
}

/// One piece of a project description (see `markdown::Block`).
#[derive(Clone, Debug, Default)]
pub struct DocData {
    /// 0 text, 1 heading, 2 quote, 3 code, 4 picture, 5 rule.
    pub kind: i32,
    pub level: i32,
    pub text: String,
    /// Markdown of kinds 0 and 2.
    pub markdown: String,
    pub image: Option<PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub struct VersionData {
    pub id: String,
    pub name: String,
    pub number: String,
    pub channel: String,
    pub meta: String,
    pub published: String,
    pub downloads: String,
}

/// The project page.
#[derive(Clone, Debug, Default)]
pub struct ProjectData {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub author: String,
    pub downloads: String,
    pub followers: String,
    pub details: String,
    pub license: String,
    pub icon: Option<PathBuf>,
    /// Browse tab of the project, -1 when ISL cannot install it.
    pub kind: i32,
    pub blocks: Vec<DocData>,
    pub versions: Vec<VersionData>,
    pub loading: bool,
    pub error: String,
}

/// One installed file of the open instance.
#[derive(Clone, Debug)]
pub struct ContentData {
    pub path: String,
    pub title: String,
    pub detail: String,
    pub enabled: bool,
    pub has_update: bool,
    pub locked: bool,
}

/// A singleplayer world or a saved server.
#[derive(Clone, Debug)]
pub struct WorldData {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub server: bool,
    pub locked: bool,
}

/// A small picture as raw RGBA bytes.
#[derive(Debug)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Bitmap {
    pub fn to_image(&self) -> Image {
        Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &self.rgba,
            self.width,
            self.height,
        ))
    }
}

/// A screenshot of an instance.
#[derive(Clone, Debug)]
pub struct ShotData {
    pub path: String,
    pub name: String,
    pub taken: String,
    pub thumb: Option<Arc<Bitmap>>,
}

/// A skin of the signed-in account.
#[derive(Clone, Debug)]
pub struct SkinData {
    pub key: String,
    pub name: String,
    pub detail: String,
    pub equipped: bool,
    pub custom: bool,
    pub preview: Option<Arc<Bitmap>>,
}

/// A cape of the signed-in account.
#[derive(Clone, Debug)]
pub struct CapeData {
    pub id: String,
    pub name: String,
    pub equipped: bool,
    pub preview: Option<Arc<Bitmap>>,
}

/// The skins page.
#[derive(Debug, Default)]
pub struct SkinsPage {
    pub capes: Vec<CapeData>,
    pub supported: bool,
    pub busy: bool,
    pub message: String,
    pub items: Vec<SkinData>,
}

#[derive(Clone, Debug)]
pub struct LogData {
    pub name: String,
    pub crash: bool,
}

/// The instance page.
#[derive(Debug, Default)]
pub struct InstancePage {
    pub info: Option<InstanceData>,
    pub content: Vec<ContentData>,
    pub logs: Vec<LogData>,
    pub worlds: Vec<WorldData>,
    pub shots: Vec<ShotData>,
    pub log_text: String,
    pub busy: bool,
    pub error: String,
}

/// Everything the UI needs to redraw.
#[derive(Debug)]
pub struct Snapshot {
    pub instances: Vec<InstanceData>,
    pub recent: Vec<InstanceData>,
    pub accounts: Vec<AccountData>,
    pub browse: Vec<BrowseData>,
    pub project: ProjectData,
    pub instance_page: InstancePage,
    pub skins: SkinsPage,
    pub account_name: String,
    pub signed_in: bool,
}

thread_local! {
    // Decoding an icon on every redraw would be wasteful. This lives on the UI
    // thread only, which is the only thread that creates Slint images.
    static ICONS: RefCell<HashMap<PathBuf, Option<Image>>> =
        RefCell::new(HashMap::new());
}

fn load_icon(path: &Path) -> Option<Image> {
    ICONS.with(|cache| {
        cache
            .borrow_mut()
            .entry(path.to_path_buf())
            .or_insert_with(|| Image::load_from_path(path).ok())
            .clone()
    })
}

fn to_row(data: InstanceData) -> InstanceRow {
    let icon = data.icon.as_deref().and_then(load_icon);

    InstanceRow {
        id: data.id.into(),
        initial: format::initial(&data.name).into(),
        name: data.name.into(),
        detail: data.detail.into(),
        played: data.played.into(),
        has_icon: icon.is_some(),
        icon: icon.unwrap_or_default(),
        state: data.state,
        progress: data.progress,
    }
}

fn to_browse_row(data: BrowseData) -> BrowseRow {
    let icon = data.icon.as_deref().and_then(load_icon);

    BrowseRow {
        id: data.id.into(),
        initial: format::initial(&data.name).into(),
        name: data.name.into(),
        summary: data.summary.into(),
        author: data.author.into(),
        downloads: data.downloads.into(),
        has_icon: icon.is_some(),
        icon: icon.unwrap_or_default(),
    }
}

fn to_doc_block(data: DocData) -> DocBlock {
    let styled = if data.markdown.is_empty() {
        StyledText::default()
    } else {
        // Plain text is the safe way out when Slint dislikes the markup.
        StyledText::from_markdown(&data.markdown)
            .unwrap_or_else(|_| StyledText::from_plain_text(&data.markdown))
    };
    let image = data.image.as_deref().and_then(load_icon);

    DocBlock {
        kind: data.kind,
        level: data.level,
        text: data.text.into(),
        styled,
        has_image: image.is_some(),
        image: image.unwrap_or_default(),
    }
}

fn apply_project(ui: &AppWindow, project: ProjectData) {
    let icon = project.icon.as_deref().and_then(load_icon);
    ui.set_project_info(ProjectInfo {
        id: project.id.into(),
        initial: format::initial(&project.title).into(),
        title: project.title.into(),
        summary: project.summary.into(),
        author: project.author.into(),
        downloads: project.downloads.into(),
        followers: project.followers.into(),
        details: project.details.into(),
        license: project.license.into(),
        has_icon: icon.is_some(),
        icon: icon.unwrap_or_default(),
        kind: project.kind,
    });

    let blocks: Vec<DocBlock> =
        project.blocks.into_iter().map(to_doc_block).collect();
    ui.set_project_blocks(ModelRc::new(VecModel::from(blocks)));

    let versions: Vec<VersionRow> = project
        .versions
        .into_iter()
        .map(|version| VersionRow {
            id: version.id.into(),
            name: version.name.into(),
            number: version.number.into(),
            channel: version.channel.into(),
            meta: version.meta.into(),
            published: version.published.into(),
            downloads: version.downloads.into(),
        })
        .collect();
    ui.set_project_versions(ModelRc::new(VecModel::from(versions)));

    ui.set_project_loading(project.loading);
    ui.set_project_error(project.error.into());
}

fn apply_instance_page(ui: &AppWindow, page: InstancePage) {
    let info = page.info.map(to_row).unwrap_or_default();
    ui.set_instance_info(info);

    let content: Vec<ContentRow> = page
        .content
        .into_iter()
        .map(|item| ContentRow {
            path: item.path.into(),
            title: item.title.into(),
            detail: item.detail.into(),
            enabled: item.enabled,
            has_update: item.has_update,
            locked: item.locked,
        })
        .collect();
    ui.set_instance_content(ModelRc::new(VecModel::from(content)));

    let logs: Vec<LogRow> = page
        .logs
        .into_iter()
        .map(|log| LogRow {
            name: log.name.into(),
            crash: log.crash,
        })
        .collect();
    ui.set_instance_logs(ModelRc::new(VecModel::from(logs)));

    let worlds: Vec<WorldRow> = page
        .worlds
        .into_iter()
        .map(|world| WorldRow {
            id: world.id.into(),
            name: world.name.into(),
            detail: world.detail.into(),
            server: world.server,
            locked: world.locked,
        })
        .collect();
    ui.set_instance_worlds(ModelRc::new(VecModel::from(worlds)));

    let shots: Vec<ShotRow> = page
        .shots
        .into_iter()
        .map(|shot| {
            let thumb = shot.thumb.as_deref().map(Bitmap::to_image);
            ShotRow {
                path: shot.path.into(),
                name: shot.name.into(),
                taken: shot.taken.into(),
                has_thumb: thumb.is_some(),
                thumb: thumb.unwrap_or_default(),
            }
        })
        .collect();
    ui.set_instance_shots(ModelRc::new(VecModel::from(shots)));

    // Setting the same big text again would reset the scroll position.
    if ui.get_instance_log_text() != page.log_text.as_str() {
        ui.set_instance_log_text(page.log_text.into());
    }
    ui.set_instance_busy(page.busy);
    ui.set_instance_error(page.error.into());
}

fn apply_skins(ui: &AppWindow, page: SkinsPage) {
    let skins: Vec<SkinRow> = page
        .items
        .into_iter()
        .map(|skin| {
            let preview = skin.preview.as_deref().map(Bitmap::to_image);
            SkinRow {
                key: skin.key.into(),
                name: skin.name.into(),
                detail: skin.detail.into(),
                equipped: skin.equipped,
                custom: skin.custom,
                has_preview: preview.is_some(),
                preview: preview.unwrap_or_default(),
            }
        })
        .collect();
    ui.set_skins(ModelRc::new(VecModel::from(skins)));

    let capes: Vec<CapeRow> = page
        .capes
        .into_iter()
        .map(|cape| {
            let preview = cape.preview.as_deref().map(Bitmap::to_image);
            CapeRow {
                id: cape.id.into(),
                name: cape.name.into(),
                equipped: cape.equipped,
                has_preview: preview.is_some(),
                preview: preview.unwrap_or_default(),
            }
        })
        .collect();
    ui.set_capes(ModelRc::new(VecModel::from(capes)));
    ui.set_skins_supported(page.supported);
    ui.set_skins_busy(page.busy);
    ui.set_skins_message(page.message.into());
}

fn rows_model(rows: Vec<InstanceData>) -> ModelRc<InstanceRow> {
    let rows: Vec<InstanceRow> = rows.into_iter().map(to_row).collect();
    ModelRc::new(VecModel::from(rows))
}

/// Pushes a snapshot into the window. Must run on the UI thread.
pub fn apply(ui: &AppWindow, snapshot: Snapshot) {
    ui.set_instances(rows_model(snapshot.instances));
    ui.set_recent(rows_model(snapshot.recent));

    let accounts: Vec<AccountRow> = snapshot
        .accounts
        .into_iter()
        .map(|account| AccountRow {
            id: account.id.into(),
            name: account.name.into(),
            provider: account.provider.into(),
            active: account.active,
        })
        .collect();
    ui.set_accounts(ModelRc::new(VecModel::from(accounts)));

    let browse: Vec<BrowseRow> =
        snapshot.browse.into_iter().map(to_browse_row).collect();
    ui.set_browse_results(ModelRc::new(VecModel::from(browse)));

    apply_project(ui, snapshot.project);
    apply_instance_page(ui, snapshot.instance_page);
    apply_skins(ui, snapshot.skins);

    ui.set_account_name(snapshot.account_name.into());
    ui.set_signed_in(snapshot.signed_in);
}
