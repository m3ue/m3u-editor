<?php

namespace App\Filament\Resources\DvrRecordingRules\Pages;

use App\Filament\Concerns\HasDvrMatchedAiringsPreviewCache;
use App\Filament\Resources\DvrRecordingRules\DvrRecordingRuleResource;
use App\Services\RustWorker;
use Filament\Actions;
use Filament\Resources\Pages\EditRecord;

class EditDvrRecordingRule extends EditRecord
{
    use HasDvrMatchedAiringsPreviewCache;

    protected static string $resource = DvrRecordingRuleResource::class;

    protected function getHeaderActions(): array
    {
        return [
            Actions\DeleteAction::make(),
        ];
    }

    protected function afterSave(): void
    {
        // Dispatch immediate scheduler tick so any newly-matching recordings materialise quickly.
        app(RustWorker::class)->tickDvrScheduler();
    }
}
