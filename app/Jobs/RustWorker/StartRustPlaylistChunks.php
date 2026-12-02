<?php

namespace App\Jobs\RustWorker;

use App\Services\RustWorker;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

/**
 * The step of a PHP import chain (after CreateBackup) that hands the staged channel rows
 * to the Rust worker's `playlist.import-chunks` job.
 */
class StartRustPlaylistChunks implements ShouldQueue
{
    use Queueable;

    public $tries = 1;

    /**
     * @param  array<string, mixed>  $options
     * @param  array<string, mixed>  $context
     */
    public function __construct(
        public array $options,
        public array $context,
    ) {}

    public function handle(RustWorker $rustWorker): void
    {
        $rustWorker->importPlaylistChunks($this->options, $this->context);
    }
}
