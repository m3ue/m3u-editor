<?php

use Spatie\LaravelSettings\Migrations\SettingsMigration;

return new class extends SettingsMigration
{
    public function up(): void
    {
        if (! $this->migrator->exists('general.tmdb_series_batch_size')) {
            $this->migrator->add('general.tmdb_series_batch_size', 100);
        }
    }

    public function down(): void
    {
        if ($this->migrator->exists('general.tmdb_series_batch_size')) {
            $this->migrator->delete('general.tmdb_series_batch_size');
        }
    }
};
