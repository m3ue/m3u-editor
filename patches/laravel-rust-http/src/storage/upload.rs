//! Copies an uploaded file to a disk.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use futures_util::TryFutureExt as _;

use crate::error::ErrorInternals as _;
use crate::http::PendingStore;

impl<'a> IntoFuture for PendingStore<'a> {
    type Output = crate::Result<String>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        let caller = self.caller;
        let stored = async move {
            let manager = super::manager();
            let disk = match self.disk {
                Some(name) => manager.disk(&name)?,
                None => manager.default_disk()?,
            };
            match self.name {
                Some(name) => disk.put_file_as(&self.directory, self.file, &name).await,
                None => disk.put_file(&self.directory, self.file).await,
            }
        };

        Box::pin(stored.map_err(move |error| error.returned_at(caller)))
    }
}
