<?php

/*
 * The panel API: the Filament panel's actions under /internal/panel/, signed by the editor
 * (VerifyPanelSignature). Every App\Panel\PanelAction under app/Panel is routed at its PATH.
 * The Rust app serves the same routes (rust-worker/src/http/panel.rs) and App\Services\RustPanel
 * calls it there; these PHP routes answer what it hands back.
 */

use App\Http\Controllers\Panel\PanelController;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Route;

foreach (File::allFiles(app_path('Panel')) as $file) {
    $action = 'App\\Panel\\'.str_replace(['/', '.php'], ['\\', ''], $file->getRelativePathname());
    if (is_subclass_of($action, PanelAction::class) && ! (new ReflectionClass($action))->isAbstract()) {
        Route::post($action::PATH, PanelController::class)->defaults('action', $action);
    }
}
