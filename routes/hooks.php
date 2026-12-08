<?php

/*
 * The editor's internal hooks: what the Rust worker hands back for the editor to run (the
 * plugins), under /internal/hooks/, signed by the worker (VerifyPanelSignature). nginx answers
 * them on the container's loopback only.
 */

use App\Http\Controllers\Internal\PluginHookController;
use Illuminate\Support\Facades\Route;

Route::post('plugins', PluginHookController::class);
