use laravel::queue::{Queueable, job};

/// `GenerateDvrNfo`: the `.nfo` sidecars of a completed recording, queued by post-processing,
/// metadata enrichment, the recordings' "Generate NFO" action and `dvr:generate-nfos`.
#[derive(Queueable)]
pub struct GenerateDvrNfo {
    pub recording_id: i64,
}

#[job(name = "dvr.nfo", tries = 2, backoff = [10.seconds(), 30.seconds()], timeout = 30.seconds())]
impl GenerateDvrNfo {
    async fn handle(self) -> laravel::Result<()> {
        crate::dvr::nfo::generate(self.recording_id).await
    }
}
