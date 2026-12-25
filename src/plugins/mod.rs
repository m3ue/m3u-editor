//! Plugins (`App\Plugins`): JavaScript extensions an admin drops into the editor's `plugins`
//! directory, reviews and trusts, then runs from their actions or the hooks they subscribe to.
//!
//! - `manifest`: `plugin.json`, its checks and the files' hashes.
//! - `manager`: discovery, trust and integrity, settings, and running actions and hooks.
//! - `installs`: uploaded and GitHub plugins, reviewed before they're installed, and uninstalling.
//! - `official`: the official plugins, and installs and updates from GitHub releases.
//! - `scaffold`: a new plugin's starter files.
//! - `runtime`: the QuickJS engine a run happens in, and `prelude.js`, the `ctx` API.
//! - `host`: what a plugin's `ctx` reaches, checked against its permissions.
//! - `managed`: the channels and the EPG a plugin makes and owns (marked with its id).
//! - `inventory`, `records` and `guides`: the user's playlists, channels, groups, stream profiles
//!   and guides, to read.
//! - `programmes`: a guide's cached programmes, to read and change.
//! - `native_jobs`: the editor's own jobs a plugin may ask for.
//! - `policy`: previewing and applying a live service with the native merge rules.
//! - `state`: a plugin's versioned JSON document per user.
//! - `store`: its keyed entries per user, which may expire, and the names its runs lock.
//! - `tmdb`: TMDB lookups with the editor's key.
//! - `youtube`: yt-dlp lookups of YouTube URLs, through the proxy or the local binary.

mod guides;
mod host;
pub mod installs;
mod inventory;
mod managed;
pub mod manager;
pub mod manifest;
pub(crate) mod native_jobs;
pub mod official;
mod policy;
mod programmes;
mod records;
mod runtime;
pub mod scaffold;
mod state;
mod store;
mod tmdb;
mod youtube;

pub use manager::{dispatch_hook, settings_for};
pub use runtime::Outcome;
