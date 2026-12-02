<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    /**
     * Failed jobs of the opt-in Rust worker (rust-worker/). Laravel for Rust's failed-jobs
     * schema differs from PHP's `failed_jobs` (job_id/error vs uuid/exception), so the worker
     * records its failures here instead. Matches its `queue::tables!` failed_jobs table.
     */
    public function up(): void
    {
        Schema::create('rust_failed_jobs', function (Blueprint $table): void {
            $table->id();
            $table->string('job_id', 36)->unique();
            $table->string('connection');
            $table->string('queue');
            $table->longText('payload');
            $table->longText('error');
            $table->timestamp('failed_at');

            $table->index(['connection', 'queue', 'failed_at']);
        });
    }

    public function down(): void
    {
        Schema::dropIfExists('rust_failed_jobs');
    }
};
