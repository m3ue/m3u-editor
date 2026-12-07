<?php

namespace App\Filament\Resources\Categories\Pages;

use App\Filament\Actions\FetchTmdbIdsForGroupsAction;
use App\Filament\Actions\SortSeriesByDateAction;
use App\Filament\Resources\Categories\CategoryResource;
use App\Models\Category;
use App\Panel\Tmdb\ReclassifyTmdbGenres;
use App\Services\PlaylistService;
use App\Services\TmdbService;
use Filament\Actions\Action;
use Filament\Actions\ActionGroup;
use Filament\Forms\Components\Select;
use Filament\Notifications\Notification;
use Filament\Resources\Pages\EditRecord;
use Filament\Schemas\Components\Utilities\Get;
use Illuminate\Database\Eloquent\Collection;

class EditCategory extends EditRecord
{
    protected static string $resource = CategoryResource::class;

    protected function getHeaderActions(): array
    {
        return [
            ActionGroup::make([
                PlaylistService::getAddGroupsToPlaylistAction('add', 'series'),
                PlaylistService::getAddGroupsToBouquetAction(type: 'category'),
                Action::make('move')
                    ->label(__('Move Series to Category'))
                    ->schema([
                        Select::make('category')
                            ->required()
                            ->live()
                            ->label(__('Category'))
                            ->helperText(__('Select the category you would like to move the series to.'))
                            ->options(fn (Get $get, $record) => Category::query()->assignableTarget()->where(['user_id' => auth()->id(), 'playlist_id' => $record->playlist_id])->get(['name', 'id'])->pluck('name', 'id'))
                            ->searchable(),
                    ])
                    ->action(function (Category $record, array $data): void {
                        CategoryResource::moveSeries(new Collection([$record]), (int) $data['category']);
                    })->after(function ($livewire) {
                        $livewire->dispatch('refreshRelation');
                        Notification::make()
                            ->success()
                            ->title(__('Series moved to category'))
                            ->body(__('The series have been moved to the chosen category.'))
                            ->send();
                    })
                    ->requiresConfirmation()
                    ->icon('heroicon-o-arrows-right-left')
                    ->modalIcon('heroicon-o-arrows-right-left')
                    ->modalDescription(__('Move the series to another category.'))
                    ->modalSubmitActionLabel(__('Move now')),
                SortSeriesByDateAction::forCategory(refreshRelation: true),
                Action::make('reclassify_tmdb_genres')
                    ->label(__('Reclassify to TMDB Genres'))
                    ->icon('heroicon-o-tag')
                    ->action(function (Category $record, Action $action): void {
                        if (! app(TmdbService::class)->isConfigured()) {
                            Notification::make()
                                ->danger()
                                ->title(__('TMDB API Key Required'))
                                ->body(__('Please configure your TMDB API key in Settings > TMDB before using this feature.'))
                                ->duration(10000)
                                ->send();
                            $action->halt();
                        }

                        ReclassifyTmdbGenres::run(['type' => 'series', 'playlist_id' => $record->playlist_id]);
                    })
                    ->after(function (): void {
                        Notification::make()
                            ->success()
                            ->title(__('Reclassify started'))
                            ->body(__('You will be notified once complete.'))
                            ->send();
                    })
                    ->requiresConfirmation()
                    ->modalIcon('heroicon-o-tag')
                    ->modalDescription(__('Reclassify this playlist\'s Series categories to TMDB genres now? Series in non-genre-matching categories will be moved to Uncategorized. Categories protected by an Auto-Add to Custom Playlist rule are skipped.')),
                Action::make('process')
                    ->label(__('Fetch Provider Metadata'))
                    ->icon('heroicon-o-arrow-down-tray')
                    ->action(function (Category $record): void {
                        CategoryResource::processSeries(new Collection([$record]));
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Series are being processed'))
                            ->body(__('You will be notified once complete.'))
                            ->duration(10000)
                            ->send();
                    })
                    ->requiresConfirmation()
                    ->icon('heroicon-o-arrow-down-tray')
                    ->modalIcon('heroicon-o-arrow-down-tray')
                    ->modalDescription(__('Process series for this category now? Only enabled series will be processed. This will fetch all episodes and seasons for the category series. This may take a while depending on the number of series in the category.'))
                    ->modalSubmitActionLabel(__('Yes, process now')),
                FetchTmdbIdsForGroupsAction::make('series'),
                Action::make('sync')
                    ->label(__('Sync Series .strm files'))
                    ->action(function (Category $record): void {
                        CategoryResource::syncSeries(new Collection([$record]));
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('.strm files are being synced for current category series. Only enabled series will be synced.'))
                            ->body(__('You will be notified once complete.'))
                            ->duration(10000)
                            ->send();
                    })
                    ->requiresConfirmation()
                    ->icon('heroicon-o-document-arrow-down')
                    ->modalIcon('heroicon-o-document-arrow-down')
                    ->modalDescription(__('Sync category series .strm files now? This will generate .strm files for the enabled series at the path set for the series.'))
                    ->modalSubmitActionLabel(__('Yes, sync now')),
                Action::make('enable')
                    ->label(__('Enable category series'))
                    ->action(function (Category $record): void {
                        CategoryResource::setSeriesEnabled(new Collection([$record]), true);
                    })->after(function ($livewire) {
                        $livewire->dispatch('refreshRelation');
                        Notification::make()
                            ->success()
                            ->title(__('Current category series enabled'))
                            ->body(__('The current category series have been enabled.'))
                            ->send();
                    })
                    ->color('success')
                    ->requiresConfirmation()
                    ->icon('heroicon-o-check-circle')
                    ->modalIcon('heroicon-o-check-circle')
                    ->modalDescription(__('Enable the current category series now?'))
                    ->modalSubmitActionLabel(__('Yes, enable now')),
                Action::make('disable')
                    ->label(__('Disable category series'))
                    ->action(function (Category $record): void {
                        CategoryResource::setSeriesEnabled(new Collection([$record]), false);
                    })->after(function ($livewire) {
                        $livewire->dispatch('refreshRelation');
                        Notification::make()
                            ->success()
                            ->title(__('Current category series disabled'))
                            ->body(__('The current category series have been disabled.'))
                            ->send();
                    })
                    ->color('warning')
                    ->requiresConfirmation()
                    ->icon('heroicon-o-x-circle')
                    ->modalIcon('heroicon-o-x-circle')
                    ->modalDescription(__('Disable the current category series now?'))
                    ->modalSubmitActionLabel(__('Yes, disable now')),
            ])->button()->label(__('Actions')),
        ];
    }
}
