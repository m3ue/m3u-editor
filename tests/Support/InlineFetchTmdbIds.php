<?php

namespace Tests\Support;

use App\Jobs\FetchTmdbIds;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Exception;

/**
 * FetchTmdbIds' lookups run on the Rust worker (checked against the PHP lookup by the tmdb parity
 * suite). This double runs the per-item PHP lookup the on-demand paths still use
 * (processVodChannel() and processSingleSeries()) over the job's scope instead, as the job did.
 */
class InlineFetchTmdbIds extends FetchTmdbIds
{
    public function handle(TmdbService $tmdb): void
    {
        $this->settings = app(GeneralSettings::class);
        $this->autoCreateGroups = (bool) $this->settings->tmdb_auto_create_groups;

        foreach ($this->buildVodQuery()?->orderBy('id')->get() ?? [] as $channel) {
            try {
                $this->processVodChannel($tmdb, $channel, $this->backfillEnrichment);
            } catch (Exception) {
                $this->errorCount++;
            }
        }
        foreach ($this->buildSeriesQuery()?->orderBy('id')->get() ?? [] as $series) {
            try {
                $this->processSingleSeries($tmdb, $series, $this->backfillEnrichment);
            } catch (Exception) {
                $this->errorCount++;
            }
        }
    }
}
