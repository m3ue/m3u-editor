//! `channels.json`, written like `EpgCacheService::saveChannelBatchOptimized()`: batches of
//! 5,000 distinct ids, the first written as-is and each later one `array_merge()`d onto the
//! decoded file. PHP's array rules decide the keys (numeric ids become ints and are
//! renumbered by every merge), and `getCachedChannels()` serves those keys as channel ids.

use std::fs;
use std::path::PathBuf;

use crate::support::json;
use serde::Serialize;

const BATCH_SIZE: usize = 5000;

#[derive(Debug, Clone, Serialize)]
pub struct CachedChannel {
    pub id: String,
    pub display_name: String,
    pub icon: String,
    pub lang: String,
}

pub struct ChannelsFile {
    path: PathBuf,
    batch: json::Array<CachedChannel>,
    written: Option<json::Array<CachedChannel>>,
}

impl ChannelsFile {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            batch: json::Array::default(),
            written: None,
        }
    }

    pub fn add(&mut self, channel: CachedChannel) -> std::io::Result<()> {
        self.batch.set(json::Key::from_php_string(&channel.id), channel);
        if self.batch.len() >= BATCH_SIZE {
            self.flush()?;
        }
        Ok(())
    }

    /// Writes the pending batch, if any, like the editor does after each batch and at the end.
    pub fn flush(&mut self) -> std::io::Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }

        let batch = std::mem::take(&mut self.batch);
        let contents = match self.written.take() {
            None => batch,
            Some(existing) => existing.merge(batch),
        };
        fs::write(&self.path, contents.json_encode())?;
        self.written = Some(contents);

        Ok(())
    }
}
