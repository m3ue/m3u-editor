//! DVR: the programmes recording rules match against, scheduling a new rule's recordings,
//! their status broadcasts, post-processing a finished capture, and recording retention.

pub mod actions;
pub mod artwork;
pub mod comskip;
pub mod enrich;
pub mod events;
pub mod files;
pub mod hls;
pub mod library;
pub mod nfo;
pub mod post_process;
pub mod programmes;
pub mod recording;
pub mod retention;
pub mod scheduler;
