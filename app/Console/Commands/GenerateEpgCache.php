<?php

namespace App\Console\Commands;

use App\Jobs\GenerateEpgCache as GenerateEpgCacheJob;
use App\Models\Epg;
use Illuminate\Console\Command;

class GenerateEpgCache extends Command
{
    /**
     * The name and signature of the console command.
     *
     * @var string
     */
    protected $signature = 'app:epg-cache-generate {id : The EPG ID to cache}';

    /**
     * The console command description.
     *
     * @var string
     */
    protected $description = 'Queue cache generation for an EPG (built by the Rust worker)';

    /**
     * Execute the console command.
     */
    public function handle()
    {
        $id = $this->argument('id');

        $epg = Epg::find($id);
        if (! $epg) {
            $this->error("EPG with ID {$id} not found");

            return 1;
        }

        // The Rust worker builds the cache; the queued job hands it over and notifies when done
        dispatch(new GenerateEpgCacheJob($epg->uuid, notify: true));
        $this->info("Queued cache generation for EPG: {$epg->name}. You will be notified when it is done.");

        return 0;
    }
}
