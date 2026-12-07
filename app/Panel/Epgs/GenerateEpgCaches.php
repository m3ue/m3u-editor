<?php

namespace App\Panel\Epgs;

use App\Enums\Status;
use App\Jobs\GenerateEpgCache;
use App\Models\Epg;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;

/**
 * Generate Cache: each EPG's cache is rebuilt in the background, notifying on completion.
 */
class GenerateEpgCaches extends PanelAction
{
    public const PATH = 'epgs/cache';

    /**
     * @param  array<string, mixed>  $input
     * @return array{caching: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $caching = [];
        foreach ($this->authorized($user, $input, Epg::class) as $epg) {
            $epg->update([
                'status' => Status::Processing,
                'cache_progress' => 0,
            ]);
            Bus::dispatch(new GenerateEpgCache($epg->uuid, notify: true));
            $caching[] = $epg->getKey();
        }

        return ['caching' => $caching];
    }
}
