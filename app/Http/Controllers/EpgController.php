<?php

namespace App\Http\Controllers;

use App\Models\Epg;
use App\Services\RustWorker;
use Dedoc\Scramble\Attributes\Group;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Request;

#[Group('EPG', 'Trigger an EPG sync.', weight: 60)]
class EpgController extends Controller
{
    /**
     * Sync the selected EPG.
     *
     * Use the `uuid` parameter to select the EPG to refresh.
     * You can find the EPG UUID by using the `User > Get your EPGs` endpoint.
     *
     *
     * @return JsonResponse
     *
     * @unauthenticated
     *
     * @response array{message: "EPG is currently being synced..."}
     */
    public function refreshEpg(Request $request, string $uuid)
    {
        $request->validate([
            // If true, will force a refresh of the EPG, ignoring any scheduling. Default is true.
            'force' => 'boolean',
        ]);

        // Fetch the EPG
        $epg = Epg::where('uuid', $uuid)->firstOrFail();

        if ($epg->isSchedulesDirectDisabled()) {
            return response()->json([
                'message' => "EPG \"{$epg->name}\" can't be synced while SchedulesDirect is disabled.",
            ], 409);
        }

        // Refresh the EPG
        // Refresh the playlist
        app(RustWorker::class)->processEpgImport($epg, (bool) ($request->force ?? true));

        return response()->json([
            'message' => "EPG \"{$epg->name}\" is currently being synced...",
        ]);
    }
}
