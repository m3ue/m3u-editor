<?php

use Spatie\LaravelSettings\Migrations\SettingsMigration;

return new class extends SettingsMigration
{
    public function up(): void
    {
        foreach (['general.allow_private_addresses', 'general.allow_private_sources'] as $setting) {
            if (! $this->migrator->exists($setting)) {
                $this->migrator->add($setting, false);
            }
        }
    }
};
