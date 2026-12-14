//! DVR: the programmes recording rules match against, scheduling and starting recordings,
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
pub mod recorder;
pub mod recording;
pub mod retention;
pub mod scheduler;
pub mod browse;
pub mod show_metadata;
pub mod tick;
