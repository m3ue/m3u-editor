//! The staged chunks between the two import phases: one JSON line per chunk, in the order
//! the PHP import creates its `Job` rows (live groups, then VOD groups).

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use super::StagedChunk;

pub struct Writer(BufWriter<File>);

impl Writer {
    pub fn create(path: &Path) -> std::io::Result<Self> {
        Ok(Self(BufWriter::new(File::create(path)?)))
    }

    pub fn write(&mut self, chunk: &StagedChunk) -> std::io::Result<()> {
        serde_json::to_writer(&mut self.0, chunk)?;
        self.0.write_all(b"\n")
    }

    pub fn finish(mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// Every staged chunk, in order.
pub fn read(path: &Path) -> std::io::Result<impl Iterator<Item = std::io::Result<StagedChunk>>> {
    let lines = BufReader::new(File::open(path)?).lines();
    Ok(lines.map(|line| serde_json::from_str(&line?).map_err(std::io::Error::other)))
}
