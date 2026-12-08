<?php

namespace App\Http\Controllers\Internal;

use App\Http\Controllers\Controller;
use App\Plugins\PluginHookDispatcher;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Request;

/**
 * A plugin hook the Rust worker fires (rust-worker/src/support/plugin_hooks.rs), such as
 * `playlist.synced` once it finished a sync: each enabled plugin that declares the hook is
 * invoked, as PluginHookDispatcher::dispatch() does for the editor's own hooks. Any hook name
 * goes through, so a new hook needs no new route. Signed by the worker (VerifyPanelSignature).
 */
class PluginHookController extends Controller
{
    public function __invoke(Request $request, PluginHookDispatcher $dispatcher): JsonResponse
    {
        $validated = $request->validate([
            'hook' => ['required', 'string', 'max:255'],
            'payload' => ['present', 'array'],
            'options' => ['present', 'array'],
        ]);

        $plugins = $dispatcher->dispatch($validated['hook'], $validated['payload'], $validated['options']);

        return response()->json(['plugins' => $plugins->pluck('id')->values()]);
    }
}
