<?php

namespace App\Filament\Resources\Series\Pages;

use App\Filament\Resources\Series\RelationManagers\EpisodesRelationManager;
use App\Filament\Resources\Series\SeriesResource;
use App\Panel\Series\UpdateSeries;
use App\Support\TmdbRating;
use App\Traits\AppliesTmdbSelection;
use Filament\Actions;
use Filament\Resources\Pages\ViewRecord;
use Illuminate\Contracts\Support\Htmlable;

class ViewSeries extends ViewRecord
{
    use AppliesTmdbSelection;

    protected static string $resource = SeriesResource::class;

    protected string $view = 'filament.resources.series.pages.view-series';

    public function getTitle(): string|Htmlable
    {
        return $this->record->name;
    }

    public function getAuth(): ?array
    {
        return null; // No auth for Series in the admin panel, will use admin auth
    }

    public function getSubheading(): string|Htmlable|null
    {
        $parts = [];

        if ($this->record->release_date) {
            $parts[] = $this->record->release_date;
        }

        if ($this->record->genre) {
            $parts[] = $this->record->genre;
        }

        if ($this->record->rating && ! TmdbRating::isVoteCountBelowThreshold($this->record->metadata['vote_count'] ?? null)) {
            $parts[] = '★ '.$this->record->rating;
        }

        return implode(' • ', $parts) ?: null;
    }

    protected function getHeaderActions(): array
    {
        return [
            Actions\Action::make('back')
                ->label(__('Back to Series'))
                ->url(SeriesResource::getUrl('index'))
                ->icon('heroicon-s-arrow-left')
                ->color('gray'),
            Actions\EditAction::make()
                ->label(__('Edit Series'))
                ->slideOver()
                ->color('gray')
                ->icon('heroicon-s-pencil'),
            SeriesResource::getCacheSeasonsAction(),
            Actions\Action::make('toggle_enabled')
                ->label(fn () => $this->record->enabled ? 'Disable Series' : 'Enable Series')
                ->icon(fn () => $this->record->enabled ? 'heroicon-o-x-circle' : 'heroicon-o-check-circle')
                ->color(fn () => $this->record->enabled ? 'danger' : 'success')
                ->action(function () {
                    $series = $this->getRecord();
                    UpdateSeries::run(['ids' => [$series->getKey()], 'values' => ['enabled' => ! $series->getAttribute('enabled')]]);
                    $series->refresh();
                    $this->refreshFormData(['enabled']);
                })
                ->requiresConfirmation(),
        ];
    }

    public function getRelationManagers(): array
    {
        return [
            EpisodesRelationManager::class,
        ];
    }
}
