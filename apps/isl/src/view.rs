//! Turns plain data prepared on background threads into Slint models.
//!
//! Slint images are not `Send`, so the backend works with the plain structs
//! below and the conversion happens on the UI thread inside `apply`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use slint::{Image, ModelRc, VecModel};

use crate::{AccountRow, AppWindow, BrowseRow, InstanceRow, format};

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

/// Everything the UI needs to redraw.
#[derive(Debug)]
pub struct Snapshot {
    pub instances: Vec<InstanceData>,
    pub recent: Vec<InstanceData>,
    pub accounts: Vec<AccountData>,
    pub browse: Vec<BrowseData>,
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

    ui.set_account_name(snapshot.account_name.into());
    ui.set_signed_in(snapshot.signed_in);
}
