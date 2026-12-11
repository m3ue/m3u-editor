<?php

/*
 * The panel API: the Filament panel's actions under /internal/panel/, signed by the editor
 * (VerifyPanelSignature). Every App\Panel\PanelAction under app/Panel is routed at its PATH.
 * The Rust app serves the same routes (rust-worker/src/http/handlers/panel.rs) and App\Services\RustPanel
 * calls it there; these PHP routes answer what it hands back.
 */

use App\Http\Controllers\Panel\PanelController;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Route;

foreach (PanelAction::all() as $path => $action) {
    Route::post($path, PanelController::class)->defaults('action', $action);
}
