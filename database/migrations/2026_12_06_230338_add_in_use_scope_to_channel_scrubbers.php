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
            $table->boolean('scan_in_use')->default(false);
        });

        Schema::create('channel_scrubber_recoveries', function (Blueprint $table) {
            $table->foreignId('channel_scrubber_id')->constrained()->cascadeOnDelete();
            $table->foreignId('channel_id')->constrained()->cascadeOnDelete();
            $table->primary(['channel_scrubber_id', 'channel_id']);
            $table->index('channel_id');
        });
    }

    /**
     * Reverse the migrations.
     */
    public function down(): void
    {
        Schema::dropIfExists('channel_scrubber_recoveries');

        Schema::table('channel_scrubbers', function (Blueprint $table) {
            $table->dropColumn('scan_in_use');
        });
    }
};
