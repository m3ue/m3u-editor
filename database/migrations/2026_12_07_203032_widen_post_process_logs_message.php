<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    /**
     * A post process log keeps the webhook's response or the script's output, which is often
     * longer than the 255 characters a string column holds (the insert then failed and the
     * run was lost). On PostgreSQL, varchar to text changes no rows, so the table isn't rewritten.
     */
    public function up(): void
    {
        Schema::table('post_process_logs', function (Blueprint $table): void {
            $table->text('message')->nullable()->change();
        });
    }

    public function down(): void
    {
        Schema::table('post_process_logs', function (Blueprint $table): void {
            $table->string('message')->nullable()->change();
        });
    }
};
