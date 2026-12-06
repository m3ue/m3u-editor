<?php

namespace App\Http\Controllers\Panel;

use App\Http\Controllers\Controller;
use App\Panel\PanelAction;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Request;

/**
 * Serves a panel API route (routes/panel.php) with its PHP action, the same contract the
 * Rust app answers. Kept until the Rust app is the only one (step 7).
 */
class PanelController extends Controller
{
    public function __invoke(Request $request): JsonResponse
    {
        /** @var class-string<PanelAction> $action */
        $action = $request->route()?->defaults['action'];

        return response()->json(app($action)->handle($request->user(), (array) $request->json()->all()));
    }
}
