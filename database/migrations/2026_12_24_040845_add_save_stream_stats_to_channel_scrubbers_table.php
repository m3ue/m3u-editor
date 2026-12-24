<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    /**
     * Run the migrations.
     */
    public function up(): void
    {
        Schema::table('channel_scrubbers', function (Blueprint $table) {
            $table->boolean('save_stream_stats')->default(false);
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::table('channel_scrubbers', function (Blueprint $table) {
            $table->dropColumn('save_stream_stats');
        });
    }
};
