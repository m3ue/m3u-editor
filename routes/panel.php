<?php

/*
 * The panel API: the Filament panel's actions under /internal/panel/, signed by the editor
 * (VerifyPanelSignature). The Rust app serves the same routes (rust-worker/src/http/panel.rs)
 * and App\Services\RustPanel calls it there; these PHP routes answer what it hands back.
 */

use App\Http\Controllers\Panel\PanelController;
use App\Panel\Playlists\DuplicatePlaylists;
use App\Panel\Playlists\ProcessPlaylists;
use App\Panel\Playlists\ProcessPlaylistSeries;
use App\Panel\Playlists\ProcessPlaylistVod;
use App\Panel\Playlists\ResetPlaylistProcessing;
use App\Panel\Playlists\ResetPlaylists;
use Illuminate\Support\Facades\Route;

foreach ([
    ResetPlaylists::class,
    ResetPlaylistProcessing::class,
    ProcessPlaylists::class,
    ProcessPlaylistSeries::class,
    ProcessPlaylistVod::class,
    DuplicatePlaylists::class,
] as $action) {
    Route::post($action::PATH, PanelController::class)->defaults('action', $action);
}
