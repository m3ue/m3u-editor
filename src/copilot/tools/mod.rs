//! The Copilot's tools: the core ones it always has (asking the user, its memory, the records of
//! the editor's resources) and the global ones Settings > AI Copilot switches on, by the PHP
//! class names it saves.

mod actions;
mod content;
mod core;
mod database;
mod docs;
mod dvr;
mod epg;
mod record_hooks;
pub mod records;
mod write_guard;

use serde_json::Value;

use crate::copilot::{Context, Tool};

/// A global tool Settings > AI Copilot may switch on, by the PHP class it saves
/// (`copilot_global_tools`), and the tools it brings (none for those not ported yet).
pub struct Global {
    pub class: &'static str,
    pub label: &'static str,
    make: fn() -> Vec<Box<dyn Tool>>,
}

const fn global(class: &'static str, label: &'static str, make: fn() -> Vec<Box<dyn Tool>>) -> Global {
    Global { class, label, make }
}

pub const GLOBAL_TOOLS: &[Global] = &[
    global(
        "App\\Filament\\CopilotTools\\SearchDocsTool",
        "Search Documentation",
        || vec![Box::new(docs::SearchDocs)],
    ),
    global(
        "App\\Filament\\CopilotTools\\EpgMappingStateTool",
        "EPG Mapper: Mapping State",
        || vec![Box::new(epg::MappingState)],
    ),
    global(
        "App\\Filament\\CopilotTools\\EpgChannelMatcherTool",
        "EPG Mapper: Channel Matcher",
        || vec![Box::new(epg::ChannelMatcher)],
    ),
    global(
        "App\\Filament\\CopilotTools\\EpgMappingApplyTool",
        "EPG Mapper: Apply Mappings",
        || vec![Box::new(epg::MappingApply)],
    ),
    global(
        "App\\Filament\\CopilotTools\\GetDatabaseSchemaTool",
        "Database: Get Schema",
        || vec![Box::new(database::Schema)],
    ),
    global(
        "App\\Filament\\CopilotTools\\ExecuteDatabaseQueryTool",
        "Database: Execute Query",
        || vec![Box::new(database::Query)],
    ),
    global("App\\Filament\\CopilotTools\\DvrOverviewTool", "DVR: Overview", || {
        vec![Box::new(dvr::Overview)]
    }),
    global("App\\Filament\\CopilotTools\\DvrScheduleTool", "DVR: Schedule", || {
        vec![Box::new(dvr::Schedule)]
    }),
    global(
        "App\\Filament\\CopilotTools\\VodContentSearchTool",
        "Content: VOD Search",
        || vec![Box::new(content::VodSearch)],
    ),
    global(
        "App\\Filament\\CopilotTools\\NetworkContentBulkAddTool",
        "Content: Network Bulk Add",
        || vec![Box::new(content::NetworkBulkAdd)],
    ),
    global(
        "App\\Filament\\CopilotTools\\NetworkContentPinTool",
        "Content: Pin to Timeslot",
        || vec![Box::new(content::NetworkPin)],
    ),
    global(
        "App\\Filament\\CopilotTools\\CustomPlaylistItemsTool",
        "Content: Custom Playlist Items",
        || vec![Box::new(actions::CustomPlaylistItems)],
    ),
    global(
        "App\\Filament\\CopilotTools\\PlaylistActionTool",
        "Playlists: Run Actions",
        || vec![Box::new(actions::PlaylistAction)],
    ),
    global("App\\Filament\\CopilotTools\\EpgActionTool", "EPG: Run Actions", || {
        vec![Box::new(actions::EpgAction)]
    }),
];

/// The global tools switched on in `context`'s settings.
pub fn enabled(context: &Context) -> Vec<&'static Global> {
    let picked: Vec<&str> = context
        .settings
        .value("copilot_global_tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    GLOBAL_TOOLS
        .iter()
        .filter(|global| picked.contains(&global.class))
        .collect()
}

/// The tools the Copilot has for `context`: the core ones, then the global ones switched on.
pub fn for_context(context: &Context) -> Vec<Box<dyn Tool>> {
    let mut tools = core::tools();
    tools.extend(records::tools());
    for global in enabled(context) {
        tools.extend((global.make)());
    }
    tools
}

/// The name of `ask_user`, whose pause the chat answers with the user's words.
pub const ASK_USER: &str = core::ASK_USER;

pub use core::{memories, options as core_options};
