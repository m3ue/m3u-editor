<?php

namespace App\Filament\Resources\Playlists;

use App\Enums\PlaylistSourceType;
use App\Enums\SeriesProbeScope;
use App\Enums\Status;
use App\Facades\PlaylistFacade;
use App\Filament\Actions\CreateMergedWithLocalMediaAction;
use App\Filament\Actions\CronHelperAction;
use App\Filament\Actions\FetchTmdbIdsForGroupsAction;
use App\Filament\Actions\ModalActionGroup;
use App\Filament\Actions\RegexTesterAction;
use App\Filament\Clusters\Settings\Pages\ManageCacheSettings;
use App\Filament\Concerns\HasCopilotSupport;
use App\Filament\Pages\EasyEditor;
use App\Filament\Pages\SportsGames;
use App\Filament\Resources\DynamicGroups\DynamicGroupResource;
use App\Filament\Resources\MediaServerIntegrations\MediaServerIntegrationResource;
use App\Filament\Resources\Playlists\Pages\CreatePlaylist;
use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Filament\Resources\Playlists\Pages\ListPlaylists;
use App\Filament\Resources\Playlists\Pages\MigrateProvider;
use App\Filament\Resources\Playlists\Pages\ViewPlaylist;
use App\Filament\Support\DefaultAuthFields;
use App\Filament\Support\DvrRequestsAiostreamsTabs;
use App\Filament\Tables\SourceCategoriesTable;
use App\Filament\Tables\SourceGroupsTable;
use App\Jobs\CopyAttributesToPlaylist;
use App\Jobs\DuplicatePlaylist;
use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportSeries;
use App\Jobs\ProcessVodChannels;
use App\Jobs\SyncMediaServer;
use App\Livewire\EpgViewer;
use App\Livewire\MediaFlowProxyUrl;
use App\Livewire\PlaylistEpgUrl;
use App\Livewire\PlaylistInfo;
use App\Livewire\PlaylistM3uUrl;
use App\Livewire\XtreamApiInfo;
use App\Livewire\XtreamDnsStatus;
use App\Models\Category;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\DynamicGroup;
use App\Models\Group;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\PlaylistAuth;
use App\Models\PlaylistProfile;
use App\Models\SourceCategory;
use App\Models\SourceGroup;
use App\Models\StreamProfile;
use App\Rules\CheckIfUrlOrLocalPath;
use App\Rules\Cron;
use App\Rules\UrlIsAllowed;
use App\Rules\UrlSafeCredential;
use App\Rules\ValidRegexPattern;
use App\Services\CachedContentDispatchService;
use App\Services\DateFormatService;
use App\Services\EpgCacheService;
use App\Services\M3uProxyService;
use App\Services\ProfileService;
use App\Services\SyncPipelineService;
use App\Services\TmdbService;
use App\Services\XtreamService;
use App\Settings\GeneralSettings;
use App\Support\ProbeCircuitBreaker;
use App\Tables\Columns\ProgressColumn;
use App\Traits\HasUserFiltering;
use Carbon\Carbon;
use EslamRedaDiv\FilamentCopilot\Contracts\CopilotResource;
use Exception;
use Filament\Actions\Action;
use Filament\Actions\ActionGroup;
use Filament\Actions\BulkAction;
use Filament\Actions\BulkActionGroup;
use Filament\Actions\DeleteAction;
use Filament\Actions\DeleteBulkAction;
use Filament\Actions\EditAction;
use Filament\Actions\ViewAction;
use Filament\Forms\Components\CheckboxList;
use Filament\Forms\Components\Component;
use Filament\Forms\Components\FileUpload;
use Filament\Forms\Components\ModalTableSelect;
use Filament\Forms\Components\Repeater;
use Filament\Forms\Components\Select;
use Filament\Forms\Components\TagsInput;
use Filament\Forms\Components\TextInput;
use Filament\Forms\Components\Toggle;
use Filament\Forms\Components\ToggleButtons;
use Filament\Notifications\Notification;
use Filament\Resources\Resource;
use Filament\Schemas\Components\Actions;
use Filament\Schemas\Components\Callout;
use Filament\Schemas\Components\Fieldset;
use Filament\Schemas\Components\Grid;
use Filament\Schemas\Components\Livewire;
use Filament\Schemas\Components\Section;
use Filament\Schemas\Components\Tabs;
use Filament\Schemas\Components\Tabs\Tab;
use Filament\Schemas\Components\Utilities\Get;
use Filament\Schemas\Components\Utilities\Set;
use Filament\Schemas\Components\Wizard\Step;
use Filament\Schemas\Schema;
use Filament\Tables;
use Filament\Tables\Columns\TextColumn;
use Filament\Tables\Columns\ToggleColumn;
use Filament\Tables\Enums\RecordActionsPosition;
use Filament\Tables\Table;
use Illuminate\Contracts\Support\Htmlable;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Support\Facades\Auth;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\HtmlString;
use Illuminate\Support\Str;
use Illuminate\Validation\Rule;

class PlaylistResource extends Resource implements CopilotResource
{
    use HasCopilotSupport;
    use HasUserFiltering;

    protected static ?string $model = Playlist::class;

    protected static ?string $recordTitleAttribute = 'name';

    public static function copilotResourceDescription(): ?string
    {
        return __('Manages M3U playlists, including live streams, VOD, and series. Supports Xtream API.');
    }

    public static function getNavigationGroup(): ?string
    {
        return __('Playlist');
    }

    public static function getModelLabel(): string
    {
        return __('Playlist');
    }

    public static function getPluralModelLabel(): string
    {
        return __('Playlists');
    }

    public static function getRecordTitle(?Model $record): string|null|Htmlable
    {
        return $record->name;
    }

    public static function getGloballySearchableAttributes(): array
    {
        return ['name', 'url'];
    }

    public static function getNavigationSort(): ?int
    {
        return 0;
    }

    public static function form(Schema $schema): Schema
    {
        return $schema
            ->components(self::getForm());
    }

    public static function table(Table $table): Table
    {
        return self::setupTable($table);
    }

    public static function setupTable(Table $table, $relationId = null): Table
    {
        return $table->persistFiltersInSession()
            ->persistSortInSession()
            ->modifyQueryUsing(function (Builder $query) {
                $query->withCount([
                    'enabled_live_channels',
                    'enabled_vod_channels',
                    'enabled_series',
                    'groups',
                    'live_channels',
                    'vod_channels',
                    'series',
                ]);
            })
            ->deferLoading()
            ->columns([
                TextColumn::make('id')
                    ->searchable()
                    ->toggleable()
                    ->sortable(),
                TextColumn::make('name')
                    ->searchable()
                    ->description(function ($record) {
                        if ($record->is_network_playlist) {
                            return new HtmlString('
                            <div class="flex items-center gap-1">
                                <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="currentColor" class="size-4">
                                    <path d="M16.364 3.636a.75.75 0 0 0-1.06 1.06 7.5 7.5 0 0 1 0 10.607.75.75 0 0 0 1.06 1.061 9 9 0 0 0 0-12.728ZM4.697 4.697a.75.75 0 0 0-1.061-1.061 9 9 0 0 0 0 12.728.75.75 0 1 0 1.06-1.06 7.5 7.5 0 0 1 0-10.607Z" />
                                    <path d="M12.475 6.464a.75.75 0 0 1 1.06 0 5 5 0 0 1 0 7.072.75.75 0 0 1-1.06-1.061 3.5 3.5 0 0 0 0-4.95.75.75 0 0 1 0-1.06ZM7.525 6.464a.75.75 0 0 1 0 1.061 3.5 3.5 0 0 0 0 4.95.75.75 0 0 1-1.06 1.06 5 5 0 0 1 0-7.07.75.75 0 0 1 1.06 0ZM11 10a1 1 0 1 1-2 0 1 1 0 0 1 2 0Z" />
                                </svg>
                                Network Playlist
                            </div>');
                        }
                        if ($record->source_type === PlaylistSourceType::LocalMedia) {
                            $integration = MediaServerIntegration::where('playlist_id', $record->id)->first();
                            $integrationLink = MediaServerIntegrationResource::getUrl('edit', ['record' => $integration]);

                            if ($integration->type === 'webdav') {
                                return new HtmlString('
                                <div class="flex items-center gap-1">
                                    <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor" class="size-4">
                                        <path d="M3 3.5A1.5 1.5 0 0 1 4.5 2h1.879a1.5 1.5 0 0 1 1.06.44l1.122 1.12A1.5 1.5 0 0 0 9.62 4H11.5A1.5 1.5 0 0 1 13 5.5v1H3v-3ZM3.081 8a1.5 1.5 0 0 0-1.423 1.974l1 3A1.5 1.5 0 0 0 4.081 14h7.838a1.5 1.5 0 0 0 1.423-1.026l1-3A1.5 1.5 0 0 0 12.919 8H3.081Z" />
                                    </svg>
                                    WebDav: '.$integration->name.'
                                </div>');
                            }

                            return new HtmlString('
                            <div class="flex items-center gap-1">
                                <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor" class="size-4">
                                    <path d="M3 3.5A1.5 1.5 0 0 1 4.5 2h1.879a1.5 1.5 0 0 1 1.06.44l1.122 1.12A1.5 1.5 0 0 0 9.62 4H11.5A1.5 1.5 0 0 1 13 5.5v1H3v-3ZM3.081 8a1.5 1.5 0 0 0-1.423 1.974l1 3A1.5 1.5 0 0 0 4.081 14h7.838a1.5 1.5 0 0 0 1.423-1.026l1-3A1.5 1.5 0 0 0 12.919 8H3.081Z" />
                                </svg>
                                Local Media: '.$integration->name.'
                            </div>');
                        }
                        if (in_array($record->source_type, [PlaylistSourceType::Emby, PlaylistSourceType::Jellyfin, PlaylistSourceType::AIOStreams])) {
                            $integration = MediaServerIntegration::where('playlist_id', $record->id)->first();
                            $integrationLink = MediaServerIntegrationResource::getUrl('edit', ['record' => $integration]);

                            return new HtmlString('
                            <div class="flex items-center gap-1">
                                <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="currentColor" class="size-4">
                                    <path d="M4.464 3.162A2 2 0 0 1 6.28 2h7.44a2 2 0 0 1 1.816 1.162l1.154 2.5c.067.145.115.291.145.438A3.508 3.508 0 0 0 16 6H4c-.288 0-.568.035-.835.1.03-.147.078-.293.145-.438l1.154-2.5Z" />
                                    <path fill-rule="evenodd" d="M2 9.5a2 2 0 0 1 2-2h12a2 2 0 1 1 0 4H4a2 2 0 0 1-2-2Zm13.24 0a.75.75 0 0 1 .75-.75H16a.75.75 0 0 1 .75.75v.01a.75.75 0 0 1-.75.75h-.01a.75.75 0 0 1-.75-.75V9.5Zm-2.25-.75a.75.75 0 0 0-.75.75v.01c0 .414.336.75.75.75H13a.75.75 0 0 0 .75-.75V9.5a.75.75 0 0 0-.75-.75h-.01ZM2 15a2 2 0 0 1 2-2h12a2 2 0 1 1 0 4H4a2 2 0 0 1-2-2Zm13.24 0a.75.75 0 0 1 .75-.75H16a.75.75 0 0 1 .75.75v.01a.75.75 0 0 1-.75.75h-.01a.75.75 0 0 1-.75-.75V15Zm-2.25-.75a.75.75 0 0 0-.75.75v.01c0 .414.336.75.75.75H13a.75.75 0 0 0 .75-.75V15a.75.75 0 0 0-.75-.75h-.01Z" clip-rule="evenodd" />
                                </svg>
                                Integration: '.$integration->name.'
                            </div>');
                        }
                    })
                    ->sortable(),
                TextColumn::make('url')
                    ->extraAttributes(['class' => 'privacy-sensitive'])
                    ->label(__('Playlist URL'))
                    ->wrap()
                    ->toggleable(isToggledHiddenByDefault: true)
                    ->searchable(),
                TextColumn::make('user_info')
                    ->label(__('Provider Streams'))
                    ->getStateUsing(function ($record) {
                        if ($record->xtream || $record->profiles_enabled) {
                            try {
                                // If profiles are enabled, show total capacity from all profiles
                                if ($record->profiles_enabled) {
                                    $poolStatus = ProfileService::getPoolStatus($record);

                                    return $poolStatus['total_capacity'] > 0 ? $poolStatus['total_capacity'] : 'N/A';
                                }
                                // Otherwise show primary account max connections
                                if ($record->xtream_status['user_info'] ?? false) {
                                    return $record->xtream_status['user_info']['max_connections'];
                                }
                            } catch (Exception $e) {
                            }
                        }

                        return 'N/A';
                    })
                    ->description(function (Playlist $record): string {
                        if (! $record->xtream && ! $record->profiles_enabled) {
                            return '';
                        }
                        // If profiles are enabled, show combined active count
                        if ($record->profiles_enabled) {
                            $poolStatus = ProfileService::getPoolStatus($record);
                            $profileCount = count($poolStatus['profiles']);

                            return "Active: {$poolStatus['total_active']} ({$profileCount} profiles)";
                        }

                        // Otherwise show primary account active
                        return 'Active: '.($record->xtream_status['user_info']['active_cons'] ?? 0);
                    })
                    ->toggleable(isToggledHiddenByDefault: true),
                TextColumn::make('available_streams')
                    ->label(__('Proxy Streams'))
                    ->toggleable()
                    ->formatStateUsing(fn (int $state): string => $state === 0 ? '∞' : (string) $state)
                    ->tooltip(__('Total streams available for this playlist (∞ indicates no limit)'))
                    ->description(function (Playlist $record): string {
                        // Cache active streams count for 5 seconds to reduce load
                        $count = Cache::remember(
                            "active_streams_{$record->id}",
                            5,
                            fn () => M3uProxyService::getPlaylistActiveStreamsCount($record)
                        );

                        return "Active: {$count}";
                    })
                    ->sortable(),
                TextColumn::make('groups_count')
                    ->label(__('Groups'))
                    ->counts('groups')
                    ->toggleable()
                    ->sortable(),
                // Tables\Columns\TextColumn::make('channels_count')
                //     ->label(__('Channels'))
                //     ->counts('channels')
                //     ->description(fn(Playlist $record): string => "Enabled: {$record->enabled_channels_count}")
                //     ->toggleable()
                //     ->sortable(),
                TextColumn::make('live_channels_count')
                    ->label(__('Live'))
                    ->description(fn (Playlist $record): string => "Enabled: {$record->enabled_live_channels_count}")
                    ->toggleable()
                    ->sortable(),
                TextColumn::make('vod_channels_count')
                    ->label(__('VOD'))
                    ->counts('vod_channels')
                    ->description(fn (Playlist $record): string => "Enabled: {$record->enabled_vod_channels_count}")
                    ->toggleable()
                    ->sortable(),
                TextColumn::make('series_count')
                    ->label(__('Series'))
                    ->counts('series')
                    ->description(fn (Playlist $record): string => "Enabled: {$record->enabled_series_count}")
                    ->toggleable()
                    ->sortable(),
                TextColumn::make('status')
                    ->sortable()
                    ->badge()
                    ->toggleable()
                    ->color(fn (Status $state) => $state->getColor()),
                ProgressColumn::make('progress')
                    ->label(__('Live Sync'))
                    ->sortable()
                    ->toggleable(),
                ProgressColumn::make('vod_progress')
                    ->label(__('VOD Sync'))
                    ->sortable()
                    ->toggleable(),
                ProgressColumn::make('series_progress')
                    ->label(__('Series Sync'))
                    ->sortable()
                    ->toggleable(),
                ToggleColumn::make('enable_proxy')
                    ->label(__('Proxy'))
                    ->toggleable()
                    ->tooltip(fn (Playlist $record): string => $record->profiles_enabled
                        ? 'Proxy is required when Provider Profiles are enabled'
                        : 'Toggle proxy status')
                    ->disabled(fn (Playlist $record): bool => $record->profiles_enabled)
                    ->hidden(fn () => ! auth()->user()->canUseProxy())
                    ->sortable(),
                ToggleColumn::make('auto_sync')
                    ->label(__('Auto Sync'))
                    ->toggleable()
                    ->tooltip(__('Toggle auto-sync status'))
                    ->sortable(),
                TextColumn::make('synced')
                    ->label(__('Last Synced'))
                    ->formatStateUsing(fn ($state) => app(DateFormatService::class)->format($state))
                    ->toggleable()
                    ->sortable(),
                TextColumn::make('sync_interval')
                    ->label(__('Next Sync'))
                    ->toggleable()
                    ->formatStateUsing(function ($state, $record) {
                        $nextSync = $record->auto_sync ? $record->nextScheduledSyncAfter(now()) : null;

                        return $nextSync ? app(DateFormatService::class)->format($nextSync) : 'N/A';
                    })
                    ->sortable(),
                TextColumn::make('sync_time')
                    ->label(__('Sync Time'))
                    ->formatStateUsing(fn (string $state): string => gmdate('H:i:s', (int) $state))
                    ->toggleable()
                    ->sortable(),
                TextColumn::make('exp_date')
                    ->label(__('Expiry Date'))
                    ->getStateUsing(function ($record) {
                        if ($record->xtream) {
                            try {
                                if ($record->xtream_status['user_info']['exp_date'] ?? false) {
                                    $expires = Carbon::createFromTimestamp($record->xtream_status['user_info']['exp_date']);

                                    return $expires->toDayDateTimeString();
                                }
                            } catch (Exception $e) {
                            }
                        }

                        return 'N/A';
                    })
                    ->toggleable(isToggledHiddenByDefault: true),
                TextColumn::make('created_at')
                    ->formatStateUsing(fn ($state) => app(DateFormatService::class)->format($state))
                    ->sortable()
                    ->toggleable(isToggledHiddenByDefault: true),
                TextColumn::make('updated_at')
                    ->formatStateUsing(fn ($state) => app(DateFormatService::class)->format($state))
                    ->sortable()
                    ->toggleable(isToggledHiddenByDefault: true),
            ])
            ->filters([
                //
            ])
            ->recordActions([
                ModalActionGroup::make('Playlist Actions')
                    ->modalHeading(fn ($record) => 'Actions for '.$record->name)
                    ->schema(self::getPlaylistActionSchema())->button()->hiddenLabel()->size('sm'),
                EditAction::make()->button()->hiddenLabel()->size('sm'),
                Action::make('manager')
                    ->label(__('Manage'))
                    ->color('gray')
                    ->tooltip(__('Use easy editor to manage groups and channels in one place'))
                    ->icon('heroicon-m-sparkles')
                    ->url(fn ($record): string => EasyEditor::getUrl(['playlistId' => $record->getKey()]))
                    ->button()->hiddenLabel()->size('sm'),
                Action::make('sports_games')
                    ->label(__('Sports'))
                    ->color('gray')
                    ->tooltip(__('See today\'s games and which channels in this playlist show them'))
                    ->icon('heroicon-m-trophy')
                    ->url(fn ($record): string => SportsGames::getUrl(['playlistId' => $record->getKey()]))
                    ->visible(fn (): bool => SportsGames::canAccess())
                    ->button()->hiddenLabel()->size('sm'),
                ViewAction::make()
                    ->button()->hiddenLabel()->size('sm'),
            ], position: RecordActionsPosition::BeforeCells)
            ->toolbarActions([
                BulkActionGroup::make([
                    BulkAction::make('process')
                        ->label(__('Process selected'))
                        ->action(function (Collection $records): void {
                            foreach ($records as $record) {
                                // For media server playlists, dispatch the media server sync job
                                if (in_array($record->source_type, [PlaylistSourceType::Emby, PlaylistSourceType::Jellyfin, PlaylistSourceType::AIOStreams])) {
                                    $integration = MediaServerIntegration::where('playlist_id', $record->id)->first();
                                    if ($integration) {
                                        app('Illuminate\Contracts\Bus\Dispatcher')
                                            ->dispatch(new SyncMediaServer($integration->id));

                                        continue;
                                    }
                                }

                                // For regular playlists, use the standard M3U import process
                                $record->update([
                                    'status' => Status::Processing,
                                    'progress' => 0,
                                    'resync_attempt' => 0,
                                ]);
                                $syncRun = app(SyncPipelineService::class)->startImport($record, trigger: 'filament_refresh');
                                app('Illuminate\Contracts\Bus\Dispatcher')
                                    ->dispatch(new ProcessM3uImport($record, force: true, syncRunId: $syncRun->id));
                            }
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Selected playlists are processing'))
                                ->body(__('The selected playlists are being processed in the background. Depending on the size of your playlist, this may take a while.'))
                                ->duration(10000)
                                ->send();
                        })
                        ->deselectRecordsAfterCompletion()
                        ->requiresConfirmation()
                        ->icon('heroicon-o-arrow-path')
                        ->modalIcon('heroicon-o-arrow-path')
                        ->modalDescription(__('Process the selected playlist(s) now?'))
                        ->modalSubmitActionLabel(__('Yes, process now')),
                    BulkAction::make('reset')
                        ->label(__('Reset status'))
                        ->icon('heroicon-o-arrow-uturn-left')
                        ->color('warning')
                        ->action(function ($records) {
                            foreach ($records as $record) {
                                // Stop the sync still in flight, so a new one doesn't run beside it
                                app(SyncPipelineService::class)->cancelActiveRuns($record);
                                $record->update([
                                    'status' => Status::Pending,
                                    'processing' => [
                                        'live_processing' => false,
                                        'vod_processing' => false,
                                        'series_processing' => false,
                                    ],
                                    'progress' => 0,
                                    'series_progress' => 0,
                                    'vod_progress' => 0,
                                    'channels' => 0,
                                    'synced' => null,
                                    'errors' => null,
                                ]);
                            }
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Playlist status reset'))
                                ->body(__('Status has been reset for the selected Playlists.'))
                                ->duration(3000)
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->icon('heroicon-o-arrow-uturn-left')
                        ->modalIcon('heroicon-o-arrow-uturn-left')
                        ->modalDescription(__('Reset status for the selected Playlists so they can be processed again. Only perform this action if you are having problems with the playlist syncing.'))
                        ->modalSubmitActionLabel(__('Yes, reset now')),
                    DeleteBulkAction::make(),
                ]),
            ])->checkIfRecordIsSelectableUsing(
                fn ($record): bool => $record->status !== Status::Processing && ! $record->isMediaServerPlaylist(),
            );
    }

    public static function getRelations(): array
    {
        return [
            // Removed SyncStatusesRelationManager to avoid showing it as a tab
            // Sync statuses are now accessible via direct navigation to the nested resource
        ];
    }

    public static function getPages(): array
    {
        return [
            // Playlists
            'index' => ListPlaylists::route('/'),
            'create' => CreatePlaylist::route('/create'),
            'view' => ViewPlaylist::route('/{record}'),
            'edit' => EditPlaylist::route('/{record}/edit'),
            'migrate-provider' => MigrateProvider::route('/{record}/migrate-provider'),
        ];
    }

    public static function getHeaderActions(): array
    {
        return [
            ActionGroup::make([
                Action::make('process')
                    ->label(__('Sync and Process'))
                    ->icon('heroicon-o-arrow-path')
                    ->action(function ($record) {
                        // For media server playlists, dispatch the media server sync job
                        if (in_array($record->source_type, [PlaylistSourceType::Emby, PlaylistSourceType::Jellyfin, PlaylistSourceType::AIOStreams])) {
                            $integration = MediaServerIntegration::where('playlist_id', $record->id)->first();
                            if ($integration) {
                                app('Illuminate\Contracts\Bus\Dispatcher')
                                    ->dispatch(new SyncMediaServer($integration->id));

                                return;
                            }
                        }

                        // For regular playlists, use the standard M3U import process
                        $record->update([
                            'status' => Status::Processing,
                            'progress' => 0,
                            'resync_attempt' => 0,
                        ]);
                        $syncRun = app(SyncPipelineService::class)->startImport($record, trigger: 'filament_refresh');
                        app('Illuminate\Contracts\Bus\Dispatcher')
                            ->dispatch(new ProcessM3uImport($record, force: true, syncRunId: $syncRun->id));
                    })->after(function ($record) {
                        $isMediaServer = in_array($record->source_type, [PlaylistSourceType::Emby, PlaylistSourceType::Jellyfin, PlaylistSourceType::AIOStreams]);
                        $message = $isMediaServer
                            ? 'Media server content is being synced in the background. Depending on the size of your library, this may take several minutes. You will be notified on completion.'
                            : 'Playlist is being processed in the background. Depending on the size of your playlist, this may take a while. You will be notified on completion.';

                        Notification::make()
                            ->success()
                            ->title($isMediaServer ? 'Media server sync started' : 'Playlist is processing')
                            ->body($message)
                            ->duration(10000)
                            ->send();
                    })
                    ->disabled(fn ($record): bool => $record->isProcessing())
                    ->requiresConfirmation()
                    ->icon('heroicon-o-arrow-path')
                    ->modalIcon('heroicon-o-arrow-path')
                    ->modalDescription(function ($record) {
                        $isMediaServer = in_array($record->source_type, [PlaylistSourceType::Emby, PlaylistSourceType::Jellyfin, PlaylistSourceType::AIOStreams]);

                        return $isMediaServer
                            ? 'Sync content from the media server now? This will fetch all movies, series, and episodes from your media server library.'
                            : 'Process playlist now?';
                    })
                    ->modalSubmitActionLabel(__('Yes, sync now')),
                Action::make('process_series')
                    ->label(__('Fetch Provider Series Metadata'))
                    ->icon('heroicon-o-arrow-down-tray')
                    ->schema([
                        Toggle::make('overwrite_existing')
                            ->label(__('Overwrite Existing Metadata'))
                            ->helperText(__('Overwrite existing metadata? Episodes and seasons will always be fetched/updated.'))
                            ->default(false),
                    ])
                    ->action(function ($record, array $data) {
                        $record->update([
                            'status' => Status::Processing,
                            'series_progress' => 0,
                        ]);
                        app('Illuminate\Contracts\Bus\Dispatcher')
                            ->dispatch(new ProcessM3uImportSeries($record, force: true, overwriteExisting: (bool) ($data['overwrite_existing'] ?? false)));
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Playlist is fetching metadata for Series'))
                            ->body(__('Playlist Series are being processed in the background. Depending on the number of enabled Series, this may take a while. You will be notified on completion.'))
                            ->duration(10000)
                            ->send();
                    })
                    ->disabled(fn ($record): bool => $record->isProcessingSeries())
                    ->hidden(fn ($record): bool => ! $record->xtream)
                    ->requiresConfirmation()
                    ->icon('heroicon-o-arrow-down-tray')
                    ->modalIcon('heroicon-o-arrow-down-tray')
                    ->modalDescription(__('Fetch Series metadata for this playlist now? Only enabled Series will be included.'))
                    ->modalSubmitActionLabel(__('Yes, process now')),
                Action::make('process_vod')
                    ->label(__('Fetch Provider VOD Metadata'))
                    ->icon('heroicon-o-arrow-down-tray')
                    ->schema([
                        Toggle::make('overwrite_existing')
                            ->label(__('Overwrite Existing Metadata'))
                            ->helperText(__('Overwrite existing metadata? If disabled, it will only fetch and process metadata if it does not already exist.'))
                            ->default(false),
                    ])
                    ->action(function ($record, array $data) {
                        $record->update([
                            'status' => Status::Processing,
                            'progress' => 0,
                        ]);
                        app('Illuminate\Contracts\Bus\Dispatcher')
                            ->dispatch(new ProcessVodChannels(playlist: $record, force: (bool) ($data['overwrite_existing'] ?? false)));
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Playlist is fetching metadata for VOD channels'))
                            ->body(__('Playlist VOD channels are being processed in the background. Depending on the number of enabled VOD channels, this may take a while. You will be notified on completion.'))
                            ->duration(10000)
                            ->send();
                    })
                    ->disabled(fn ($record): bool => $record->isProcessingVod())
                    ->hidden(fn ($record): bool => ! $record->xtream)
                    ->requiresConfirmation()
                    ->icon('heroicon-o-arrow-down-tray')
                    ->modalIcon('heroicon-o-arrow-down-tray')
                    ->modalDescription(__('Fetch VOD metadata for this playlist now? Only enabled VOD channels will be included.'))
                    ->modalSubmitActionLabel(__('Yes, process now')),
                FetchTmdbIdsForGroupsAction::makeForPlaylist('series')
                    ->hidden(fn ($record): bool => ! $record->xtream),
                FetchTmdbIdsForGroupsAction::makeForPlaylist('vod')
                    ->hidden(fn ($record): bool => ! $record->xtream),
                CreateMergedWithLocalMediaAction::make(),
                Action::make('reset_processing')
                    ->label(__('Reset Processing State'))
                    ->icon('heroicon-o-arrow-path')
                    ->color('warning')
                    ->requiresConfirmation()
                    ->modalHeading(__('Reset Processing State'))
                    ->modalDescription(__('This will clear any stuck processing locks and allow new syncs to run. Use this if syncs appear stuck.'))
                    ->modalSubmitActionLabel(__('Reset'))
                    ->action(function ($record) {
                        // Stop the sync still in flight, so a new one doesn't run beside it
                        app(SyncPipelineService::class)->cancelActiveRuns($record);

                        // Clear processing flag
                        $record->update([
                            'processing' => [
                                'live_processing' => false,
                                'vod_processing' => false,
                                'series_processing' => false,
                            ],
                        ]);

                        Notification::make()
                            ->success()
                            ->title(__('Processing state reset'))
                            ->body(__('The playlist is no longer processing. You can now run new syncs.'))
                            ->send();
                    })
                    ->visible(fn ($record) => $record->isProcessing()),
                Action::make('Download M3U')
                    ->label(__('Download M3U'))
                    ->icon('heroicon-o-arrow-down-tray')
                    ->url(fn ($record) => PlaylistFacade::getUrls($record)['m3u'])
                    ->openUrlInNewTab(),
                EpgCacheService::getEpgPlaylistAction(),
                Action::make('HDHomeRun URL')
                    ->label(__('HDHomeRun URL'))
                    ->icon('heroicon-o-arrow-top-right-on-square')
                    ->url(fn ($record) => PlaylistFacade::getUrls($record)['hdhr'])
                    ->openUrlInNewTab(),
                Action::make('Duplicate')
                    ->label(__('Duplicate'))
                    ->schema([
                        TextInput::make('name')
                            ->label(__('Playlist name'))
                            ->required()
                            ->helperText(__('This will be the name of the duplicated playlist.')),
                    ])
                    ->action(function ($record, $data) {
                        app('Illuminate\Contracts\Bus\Dispatcher')
                            ->dispatch(new DuplicatePlaylist($record, $data['name']));
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Playlist is being duplicated'))
                            ->body(__('Playlist is being duplicated in the background. You will be notified on completion.'))
                            ->duration(3000)
                            ->send();
                    })
                    ->hidden(fn ($record): bool => $record->isMediaServerPlaylist())
                    ->requiresConfirmation()
                    ->icon('heroicon-o-document-duplicate')
                    ->modalIcon('heroicon-o-document-duplicate')
                    ->modalDescription(__('Duplicate playlist now?'))
                    ->modalSubmitActionLabel(__('Yes, duplicate now')),
                Action::make('reset')
                    ->label(__('Reset status'))
                    ->icon('heroicon-o-arrow-uturn-left')
                    ->color('warning')
                    ->action(function ($record) {
                        // Stop the sync still in flight, so a new one doesn't run beside it
                        app(SyncPipelineService::class)->cancelActiveRuns($record);
                        $record->update([
                            'status' => Status::Pending,
                            'processing' => [
                                'live_processing' => false,
                                'vod_processing' => false,
                                'series_processing' => false,
                            ],
                            'progress' => 0,
                            'series_progress' => 0,
                            'vod_progress' => 0,
                            'channels' => 0,
                            'synced' => null,
                            'errors' => null,
                        ]);
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Playlist status reset'))
                            ->body(__('Playlist status has been reset.'))
                            ->duration(3000)
                            ->send();
                    })
                    ->requiresConfirmation()
                    ->icon('heroicon-o-arrow-uturn-left')
                    ->modalIcon('heroicon-o-arrow-uturn-left')
                    ->modalDescription(__('Reset playlist status so it can be processed again. Only perform this action if you are having problems with the playlist syncing.'))
                    ->modalSubmitActionLabel(__('Yes, reset now')),
                DeleteAction::make()
                    ->disabled(fn ($record): bool => $record->isProcessing()),
            ])->button(),
        ];
    }

    public static function infolist(Schema $schema): Schema
    {
        return $schema
            ->components([
                Tabs::make()
                    ->persistTabInQueryString()
                    ->columnSpanFull()
                    ->tabs(array_filter([
                        Tab::make(__('Details'))
                            ->icon('heroicon-o-play')
                            ->schema([
                                Livewire::make(PlaylistInfo::class),
                            ]),
                        Tab::make(__('Links'))
                            ->icon('heroicon-m-link')
                            ->schema([
                                Section::make()
                                    ->columns(2)
                                    ->schema([
                                        Grid::make()
                                            ->columnSpan(1)
                                            ->columns(1)
                                            ->schema([
                                                Livewire::make(PlaylistM3uUrl::class)
                                                    ->columnSpanFull(),
                                            ]),
                                        Grid::make()
                                            ->columnSpan(1)
                                            ->columns(1)
                                            ->schema([
                                                Livewire::make(PlaylistEpgUrl::class),
                                            ]),
                                    ]),
                            ]),
                        Tab::make(__('Xtream API'))
                            ->icon('heroicon-m-bolt')
                            ->schema([
                                Section::make()
                                    ->columns(1)
                                    ->schema([
                                        Livewire::make(XtreamApiInfo::class),
                                        Livewire::make(XtreamDnsStatus::class),
                                    ]),
                            ]),
                        PlaylistFacade::mediaFlowProxyEnabled()
                            ? Tab::make(__('MediaFlow Proxy'))
                                ->icon('heroicon-m-shield-check')
                                ->schema([
                                    Section::make()
                                        ->columns(1)
                                        ->schema([
                                            Livewire::make(MediaFlowProxyUrl::class, ['section' => 'all']),
                                        ]),
                                ])
                            : null,
                    ]))->contained(false),
                Livewire::make(EpgViewer::class)
                    ->columnSpanFull(),
            ]);
    }

    public static function getFormSections($creating = false, $includeAuth = false): array
    {
        // Define the form fields for each section
        $nameFields = [
            TextInput::make('name')
                ->helperText(__('Enter the name of the playlist. Internal use only.'))
                ->required(),
            Grid::make()
                ->columnSpanFull()
                ->columns(3)
                ->schema([
                    Toggle::make('short_urls_enabled')
                        ->label(__('Use Short URLs'))
                        ->helperText(__('When enabled, short URLs will be used for the playlist links. Save changes to generate the short URLs (or remove them).'))
                        ->columnSpan(2)
                        ->inline(false)
                        ->default(false),
                    Toggle::make('edit_uuid')
                        ->label(__('View/Update Unique Identifier'))
                        ->columnSpanFull()
                        ->inline(false)
                        ->live()
                        ->dehydrated(false)
                        ->default(false),
                    TextInput::make('uuid')
                        ->label(__('Unique Identifier'))
                        ->columnSpanFull()
                        ->rules(function ($record) {
                            return [
                                'required',
                                'min:3',
                                'max:36',
                                'regex:/^[a-zA-Z0-9_\-]+$/',
                                Rule::unique('playlists', 'uuid')->ignore($record?->id),
                                Rule::unique('playlist_aliases', 'uuid'), // Ensure UUID is unique in playlist_aliases table as well
                            ];
                        })
                        ->helperText(__('3-36 characters. Only letters, numbers, hyphens, and underscores are allowed.'))
                        ->hintIcon(
                            'heroicon-m-exclamation-triangle',
                            tooltip: __('Be careful changing this value as this will change the URLs for the Playlist, its EPG, and HDHR.')
                        )
                        ->hidden(fn ($get): bool => ! $get('edit_uuid'))
                        ->required(),
                ])->hiddenOn('create'),
        ];

        $typeFields = [
            Grid::make()
                ->columns(2)
                ->columnSpanFull()
                ->schema([
                    ToggleButtons::make('xtream')
                        ->label(__('Playlist type'))
                        ->grouped()
                        ->boolean()
                        ->options([
                            false => 'm3u8 url or local file',
                            true => 'Xtream API',
                        ])
                        ->icons([
                            false => 'heroicon-s-link',
                            true => 'heroicon-s-bolt',
                        ])
                        ->colors([
                            false => 'primary',
                            true => 'success',
                        ])
                        ->default(false)
                        ->live(),
                    TextInput::make('xtream_config.url')
                        ->extraInputAttributes(['class' => 'privacy-sensitive'])
                        ->label(__('Xtream API URL'))
                        ->live()
                        ->helperText(__('Enter the full url, using <url>:<port> format - without trailing slash (/).'))
                        ->prefixIcon('heroicon-m-globe-alt')
                        ->rules([new UrlIsAllowed])
                        ->maxLength(4000)
                        ->url()
                        ->columnSpan(2)
                        ->required()
                        ->hidden(fn (Get $get): bool => ! $get('xtream'))
                        ->suffixAction(
                            Action::make('test_xtream_connection')
                                ->label(__('Test connection'))
                                ->icon('heroicon-m-signal')
                                ->tooltip(__('Test Xtream API connection using the credentials below'))
                                ->action(function (Get $get): void {
                                    $url = $get('xtream_config.url');
                                    $username = $get('xtream_config.username');
                                    $password = $get('xtream_config.password');

                                    if (empty($url) || empty($username) || empty($password)) {
                                        Notification::make()
                                            ->title(__('Missing Credentials'))
                                            ->body(__('Please fill in the Xtream API URL, username, and password before testing.'))
                                            ->warning()
                                            ->send();

                                        return;
                                    }

                                    if ($refusal = UrlIsAllowed::refusal($url)) {
                                        Notification::make()
                                            ->title(__('Connection Failed'))
                                            ->body($refusal)
                                            ->danger()
                                            ->send();

                                        return;
                                    }

                                    try {
                                        $xtream = XtreamService::make(xtream_config: [
                                            'url' => $url,
                                            'username' => $username,
                                            'password' => $password,
                                        ])->withRequestSettings($get('user_agent'), $get('disable_ssl_verification'))->forOwner(auth()->user());

                                        $result = $xtream->userInfo(timeout: 10);

                                        if (empty($result) || ! isset($result['user_info'])) {
                                            Notification::make()
                                                ->title(__('Connection Failed'))
                                                ->body(__('No valid response from the Xtream API. Check your URL, username, and password.'))
                                                ->danger()
                                                ->send();

                                            return;
                                        }

                                        $userInfo = $result['user_info'];
                                        $serverInfo = $result['server_info'] ?? [];

                                        $status = $userInfo['status'] ?? 'Unknown';
                                        $maxConnections = $userInfo['max_connections'] ?? '?';
                                        $activeCons = $userInfo['active_cons'] ?? '0';
                                        $expDate = ! empty($userInfo['exp_date'])
                                            ? date('Y-m-d', (int) $userInfo['exp_date'])
                                            : 'Never';
                                        $serverUrl = $serverInfo['url'] ?? $url;
                                        $serverTime = ! empty($serverInfo['time_now'])
                                            ? $serverInfo['time_now']
                                            : 'Unknown';

                                        $isActive = $status === 'Active';
                                        $statusIcon = $isActive ? '✅' : '⚠️';

                                        $details = "{$statusIcon} **Status:** {$status}\n\n";
                                        $details .= "**Max Connections:** {$maxConnections}\n\n";
                                        $details .= "**Active Connections:** {$activeCons}\n\n";
                                        $details .= "**Expires:** {$expDate}\n\n";
                                        $details .= "**Server:** {$serverUrl}\n\n";
                                        $details .= "**Server Time:** {$serverTime}";

                                        Notification::make()
                                            ->title(__('Connection Successful'))
                                            ->body(Str::markdown($details))
                                            ->success()
                                            ->persistent()
                                            ->send();
                                    } catch (Exception $e) {
                                        Notification::make()
                                            ->title(__('Connection Failed'))
                                            ->body($e->getMessage())
                                            ->danger()
                                            ->send();
                                    }
                                }),
                        ),
                    Section::make(__('DNS failover URLs'))
                        ->icon('heroicon-s-globe-alt')
                        ->iconSize('md')
                        ->compact()
                        ->live()
                        ->collapsed()
                        ->schema([
                            Repeater::make('xtream_fallback_urls')
                                ->label(__('Alternative URLs'))
                                ->hiddenLabel()
                                ->live()
                                ->hintIcon(
                                    'heroicon-s-information-circle',
                                    tooltip: __('Alternative Xtream API URLs to try if the primary URL fails during a sync operation. Stream URLs will be automatically updated to the resolved URL.'),
                                )
                                ->helperText(__('Alternative Xtream API URLs. If the primary URL fails during a sync, these will be tried in order (same credentials are used for all URLs).'))
                                ->simple(
                                    TextInput::make('url')
                                        ->extraInputAttributes(['class' => 'privacy-sensitive'])
                                        ->label(__('URL'))
                                        ->prefixIcon('heroicon-m-globe-alt')
                                        ->rules([new UrlIsAllowed])
                                        ->maxLength(4000)
                                        ->url()
                                        ->required(),
                                )
                                ->defaultItems(0)
                                ->maxItems(10)
                                ->collapsible()
                                ->collapsed()
                                ->reorderable()
                                ->extraItemActions([
                                    Action::make('test_dns_url')
                                        ->label(__('Test'))
                                        ->icon('heroicon-o-signal')
                                        ->color('info')
                                        ->tooltip(__('Test connection to this fallback URL'))
                                        ->action(function (array $arguments, Repeater $component, Get $get, ?Playlist $record): void {
                                            $itemKey = $arguments['item'];
                                            $allItems = $component->getState();
                                            $url = $allItems[$itemKey]['url'] ?? null;

                                            if (empty($url)) {
                                                Notification::make()
                                                    ->title(__('Missing URL'))
                                                    ->body(__('Please enter a URL first.'))
                                                    ->warning()
                                                    ->send();

                                                return;
                                            }

                                            $config = $record?->xtream_config ?? [];
                                            $username = $config['username'] ?? null;
                                            $password = $config['password'] ?? null;

                                            if (empty($username) || empty($password)) {
                                                Notification::make()
                                                    ->title(__('Missing Credentials'))
                                                    ->body(__('Save the playlist with Xtream credentials before testing a fallback URL.'))
                                                    ->warning()
                                                    ->send();

                                                return;
                                            }

                                            if ($refusal = UrlIsAllowed::refusal($url)) {
                                                Notification::make()
                                                    ->title(__('Connection Failed'))
                                                    ->body($refusal)
                                                    ->danger()
                                                    ->send();

                                                return;
                                            }

                                            try {
                                                $xtream = XtreamService::make(xtream_config: [
                                                    'url' => $url,
                                                    'username' => $username,
                                                    'password' => $password,
                                                ])->withRequestSettings($get('user_agent'), $get('disable_ssl_verification'))->forOwner(auth()->user());

                                                $result = $xtream->userInfo(timeout: 10);

                                                if (empty($result) || ! isset($result['user_info'])) {
                                                    Notification::make()
                                                        ->title(__('Connection Failed'))
                                                        ->body(__('No valid response from the Xtream API. Check the URL and credentials.'))
                                                        ->danger()
                                                        ->send();

                                                    return;
                                                }

                                                $userInfo = $result['user_info'];
                                                $serverInfo = $result['server_info'] ?? [];

                                                $status = $userInfo['status'] ?? 'Unknown';
                                                $maxConnections = $userInfo['max_connections'] ?? '?';
                                                $activeCons = $userInfo['active_cons'] ?? '0';
                                                $expDate = ! empty($userInfo['exp_date'])
                                                    ? date('Y-m-d', (int) $userInfo['exp_date'])
                                                    : 'Never';
                                                $serverUrl = $serverInfo['url'] ?? $url;
                                                $serverTime = ! empty($serverInfo['time_now'])
                                                    ? $serverInfo['time_now']
                                                    : 'Unknown';

                                                $isActive = $status === 'Active';
                                                $statusIcon = $isActive ? '✅' : '⚠️';

                                                $details = "{$statusIcon} **Status:** {$status}\n\n";
                                                $details .= "**Max Connections:** {$maxConnections}\n\n";
                                                $details .= "**Active Connections:** {$activeCons}\n\n";
                                                $details .= "**Expires:** {$expDate}\n\n";
                                                $details .= "**Server:** {$serverUrl}\n\n";
                                                $details .= "**Server Time:** {$serverTime}";

                                                Notification::make()
                                                    ->title(__('Connection Successful'))
                                                    ->body(Str::markdown($details))
                                                    ->success()
                                                    ->persistent()
                                                    ->send();
                                            } catch (Exception $e) {
                                                Notification::make()
                                                    ->title(__('Connection Failed'))
                                                    ->body($e->getMessage())
                                                    ->danger()
                                                    ->send();
                                            }
                                        }),
                                ])
                                ->columnSpan(2),
                        ])->hidden(fn (Get $get): bool => ! $get('xtream')),
                    Grid::make()
                        ->columnSpanFull()
                        ->schema([
                            Fieldset::make(__('Config'))
                                ->columns(3)
                                ->schema([
                                    TextInput::make('xtream_config.username')
                                        ->extraInputAttributes(['class' => 'privacy-sensitive'])
                                        ->label(__('Xtream API Username'))
                                        ->live()
                                        ->required()
                                        ->columnSpan(1),
                                    TextInput::make('xtream_config.password')
                                        ->label(__('Xtream API Password'))
                                        ->live()
                                        ->required()
                                        ->columnSpan(1)
                                        ->password()
                                        ->revealable(),
                                    Select::make('xtream_config.output')
                                        ->label(__('Input Stream Format'))
                                        ->required()
                                        ->columnSpan(1)
                                        ->hintIcon(
                                            'heroicon-s-information-circle',
                                            tooltip: __('This is the format that will be used for the imported streams. If you change this later, the playlist will need to be synced for the changes to be applied.'),
                                        )
                                        ->options([
                                            'ts' => 'MPEG-TS (.ts)',
                                            'm3u8' => 'HLS (.m3u8)',
                                        ])->default('ts'),
                                    CheckboxList::make('xtream_config.import_options')
                                        ->label(__('Groups and Streams to Import'))
                                        ->columnSpan(2)
                                        ->live()
                                        ->options([
                                            'live' => 'Live',
                                            'vod' => 'VOD',
                                            'series' => 'Series',
                                        ])->helperText(__('NOTE: Playlist series can be managed in the Series section. You will need to enabled the VOD channels and Series you wish to import metadata for as it will only be imported for enabled channels and series.')),
                                    Toggle::make('xtream_config.import_epg')
                                        ->label(__('Import EPG'))
                                        ->helperText(__('If your provider supports EPG, you can import it automatically.'))
                                        ->columnSpan(1)
                                        ->inline(false)
                                        ->default(true),
                                ]),
                        ])->hidden(fn (Get $get): bool => ! $get('xtream')),
                    TextInput::make('url')
                        ->extraInputAttributes(['class' => 'privacy-sensitive'])
                        ->label(__('URL or Local file path'))
                        ->columnSpan(2)
                        ->prefixIcon('heroicon-m-globe-alt')
                        ->helperText(__('Enter the URL of the playlist file. If this is a local file, you can enter a full or relative path. If changing URL, the playlist will be re-imported. Use with caution as this could lead to data loss if the new playlist differs from the old one.'))
                        ->requiredWithout('uploads')
                        ->rules(fn (): array => [
                            new CheckIfUrlOrLocalPath(urlOnly: ! auth()->user()?->isAdmin()),
                            new UrlIsAllowed,
                        ])
                        ->maxLength(255)
                        ->hidden(fn (Get $get): bool => (bool) $get('xtream')),
                    FileUpload::make('uploads')
                        // Without this, the browser could name any file on the disk as its upload
                        ->preventFilePathTampering()
                        ->label(__('File'))
                        ->columnSpan(2)
                        ->disk('local')
                        ->directory('playlist')
                        ->helperText(__('Upload the playlist file. This will be used to import groups and channels.'))
                        ->maxSize(fn (): int => config('livewire.temporary_file_upload.field_max_size'))
                        ->rules(['file'])
                        ->requiredWithout('url')
                        ->hidden(fn (Get $get): bool => (bool) $get('xtream')),
                ]),

            Grid::make()
                ->columns(3)
                ->columnSpanFull()
                ->schema([
                    TextInput::make('user_agent')
                        ->helperText(__('User agent string to use for fetching the playlist.'))
                        ->default('Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36')
                        ->columnSpan(2)
                        ->required(),
                    Toggle::make('disable_ssl_verification')
                        ->label(__('Disable SSL verification'))
                        ->helperText(__('Only disable this if you are having issues.'))
                        ->columnSpan(1)
                        ->onColor('danger')
                        ->inline(false)
                        ->default(false),
                ]),

            // Provider Profiles Section (Xtream and M3U playlists)
            Section::make(__('Provider Profiles'))
                ->description(fn (Get $get): string => $get('xtream')
                    ? __('Pool multiple Xtream accounts from this provider to increase concurrent stream capacity.')
                    : __('Pool multiple accounts from this provider under one M3U playlist. Channels and groups sync from the primary account; each additional profile\'s credentials are swapped into the stream URL when a stream starts.'))
                ->icon('heroicon-o-user-group')
                ->iconSize('md')
                ->collapsible()
                ->compact()
                ->collapsed(fn (?Playlist $record): bool => ! ($record?->profiles_enabled ?? false))
                // Without proxy access, profiles still work in Redirect mode (players go
                // straight to the provider), so the section stays and Redirect is locked on.
                ->hidden(fn (?Playlist $record): bool => $record?->is_network_playlist ?? false)
                ->schema([
                    Grid::make()
                        ->columns(3)
                        ->columnSpanFull()
                        ->schema([
                            Toggle::make('profiles_enabled')
                                ->label(__('Enable Provider Profiles'))
                                ->helperText(fn (): string => auth()->user()->canUseProxy()
                                    ? __('NOTE: When enabled, proxy mode is required for accurate connection tracking, unless Redirect mode is used.')
                                    : __('The proxy is not available to you, so Provider Profiles redirect players straight to the provider.'))
                                ->live()
                                ->afterStateUpdated(function (Set $set, Get $get, $state) {
                                    if ($state) {
                                        if (! auth()->user()->canUseProxy()) {
                                            $set('profiles_redirect', true);
                                        }
                                        $set('enable_proxy', ! $get('profiles_redirect'));
                                    }
                                })
                                ->rules([
                                    fn (Get $get): \Closure => function (string $attribute, $value, \Closure $fail) use ($get) {
                                        if ($value && ! $get('profiles_redirect') && ! config('proxy.m3u_proxy_token')) {
                                            $fail('Provider Profiles require the m3u-proxy to be configured. Please ensure M3U_PROXY_TOKEN is set.');
                                        }
                                    },
                                ])
                                ->inline(false)
                                ->default(false)
                                ->columnSpanFull(),

                            Grid::make()
                                ->columns(1)
                                ->columnSpan(1)
                                ->schema([
                                    Toggle::make('bypass_provider_limits')
                                        ->label(__('Bypass Provider Connection Limits'))
                                        ->hintIcon(
                                            'heroicon-m-question-mark-circle',
                                            tooltip: __('Only the "Available Streams" setting (Output tab) will determine when 503 errors are returned. Enable this if you use stream pooling or if your provider allows more connections than reported.')
                                        )
                                        ->helperText(__('When enabled, the proxy will attempt to start streams even if the provider\'s reported connection limit has been reached.'))
                                        ->visible(fn (Get $get): bool => (bool) $get('profiles_enabled'))
                                        ->inline(false)
                                        ->live()
                                        ->default(false),
                                    Callout::make(__('Provider Limits Warning'))
                                        ->warning()
                                        ->description('Provider connection limits will not be enforced. If the provider strictly enforces its limit, streams may fail at the provider level rather than being blocked by the proxy.')
                                        ->visible(fn (Get $get): bool => (bool) $get('profiles_enabled') && (bool) $get('bypass_provider_limits')),
                                ]),

                            Toggle::make('enable_provider_affinity')
                                ->label(__('Enable Provider Affinity'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('When enabled, the proxy will remember which provider profile a client was assigned to and prefer it on subsequent requests. This prevents unnecessary profile switches during channel changes.')
                                )
                                ->helperText(__('Remember which provider profile a client was assigned to and prefer it on subsequent requests.'))
                                ->visible(fn (Get $get): bool => (bool) $get('profiles_enabled'))
                                ->inline(false)
                                ->default(false),
                            Toggle::make('profiles_redirect')
                                ->label(__('Redirect Players to Provider'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Instead of proxying, send each player straight to the provider using an account with a free slot. Streams do not pass through this server.')
                                )
                                ->helperText(__('Players connect to the provider directly. Stream proxy features (transcoding, sharing one connection between viewers, stopping the oldest stream) are not available.'))
                                ->visible(fn (Get $get): bool => (bool) $get('profiles_enabled'))
                                ->live()
                                ->afterStateUpdated(fn (Set $set, $state) => $set('enable_proxy', ! $state))
                                // Without proxy access Redirect is the only mode that pools accounts.
                                // Disabled fields are not saved by default, and the forced value
                                // also covers a tampered request.
                                ->disabled(fn (): bool => ! auth()->user()->canUseProxy())
                                ->dehydrated()
                                ->dehydrateStateUsing(fn ($state): bool => ! auth()->user()->canUseProxy() || (bool) $state)
                                ->inline(false)
                                ->default(fn (): bool => ! auth()->user()->canUseProxy()),
                        ]),

                    Grid::make()
                        ->columns(3)
                        ->columnSpanFull()
                        ->visible(fn (Get $get): bool => (bool) $get('profiles_enabled') && (bool) $get('profiles_redirect'))
                        ->schema([
                            Toggle::make('profiles_redirect_poll_provider')
                                ->label(__('Poll Provider for Active Connections'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Ask each account how many streams it is using before picking one. When off, every redirect counts as a busy stream for the hold time instead.')
                                )
                                ->helperText(__('Most accurate, but depends on the provider reporting active connections correctly.'))
                                ->visible(fn (Get $get): bool => (bool) $get('xtream'))
                                ->live()
                                ->inline(false)
                                ->default(true),
                            TextInput::make('profiles_redirect_cache_seconds')
                                ->label(__('Provider Count Cache (seconds)'))
                                ->helperText(__('How long a provider\'s active connection count is reused before asking again.'))
                                ->numeric()
                                ->minValue(1)
                                ->maxValue(300)
                                ->placeholder('10')
                                ->default(10)
                                ->required()
                                ->visible(fn (Get $get): bool => (bool) $get('xtream') && (bool) $get('profiles_redirect_poll_provider')),
                            TextInput::make('profiles_redirect_hold_seconds')
                                ->label(__('Connection Hold (seconds)'))
                                ->helperText(__('How long each redirect counts as a busy stream. A new stream from the same player replaces its previous one.'))
                                ->numeric()
                                ->minValue(1)
                                ->maxValue(86400)
                                ->placeholder('3600')
                                ->default(3600)
                                ->required()
                                ->visible(fn (Get $get): bool => ! $get('xtream') || ! $get('profiles_redirect_poll_provider')),
                            Callout::make(__('Redirect Mode Warning'))
                                ->warning()
                                ->description(__('Players receive the provider account\'s username and password in the stream URL, and the provider sees each account used from your viewers\' own IP addresses. Some providers ban accounts that are shared this way.'))
                                ->columnSpanFull(),
                        ]),

                    Fieldset::make(__('Primary Profile'))
                        ->columns(2)
                        ->visible(fn (Get $get): bool => $get('profiles_enabled'))
                        ->schema([
                            Callout::make(__('Primary Account'))
                                ->description(function (?Playlist $record, Get $get): string {
                                    if (! $get('xtream')) {
                                        return static::describeM3uPrimaryProfile($record, $get('url'));
                                    }

                                    if (! $record || ! $record->xtream_config) {
                                        return 'Configure Xtream credentials above first.';
                                    }

                                    $username = $record->xtream_config['username'] ?? 'Unknown';
                                    $primaryProfile = $record->profiles()->where('is_primary', true)->first();

                                    if ($primaryProfile) {
                                        $maxStreams = $primaryProfile->max_streams ?? 1;
                                        $providerMax = $primaryProfile->provider_max_connections ?? 'Unknown';

                                        return "Username: {$username} | Max Streams: {$maxStreams} (Provider: {$providerMax})";
                                    }

                                    return "Username: {$username} (Profile will be created when saved)";
                                }),

                            TextInput::make('primary_profile_max_streams')
                                ->label(__('Primary Max Streams'))
                                ->numeric()
                                ->minValue(1)
                                ->default(1)
                                ->helperText(__('Concurrent streams this account allows. M3U providers cannot be queried for this, so set it manually.'))
                                ->dehydrated(false)
                                ->afterStateHydrated(function (TextInput $component, ?Playlist $record): void {
                                    $component->state($record?->primaryProfile()?->max_streams ?? 1);
                                })
                                ->visible(fn (Get $get): bool => ! $get('xtream'))
                                ->columnSpan(1),

                            Actions::make([
                                Action::make('test_primary_profile')
                                    ->label(__('Test Primary'))
                                    ->icon('heroicon-o-signal')
                                    ->color('info')
                                    ->tooltip(__('Test primary account credentials and detect max connections'))
                                    ->action(function (Get $get, ?Playlist $record): void {
                                        $xtreamConfig = $record?->xtream_config;

                                        if (! $xtreamConfig) {
                                            // Try to build from form data
                                            $url = $get('xtream_config.url') ?? $get('xtream_config.server');
                                            $username = $get('xtream_config.username');
                                            $password = $get('xtream_config.password');

                                            if (empty($url) || empty($username) || empty($password)) {
                                                Notification::make()
                                                    ->title(__('Missing Credentials'))
                                                    ->body(__('Please configure Xtream credentials first.'))
                                                    ->danger()
                                                    ->send();

                                                return;
                                            }

                                            if ($refusal = UrlIsAllowed::refusal($url)) {
                                                Notification::make()
                                                    ->title(__('Primary Account Test Failed'))
                                                    ->body($refusal)
                                                    ->danger()
                                                    ->send();

                                                return;
                                            }

                                            $xtreamConfig = [
                                                'url' => $url,
                                                'username' => $username,
                                                'password' => $password,
                                            ];
                                        } else {
                                            $xtreamConfig = [
                                                'url' => $xtreamConfig['url'] ?? $xtreamConfig['server'] ?? '',
                                                'username' => $xtreamConfig['username'] ?? '',
                                                'password' => $xtreamConfig['password'] ?? '',
                                            ];
                                        }

                                        $result = ProfileService::testCredentials($xtreamConfig, $get('user_agent'), $get('disable_ssl_verification'), auth()->user());

                                        if ($result['valid']) {
                                            // If the primary profile exists, only update max_streams when not manually set
                                            $primaryProfile = $record?->profiles()->where('is_primary', true)->first();
                                            if ($primaryProfile) {
                                                $currentMax = $primaryProfile->max_streams ?? null;
                                                $shouldUpdateMax = ! $currentMax || $currentMax <= 1;

                                                if ($shouldUpdateMax && $result['max_connections'] > 0) {
                                                    $primaryProfile->update(['max_streams' => $result['max_connections']]);
                                                }
                                            }

                                            $expDate = $result['exp_date'] ? " | Expires: {$result['exp_date']}" : '';
                                            Notification::make()
                                                ->title(__('Primary Account Valid ✓'))
                                                ->body("Status: {$result['status']} | Max Connections: {$result['max_connections']} | Active: {$result['active_cons']}{$expDate}")
                                                ->success()
                                                ->duration(8000)
                                                ->send();
                                        } else {
                                            Notification::make()
                                                ->title(__('Primary Account Test Failed'))
                                                ->body($result['error'] ?? 'Unknown error')
                                                ->danger()
                                                ->send();
                                        }
                                    }),
                            ])
                                ->visible(fn (Get $get): bool => (bool) $get('xtream'))
                                ->verticallyAlignEnd(),
                        ]),

                    Repeater::make('additional_profiles')
                        ->label(__('Additional Profiles'))
                        ->relationship('profiles', fn ($query) => $query->where('is_primary', false)->orderBy('priority'))
                        ->visible(fn (Get $get): bool => $get('profiles_enabled'))
                        ->schema([
                            TextInput::make('name')
                                ->label(__('Profile Name'))
                                ->placeholder(__('Backup Account'))
                                ->columnSpan(2),
                            TextInput::make('url')
                                ->extraInputAttributes(['class' => 'privacy-sensitive'])
                                ->label(fn (Get $get): string => $get('../../xtream') ? __('Provider URL') : __('Provider URL or M3U URL'))
                                ->placeholder(fn (Get $get, $livewire) => $livewire->getRecord()?->xtream_config['url']
                                    ?? $livewire->getRecord()?->primaryProfile()?->url
                                    ?? 'http://provider.com:port')
                                ->rules([new UrlIsAllowed])
                                ->helperText(fn (Get $get): string => $get('../../xtream')
                                    ? __('Leave blank to use the same provider as the primary account.')
                                    : __('Leave blank to use the same provider as the primary account. You can also paste this account\'s full M3U URL and its username and password will be filled in automatically.'))
                                ->columnSpan(2),
                            TextInput::make('username')
                                ->extraInputAttributes(['class' => 'privacy-sensitive'])
                                ->label(__('Username'))
                                // An M3U URL pasted into the URL field supplies the credentials itself
                                ->required(fn (Get $get): bool => (bool) $get('../../xtream') || ! PlaylistProfile::parseM3uUrlCredentials($get('url')))
                                ->live(onBlur: true)
                                ->columnSpan(1),
                            TextInput::make('password')
                                ->label(__('Password'))
                                ->password()
                                ->revealable()
                                ->required(fn ($record, Get $get) => $record === null // Only required for new profiles
                                    && ((bool) $get('../../xtream') || ! PlaylistProfile::parseM3uUrlCredentials($get('url'))))
                                ->dehydrated(fn ($state, $record) => filled($state) || $record === null) // Only save if filled or new
                                ->dehydrateStateUsing(fn ($state, $record) => filled($state) ? $state : $record?->password)
                                // The model hides `password` from attributesToArray(), which the relationship
                                // repeater fills its items from, so load it explicitly or the reveal button has
                                // nothing to show for a saved profile.
                                ->afterStateHydrated(function (TextInput $component, $record, $state): void {
                                    if (blank($state) && $record instanceof PlaylistProfile && filled($record->password)) {
                                        $component->state($record->password);
                                    }
                                })
                                ->placeholder(fn ($record) => $record?->password ? '••••••••' : null)
                                ->live(onBlur: true)
                                ->columnSpan(1),
                            TextInput::make('max_streams')
                                ->label(__('Max Streams'))
                                ->numeric()
                                ->default(1)
                                ->minValue(1)
                                ->helperText(fn (Get $get): string => $get('../../xtream')
                                    ? __('Use "Test" to auto-detect from provider.')
                                    : __('Concurrent streams this account allows.'))
                                ->columnSpan(1),
                            TextInput::make('priority')
                                ->label(__('Priority'))
                                ->numeric()
                                ->default(fn ($record) => PlaylistProfile::where('playlist_id', $record?->playlist_id)->max('priority') + 1 ?? 1)
                                ->helperText(__('Lower = tried first'))
                                ->columnSpan(1),
                            Toggle::make('enabled')
                                ->label(__('Enabled'))
                                ->default(true)
                                ->inline(false)
                                ->columnSpan(1),
                        ])
                        ->columns(4)
                        ->addActionLabel('Add Profile')
                        ->reorderable()
                        ->collapsible()
                        ->itemLabel(fn (array $state): string|HtmlString => match (true) {
                            filled($state['name'] ?? null) => $state['name'],
                            filled($state['username'] ?? null) => new HtmlString('<span class="privacy-sensitive">'.e($state['username']).'</span>'),
                            default => 'New Profile',
                        })
                        ->extraItemActions([
                            Action::make('test_profile')
                                ->label(__('Test'))
                                ->icon('heroicon-o-signal')
                                ->color('info')
                                ->tooltip(__('Test credentials and auto-detect max connections'))
                                // M3U providers expose no account API to test against
                                ->visible(fn (Get $get): bool => (bool) $get('xtream'))
                                ->action(function (array $arguments, Repeater $component, Get $get, Set $set, ?Playlist $record): void {
                                    // Get the item data directly from the repeater's state
                                    $itemKey = $arguments['item'];
                                    $allItems = $component->getState();
                                    $profileData = $allItems[$itemKey] ?? null;

                                    // If password is empty, try to get it from the existing database record
                                    $password = $profileData['password'] ?? null;
                                    if (empty($password) && ! empty($profileData['id'])) {
                                        $existingProfile = PlaylistProfile::find($profileData['id']);
                                        $password = $existingProfile?->password;
                                    }

                                    if (! $profileData || empty($profileData['username']) || empty($password)) {
                                        Notification::make()
                                            ->title(__('Missing Credentials'))
                                            ->body(__('Please enter username and password first.'))
                                            ->danger()
                                            ->send();

                                        return;
                                    }

                                    // Use profile's URL if provided, otherwise use playlist's base URL
                                    $url = $profileData['url'] ?? $record?->xtream_config['url'] ?? $record?->xtream_config['server'] ?? null;

                                    if (empty($url)) {
                                        Notification::make()
                                            ->title(__('Missing URL'))
                                            ->body(__('Please provide a provider URL or configure the playlist Xtream URL.'))
                                            ->danger()
                                            ->send();

                                        return;
                                    }

                                    if (! empty($profileData['url']) && ($refusal = UrlIsAllowed::refusal($url))) {
                                        Notification::make()
                                            ->title(__('Profile Test Failed'))
                                            ->body($refusal)
                                            ->danger()
                                            ->send();

                                        return;
                                    }

                                    // Build xtream config for testing
                                    $testConfig = [
                                        'url' => $url,
                                        'username' => $profileData['username'],
                                        'password' => $password,
                                    ];

                                    $result = ProfileService::testCredentials($testConfig, $get('user_agent'), $get('disable_ssl_verification'), auth()->user());

                                    if ($result['valid']) {
                                        $currentMax = $allItems[$itemKey]['max_streams'] ?? null;
                                        $shouldUpdateMax = ! $currentMax || $currentMax <= 1;

                                        if ($shouldUpdateMax && $result['max_connections'] > 0) {
                                            $allItems[$itemKey]['max_streams'] = $result['max_connections'];
                                            $component->state($allItems);
                                        }

                                        $expDate = $result['exp_date'] ? " | Expires: {$result['exp_date']}" : '';
                                        Notification::make()
                                            ->title(__('Profile Valid ✓'))
                                            ->body("Status: {$result['status']} | Max Connections: {$result['max_connections']} | Active: {$result['active_cons']}{$expDate}")
                                            ->success()
                                            ->duration(8000)
                                            ->send();
                                    } else {
                                        Notification::make()
                                            ->title(__('Profile Test Failed'))
                                            ->body($result['error'] ?? 'Unknown error')
                                            ->danger()
                                            ->send();
                                    }
                                }),
                        ])
                        ->mutateRelationshipDataBeforeCreateUsing(function (array $data, Get $get, $livewire): array {
                            $record = $livewire->getRecord();
                            $data['user_id'] = $record->user_id;
                            $data['playlist_id'] = $record->id;

                            // M3U providers: no account API to test, only normalise the entered URL/credentials
                            if (! $record->xtream) {
                                return PlaylistProfile::normalizeM3uProfileInput($data);
                            }

                            // Auto-test credentials and populate max_streams if not manually set or set to default
                            if (($data['max_streams'] ?? 1) <= 1 && ! empty($data['username']) && ! empty($data['password'])) {
                                // Use profile URL if provided, otherwise use playlist URL
                                $url = $data['url'] ?? $record->xtream_config['url'] ?? $record->xtream_config['server'] ?? null;
                                if ($url) {
                                    $testConfig = [
                                        'url' => $url,
                                        'username' => $data['username'],
                                        'password' => $data['password'],
                                    ];
                                    $result = ProfileService::testCredentials($testConfig, $get('user_agent'), $get('disable_ssl_verification'), auth()->user());
                                    if ($result['valid'] && $result['max_connections'] > 1) {
                                        $data['max_streams'] = $result['max_connections'];
                                    }
                                }
                            }

                            return $data;
                        })
                        ->mutateRelationshipDataBeforeSaveUsing(function (array $data, Get $get, $livewire, $record): array {
                            $playlist = $livewire->getRecord();
                            $existingProfile = $record instanceof PlaylistProfile ? $record : null;

                            // If password is empty but we have an existing record, preserve the old password
                            if (empty($data['password']) && $existingProfile) {
                                $data['password'] = $existingProfile->password;
                            }

                            // If URL is empty but we have an existing record, preserve the old URL
                            if (empty($data['url']) && $existingProfile) {
                                $data['url'] = $existingProfile->url;
                            }

                            // M3U providers: no account API to test, only normalise the entered URL/credentials
                            if (! $playlist->xtream) {
                                return PlaylistProfile::normalizeM3uProfileInput($data, $existingProfile);
                            }

                            // Auto-test credentials and update max_streams if still at default
                            if (($data['max_streams'] ?? 1) <= 1 && ! empty($data['username']) && ! empty($data['password'])) {
                                // Use profile URL if provided, otherwise use playlist URL
                                $url = $data['url'] ?? $playlist->xtream_config['url'] ?? $playlist->xtream_config['server'] ?? null;
                                if ($url) {
                                    $testConfig = [
                                        'url' => $url,
                                        'username' => $data['username'],
                                        'password' => $data['password'],
                                    ];
                                    $result = ProfileService::testCredentials($testConfig, $get('user_agent'), $get('disable_ssl_verification'), auth()->user());
                                    if ($result['valid'] && $result['max_connections'] > 1) {
                                        $data['max_streams'] = $result['max_connections'];
                                    }
                                }
                            }

                            return $data;
                        }),

                    Callout::make(__('Pool Status'))
                        ->description(function (?Playlist $record, Get $get): HtmlString {
                            if (! $record || ! $record->profiles_enabled) {
                                return new HtmlString('Enable profiles to see pool status.');
                            }
                            $status = ProfileService::getPoolStatus($record);

                            // Check if primary profile exists - if not, estimate from xtream_status
                            $hasPrimaryProfile = collect($status['profiles'])->contains('is_primary', true);
                            if (! $hasPrimaryProfile && $record->xtream) {
                                // Primary profile will be created on save - show estimated capacity
                                $primaryMax = $record->xtream_status['user_info']['max_connections'] ?? 1;
                                $primaryActive = $record->xtream_status['user_info']['active_cons'] ?? 0;

                                // Add pending primary to the display
                                array_unshift($status['profiles'], [
                                    'is_primary' => true,
                                    'name' => 'Primary (pending)',
                                    'username' => $record->xtream_config['username'] ?? '',
                                    'enabled' => true,
                                    'max_streams' => $primaryMax,
                                    'active_connections' => $primaryActive,
                                ]);
                                $status['total_capacity'] += $primaryMax;
                                $status['total_active'] += $primaryActive;
                                $status['available'] = max(0, $status['total_capacity'] - $status['total_active']);
                            }

                            // Build profile breakdown
                            $profileLines = [];
                            foreach ($status['profiles'] as $profile) {
                                $name = $profile['is_primary'] ? '⭐ Primary' : ($profile['name'] ?? $profile['username']);
                                $statusIcon = $profile['enabled'] ? '✓' : '✗';
                                $profileLines[] = "{$statusIcon} {$name}: {$profile['active_connections']}/{$profile['max_streams']} streams";
                            }

                            $html = "<div class='space-y-1'>";
                            $html .= "<div class='font-semibold'>Total: {$status['total_active']}/{$status['total_capacity']} active | {$status['available']} available</div>";
                            if (count($profileLines) > 0) {
                                $html .= "<div class='text-sm text-gray-500 dark:text-gray-400'>".implode('<br>', $profileLines).'</div>';
                            }
                            $html .= '</div>';

                            return new HtmlString($html);
                        })
                        ->visible(fn (Get $get, ?Playlist $record): bool => $get('profiles_enabled') && $record?->exists),
                ]),
        ];

        $schedulingFields = [
            Grid::make()
                ->columns(2)
                ->columnSpanFull()
                ->schema([
                    Grid::make()
                        ->columns(2)
                        ->columnSpanFull()
                        ->schema([
                            Toggle::make('auto_sync')
                                ->label(__('Automatically sync playlist'))
                                ->helperText(__('When enabled, the playlist will be automatically re-synced at the specified interval.'))
                                ->live()
                                ->inline(false)
                                ->default(true),
                            Toggle::make('backup_before_sync')
                                ->label(__('Backup Before Sync'))
                                ->helperText(__('When enabled, a backup will be created before syncing.'))
                                ->inline(false)
                                ->default(false),
                        ]),

                    TextInput::make('sync_interval')
                        ->label(__('Sync Schedule'))
                        ->suffix(config('app.timezone'))
                        ->rules([new Cron])
                        ->live()
                        ->placeholder(__('0 0 * * *'))
                        ->columnSpanFull()
                        ->hintAction(
                            CronHelperAction::make(name: 'playlist-sync-cron', cronField: 'sync_interval')
                        )
                        ->helperText(fn ($get) => ($nextSync = Playlist::nextSyncForInterval($get('sync_interval')))
                            ? 'Next scheduled sync: '.app(DateFormatService::class)->format($nextSync)
                            : 'Specify the CRON schedule for automatic sync, e.g. "0 3 * * *".')
                        ->hidden(fn (Get $get): bool => ! $get('auto_sync')),

                    Grid::make()
                        ->columns(2)
                        ->columnSpanFull()
                        ->schema([
                            Toggle::make('auto_resync_on_failure')
                                ->label(__('Auto resync on failure'))
                                ->helperText(__('When enabled, a failed sync is retried automatically before waiting for the next scheduled sync. Invalidated syncs always wait for the next scheduled sync.'))
                                ->live()
                                ->inline(false)
                                ->default(true),
                            TextInput::make('auto_resync_retries')
                                ->label(__('Max retry attempts'))
                                ->numeric()
                                ->default(3)
                                ->minValue(1)
                                ->maxValue(10)
                                ->helperText(fn () => __('Number of retry attempts before waiting for the next scheduled sync. Each retry waits :minutes minutes (Settings > Sync Options).', [
                                    'minutes' => app(GeneralSettings::class)->failedRetryCooldownMinutes(),
                                ]))
                                ->hidden(fn (Get $get): bool => ! $get('auto_resync_on_failure')),
                        ])->hidden(fn (Get $get): bool => ! $get('auto_sync')),

                    Callout::make(__('Last Synced'))
                        ->columnSpan(2)
                        ->description(fn ($record) => app(DateFormatService::class)->format($record?->synced)),
                ]),
        ];

        $processingFields = [
            Section::make(__('Playlist Processing'))
                ->description(__('Processing settings for the playlist'))
                ->columnSpanFull()
                ->columns(columns: 2)
                ->schema([
                    Toggle::make('import_prefs.import_via_category')
                        ->label(__('Fetch by category'))
                        ->live()
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('This may slow down the import process but can help with larger playlists that time out when fetching all items at once.')
                        )
                        ->hidden(fn (Get $get): bool => ! $get('xtream'))
                        ->inline(true)
                        ->default(false)
                        ->helperText(__('When enabled, the playlist will fetch items by category.')),

                    Toggle::make('import_prefs.preprocess')
                        ->label(__('Preprocess playlist'))
                        ->live()
                        ->inline(true)
                        ->default(false)
                        ->helperText(__('When enabled, the playlist will be preprocessed before importing. You can then select which groups you would like to import.')),

                    Toggle::make('import_prefs.use_regex')
                        ->label(__('Use regex for filtering'))
                        ->inline(true)
                        ->live()
                        ->default(false)
                        ->helperText(__('When enabled, groups will be included based on regex pattern match instead of prefix.'))
                        ->hidden(fn (Get $get): bool => ! $get('import_prefs.preprocess') || ! $get('status')),

                    Fieldset::make(__('Live channel processing'))
                        ->schema([
                            ModalTableSelect::make('import_prefs.selected_groups')
                                ->tableConfiguration(SourceGroupsTable::class)
                                ->label(__('Live groups to import'))
                                ->columnSpan(1)
                                ->multiple()
                                ->helperText(__('NOTE: If the list is empty, sync the playlist and check again once complete.'))
                                ->tableArguments(fn ($record, Get $get): array => [
                                    'playlist_id' => $record?->id,
                                    'type' => 'live',
                                    'selected' => $get('import_prefs.selected_groups') ?? [],
                                ])
                                ->selectAction(
                                    fn (Action $action) => $action
                                        ->label(__('Select live groups'))
                                        ->modalHeading(__('Search live groups'))
                                        ->modalSubmitActionLabel(__('Confirm selection'))
                                        ->button(),
                                )
                                ->hintAction(
                                    Action::make('clear_groups')
                                        ->label(__('Clear all'))
                                        ->icon('heroicon-o-x-mark')
                                        ->color('danger')
                                        ->action(function (Set $set) {
                                            $set('import_prefs.selected_groups', []);
                                        })
                                        ->requiresConfirmation()
                                        ->modalHeading(__('Clear selection'))
                                        ->modalDescription(__('Are you sure you want to clear all selected live groups?'))
                                        ->modalSubmitActionLabel(__('Clear'))
                                )
                                ->getOptionLabelFromRecordUsing(fn ($record) => $record->name)
                                ->getOptionLabelsUsing(fn (array $values, $record): array => SourceGroup::displayLabelsForIds($record?->id, 'live', $values))
                                ->afterStateHydrated(function ($component, $state, $record) {
                                    // Convert names to IDs for display when loading existing data
                                    if (is_array($state) && ! empty($state)) {
                                        // Check if first item is a string (name) - need to convert to IDs
                                        if (is_string($state[0] ?? null)) {
                                            $ids = SourceGroup::where('playlist_id', $record?->id)
                                                ->where('type', 'live')
                                                ->whereIn('name', $state)
                                                ->pluck('id')
                                                ->unique()
                                                ->values()
                                                ->toArray();
                                            $component->state($ids);
                                        }
                                    }
                                })
                                ->dehydrateStateUsing(function ($state, $record) {
                                    // Convert IDs back to names for storage
                                    if (is_array($state) && ! empty($state)) {
                                        return SourceGroup::where('playlist_id', $record?->id)
                                            ->where('type', 'live')
                                            ->whereIn('id', $state)
                                            ->pluck('name')
                                            ->unique()
                                            ->values()
                                            ->toArray();
                                    }

                                    return $state;
                                }),
                            TagsInput::make('import_prefs.included_group_prefixes')
                                ->label(fn (Get $get) => ! $get('import_prefs.use_regex') ? 'Live group prefixes to import' : 'Regex patterns to import')
                                ->helperText(__('Press [tab] or [return] to add item.'))
                                ->columnSpan(1)
                                ->suggestions([
                                    'US -',
                                    'UK -',
                                    'CA -',
                                    '^(US|UK|CA)',
                                    'Sports.*HD$',
                                    '\[.*\]',
                                ])
                                ->splitKeys(['Tab', 'Return'])
                                ->rules(fn (Get $get): array => $get('import_prefs.use_regex') ? [new ValidRegexPattern] : [])
                                ->hintAction(
                                    RegexTesterAction::make(name: 'test-live-groups', flags: 'u', samplesContext: 'groups')
                                        ->visible(fn (Get $get): bool => (bool) $get('import_prefs.use_regex'))
                                ),
                        ])->hidden(fn (Get $get): bool => ! $get('import_prefs.preprocess') || ! $get('status')),

                    Fieldset::make(__('VOD processing'))
                        ->schema([
                            ModalTableSelect::make('import_prefs.selected_vod_groups')
                                ->tableConfiguration(SourceGroupsTable::class)
                                ->label(__('VOD groups to import'))
                                ->columnSpan(1)
                                ->multiple()
                                ->helperText(__('NOTE: If the list is empty, sync the playlist and check again once complete.'))
                                ->tableArguments(fn ($record, Get $get): array => [
                                    'playlist_id' => $record?->id,
                                    'type' => 'vod',
                                    'selected' => $get('import_prefs.selected_vod_groups') ?? [],
                                ])
                                ->selectAction(
                                    fn (Action $action) => $action
                                        ->label(__('Select VOD groups'))
                                        ->modalHeading(__('Search VOD groups'))
                                        ->modalSubmitActionLabel(__('Confirm selection'))
                                        ->button(),
                                )
                                ->hintAction(
                                    Action::make('clear_groups')
                                        ->label(__('Clear all'))
                                        ->icon('heroicon-o-x-mark')
                                        ->color('danger')
                                        ->action(function (Set $set) {
                                            $set('import_prefs.selected_vod_groups', []);
                                        })
                                        ->requiresConfirmation()
                                        ->modalHeading(__('Clear selection'))
                                        ->modalDescription(__('Are you sure you want to clear all selected VOD groups?'))
                                        ->modalSubmitActionLabel(__('Clear'))
                                )
                                ->getOptionLabelFromRecordUsing(fn ($record) => $record->name)
                                ->getOptionLabelsUsing(fn (array $values, $record): array => SourceGroup::displayLabelsForIds($record?->id, 'vod', $values))
                                ->afterStateHydrated(function ($component, $state, $record) {
                                    // Convert names to IDs for display when loading existing data
                                    if (is_array($state) && ! empty($state)) {
                                        // Check if first item is a string (name) - need to convert to IDs
                                        if (is_string($state[0] ?? null)) {
                                            $ids = SourceGroup::where('playlist_id', $record?->id)
                                                ->where('type', 'vod')
                                                ->whereIn('name', $state)
                                                ->pluck('id')
                                                ->unique()
                                                ->values()
                                                ->toArray();
                                            $component->state($ids);
                                        }
                                    }
                                })
                                ->dehydrateStateUsing(function ($state, $record) {
                                    // Convert IDs back to names for storage
                                    if (is_array($state) && ! empty($state)) {
                                        return SourceGroup::where('playlist_id', $record?->id)
                                            ->where('type', 'vod')
                                            ->whereIn('id', $state)
                                            ->pluck('name')
                                            ->unique()
                                            ->values()
                                            ->toArray();
                                    }

                                    return $state;
                                }),
                            TagsInput::make('import_prefs.included_vod_group_prefixes')
                                ->label(fn (Get $get) => ! $get('import_prefs.use_regex') ? 'VOD group prefixes to import' : 'Regex patterns to import')
                                ->helperText(__('Press [tab] or [return] to add item.'))
                                ->columnSpan(1)
                                ->suggestions([
                                    'US -',
                                    'UK -',
                                    'CA -',
                                    '^(US|UK|CA)',
                                    'Sports.*HD$',
                                    '\[.*\]',
                                ])
                                ->splitKeys(['Tab', 'Return'])
                                ->rules(fn (Get $get): array => $get('import_prefs.use_regex') ? [new ValidRegexPattern] : [])
                                ->hintAction(
                                    RegexTesterAction::make(name: 'test-vod-groups', flags: 'u', samplesContext: 'vod_groups')
                                        ->visible(fn (Get $get): bool => (bool) $get('import_prefs.use_regex'))
                                ),
                        ])->hidden(fn (Get $get): bool => ! $get('import_prefs.preprocess') || ! $get('status') || ! $get('xtream')),

                    Fieldset::make(__('Series processing'))
                        ->schema([
                            ModalTableSelect::make('import_prefs.selected_categories')
                                ->tableConfiguration(SourceCategoriesTable::class)
                                ->label(__('Categories to import'))
                                ->columnSpan(1)
                                ->multiple()
                                ->helperText(__('NOTE: If the list is empty, sync the playlist and check again once complete.'))
                                ->tableArguments(fn ($record, Get $get): array => [
                                    'playlist_id' => $record?->id,
                                    'selected' => $get('import_prefs.selected_categories') ?? [],
                                ])
                                ->selectAction(
                                    fn (Action $action) => $action
                                        ->label(__('Select categories'))
                                        ->modalHeading(__('Search categories'))
                                        ->modalSubmitActionLabel(__('Confirm selection'))
                                        ->button(),
                                )
                                ->hintAction(
                                    Action::make('clear_categories')
                                        ->label(__('Clear all'))
                                        ->icon('heroicon-o-x-mark')
                                        ->color('danger')
                                        ->action(function (Set $set) {
                                            $set('import_prefs.selected_categories', []);
                                        })
                                        ->requiresConfirmation()
                                        ->modalHeading(__('Clear selection'))
                                        ->modalDescription(__('Are you sure you want to clear all selected categories?'))
                                        ->modalSubmitActionLabel(__('Clear'))
                                )
                                ->getOptionLabelFromRecordUsing(fn ($record) => $record->name)
                                ->getOptionLabelsUsing(fn (array $values, $record): array => SourceCategory::displayLabelsForIds($record?->id, $values))
                                ->afterStateHydrated(function ($component, $state, $record) {
                                    // Convert names to IDs for display when loading existing data
                                    if (is_array($state) && ! empty($state)) {
                                        // Check if first item is a string (name) - need to convert to IDs
                                        if (is_string($state[0] ?? null)) {
                                            $ids = SourceCategory::where('playlist_id', $record?->id)
                                                ->whereIn('name', $state)
                                                ->pluck('id')
                                                ->unique()
                                                ->values()
                                                ->toArray();
                                            $component->state($ids);
                                        }
                                    }
                                })
                                ->dehydrateStateUsing(function ($state, $record) {
                                    // Convert IDs back to names for storage
                                    if (is_array($state) && ! empty($state)) {
                                        return SourceCategory::where('playlist_id', $record?->id)
                                            ->whereIn('id', $state)
                                            ->pluck('name')
                                            ->unique()
                                            ->values()
                                            ->toArray();
                                    }

                                    return $state;
                                }),
                            TagsInput::make('import_prefs.included_category_prefixes')
                                ->label(fn (Get $get) => ! $get('import_prefs.use_regex') ? 'Category prefixes to import' : 'Regex patterns to import')
                                ->helperText(__('Press [tab] or [return] to add item.'))
                                ->columnSpan(1)
                                ->suggestions([
                                    'US -',
                                    'UK -',
                                    'CA -',
                                    '^(US|UK|CA)',
                                    'Sports.*HD$',
                                    '\[.*\]',
                                ])
                                ->splitKeys(['Tab', 'Return'])
                                ->rules(fn (Get $get): array => $get('import_prefs.use_regex') ? [new ValidRegexPattern] : [])
                                ->hintAction(
                                    RegexTesterAction::make(name: 'test-categories', flags: 'u', samplesContext: 'categories')
                                        ->visible(fn (Get $get): bool => (bool) $get('import_prefs.use_regex'))
                                ),
                        ])->hidden(fn (Get $get): bool => ! $get('import_prefs.preprocess') || ! $get('status') || ! $get('xtream')),

                    TagsInput::make('import_prefs.ignored_file_types')
                        ->label(__('Ignored file types'))
                        ->helperText(__('Press [tab] or [return] to add item. You can ignore certain file types from being imported (.e.g.: ".mkv", ".mp4", etc.) This is useful for ignoring VOD or other unwanted content.'))
                        ->columnSpanFull()
                        ->suggestions([
                            '.avi',
                            '.mkv',
                            '.mp4',
                        ])->splitKeys(['Tab', 'Return']),
                ]),

            // Dynamic Groups (TMDB) - nested inside Playlist Processing
            // (per CJ's 2026-08-30 amendment: should sit alongside the
            // Live/VOD/Series processing fieldsets, not as a standalone
            // top-level section). Nested Section keeps ->description() and
            // ->collapsible() semantics. columnSpanFull() is preserved
            // because the parent section uses ->columns(2).
            Section::make(__('Dynamic Groups (TMDB)'))
                ->description(__('Per-playlist virtual groups computed from TMDB list endpoints (Trending, Popular, In Theatres, Coming Soon, Top <Genre>, by TV Network, by Streaming Service). Categories are prepended to the Xtream VOD/series category lists. Requires the TMDB API key in Settings → TMDB Integration.'))
                ->columnSpanFull()
                ->collapsible()
                ->columns(2)
                ->collapsed($creating)
                ->schema([
                    Toggle::make('reclassify_vod_groups_to_tmdb_genres')
                        ->label(__('Auto-reclassify VOD groups to TMDB genres on sync'))
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('After each sync, route each enabled VOD channel out of any group that doesn\'t match a TMDB genre into its own genre group (or "Uncategorized" if no genre data). Groups referenced by an Auto-Add to Custom Playlist rule, or merged groups, are never touched.')
                        )
                        ->default(false)
                        ->inline(false),
                    Toggle::make('reclassify_series_categories_to_tmdb_genres')
                        ->label(__('Auto-reclassify Series categories to TMDB genres on sync'))
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('After each sync, route each enabled series out of any category that doesn\'t match a TMDB genre into its own genre category (or "Uncategorized" if no genre data). Categories referenced by an Auto-Add to Custom Playlist rule, or merged categories, are never touched. Independent of the VOD toggle, turn this on/off separately if genre-based categorization doesn\'t fit how you organize series.')
                        )
                        ->default(false)
                        ->inline(false),
                    Repeater::make('dynamic_groups_config')
                        ->label(__('Dynamic Groups Configuration'))
                        ->columnSpanFull()
                        ->schema(self::getDynamicGroupRuleSchema())
                        ->columns(12)
                        ->reorderable()
                        ->reorderableWithButtons()
                        ->collapsible()
                        ->defaultItems(0)
                        ->addActionLabel(__('Add dynamic group'))
                        ->itemLabel(function (array $state): ?string {
                            $name = $state['name'] ?? null;
                            if (! $name) {
                                return null;
                            }
                            $type = $state['type'] ?? null;
                            $source = $state['source'] ?? null;
                            $typeLabel = match ($type) {
                                'series' => __('Series'),
                                'vod' => __('VOD'),
                                default => null,
                            };
                            $sourceLabel = DynamicGroupResource::sourceLabelFor((string) $type)[$source] ?? $source;
                            $disabled = ($state['enabled'] ?? true) ? '' : ' ('.__('Disabled').')';

                            return $typeLabel
                                ? "{$name} ({$typeLabel} - {$sourceLabel}){$disabled}"
                                : "{$name} ({$sourceLabel}){$disabled}";
                        }),
                ])->hidden(! config('feature.playlist_tmdb_dynamic_groups')),

            Section::make(__('URL Find & Replace Preprocessing'))
                ->description(__('Define find & replace rules that run against each provider stream URL during import, before channels are saved. Useful for cleaning up malformed provider URLs (e.g. fixing a wrong scheme or port). Rules execute in order and only affect newly imported data - existing channel URLs are not modified until the next sync.'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->schema([
                    Repeater::make('url_find_replace_rules')
                        ->label(__('URL Find & Replace Rule'))
                        ->schema([
                            Toggle::make('enabled')
                                ->label(__('Enabled'))
                                ->default(true)
                                ->inline(false)
                                ->columnSpan(1),
                            TextInput::make('name')
                                ->label(__('Rule Name'))
                                ->required()
                                ->placeholder(__('e.g. Fix https on port 80'))
                                ->columnSpan(2),
                            Toggle::make('use_regex')
                                ->label(__('Use regex for URL find & replace'))
                                ->default(false)
                                ->inline(false)
                                ->live()
                                ->columnSpan(2),
                            TextInput::make('find')
                                ->label(fn (Get $get): string => ($get('use_regex') ?? false) ? __('Pattern to find') : __('String to find'))
                                ->required()
                                ->placeholder(fn (Get $get): string => ($get('use_regex') ?? false) ? '^https://(.*):80/' : 'https://')
                                ->rules(fn (Get $get) => $get('use_regex') ? [new ValidRegexPattern] : [])
                                ->suffixAction(
                                    RegexTesterAction::make(
                                        samplesContext: 'urls',
                                        patternField: 'find',
                                        replacementField: 'replace_with',
                                    )->visible(fn (Get $get): bool => (bool) ($get('use_regex') ?? false))
                                )
                                ->columnSpan(3),
                            TextInput::make('replace_with')
                                ->label(__('Replace with'))
                                ->placeholder(__('Leave empty to remove'))
                                ->columnSpan(3),
                        ])
                        ->columns(11)
                        ->reorderable()
                        ->reorderableWithButtons()
                        ->collapsible()
                        ->defaultItems(0)
                        ->addActionLabel('Add URL find & replace rule')
                        ->itemLabel(fn (array $state): ?string => ($state['name'] ?? null)
                            ? ($state['name'].($state['enabled'] ?? true ? '' : ' (disabled)'))
                            : null
                        ),
                ]),

            Section::make(__('Stream Probing'))
                ->description(__('Configure automatic stream probing after each playlist sync.'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->columns(2)
                ->schema([
                    Fieldset::make(__('Live'))
                        ->columnSpanFull()
                        ->schema([
                            Toggle::make('auto_probe_streams')
                                ->label(__('Probe Live streams after sync'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('When enabled, live channels will be probed with ffprobe after sync to collect stream metadata (codec, resolution, bitrate) and store it to the database for fast retrieval.').' '.__('Required for fast channel switching when using the emby-xtream plugin.')
                                )
                                ->live()
                                ->columnSpanFull()
                                ->inline(true)
                                ->default(false),

                            Toggle::make('auto_probe_streams_only_unprobed')
                                ->label(__('Only probe Live streams that have not been probed before'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Keeps automatic Live stream probing incremental by skipping streams that already have stored stream metadata.')
                                )
                                ->inline(true)
                                ->default(true)
                                ->visible(fn (Get $get): bool => (bool) $get('auto_probe_streams')),

                            Toggle::make('auto_probe_streams_include_disabled')
                                ->label(__('Include disabled Live streams'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Also probes disabled Live streams after sync while still respecting the per-channel probe opt-out setting.')
                                )
                                ->inline(true)
                                ->default(false)
                                ->visible(fn (Get $get): bool => (bool) $get('auto_probe_streams')),
                        ]),

                    Fieldset::make(__('VOD & Series'))
                        ->columnSpanFull()
                        ->schema([
                            Toggle::make('auto_probe_vod_streams')
                                ->label(__('Probe VOD & series streams after sync'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('When enabled, both VOD movies and series episodes are automatically probed after each sync. This significantly increases sync time but enables Trash Guide naming with stream-stat-based quality/codec/HDR detection. It falls back to existing TMDB metadata where probing is not possible.')
                                )
                                ->live()
                                ->columnSpanFull()
                                ->inline(true)
                                ->default(false),

                            Toggle::make('auto_probe_vod_streams_only_unprobed')
                                ->label(__('Only probe VOD and series streams that have not been probed before'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Keeps automatic VOD and series probing incremental by skipping streams that already have stored stream metadata.')
                                )
                                ->live()
                                ->inline(true)
                                ->default(true)
                                ->visible(fn (Get $get): bool => (bool) $get('auto_probe_vod_streams')),

                            Toggle::make('auto_probe_vod_streams_include_disabled')
                                ->label(__('Include disabled VOD and series streams'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Also probes disabled VOD streams and series episodes after sync while still respecting the per-stream probe opt-out setting.')
                                )
                                ->inline(true)
                                ->default(false)
                                ->visible(fn (Get $get): bool => (bool) $get('auto_probe_vod_streams')),

                            TextInput::make('auto_probe_vod_streams_retry_failed_days')
                                ->label(__('Retry failed probes after (days)'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('When only probing streams that have not been probed before, VOD streams and episodes whose probe failed are skipped until this many days have passed.')
                                )
                                ->helperText(__('Set to 0 to retry on every sync.'))
                                ->integer()
                                ->minValue(0)
                                ->maxValue(365)
                                ->default(7)
                                ->required()
                                ->visible(fn (Get $get): bool => (bool) $get('auto_probe_vod_streams') && (bool) $get('auto_probe_vod_streams_only_unprobed')),

                            TextInput::make('auto_probe_vod_streams_failure_threshold')
                                ->label(__('Pause probing when failures exceed (%)'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Stops an automatic VOD and series probe run once at least :count streams have been probed and more than this share of them failed, which usually means the provider is unreachable.', ['count' => ProbeCircuitBreaker::MIN_SAMPLE])
                                )
                                ->helperText(__('Set to 0 to never pause.'))
                                ->integer()
                                ->minValue(0)
                                ->maxValue(100)
                                ->default(80)
                                ->required()
                                ->visible(fn (Get $get): bool => (bool) $get('auto_probe_vod_streams')),

                            Select::make('auto_probe_series_scope')
                                ->label(__('Series episodes to probe'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Episodes of a season usually share codec, resolution, HDR and audio tracks. Probing only the first episode of each season or series and reusing its stream info for the others makes series probing much faster on large catalogs.')
                                )
                                ->options(SeriesProbeScope::class)
                                ->default(SeriesProbeScope::All->value)
                                ->selectablePlaceholder(false)
                                ->required()
                                ->columnSpanFull()
                                ->visible(fn (Get $get): bool => (bool) $get('auto_probe_vod_streams')),
                        ]),

                    Toggle::make('probe_use_batching')
                        ->label(__('Parallel processing'))
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Process in parallel rather than one-at-a-time for significantly faster results.')
                        )
                        ->inline(true)
                        ->default(false)
                        ->visible(fn (Get $get): bool => (bool) $get('auto_probe_streams') || (bool) $get('auto_probe_vod_streams')),

                    TextInput::make('probe_timeout')
                        ->label(__('Probe timeout (seconds)'))
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Seconds to wait per stream (5 to 60). Streams that do not respond within this window will be skipped.')
                        )
                        ->integer()
                        ->minValue(5)
                        ->maxValue(60)
                        ->default(15)
                        ->required()
                        ->visible(fn (Get $get): bool => (bool) $get('auto_probe_streams') || (bool) $get('auto_probe_vod_streams')),
                ]),

            Section::make(__('Auto-Enable Settings'))
                ->description(__('Settings for automatically enabling new content'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->columns(2)
                ->schema([
                    Toggle::make('enable_channels')
                        ->label(__('Enable new Live channels'))
                        ->columnSpanFull()
                        ->live()
                        ->inline(true)
                        ->default(false)
                        ->helperText(__('When enabled, newly added Live channels will be enabled by default.')),

                    Fieldset::make(__('Default options for new Live channels'))
                        ->columnSpanFull()
                        ->schema([
                            Toggle::make('import_prefs.channel_default_mapping_enabled')
                                ->label(__('Enable EPG mapping by default'))
                                ->inline(true)
                                ->default(true)
                                ->helperText(__('When enabled, newly added channels will have EPG mapping enabled by default on sync.')),
                            Toggle::make('import_prefs.channel_default_merge_enabled')
                                ->label(__('Enable merging by default'))
                                ->inline(true)
                                ->default(true)
                                ->helperText(__('When enabled, newly added channels will have merging enabled by default on sync.')),
                            Toggle::make('import_prefs.channel_default_probe_enabled')
                                ->label(__('Enable stream probing by default'))
                                ->inline(true)
                                ->default(true)
                                ->helperText(__('When enabled, newly added channels will be included in automatic stream probing after sync.')),
                        ])
                        ->hidden(fn (Get $get): bool => ! $get('enable_channels')),

                    Toggle::make('enable_vod_channels')
                        ->label(__('Enable new VOD channels'))
                        ->columnSpanFull()
                        ->live()
                        ->inline(true)
                        ->default(false)
                        ->helperText(__('When enabled, newly added VOD channels will be enabled by default.'))
                        ->hidden(fn (Get $get): bool => ! $get('xtream')),

                    Fieldset::make(__('Default options for new VOD channels'))
                        ->columnSpanFull()
                        ->schema([
                            Toggle::make('import_prefs.vod_channel_default_merge_enabled')
                                ->label(__('Enable merging by default'))
                                ->inline(true)
                                ->default(true)
                                ->helperText(__('When enabled, newly added VOD channels will have merging enabled by default on sync.')),
                        ])
                        ->hidden(fn (Get $get): bool => ! $get('enable_vod_channels')),

                    Toggle::make('enable_series')
                        ->label(__('Enable new series'))
                        ->columnSpanFull()
                        ->live()
                        ->inline(true)
                        ->default(false)
                        ->helperText(__('When enabled, newly added series will be enabled by default on sync.'))
                        ->hidden(fn (Get $get): bool => ! $get('xtream')),
                ]),

            Section::make(__('Series Processing'))
                ->description(__('Processing options for playlist series'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->columns(3)
                ->schema([
                    Toggle::make('auto_fetch_series_metadata')
                        ->label(__('Fetch metadata'))
                        ->inline(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Recommend leaving this disabled unless you are including Series in the M3U output or syncing stream files. When accessing via the Xtream API, metadata will be automatically fetched.')
                        )
                        ->default(false)
                        ->helperText(__('Fetches episode metadata for enabled series after each sync. Required for stream file sync.')),
                    Toggle::make('auto_sync_series_stream_files')
                        ->label(__('Sync stream files'))
                        ->inline(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Requires "Fetch metadata" to be enabled. Stream files will be generated after metadata has been fully fetched.')
                        )
                        ->default(false)
                        ->helperText(__('Generates .strm files for enabled series after metadata fetch completes. Requires "Fetch metadata" to be enabled.')),
                    Toggle::make('include_series_in_m3u')
                        ->label(__('Include series in M3U output'))
                        ->inline(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Enable this to output your enabled series in the M3U file. It is recommended to enable the "Fetch metadata" option when enabled, otherwise you will need to manually fetch metadata for each series.')
                        )
                        ->default(false)
                        ->helperText(__('When enabled, series will be included in the M3U output. It is recommended to enable the "Fetch metadata" option when enabled.')),
                    Toggle::make('preserve_series_metadata')
                        ->label(__('Preserve local metadata'))
                        ->inline(false)
                        ->columnSpanFull()
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('New series, seasons and episodes still import normally, and removed ones are still cleaned up. Choosing "Overwrite Existing Metadata" on a metadata refresh replaces the stored values.')
                        )
                        ->default(false)
                        ->helperText(__('Keeps stored details, artwork and episode data (manual edits or TMDB) on existing series during provider syncs. The provider only fills blank fields.')),
                ])->hidden(fn (Get $get): bool => ! $get('xtream')),

            Section::make(__('VOD Processing'))
                ->description(__('Processing options for playlist VOD'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->columns(3)
                ->schema([
                    Toggle::make('auto_fetch_vod_metadata')
                        ->label(__('Fetch metadata'))
                        ->inline(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Enable this to automatically fetch metadata for enabled VOD channels. When accessing via the Xtream API, metadata will be automatically fetched.')
                        )
                        ->default(false)
                        ->helperText(__('This will only fetch metadata for enabled VOD channels.')),
                    Toggle::make('auto_sync_vod_stream_files')
                        ->label(__('Sync stream files'))
                        ->inline(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Enable this to automatically sync stream files for enabled VOD channels.')
                        )
                        ->default(false)
                        ->helperText(__('This will only sync stream files for enabled VOD channels.')),
                    Toggle::make('include_vod_in_m3u')
                        ->label(__('Include VOD in M3U output'))
                        ->inline(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Enable this to output your enabled VOD channels in the M3U file.')
                        )
                        ->default(false)
                        ->helperText(__('When enabled, VOD channels will be included in the M3U output.')),
                    Toggle::make('preserve_vod_metadata')
                        ->label(__('Preserve local metadata'))
                        ->inline(false)
                        ->columnSpanFull()
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('New movies still import normally, and removed ones are still cleaned up. Stream URLs keep updating so playback is unaffected.')
                        )
                        ->default(false)
                        ->helperText(__('Keeps stored details, rating, year and added date (manual edits or TMDB) on existing movies during provider syncs.')),
                ])->hidden(fn (Get $get): bool => ! $get('xtream')),

            Section::make(__('Media Server Sources'))
                ->description(__('Use matching files from your media server integrations instead of provider streams'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->columns(3)
                ->schema([
                    Toggle::make('prefer_media_server_sources')
                        ->label(__('Prefer media server sources'))
                        ->inline(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('When a VOD movie or series episode matches an item in your Emby, Jellyfin, Plex, or local media integrations (by TMDB/TVDB/IMDB ID), stream the integration\'s file instead of the provider\'s. Falls back to the provider if the media source is unavailable.')
                        )
                        ->default(false)
                        ->helperText(__('Requires TMDB IDs on this playlist (enable TMDB lookup or metadata fetch).')),
                ])->hidden(fn (?Playlist $record): bool => $record !== null && $record->isMediaServerPlaylist()),

            Section::make(__('Auto-Merge Processing'))
                ->description(__('After each sync, link duplicates across your playlists as failovers. Turn on each type of content you want merged.'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->columns(2)
                ->schema([
                    Fieldset::make(__('What to merge'))
                        ->columnSpanFull()
                        ->columns(3)
                        ->schema([
                            Toggle::make('auto_merge_channels_enabled')
                                ->label(__('Live channels'))
                                ->helperText(__('Match Live channels by stream ID.'))
                                ->live()
                                ->inline(false)
                                ->default(false),
                            Toggle::make('auto_merge_config.merge_vod')
                                ->label(__('VOD channels'))
                                ->helperText(__('Match movies by the VOD Merge key below.'))
                                ->live()
                                ->inline(false)
                                ->default(false),
                            Toggle::make('auto_merge_config.merge_series')
                                ->label(__('Series'))
                                ->helperText(__('Match series by TMDB or TVDB ID, then link their episodes.'))
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Series without a TMDB or TVDB ID never match. Disabled series only get IDs when Auto-lookup scope (under TMDB Auto-lookup Settings) is All new or Both, or after Fetch TMDB Metadata, so check that for backup playlists. You can also link series by hand on the Series edit page. Disabled series used as failovers still have their episodes fetched.')
                                )
                                ->live()
                                ->inline(false)
                                ->default(false),
                        ]),

                    Fieldset::make(__('Merge sources'))
                        ->columnSpanFull()
                        ->columns(2)
                        ->hidden(fn (Get $get): bool => ! self::autoMergesAnything($get))
                        ->schema([
                            Select::make('auto_merge_config.preferred_playlist_id')
                                ->label(__('Preferred Playlist (optional)'))
                                ->options(fn () => Playlist::where('user_id', auth()->id())->pluck('name', 'id'))
                                ->searchable()
                                ->columnSpanFull()
                                ->placeholder(__('Use this playlist only'))
                                ->helperText(__('If set, channels, movies, and series from this playlist are preferred as master during merge. Leave empty to prefer this playlist.')),
                            Repeater::make('auto_merge_config.failover_playlists')
                                ->label(__('Additional Failover Playlists (optional)'))
                                ->helperText(__('Playlists to take failovers from, in order. Leave empty to only merge duplicates within this playlist.'))
                                ->reorderable()
                                ->reorderableWithButtons()
                                ->simple(
                                    Select::make('playlist_failover_id')
                                        ->label(__('Failover Playlist'))
                                        ->options(fn () => Playlist::where('user_id', auth()->id())->pluck('name', 'id'))
                                        ->searchable()
                                        ->required()
                                )
                                ->distinct()
                                ->columns(1)
                                ->addActionLabel('Add failover playlist')
                                ->columnSpanFull()
                                ->defaultItems(0),
                        ]),

                    Fieldset::make(__('VOD matching'))
                        ->columnSpanFull()
                        ->columns(2)
                        ->hidden(fn (Get $get): bool => ! $get('auto_merge_config.merge_vod'))
                        ->schema([
                            Select::make('auto_merge_config.merge_key')
                                ->label(__('VOD Merge key'))
                                ->options([
                                    'stream_id' => 'Stream ID (default)',
                                    'tmdb_id' => 'TMDB ID',
                                ])
                                ->default('stream_id')
                                ->required()
                                ->helperText(__('Use TMDB ID to merge the same movie across providers when stream IDs differ. VOD channels without a TMDB ID are skipped.'))
                                ->columnSpanFull(),
                        ]),

                    Fieldset::make(__('Live and VOD merge behavior'))
                        ->columnSpanFull()
                        ->columns(2)
                        ->hidden(fn (Get $get): bool => ! self::autoMergesChannels($get))
                        ->schema([
                            TagsInput::make('auto_merge_config.regex_patterns')
                                ->label(__('Regex merge patterns'))
                                ->placeholder('/^BBC\\s*One$/i')
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Each pattern matches channels by title or name, grouping them as master + failovers. The highest-scoring match becomes the master. Use PHP regex syntax, e.g. /^CCTV[-]?1$/i')
                                )
                                ->helperText(__('Regex patterns for failover grouping. Useful when the same channel has different names within and across providers.'))
                                ->splitKeys(['Tab', 'Return']),
                            Toggle::make('auto_merge_config.check_resolution')
                                ->label(__('Prioritize by resolution'))
                                ->inline(false)
                                ->default(false)
                                ->hintIcon(
                                    'heroicon-m-exclamation-triangle',
                                    tooltip: __('⚠️ IPTV WARNING: This will analyze each stream to determine resolution, which may cause rate limiting or blocking with IPTV providers.')
                                )
                                ->helperText(__('When enabled, channels with higher resolution will be prioritized as master.')),
                            Toggle::make('auto_merge_config.force_complete_remerge')
                                ->label(__('Force complete re-merge'))
                                ->inline(false)
                                ->default(false)
                                ->hintIcon(
                                    'heroicon-m-exclamation-triangle',
                                    tooltip: __('This will re-evaluate ALL existing failover relationships on each sync.')
                                )
                                ->helperText(__('When enabled, all channels will be re-evaluated during merge, including existing failover relationships.')),
                            Toggle::make('auto_merge_config.new_channels_only')
                                ->label(__('Merge only new channels'))
                                ->inline(false)
                                ->hintIcon(
                                    'heroicon-m-exclamation-triangle',
                                    tooltip: __('When enabled, only newly synced channels will be merged. Disable to re-process all channels on each sync.')
                                )
                                ->default(true),
                            Toggle::make('auto_merge_deactivate_failover')
                                ->label(__('Deactivate failover channels'))
                                ->inline(false)
                                ->hintIcon(
                                    'heroicon-m-exclamation-triangle',
                                    tooltip: __('When enabled, channels that become failovers will be automatically disabled.')
                                )
                                ->default(false),
                            Toggle::make('auto_merge_config.prefer_catchup_as_primary')
                                ->label(__('Prefer catch-up as primary'))
                                ->inline(false)
                                ->hintIcon(
                                    'heroicon-m-exclamation-triangle',
                                    tooltip: __('When enabled, channels with catch-up enabled will be selected as the master when available.')
                                )
                                ->default(false),
                            Toggle::make('auto_merge_config.exclude_disabled_groups')
                                ->label(__('Exclude disabled groups from master selection'))
                                ->inline(false)
                                ->hintIcon(
                                    'heroicon-m-exclamation-triangle',
                                    tooltip: __('Channels from disabled groups will never be selected as master, only as failovers.')
                                )
                                ->default(false),
                            Toggle::make('auto_merge_config.scrubber_aware_master_selection')
                                ->label(__('Scrubber-aware master selection'))
                                ->inline(false)
                                ->hintIcon(
                                    'heroicon-m-exclamation-triangle',
                                    tooltip: __('When enabled, channels confirmed dead by the scrubber are excluded from master selection. Leave disabled to allow all channels to be eligible as master (default behavior).')
                                )
                                ->helperText(__('When enabled, channels confirmed dead by the scrubber are excluded from master selection.'))
                                ->default(false),
                        ]),

                    Fieldset::make(__('Fallback matching for channels without IDs'))
                        ->columnSpanFull()
                        ->columns(2)
                        ->hidden(fn (Get $get): bool => ! self::autoMergesChannels($get))
                        ->schema([
                            Toggle::make('auto_merge_config.fallback_name_matching_enabled')
                                ->label(__('Enable name or alias fallback'))
                                ->live()
                                ->inline(false)
                                ->default(false)
                                ->helperText(__('Only channels without a usable stream ID are matched by name or alias. Quality labels such as HD, FHD, UHD and 4K are not removed automatically to avoid merging SD and HD variants by accident.')),
                            Select::make('auto_merge_config.fallback_name_matching_mode')
                                ->label(__('Fallback match mode'))
                                ->options([
                                    'normalized_name' => __('Exact normalized name only'),
                                    'alias_rules' => __('Alias rules only'),
                                    'normalized_name_and_alias_rules' => __('Normalized name and alias rules'),
                                ])
                                ->default('normalized_name')
                                ->visible(fn (Get $get): bool => (bool) $get('auto_merge_config.fallback_name_matching_enabled')),
                            Repeater::make('auto_merge_config.fallback_alias_rules')
                                ->label(__('Fallback alias groups'))
                                ->helperText(__('Add aliases that should deliberately merge together. Duplicate aliases across groups are ignored to avoid bridging groups.'))
                                ->schema([
                                    TextInput::make('label')
                                        ->label(__('Group label'))
                                        ->placeholder(__('e.g. "BBC One variants'))
                                        ->required(),
                                    TagsInput::make('aliases')
                                        ->label(__('Aliases'))
                                        ->placeholder(__('e.g. "BBC One, BBC 1, BBC1, BBC One HD'))
                                        ->splitKeys(['Tab', 'Return', ',']),
                                ])
                                ->columns(2)
                                ->columnSpanFull()
                                ->defaultItems(0)
                                ->visible(fn (Get $get): bool => (bool) $get('auto_merge_config.fallback_name_matching_enabled')),
                        ]),

                    Fieldset::make(__('Advanced Priority Scoring (optional)'))
                        ->columnSpanFull()
                        ->columns(2)
                        ->hidden(fn (Get $get): bool => ! self::autoMergesChannels($get))
                        ->schema([
                            Select::make('auto_merge_config.prefer_codec')
                                ->label(__('Preferred Codec'))
                                ->options([
                                    'hevc' => 'HEVC / H.265 (smaller file size)',
                                    'h264' => 'H.264 / AVC (better compatibility)',
                                ])
                                ->placeholder(__('No preference'))
                                ->helperText(__('Prioritize channels with a specific video codec.')),
                            TagsInput::make('auto_merge_config.priority_keywords')
                                ->label(__('Priority Keywords'))
                                ->placeholder(__('Add keyword...'))
                                ->helperText(__('Channels with these keywords in their name will be prioritized (e.g., "RAW", "LOCAL", "HD").'))
                                ->splitKeys(['Tab', 'Return']),
                            Repeater::make('auto_merge_config.group_priorities')
                                ->label(__('Group Priority Weights'))
                                ->helperText(__('Assign priority weights to specific groups. Higher weight = more preferred as master. Leave empty for default behavior.'))
                                ->columnSpanFull()
                                ->columns(2)
                                ->schema([
                                    Select::make('group_id')
                                        ->label(__('Group'))
                                        ->options(fn () => Group::query()
                                            ->with(['playlist'])
                                            ->where(['user_id' => auth()->id(), 'type' => 'live'])
                                            ->get(['name', 'id', 'playlist_id'])
                                            ->transform(fn ($group) => [
                                                'id' => $group->id,
                                                'name' => $group->name.' ('.$group->playlist->name.')',
                                            ])->pluck('name', 'id')
                                        )
                                        ->searchable()
                                        ->required(),
                                    TextInput::make('weight')
                                        ->label(__('Weight'))
                                        ->numeric()
                                        ->default(100)
                                        ->minValue(1)
                                        ->maxValue(1000)
                                        ->helperText(__('1-1000, higher = more preferred'))
                                        ->required(),
                                ])
                                ->reorderable()
                                ->reorderableWithButtons()
                                ->addActionLabel('Add group priority')
                                ->defaultItems(0)
                                ->dehydrateStateUsing(function ($state) {
                                    // Store as an array of objects [{group_id: id|null, weight: weight}, ...]
                                    if (is_array($state) && ! empty($state)) {
                                        $formatted = [];
                                        foreach ($state as $item) {
                                            if (is_array($item) && isset($item['weight'])) {
                                                $groupId = $item['group_id'] ?? null;
                                                if (! $groupId) {
                                                    continue;
                                                }
                                                $formatted[] = [
                                                    'group_id' => $groupId,
                                                    'weight' => (int) $item['weight'],
                                                ];
                                            }
                                        }

                                        return $formatted;
                                    }

                                    return [];
                                }),
                            Repeater::make('auto_merge_config.priority_attributes')
                                ->label(__('Priority Order'))
                                ->helperText(__('Drag to reorder priority attributes. First attribute has highest priority. Leave empty for default order.'))
                                ->columnSpanFull()
                                ->simple(
                                    Select::make('attribute')
                                        ->options([
                                            'playlist_priority' => '📋 Playlist Priority (from failover list order)',
                                            'group_priority' => '📁 Group Priority (from weights above)',
                                            'catchup_support' => '⏪ Catch-up/Replay Support',
                                            'resolution' => '📺 Resolution (requires stream analysis)',
                                            'codec' => '🎬 Codec Preference (HEVC/H264)',
                                            'keyword_match' => '🏷️ Keyword Match',
                                        ])
                                        ->required()
                                )
                                ->reorderable()
                                ->reorderableWithDragAndDrop()
                                ->distinct()
                                ->addActionLabel('Add priority attribute')
                                ->defaultItems(0)
                                ->afterStateHydrated(function ($component, $state) {
                                    // Convert stored format to repeater format (Array of config attributes)
                                    if (is_array($state) && ! empty($state)) {
                                        $formatted = [];
                                        foreach ($state as $item) {
                                            if (is_string($item)) {
                                                $formatted[] = ['attribute' => $item];
                                            } elseif (is_array($item) && isset($item['attribute'])) {
                                                $formatted[] = $item;
                                            }
                                        }
                                        $component->state($formatted);
                                    }
                                }),
                        ]),
                ]),
            Section::make(__('Find & Replace Rules'))
                ->description(__('Define find & replace rules that automatically run after each playlist sync. Rules execute in order.'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->schema([
                    Repeater::make('find_replace_rules')
                        ->label('')
                        ->schema([
                            Toggle::make('enabled')
                                ->label(__('Enabled'))
                                ->default(true)
                                ->inline(false)
                                ->columnSpan(1),
                            TextInput::make('name')
                                ->label(__('Rule Name'))
                                ->required()
                                ->placeholder(__('e.g. Remove country prefix'))
                                ->columnSpan(2),
                            Select::make('target')
                                ->label(__('Target'))
                                ->options([
                                    'channels' => 'Live Channels',
                                    'vod_channels' => 'VOD Channels',
                                    'groups' => 'Live Groups',
                                    'vod_groups' => 'VOD Groups',
                                    'series' => 'Series',
                                    'categories' => 'Series Categories',
                                ])
                                ->default('channels')
                                ->required()
                                ->live()
                                ->afterStateUpdated(fn (Set $set, ?string $state) => $set('column', match ($state) {
                                    'groups', 'vod_groups', 'categories', 'series' => 'name',
                                    default => 'title',
                                }))
                                ->columnSpan(2),
                            Select::make('column')
                                ->label(__('Column to modify'))
                                ->options(fn (Get $get): array => match ($get('target')) {
                                    'series' => [
                                        'name' => 'Series Name',
                                        'genre' => 'Genre',
                                        'plot' => 'Plot',
                                    ],
                                    'groups', 'vod_groups' => [
                                        'name' => 'Group Name',
                                    ],
                                    'categories' => [
                                        'name' => 'Category Name',
                                    ],
                                    'vod_channels' => [
                                        'title' => 'Channel Title',
                                        'name' => 'Channel Name (tvg-name)',
                                        'info->description' => 'Description (metadata)',
                                        'info->genre' => 'Genre (metadata)',
                                    ],
                                    default => [
                                        'title' => 'Channel Title',
                                        'name' => 'Channel Name (tvg-name)',
                                    ],
                                })
                                ->default(fn (Get $get): string => match ($get('target')) {
                                    'groups', 'vod_groups', 'categories', 'series' => 'name',
                                    default => 'title',
                                })
                                ->required()
                                ->columnSpan(2),

                            Toggle::make('use_regex')
                                ->label(__('Use Regex'))
                                ->default(true)
                                ->inline(false)
                                ->live()
                                ->columnSpan(1),
                            TextInput::make('find_replace')
                                ->label(fn (Get $get): string => ($get('use_regex') ?? true) ? 'Pattern to find' : 'String to find')
                                ->required()
                                ->placeholder(fn (Get $get): string => ($get('use_regex') ?? true) ? '^(US- |UK- |CA- )' : 'US -')
                                ->suffixAction(
                                    RegexTesterAction::make(
                                        samplesContext: fn (Get $get): string => $get('target') ?? 'channels',
                                        patternField: 'find_replace',
                                        replacementField: 'replace_with',
                                    )->visible(fn (Get $get): bool => (bool) ($get('use_regex') ?? true))
                                )
                                ->columnSpan(3),
                            TextInput::make('replace_with')
                                ->label(__('Replace with'))
                                ->placeholder(__('Leave empty to remove'))
                                ->columnSpan(3),
                        ])
                        ->columns(7)
                        ->reorderable()
                        ->reorderableWithButtons()
                        ->collapsible()
                        ->defaultItems(0)
                        ->addActionLabel('Add find & replace rule')
                        ->itemLabel(fn (array $state): ?string => ($state['name'] ?? null)
                            ? ($state['name'].($state['enabled'] ?? true ? '' : ' (disabled)'))
                            : null
                        ),
                ]),
            Section::make(__('Auto Enable/Disable Rules'))
                ->description(__('Automatically enable or disable channels whose title or name matches a regex pattern, re-evaluated after each playlist sync. Rules run in order and the last matching rule wins; channels matching no rule keep their current state. Useful for event channels that providers rename between syncs (e.g. disable "NO EVENT" placeholders).'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->schema([
                    Repeater::make('channel_enable_rules')
                        ->label(__('Auto enable/disable rules'))
                        ->schema([
                            Toggle::make('enabled')
                                ->label(__('Enabled'))
                                ->default(true)
                                ->inline(false)
                                ->columnSpan(1),
                            TextInput::make('name')
                                ->label(__('Rule Name'))
                                ->required()
                                ->placeholder(__('e.g. Disable idle event channels'))
                                ->columnSpan(2),
                            Select::make('target')
                                ->label(__('Target'))
                                ->options([
                                    'channels' => 'Live Channels',
                                    'vod_channels' => 'VOD Channels',
                                ])
                                ->default('channels')
                                ->required()
                                ->columnSpan(2),
                            Select::make('column')
                                ->label(__('Column to match'))
                                ->options([
                                    'title' => 'Channel Title',
                                    'name' => 'Channel Name (tvg-name)',
                                ])
                                ->default('title')
                                ->required()
                                ->columnSpan(2),
                            Select::make('action')
                                ->label(__('Action'))
                                ->options([
                                    'enable' => 'Enable matching channels',
                                    'disable' => 'Disable matching channels',
                                ])
                                ->default('disable')
                                ->required()
                                ->columnSpan(2),
                            TextInput::make('pattern')
                                ->label(__('Pattern to match'))
                                ->required()
                                ->placeholder(__('e.g. NO EVENT'))
                                ->suffixAction(
                                    RegexTesterAction::make(
                                        name: 'test-enable-rules',
                                        samplesContext: fn (Get $get): string => $get('target') ?? 'channels',
                                        patternField: 'pattern',
                                    )
                                )
                                ->columnSpan(5),
                        ])
                        ->columns(7)
                        ->reorderable()
                        ->reorderableWithButtons()
                        ->collapsible()
                        ->defaultItems(0)
                        ->addActionLabel('Add enable/disable rule')
                        ->itemLabel(fn (array $state): ?string => ($state['name'] ?? null)
                            ? ($state['name'].($state['enabled'] ?? true ? '' : ' (disabled)'))
                            : null
                        ),
                ]),
            Section::make(__('Sort Alpha Configs'))
                ->description(__('Define sort configurations that automatically run after each playlist sync. Configurations execute in order.'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->schema([
                    Repeater::make('sort_alpha_config')
                        ->label('')
                        ->schema([
                            Toggle::make('enabled')
                                ->label(__('Enabled'))
                                ->default(true)
                                ->inline(false)
                                ->columnSpan(1),
                            Select::make('target')
                                ->label(__('Target'))
                                ->options([
                                    'live_groups' => 'Live Groups',
                                    'vod_groups' => 'VOD Groups',
                                    'series_categories' => 'Series Categories',
                                ])
                                ->live()
                                ->default('live_groups')
                                ->required()
                                ->afterStateUpdated(function (Set $set, ?string $state): void {
                                    $set('group', ['all']);
                                    $set('column', $state === 'series_categories' ? 'release_date' : 'title');
                                    $set('sort', $state === 'series_categories' ? 'DESC' : 'ASC');
                                })
                                ->columnSpan(1),
                            Select::make('group')
                                ->label(fn (Get $get): string => $get('target') === 'series_categories' ? __('Categories') : __('Groups'))
                                ->options(function (Get $get, ?Playlist $record): array {
                                    if ($get('target') === 'series_categories') {
                                        // Use array union (+) rather than spread (...) so numeric
                                        // string names (e.g. "2024") keep their name as the array
                                        // key instead of being reindexed to an integer position.
                                        return ['all' => 'All categories'] + ($record
                                            ? SourceCategory::where('playlist_id', $record->id)
                                                ->orderBy('name')
                                                ->pluck('name', 'name')
                                                ->toArray()
                                            : []);
                                    }

                                    return ['all' => 'All groups'] + ($record
                                        ? SourceGroup::where('playlist_id', $record->id)
                                            ->where('type', match ($get('target')) {
                                                'vod_groups' => 'vod',
                                                default => 'live',
                                            })
                                            ->orderBy('name')
                                            ->pluck('name', 'name')
                                            ->toArray()
                                        : []);
                                })
                                ->default(['all'])
                                ->multiple()
                                ->searchable()
                                ->columnSpan(3),
                            Select::make('column')
                                ->label(__('Sort By'))
                                ->options(function (Get $get): array {
                                    $alphaOptions = [
                                        'title' => 'Title (or override if set)',
                                        'name' => 'Name (or override if set)',
                                        'stream_id' => 'ID (or override if set)',
                                        'channel' => 'Channel No.',
                                    ];

                                    return match ($get('target')) {
                                        'series_categories' => [
                                            'release_date' => 'Release Date',
                                            'recent_activity' => __('Most Recent Activity'),
                                            'rating' => __('Rating'),
                                        ],
                                        'vod_groups' => [
                                            ...$alphaOptions,
                                            'release_date' => 'Release Date',
                                            'rating' => __('Rating'),
                                        ],
                                        default => $alphaOptions,
                                    };
                                })
                                ->live()
                                ->default('title')
                                ->required()
                                ->afterStateUpdated(fn (Set $set, ?string $state) => $set('sort', in_array(($state ?? ''), ['release_date', 'recent_activity', 'rating'], true) ? 'DESC' : 'ASC'))
                                ->columnSpan(2),
                            Select::make('sort')
                                ->label(__('Sort Order'))
                                ->options([
                                    'ASC' => 'A to Z or 0 to 9',
                                    'DESC' => 'Z to A or 9 to 0',
                                ])
                                ->default('ASC')
                                ->required()
                                ->columnSpan(2),
                        ])
                        ->columns(9)
                        ->reorderable()
                        ->reorderableWithButtons()
                        ->collapsible()
                        ->defaultItems(0)
                        ->addActionLabel('Add sort config')
                        ->itemLabel(function (array $state): ?string {
                            if (empty($state['target'])) {
                                return null;
                            }
                            $targetLabel = match ($state['target']) {
                                'vod_groups' => 'VOD Groups',
                                'series_categories' => 'Series Categories',
                                default => 'Live Groups',
                            };
                            $groups = (array) ($state['group'] ?? ['all']);
                            $groupLabel = \in_array('all', $groups) ? 'All' : implode(', ', $groups);
                            $disabled = ($state['enabled'] ?? true) ? '' : ' (disabled)';

                            return "{$targetLabel} — {$groupLabel}{$disabled}";
                        }),
                ]),

            Section::make(__('Auto-Add to Custom Playlist'))
                ->description(__('Configure groups to automatically sync into Custom Playlists after each successful sync. Each rule syncs the selected source group(s) into one Custom Playlist.'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->schema([
                    Repeater::make('auto_sync_to_custom_config')
                        ->label('')
                        ->schema([
                            Toggle::make('enabled')
                                ->label(__('Enabled'))
                                ->default(true)
                                ->inline(false)
                                ->columnSpan(1),
                            Select::make('type')
                                ->label(__('Source Type'))
                                ->options([
                                    'live_groups' => 'Live Groups',
                                    'vod_groups' => 'VOD Groups',
                                    'series_categories' => 'Series Categories',
                                ])
                                ->live()
                                ->default('live_groups')
                                ->required()
                                ->afterStateUpdated(function (Set $set): void {
                                    $set('groups', []);
                                    $set('channels', []);
                                    $set('channel_name_patterns', []);
                                    $set('group_filter', 'selected');
                                })
                                ->columnSpan(2),
                            Select::make('group_filter')
                                ->label(__('Group Filter'))
                                ->options([
                                    'selected' => 'Selected Groups',
                                    'new_only' => 'New Groups Only',
                                ])
                                ->default('selected')
                                ->afterStateHydrated(fn ($component, $state) => $component->state($state ?? 'selected'))
                                ->live()
                                ->native(false)
                                ->required()
                                ->hintIcon('heroicon-m-question-mark-circle', tooltip: __('"New Groups Only" automatically syncs any group flagged as new (first import or re-added) into the Custom Playlist, without needing to select them manually.'))
                                ->visible(fn (Get $get): bool => $get('type') !== 'series_categories')
                                ->afterStateUpdated(function (Set $set): void {
                                    $set('groups', []);
                                    $set('channels', []);
                                    $set('channel_name_patterns', []);
                                })
                                ->columnSpan(2),
                            Select::make('groups')
                                ->label(__('Groups'))
                                ->options(function (Get $get, ?Playlist $record): array {
                                    if (! $record) {
                                        return [];
                                    }

                                    $type = $get('type') ?? 'live_groups';
                                    if ($type === 'series_categories') {
                                        return Category::where('playlist_id', $record->id)
                                            ->where([
                                                ['name', '!=', ''],
                                                ['name', '!=', null],
                                            ])
                                            ->orderBy('name')
                                            ->pluck('name', 'id')
                                            ->toArray();
                                    }

                                    $groupType = $type === 'vod_groups' ? 'vod' : 'live';

                                    return Group::where('playlist_id', $record->id)
                                        ->where('type', $groupType)
                                        ->where([
                                            ['name', '!=', ''],
                                            ['name', '!=', null],
                                        ])
                                        ->orderBy('name')
                                        ->pluck('name', 'id')
                                        ->toArray();
                                })
                                ->multiple()
                                ->searchable()
                                ->required(fn (Get $get): bool => ($get('group_filter') ?? 'selected') !== 'new_only')
                                ->hidden(fn (Get $get): bool => ($get('group_filter') ?? 'selected') === 'new_only')
                                ->columnSpan(4),
                            Select::make('custom_playlist_id')
                                ->label(__('Custom Playlist'))
                                ->options(fn (?Playlist $record): array => CustomPlaylist::where('user_id', $record?->user_id ?? auth()->id())
                                    ->orderBy('name')
                                    ->pluck('name', 'id')
                                    ->toArray()
                                )
                                ->live()
                                ->required()
                                ->searchable()
                                ->afterStateUpdated(function (Set $set): void {
                                    $set('mode', 'original');
                                    $set('category', null);
                                    $set('new_category', null);
                                    $set('groups', []);
                                })
                                ->columnSpan(3),
                            Fieldset::make(__('Filter Channels (optional)'))
                                ->schema([
                                    Select::make('channels')
                                        ->label(__('Limit to Channels'))
                                        ->multiple()
                                        ->searchable()
                                        ->preload(false)
                                        ->getSearchResultsUsing(function (string $search, Get $get, ?Playlist $record): array {
                                            $groupIds = array_map('intval', (array) $get('groups'));
                                            if (! $record || $groupIds === []) {
                                                return [];
                                            }

                                            return Channel::where('playlist_id', $record->id)
                                                ->whereIn('group_id', $groupIds)
                                                ->where(function ($query) use ($search): void {
                                                    $query->where('title', 'ilike', "%{$search}%")
                                                        ->orWhere('title_custom', 'ilike', "%{$search}%")
                                                        ->orWhere('name', 'ilike', "%{$search}%")
                                                        ->orWhere('name_custom', 'ilike', "%{$search}%");
                                                })
                                                ->orderBy('title')
                                                ->limit(50)
                                                ->get(['id', 'title', 'title_custom', 'name', 'name_custom'])
                                                ->mapWithKeys(fn (Channel $channel): array => [$channel->id => $channel->title_custom ?? $channel->title ?? $channel->name_custom ?? $channel->name])
                                                ->toArray();
                                        })
                                        ->getOptionLabelsUsing(fn (array $values): array => Channel::whereIn('id', $values)
                                            ->get(['id', 'title', 'title_custom', 'name', 'name_custom'])
                                            ->mapWithKeys(fn (Channel $channel): array => [$channel->id => $channel->title_custom ?? $channel->title ?? $channel->name_custom ?? $channel->name])
                                            ->toArray()
                                        )
                                        ->helperText(__('Leave empty to include all channels in the selected groups.'))
                                        ->columnSpan(1),
                                    TagsInput::make('channel_name_patterns')
                                        ->label(__('Channel Name Patterns'))
                                        ->rules([new ValidRegexPattern])
                                        ->placeholder(__('Regex, e.g. ^ESPN'))
                                        ->hintIcon('heroicon-m-question-mark-circle', tooltip: __('Optional regex (case-sensitive, no delimiters). Only channels whose name matches, or that are picked, are synced. Leave empty to sync all.'))
                                        ->hintAction(RegexTesterAction::make(name: 'test-auto-add-channels', flags: 'u', samplesContext: 'channels'))
                                        ->columnSpan(1),
                                ])
                                ->columns(2)
                                ->visible(fn (Get $get): bool => $get('type') !== 'series_categories' && ($get('group_filter') ?? 'selected') !== 'new_only')
                                ->columnSpanFull(),
                            Select::make('sync_mode')
                                ->label(__('Sync Mode'))
                                ->native(false)
                                ->options([
                                    'full_sync' => 'Sync (add & remove)',
                                    'add_only' => 'Add only',
                                ])
                                ->default('full_sync')
                                ->required()
                                ->hintIcon('heroicon-m-question-mark-circle', tooltip: __('"Sync" adds new channels and removes channels no longer in the source group. "Add only" never removes channels from the Custom Playlist.'))
                                ->columnSpan(4),
                            Select::make('mode')
                                ->label(__('Group Assignment'))
                                ->options([
                                    'original' => 'Use original group name',
                                    'select' => 'Select existing group',
                                    'create' => 'Create new group',
                                ])
                                ->default('original')
                                ->live()
                                ->native(false)
                                ->required()
                                ->visible(fn (Get $get): bool => (bool) $get('custom_playlist_id'))
                                ->columnSpan(4),
                            Select::make('category')
                                ->label(__('Select Group'))
                                ->required(fn (Get $get): bool => $get('mode') === 'select')
                                ->visible(fn (Get $get): bool => (bool) $get('custom_playlist_id') && $get('mode') === 'select')
                                ->options(function (Get $get): array {
                                    $customPlaylist = CustomPlaylist::find($get('custom_playlist_id'));
                                    if (! $customPlaylist) {
                                        return [];
                                    }
                                    $tagFn = ($get('type') === 'series_categories') ? 'categoryTags' : 'groupTags';

                                    return $customPlaylist->$tagFn()->get()
                                        ->mapWithKeys(fn ($tag) => [$tag->getAttributeValue('name') => $tag->getAttributeValue('name')])
                                        ->toArray();
                                })
                                ->searchable()
                                ->columnSpan(4),
                            TextInput::make('new_category')
                                ->label(__('New Group Name'))
                                ->required(fn (Get $get): bool => $get('mode') === 'create')
                                ->visible(fn (Get $get): bool => (bool) $get('custom_playlist_id') && $get('mode') === 'create')
                                ->columnSpan(4),
                        ])
                        ->columns(12)
                        ->reorderable()
                        ->reorderableWithButtons()
                        ->collapsible()
                        ->defaultItems(0)
                        ->addActionLabel(__('Add auto-add rule'))
                        ->itemLabel(function (array $state): ?string {
                            $type = $state['type'] ?? null;
                            if (! $type) {
                                return null;
                            }
                            $typeLabel = match ($type) {
                                'vod_groups' => 'VOD Groups',
                                'series_categories' => 'Series Categories',
                                default => 'Live Groups',
                            };
                            $groupFilter = $state['group_filter'] ?? 'selected';
                            if ($groupFilter === 'new_only') {
                                $groupLabel = 'New groups only';
                            } else {
                                $groupIds = (array) ($state['groups'] ?? []);
                                $groupCount = count($groupIds);
                                $groupLabel = $groupCount === 0 ? 'No groups' : "{$groupCount} group".($groupCount === 1 ? '' : 's');
                            }
                            $customPlaylistId = $state['custom_playlist_id'] ?? null;
                            $customPlaylistName = $customPlaylistId
                                ? (CustomPlaylist::find($customPlaylistId)?->name ?? "Playlist #{$customPlaylistId}")
                                : 'No playlist';
                            $disabled = ($state['enabled'] ?? true) ? '' : ' (disabled)';

                            return "{$typeLabel} — {$groupLabel} → {$customPlaylistName}{$disabled}";
                        }),
                ]),
        ];

        $outputFields = [
            Section::make(__('Playlist Output'))
                ->description(__('Determines how the playlist is output'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->columns(3)
                ->schema([
                    ...PlaylistFacade::getOutputTogglesSchema(),
                    Toggle::make('sync_logs_enabled')
                        ->label(__('Enable Sync Logs'))
                        ->inline(false)
                        ->live()
                        ->default(true)
                        ->disabled(fn (Get $get): bool => config('dev.disable_sync_logs', false))
                        ->hint(fn (Get $get): string => config('dev.disable_sync_logs', false) ? 'Sync logs disabled globally in settings' : '')
                        ->hintIcon(fn (Get $get): string => config('dev.disable_sync_logs', false) ? 'heroicon-m-lock-closed' : '')
                        ->helperText(__('Retain logs of playlist syncs. This is useful for debugging and tracking changes to the playlist. This can lead to increased sync time and storage usage depending on the size of the playlist.')),
                    Toggle::make('auto_sort')
                        ->label(__('Channel Auto Sort'))
                        ->columnSpan(1)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('You will need to re-sync your playlist, or wait for the next scheduled sync, if changing this. This will overwrite any existing channel sort order customization for this playlist.')
                        )
                        ->inline(false)
                        ->default(true)
                        ->helperText(__('Automatically assign Channel sort number based on playlist order')),
                    Toggle::make('auto_sort_groups')
                        ->label(__('Group Auto Sort'))
                        ->columnSpan(1)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('You will need to re-sync your playlist, or wait for the next scheduled sync, if changing this. This will overwrite any existing group sort order customization for this playlist.')
                        )
                        ->inline(false)
                        ->default(true)
                        ->helperText(__('Automatically assign Group sort number based on playlist order')),
                    Toggle::make('auto_sort_categories')
                        ->label(__('Category Auto Sort'))
                        ->columnSpan(1)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('You will need to re-sync your playlist, or wait for the next scheduled sync, if changing this. This will overwrite any existing series category sort order customization for this playlist.')
                        )
                        ->inline(false)
                        ->default(false)
                        ->helperText(__('Automatically assign Series Category sort number based on provider order')),
                    Toggle::make('disable_catchup')
                        ->label(__('Disable catch-up'))
                        ->inline(false)
                        ->default(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('When enabled, catch-up attributes will be stripped from M3U output and Xtream API responses (tv_archive, tv_archive_duration, has_archive).')
                        )
                        ->helperText(__('Strip all catch-up related attributes from the playlist output and Xtream API. Useful when your provider\'s catch-up doesn\'t work or is unreliable.')),
                    Toggle::make('disable_m3u_xtream_format')
                        ->label(__('Disable Xtream URL format in M3U output'))
                        ->inline(false)
                        ->default(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('When enabled, the provider\'s original stream URL will be used directly in M3U output instead of the internal Xtream-format URL.')
                        )
                        ->afterStateHydrated(function (Toggle $component) {
                            if (config('app.disable_m3u_xtream_format', false)) {
                                $component->state(true);
                            }
                        })
                        ->dehydrated(fn (): bool => ! config('app.disable_m3u_xtream_format', false))
                        ->disabled(fn (): bool => config('app.disable_m3u_xtream_format', false))
                        ->helperText(config('app.disable_m3u_xtream_format', false) ? __('Already set by environment variable!') : __('Output the provider URL directly in M3U instead of routing through the internal Xtream URL format.')),
                    Toggle::make('output_tvg_type')
                        ->label(__('Enable TVG Type Output'))
                        ->inline(false)
                        ->default(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('This can be used by clients to better categorize channels.')
                        )
                        ->helperText(__('When enabled, a <tvg-type> tag will be included in the M3U output based on the channel type (live, vod, series).')),
                    Toggle::make('auto_channel_increment')
                        ->label(__('Auto channel number increment'))
                        ->columnSpan(1)
                        ->inline(false)
                        ->live()
                        ->default(false)
                        ->helperText(__('If no channel number is set, output an automatically incrementing number.')),
                    Toggle::make('force_channel_numbering')
                        ->label(__('Force channel number override'))
                        ->columnSpan(1)
                        ->inline(false)
                        ->live()
                        ->default(false)
                        ->hidden(fn (Get $get): bool => ! $get('auto_channel_increment'))
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('When enabled, the incrementing channel number always replaces the number provided by the source feed, instead of only filling in missing numbers.')
                        )
                        ->helperText(__('Always assign an incrementing channel number, overriding any number provided by the source.')),
                    TextInput::make('channel_start')
                        ->helperText(__('The starting channel number.'))
                        ->columnSpan(1)
                        ->rules(['min:1'])
                        ->integer()
                        ->hidden(fn (Get $get): bool => ! $get('auto_channel_increment'))
                        ->required(),
                    Toggle::make('sort_by_channel_number')
                        ->label(__('Sort by channel number'))
                        ->columnSpan(1)
                        ->inline(false)
                        ->default(false)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Channels without a number are output last, in the standard group order.')
                        )
                        ->helperText(__('Output channels ordered by channel number instead of by group.')),
                ]),
            Section::make(__('Streaming Output'))
                ->description(__('Output processing options'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->columns(2)
                ->schema([
                    Toggle::make('enable_proxy')
                        ->label(__('Enable Stream Proxy'))
                        ->hint(fn (Get $get): string => $get('enable_proxy') ? 'Proxied' : 'Not proxied')
                        ->hintIcon(fn (Get $get): string => ! $get('enable_proxy') ? 'heroicon-m-lock-open' : 'heroicon-m-lock-closed')
                        ->live()
                        ->helperText(fn (Get $get): string => match (true) {
                            ! $get('profiles_enabled') => 'When enabled, all streams will be proxied through the application. This allows for better compatibility with various clients and enables features such as stream limiting and output format selection.',
                            (bool) $get('profiles_redirect') => __('Proxy mode is off while Provider Profiles redirect players to the provider.'),
                            default => 'Proxy mode is required when Provider Profiles are enabled.',
                        })
                        ->disabled(fn (Get $get): bool => (bool) $get('profiles_enabled'))
                        ->dehydrated()
                        ->inline(false)
                        ->default(false)
                        ->hidden(fn () => ! auth()->user()->canUseProxy()),
                    Toggle::make('enable_logo_proxy')
                        ->label(__('Enable Logo Proxy'))
                        ->hint(fn (Get $get): string => $get('enable_logo_proxy') ? 'Proxied' : 'Not proxied')
                        ->hintIcon(fn (Get $get): string => ! $get('enable_logo_proxy') ? 'heroicon-m-lock-open' : 'heroicon-m-lock-closed')
                        ->live()
                        ->helperText(__('When enabled, channel logos will be proxied through the application. Logos will be cached for up to 30 days to reduce bandwidth and speed up loading times.'))
                        ->inline(false)
                        ->default(false)
                        ->hidden(fn () => ! auth()->user()->canUseProxy()),
                    TextInput::make('streams')
                        ->label(__('HDHR/Xtream API Streams'))
                        ->helperText(__('Number of streams available for HDHR and Xtream API service (if using).'))
                        ->columnSpan(1)
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Enter 0 to use to use provider defined value. This value is also used when generating the Xtream API user info response.')
                        )
                        ->rules(['min:0'])
                        ->integer()
                        ->default(0) // Default to 0 streams (unlimited)
                        ->required(),
                    TextInput::make('server_timezone')
                        ->label(__('Provider Timezone'))
                        ->helperText(__('The portal/provider timezone (DST-aware). Needed to correctly use timeshift functionality.'))
                        ->placeholder(__('Etc/UTC'))
                        ->hintAction(
                            Action::make('get_provider_value')
                                ->label(__('Get from playlist status'))
                                ->icon('heroicon-o-clock')
                                ->action(action: function ($record, Set $set) {
                                    $value = $record->xtream_status['server_info']['timezone'] ?? null;
                                    if ($value) {
                                        $set('server_timezone', $value);
                                        Notification::make()
                                            ->title(__('Current Provider Timezone'))
                                            ->body("Provider timezone retrieved from playlist status: {$value}. Press save changes to apply this value, or you can manually enter a different timezone if needed.")
                                            ->success()
                                            ->send();

                                        return;
                                    }
                                    Notification::make()
                                        ->title(__('Provider Timezone Not Found'))
                                        ->body(__('Provider timezone not found in playlist status. Make sure the playlist is connected and has synced at least once to retrieve this information.'))
                                        ->danger()
                                        ->send();
                                })
                        ),

                    Grid::make()
                        ->columns(3)
                        ->schema([
                            TextInput::make('available_streams')
                                ->label(__('Available Streams'))
                                ->hint(__('Set to 0 for unlimited streams.'))
                                ->helperText(__('Maximum proxy streams allowed. Applies regardless of Provider Profiles - set to 0 for unlimited. When Provider Profiles are enabled, this is the authoritative proxy-level limit while provider limits control routing.'))
                                ->columnSpan(1)
                                ->rules(['min:0'])
                                ->integer()
                                ->default(0) // Default to 0 streams (for unlimited)
                                ->required(),
                            Toggle::make('strict_live_ts')
                                ->label(__('Enable Strict Live TS Handling'))
                                ->hintAction(
                                    Action::make('learn_more_strict_live_ts')
                                        ->label(__('Learn More'))
                                        ->icon('heroicon-o-arrow-top-right-on-square')
                                        ->iconPosition('after')
                                        ->size('sm')
                                        ->url('https://m3ue.sparkison.dev/docs/proxy/strict-live-ts')
                                        ->openUrlInNewTab(true)
                                )
                                ->helperText(__('Enhanced stability for live MPEG-TS streams with PVR clients like Kodi and HDHomeRun (only used when not using transcoding profiles).'))
                                ->inline(false)
                                ->default(false),
                            Toggle::make('use_sticky_session')
                                ->label(__('Enable Sticky Session Handler'))
                                ->hintAction(
                                    Action::make('learn_more_sticky_session')
                                        ->label(__('Learn More'))
                                        ->icon('heroicon-o-arrow-top-right-on-square')
                                        ->iconPosition('after')
                                        ->size('sm')
                                        ->url('https://m3ue.sparkison.dev/docs/proxy/sticky-sessions')
                                        ->openUrlInNewTab(true)
                                )
                                ->helperText('')
                                ->inline(false)
                                ->default(false)
                                ->helperText(__('Lock clients to specific backend origins after redirects to prevent playback loops when load balancers bounce between origins. Disable if your provider doesn\'t use load balancing.')),
                        ])->hidden(fn (Get $get): bool => ! $get('enable_proxy')),

                    Fieldset::make(__('Transcoding Settings (optional)'))
                        ->columnSpanFull()
                        ->schema([
                            Select::make('stream_profile_id')
                                ->label(__('Live Streaming Profile'))
                                ->relationship('streamProfile', 'name')
                                ->options(function () {
                                    return StreamProfile::where('user_id', auth()->id())->pluck('name', 'id');
                                })
                                ->searchable()
                                ->preload()
                                ->nullable()
                                ->helperText(__('Select a transcoding profile to apply to Live streams for external clients (VLC, Kodi, etc.). Does not affect the in-app player. Leave empty for direct stream proxying.'))
                                ->placeholder(__('Leave empty for direct stream proxying')),
                            Select::make('vod_stream_profile_id')
                                ->label(__('VOD and Series Streaming Profile'))
                                ->relationship('vodStreamProfile', 'name')
                                ->options(function () {
                                    return StreamProfile::where('user_id', auth()->id())->pluck('name', 'id');
                                })
                                ->searchable()
                                ->preload()
                                ->nullable()
                                ->hintIcon(
                                    'heroicon-m-question-mark-circle',
                                    tooltip: __('Time seeking is not supported when transcoding VOD or Series streams. This is a limitation of live-transcoding. Leave empty to allow time seeking.')
                                )
                                ->helperText(__('Select a transcoding profile to apply to VOD and Series streams for external clients (VLC, Kodi, etc.). Does not affect the in-app player. Leave empty for direct stream proxying.'))
                                ->placeholder(__('Leave empty for direct stream proxying')),
                        ])->hidden(fn (Get $get): bool => ! $get('enable_proxy')),

                    Fieldset::make(__('HTTP Headers (optional)'))
                        ->columnSpanFull()
                        ->schema([
                            Repeater::make('custom_headers')
                                ->hiddenLabel()
                                ->helperText(__('Custom headers to use when streaming via the proxy.'))
                                ->columnSpanFull()
                                ->columns(2)
                                ->default([])
                                ->schema([
                                    TextInput::make('header')
                                        ->label(__('Header'))
                                        ->required()
                                        ->placeholder(__('e.g. Authorization')),
                                    TextInput::make('value')
                                        ->label(__('Value'))
                                        ->required()
                                        ->placeholder(__('e.g. Bearer abc123')),
                                ]),
                        ])->hidden(fn (Get $get): bool => ! $get('enable_proxy')),
                ]),
            Section::make(__('Cache'))
                ->description(__('Options for cached VOD and episode downloads. Caching must be enabled in Settings > Cache.'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->columns(2)
                ->hidden(fn (): bool => ! app(CachedContentDispatchService::class)->isEnabled())
                ->schema([
                    Toggle::make('share_cache_across_playlists')
                        ->label(__('Share cache across playlists'))
                        ->inline(false)
                        ->helperText(__('Let your other playlists play this playlist\'s cached files for the same movie or episode instead of downloading their own copy. Only affects playlists you own.'))
                        ->default(fn (): bool => (bool) (app(GeneralSettings::class)->default_share_cache_across_playlists ?? false)),
                    Select::make('cache_retention_mode')
                        ->label(__('Cache retention mode'))
                        ->options(ManageCacheSettings::cacheRetentionOptions())
                        ->placeholder(fn (): string => __('Use global default (:mode)', [
                            'mode' => ManageCacheSettings::cacheRetentionOptions()[app(GeneralSettings::class)->cache_retention_mode ?: 'automatic']
                                ?? ManageCacheSettings::cacheRetentionOptions()['automatic'],
                        ]))
                        ->helperText(__('Overrides the global retention mode for this playlist. Leave empty to use the global setting.')),
                    TextInput::make('cache_prefetch_episodes')
                        ->label(__('Prefetch next episodes'))
                        ->integer()
                        ->minValue(0)
                        ->maxValue(10)
                        ->default(0)
                        ->live(onBlur: true)
                        ->helperText(__('When an episode starts playing, download this many of the episodes after it in the background. 0 turns prefetch off.')),
                    TextInput::make('cache_prefetch_keep_days')
                        ->label(__('Prefetch keep days'))
                        ->integer()
                        ->minValue(1)
                        ->maxValue(365)
                        ->default(3)
                        ->suffix(__('days'))
                        ->hidden(fn (Get $get): bool => (int) $get('cache_prefetch_episodes') < 1)
                        ->helperText(__('Prefetched episodes are removed after this many days without playback. Use Keep on Cached Downloads to hold one.')),
                ]),
            Section::make(__('EPG Output'))
                ->description(__('EPG output options'))
                ->columnSpanFull()
                ->collapsible()
                ->collapsed($creating)
                ->columns(2)
                ->schema([
                    Toggle::make('dummy_epg')
                        ->label(__('Enable dummy EPG'))
                        ->columnSpan(1)
                        ->live()
                        ->inline(false)
                        ->default(false)
                        ->helperText(__('When enabled, dummy EPG data will be generated for the number of days set below. Thus, it is possible to assign channels for which no EPG data is available. As program information, the channel title and the set program length are used.')),
                    Select::make('id_channel_by')
                        ->label(__('Preferred TVG ID output'))
                        ->helperText(__('How you would like to ID your channels in the EPG.'))
                        ->options([
                            'stream_id' => 'TVG ID/Stream ID (default)',
                            'channel_id' => 'Channel ID (recommended for HDHR)',
                            'number' => 'Channel Number',
                            'name' => 'Channel Name',
                            'title' => 'Channel Title',
                        ])
                        ->required()
                        ->default('stream_id') // Default to stream_id
                        ->columnSpan(1),
                    Grid::make()
                        ->columnSpanFull()
                        ->columns(3)
                        ->schema([
                            Toggle::make('dummy_epg_category')
                                ->label(__('Channel group as category'))
                                ->columnSpan(1)
                                ->inline(false)
                                ->default(false)
                                ->helperText(__('When enabled, the channel group will be assigned to the dummy EPG as a <category> tag.'))
                                ->hidden(fn (Get $get): bool => ! $get('dummy_epg')),
                            TextInput::make('dummy_epg_length')
                                ->label(__('Dummy program length (in minutes)'))
                                ->columnSpan(1)
                                ->rules(['min:1'])
                                ->integer()
                                ->default(120)
                                ->hidden(fn (Get $get): bool => ! $get('dummy_epg')),
                            TextInput::make('dummy_epg_days')
                                ->label(__('Dummy EPG length (in days)'))
                                ->columnSpan(1)
                                ->rules(['min:1', 'max:14'])
                                ->integer()
                                ->default(5)
                                ->helperText(__('How many days of dummy EPG data to generate. AED profiles can override this per profile.'))
                                ->hidden(fn (Get $get): bool => ! $get('dummy_epg')),
                        ]),
                    Repeater::make('dummy_epg_fallback_order')
                        ->label(__('Dummy EPG Title Source'))
                        ->helperText(__('Which field to use as the programme title for dummy EPG entries. Tried in order - first non-empty value wins. Leave empty to use the channel title.'))
                        ->schema([
                            Select::make('method')
                                ->label(__('Field'))
                                ->options(fn (Get $get): array => collect([
                                    'stream_id' => __('TVG ID / Stream ID'),
                                    'name' => __('Channel Name'),
                                    'title' => __('Channel Title'),
                                    'number' => __('Channel Number'),
                                ])->all())
                                ->required()
                                ->columnSpanFull(),
                        ])
                        ->reorderable()
                        ->reorderableWithButtons()
                        ->addActionLabel(__('Add title source'))
                        ->columnSpanFull()
                        ->hidden(fn (Get $get): bool => ! $get('dummy_epg')),
                ]),

        ];

        $authFields = [
            Select::make('assigned_auth_ids')
                ->label(__('Assigned Auths'))
                ->multiple()
                ->options(function ($record) {
                    $options = [];

                    // Get currently assigned auths for this playlist
                    if ($record) {
                        $currentAuths = $record->playlistAuths()->get();
                        foreach ($currentAuths as $auth) {
                            $options[$auth->id] = $auth->name.' (currently assigned)';
                        }
                    }

                    // Get unassigned auths
                    $unassignedAuths = PlaylistAuth::where('user_id', auth()->id())
                        ->whereDoesntHave('assignedPlaylist')
                        ->get();

                    foreach ($unassignedAuths as $auth) {
                        $options[$auth->id] = $auth->name;
                    }

                    return $options;
                })
                ->searchable()
                ->nullable()
                ->placeholder(__('Select auths or leave empty'))
                ->default(function ($record) {
                    if ($record) {
                        return $record->playlistAuths()->pluck('playlist_auths.id')->toArray();
                    }

                    return [];
                })
                ->afterStateHydrated(function ($component, $state, $record) {
                    if ($record) {
                        $currentAuthIds = $record->playlistAuths()->pluck('playlist_auths.id')->toArray();
                        $component->state($currentAuthIds);
                    }
                })
                ->hintIcon(
                    'heroicon-m-question-mark-circle',
                    tooltip: __('Only unassigned auths are available. Each auth can only be assigned to one playlist at a time. You will also be able to access the Xtream API using any assigned auths.')
                )
                ->helperText(__('Simple authentication for playlist access.'))
                ->afterStateUpdated(function ($state, $record) {
                    if (! $record) {
                        return;
                    }

                    $currentAuthIds = $record->playlistAuths()->pluck('playlist_auths.id')->toArray();
                    $newAuthIds = $state ? (is_array($state) ? $state : [$state]) : [];

                    // Find auths to remove (currently assigned but not in new selection)
                    $authsToRemove = array_diff($currentAuthIds, $newAuthIds);
                    foreach ($authsToRemove as $authId) {
                        $auth = PlaylistAuth::find($authId);
                        if ($auth) {
                            $auth->clearAssignment();
                        }
                    }

                    // Find auths to add (in new selection but not currently assigned)
                    $authsToAdd = array_diff($newAuthIds, $currentAuthIds);
                    foreach ($authsToAdd as $authId) {
                        $auth = PlaylistAuth::find($authId);
                        if ($auth) {
                            $auth->assignTo($record);
                        }
                    }
                })->dehydrated(false), // Don't save this field directly
            ...DefaultAuthFields::schema(),
        ];

        $sections = ['Name' => $nameFields];
        if ($includeAuth) {
            $sections['Auth'] = $authFields;
        }
        $sections['Type'] = $typeFields;
        $sections['Scheduling'] = $schedulingFields;
        $sections['Processing'] = $processingFields;
        $sections['Output'] = $outputFields;

        // Return sections and fields
        return $sections;
    }

    /**
     * Shared Dynamic Groups (TMDB) rule schema: the rule fields, the Caching
     * fieldset and the Preview action. Used by the `dynamic_groups_config`
     * Repeater on the Playlist form and by the create/edit actions on the
     * VOD / Series Dynamic Groups listings (DynamicGroupRuleActions), so both
     * surfaces always offer the same fields. Laid out for a 12-column grid,
     * or a 10-column one with `$useTenCol` (the listing actions, which drop
     * the Content Type field).
     *
     * @return array<int, Component>
     */
    public static function getDynamicGroupRuleSchema(bool $useTenCol = false): array
    {
        $nameSpan = $useTenCol ? 7 : 9;
        $cacheCols = $useTenCol ? 6 : 12;
        $cachingEnabled = app(CachedContentDispatchService::class)->isEnabled();

        return [
            Toggle::make('enabled')
                ->label(__('Enabled'))
                ->default(true)
                ->inline(false)
                ->columnSpan(1),
            Select::make('type')
                ->label(__('Content Type'))
                ->options([
                    'vod' => __('VOD (Movies)'),
                    'series' => __('Series'),
                ])
                ->live()
                ->required()
                ->afterStateUpdated(function (Set $set): void {
                    // Reset source-dependent fields so the user
                    // cannot keep a provider/genre/network that
                    // is no longer relevant after switching
                    // between vod and series.
                    $set('source', null);
                    $set('tmdb_params', []);
                })
                ->columnSpan(2),
            Select::make('source')
                ->label(__('Source'))
                ->searchable()
                ->options(fn (Get $get): array => DynamicGroupResource::sourceLabelFor((string) $get('type')))
                ->live()
                ->required()
                ->columnSpan(3),
            Select::make('tmdb_params.genre_id')
                ->label(__('Genre'))
                ->searchable()
                ->options(function (Get $get): array {
                    $tmdb = app(TmdbService::class);
                    if (! $tmdb->isConfigured()) {
                        return [];
                    }
                    $genres = $get('type') === 'series'
                        ? $tmdb->getTvGenres()
                        : $tmdb->getMovieGenres();

                    return array_column($genres, 'name', 'id');
                })
                ->required()
                ->visible(fn (Get $get): bool => $get('source') === 'top_genre')
                ->columnSpan(6),
            Select::make('tmdb_params.network_id')
                ->label(__('TV Network'))
                ->searchable()
                ->options(TmdbService::TV_NETWORKS)
                ->required()
                ->visible(fn (Get $get): bool => $get('source') === 'tmdb_network')
                ->columnSpan(6),
            Select::make('tmdb_params.provider_id')
                ->label(__('Streaming Service'))
                ->searchable()
                ->options(function (Get $get): array {
                    $tmdb = app(TmdbService::class);
                    if (! $tmdb->isConfigured()) {
                        return [];
                    }
                    $region = $get('tmdb_params.region') ?: 'US';
                    $mediaType = $get('type') === 'series' ? 'tv' : 'movie';
                    $providers = $tmdb->getWatchProviders($mediaType, $region);

                    return array_column($providers, 'name', 'id');
                })
                ->required()
                ->live()
                ->visible(fn (Get $get): bool => $get('source') === 'provider')
                ->columnSpan(5),
            TextInput::make('tmdb_params.region')
                ->label(__('Region'))
                ->placeholder('US')
                ->maxLength(2)
                ->live()
                ->visible(fn (Get $get): bool => $get('source') === 'provider')
                ->columnSpan(1),
            Select::make('tmdb_params.time_window')
                ->label(__('Time Window'))
                ->options([
                    'day' => __('Today'),
                    'week' => __('This Week'),
                ])
                ->default('week')
                ->visible(fn (Get $get): bool => $get('source') === 'trending')
                ->columnSpan(6),
            Select::make('tmdb_params.pages')
                ->label(__('Pages to Fetch'))
                ->hintIcon(
                    'heroicon-m-question-mark-circle',
                    tooltip: __('TMDB paginates results ~20 per page. Increase this if items you expect (e.g. a recent theatrical release) aren\'t showing up - they may simply be on a later page than the default covers. Applies to all paginated sources (Trending, Popular, Now Playing, Upcoming, Top Genre).')
                )
                ->options(collect(range(1, TmdbService::MAX_DYNAMIC_GROUP_PAGES))->mapWithKeys(fn (int $pages): array => [
                    $pages => __(':pages (~:items items)', ['pages' => $pages, 'items' => $pages * 20]),
                ])->all())
                ->default(3)
                ->native(false)
                ->columnSpan(3),
            TextInput::make('name')
                ->label(__('Category Name'))
                ->placeholder(__('e.g. Trending Now, Top Comedy, Netflix'))
                ->required()
                ->rules([
                    // Reject a sibling rule with the same (type, source, name) identity,
                    // consistently with the separate Dynamic Group Create/Edit action's
                    // conflict check (see DynamicGroupRuleActions::save()). Two conflicting
                    // rules would otherwise both save, but materialize onto the same row,
                    // silently keeping only the last rule's membership.
                    fn (Get $get): \Closure => function (string $attribute, $value, \Closure $fail) use ($get): void {
                        $type = (string) ($get('type') ?? '');
                        $source = (string) ($get('source') ?? '');
                        $name = trim((string) $value);

                        if ($type === '' || $source === '' || $name === '') {
                            return;
                        }

                        $siblings = collect($get('../../dynamic_groups_config') ?? []);
                        $duplicateCount = $siblings->filter(fn (array $rule): bool => (string) ($rule['type'] ?? '') === $type
                            && (string) ($rule['source'] ?? '') === $source
                            && trim((string) ($rule['name'] ?? '')) === $name)->count();

                        if ($duplicateCount > 1) {
                            $fail(__('Another dynamic group rule already uses this content type, source and category name.'));
                        }
                    },
                ])
                ->columnSpan(fn (Get $get): int => in_array($get('source'), [
                    'trending',
                    'top_genre',
                    'provider',
                    'tmdb_network',
                ], true) ? $nameSpan : 3),
            Fieldset::make(__('Caching'))
                ->columnSpanFull()
                ->columns($cacheCols)
                ->schema([
                    // With caching off in Settings nothing is cached, so the
                    // rule's options are hidden behind a locked "off" toggle.
                    // They still save as stored: a save meanwhile must not
                    // wipe them, or retention would release the rule's files.
                    Toggle::make('cache_enabled')
                        ->label(__('Cache group members'))
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __("Automatically download this group's members via Cached Downloads. Series rules cache only each series' latest season."),
                        )
                        ->live()
                        ->default(false)
                        ->inline(false)
                        ->visible($cachingEnabled)
                        ->dehydratedWhenHidden()
                        ->columnSpan(3),
                    Toggle::make('cache_enabled_locked')
                        ->label(__('Cache group members'))
                        ->helperText(__('Caching is currently disabled in Settings.'))
                        ->formatStateUsing(fn (): bool => false)
                        ->disabled()
                        ->dehydrated(false)
                        ->inline(false)
                        ->hidden($cachingEnabled)
                        ->columnSpan(3),
                    Toggle::make('cache_never_expire')
                        ->label(__('Never expire'))
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('Keep everything this rule caches, even after it leaves the group. Kept files show as Manual on Cached Downloads.'),
                        )
                        ->live()
                        ->default(false)
                        ->inline(false)
                        ->visible(fn (Get $get): bool => $cachingEnabled && (bool) $get('cache_enabled'))
                        ->dehydratedWhenHidden(fn (Get $get): bool => ! $cachingEnabled && (bool) $get('cache_enabled'))
                        ->columnSpan(3),
                    TextInput::make('cache_keep_days')
                        ->label(__('Keep after leaving (days)'))
                        ->hintIcon(
                            'heroicon-m-question-mark-circle',
                            tooltip: __('How long a cached item is kept after it leaves the group. 0 removes it at the next daily cleanup.'),
                        )
                        ->numeric()
                        ->minValue(0)
                        ->default(0)
                        ->disabled(fn (Get $get): bool => (bool) $get('cache_never_expire'))
                        ->dehydrated()
                        ->visible(fn (Get $get): bool => $cachingEnabled && (bool) $get('cache_enabled'))
                        ->dehydratedWhenHidden(fn (Get $get): bool => ! $cachingEnabled && (bool) $get('cache_enabled'))
                        ->columnSpan(3),
                    TextInput::make('cache_max_items')
                        ->label(__('Top N members'))
                        ->numeric()
                        ->minValue(1)
                        ->default(20)
                        ->placeholder(__('No limit'))
                        ->visible(fn (Get $get): bool => $cachingEnabled && (bool) $get('cache_enabled'))
                        ->dehydratedWhenHidden(fn (Get $get): bool => ! $cachingEnabled && (bool) $get('cache_enabled'))
                        ->columnSpan(3),
                ]),
            // Matching runs against the playlist's synced VOD/series rows, so
            // there is nothing to preview until a playlist is known: the one
            // being edited, the row's playlist, or the picked playlist_id.
            Actions::make([
                Action::make('preview_dynamic_group')
                    ->label(__('Preview'))
                    ->icon('heroicon-o-eye')
                    ->color('primary')
                    ->tooltip(__('Preview the entries this rule currently matches'))
                    ->modalHeading(function (Get $get): string {
                        $name = trim((string) $get('name'));

                        return $name !== ''
                            ? __('Preview: :name', ['name' => $name])
                            : __('Preview dynamic group');
                    })
                    ->modalWidth('2xl')
                    ->modalSubmitAction(false)
                    ->modalCancelActionLabel(__('Close'))
                    // Raw form state so the preview reflects the rule as
                    // currently edited, before anything is saved.
                    ->modalContent(fn (Get $get, Actions $schemaComponent) => view(
                        'filament.forms.dynamic-group-preview',
                        self::getDynamicGroupPreviewData(
                            [
                                'type' => $get('type'),
                                'source' => $get('source'),
                                'tmdb_params' => (array) ($get('tmdb_params') ?? []),
                            ],
                            self::getDynamicGroupRulePlaylist($get, $schemaComponent->getRecord()),
                        ),
                    )),
            ])
                ->key('dynamic_group_preview')
                ->columnSpanFull()
                ->visible(fn (Get $get, ?Model $record): bool => $record !== null || filled($get('playlist_id'))),
        ];
    }

    /**
     * The playlist a dynamic-group rule form belongs to: the Playlist being
     * edited (Playlist form repeater), the row's playlist (listing edit), or
     * the picked playlist (listing create, scoped to the user's own).
     */
    public static function getDynamicGroupRulePlaylist(Get $get, Model|array|null $record): ?Playlist
    {
        return match (true) {
            $record instanceof Playlist => $record,
            $record instanceof DynamicGroup => $record->playlist,
            filled($get('playlist_id')) => Playlist::query()->where('user_id', Auth::id())->find($get('playlist_id')),
            default => null,
        };
    }

    /**
     * Build the view data for the dynamic-group rule preview modal.
     *
     * Uses the same TMDB collection (TmdbService::collectDynamicGroupResults)
     * and item matching (DynamicGroup::itemsMatchingTmdbIds) as the
     * SyncDynamicGroups job, so the preview always shows exactly what a sync
     * would attach.
     *
     * @param  array<string, mixed>  $rule  Raw (unvalidated) rule form state
     * @return array{error: ?string, type: string, tmdbTotal: int, matched: array<int, string>, matchedTotal: int, unmatched: array<int, array<string, mixed>>, unmatchedTotal: int}
     */
    public static function getDynamicGroupPreviewData(array $rule, ?Playlist $record): array
    {
        $type = (string) ($rule['type'] ?? '');
        $source = (string) ($rule['source'] ?? '');

        $base = [
            'error' => null,
            'type' => $type,
            'tmdbTotal' => 0,
            'matched' => [],
            'matchedTotal' => 0,
            'unmatched' => [],
            'unmatchedTotal' => 0,
        ];

        if (! $record) {
            return ['error' => __('Save the playlist before previewing dynamic groups.')] + $base;
        }

        if (! in_array($type, ['vod', 'series'], true) || $source === '') {
            return ['error' => __('Select a content type and source first.')] + $base;
        }

        $tmdb = app(TmdbService::class);
        if (! $tmdb->isConfigured()) {
            return ['error' => __('TMDB is not configured. Add your TMDB API key in Settings → TMDB Integration.')] + $base;
        }

        $results = $tmdb->collectDynamicGroupResults($type, $source, (array) ($rule['tmdb_params'] ?? []));
        if ($results === []) {
            return ['error' => __('TMDB returned no titles for this rule. Check the rule parameters, or try again later.')] + $base;
        }

        $tmdbIds = array_map(
            fn (array $item): string => (string) ($item['tmdb_id'] ?? 0),
            $results,
        );

        // cursor() keeps memory flat; the TMDB id set bounds the row count
        // (a few hundred at most) regardless.
        $matched = [];
        $matchedTmdbIds = [];
        $itemsQuery = DynamicGroup::itemsMatchingTmdbIds($type, $record->id, $tmdbIds)
            ->select($type === 'vod' ? ['id', 'name', 'name_custom', 'tmdb_id'] : ['id', 'name', 'tmdb_id']);
        foreach ($itemsQuery->cursor() as $item) {
            $matchedTmdbIds[(string) $item->tmdb_id] = true;
            $matched[] = $type === 'vod'
                ? ($item->name_custom ?? $item->name)
                : $item->name;
        }
        sort($matched, SORT_NATURAL | SORT_FLAG_CASE);

        $unmatched = array_values(array_filter(
            $results,
            fn (array $item): bool => ! isset($matchedTmdbIds[(string) ($item['tmdb_id'] ?? 0)]),
        ));

        return [
            'error' => null,
            'type' => $type,
            'tmdbTotal' => count($results),
            'matched' => array_slice($matched, 0, 50),
            'matchedTotal' => count($matched),
            'unmatched' => array_slice($unmatched, 0, 50),
            'unmatchedTotal' => count($unmatched),
        ];
    }

    public static function getForm(): array
    {
        $tabs = [];
        foreach (collect(self::getFormSections(creating: false, includeAuth: true)) as $section => $fields) {
            if ($section === 'Name') {
                $section = 'General';
            }

            // Determine icon for section
            $icon = match (strtolower($section)) {
                'general' => 'heroicon-m-cog',
                'auth' => 'heroicon-m-key',
                'type' => 'heroicon-m-document-text',
                'scheduling' => 'heroicon-m-calendar',
                'processing' => 'heroicon-m-arrow-path',
                'output' => 'heroicon-m-arrow-up-right',
                default => null,
            };

            if (! in_array($section, ['Processing', 'Output'])) {
                // Wrap the fields in a section
                $fields = [
                    Section::make($section)
                        ->icon($icon)
                        ->schema($fields),
                ];
            }

            $tabs[] = Tab::make($section)
                ->icon($icon)
                ->schema($fields);
        }

        // DVR / Requests / AIOStreams tabs — settings for the dvrSetting/requestSetting
        // HasOne relationships and the aiostreams_integration_id column. Shared with
        // CustomPlaylistResource/MergedPlaylistResource; fields are hydrated/dehydrated
        // via the HasDvrAndRequestFormHooks trait on each resource's Edit page.
        if ($dvrTab = DvrRequestsAiostreamsTabs::dvrTab()) {
            $tabs[] = $dvrTab;
        }

        $tabs[] = DvrRequestsAiostreamsTabs::requestsTab();

        $tabs[] = DvrRequestsAiostreamsTabs::aiostreamsTab();

        // Compose the form with tabs and sections
        return [
            Grid::make()
                ->columns(3)
                ->schema([
                    Tabs::make()
                        ->tabs($tabs)
                        ->columnSpanFull()
                        ->contained(false)
                        ->persistTabInQueryString(),
                ])->columnSpanFull(),

        ];
    }

    /**
     * Describe an M3U playlist's primary account for the Provider Profiles section.
     *
     * Before the profile exists the credentials are previewed from the M3U URL in
     * the form, so the user can see what will be used when they save.
     */
    public static function describeM3uPrimaryProfile(?Playlist $record, ?string $formUrl): string
    {
        $primaryProfile = $record?->primaryProfile();

        if ($primaryProfile) {
            $credentials = filled($primaryProfile->username)
                ? "Username: {$primaryProfile->username}"
                : 'Credentials: parsed from each stream URL (none found in the M3U URL)';

            return "{$credentials} | Max Streams: {$primaryProfile->max_streams}";
        }

        $credentials = PlaylistProfile::parseM3uUrlCredentials($formUrl);

        return $credentials
            ? "Username: {$credentials['username']} (Profile will be created when saved)"
            : 'No credentials found in the M3U URL; they will be parsed from each stream URL instead (Profile will be created when saved)';
    }

    /**
     * Create or sync an M3U playlist's primary profile when its form is saved.
     *
     * Xtream playlists get their primary profile from PlaylistListener; M3U ones get
     * it here, only when a user saves the form with profiles enabled. The stream
     * limit field is not a playlist column (it lives on the primary PlaylistProfile),
     * so it is excluded from the saved form data and read from the raw form state.
     *
     * @param  array<string, mixed>  $rawFormState
     */
    public static function syncM3uPrimaryProfileFromForm(Playlist $record, array $rawFormState): void
    {
        $maxStreams = $rawFormState['primary_profile_max_streams'] ?? null;

        ProfileService::ensureM3uPrimaryProfile(
            $record,
            is_numeric($maxStreams) ? (int) $maxStreams : null,
        );
    }

    public static function getFormSteps(): array
    {
        $wizard = [];
        foreach (self::getFormSections(creating: true) as $step => $fields) {
            if (! in_array($step, ['Processing', 'Output'])) {
                // Wrap the fields in a section
                $fields = [
                    Section::make('')
                        ->schema($fields),
                ];
            }
            $wizard[] = Step::make($step)
                ->schema($fields);

            // Add auth after type step
            if ($step === 'Type') {
                $wizard[] = Step::make(__('Auth'))
                    ->schema([
                        Section::make(__('Auth'))
                            ->description(__('Add or create additional authentication methods for this playlist.'))
                            ->schema([
                                ToggleButtons::make('auth_option')
                                    ->label(__('Authentication Option'))
                                    ->options([
                                        'none' => 'No Authentication',
                                        'existing' => 'Use Existing Auth',
                                        'create' => 'Create New Auth',
                                    ])
                                    ->icons([
                                        'none' => 'heroicon-o-lock-open',
                                        'existing' => 'heroicon-o-key',
                                        'create' => 'heroicon-o-plus',
                                    ])
                                    ->default('none')
                                    ->live()
                                    ->inline()
                                    ->grouped()
                                    ->columnSpanFull(),

                                // Existing Auth Selection
                                Select::make('existing_auth_id')
                                    ->label(__('Select Existing Auth'))
                                    ->helperText(__('Only unassigned auths are available. Each auth can only be assigned to one playlist at a time.'))
                                    ->options(function () {
                                        return PlaylistAuth::where('user_id', auth()->id())
                                            ->whereDoesntHave('assignedPlaylist')
                                            ->pluck('name', 'id')
                                            ->toArray();
                                    })
                                    ->searchable()
                                    ->placeholder(__('Select an auth to assign'))
                                    ->columnSpanFull()
                                    ->visible(fn (Get $get): bool => $get('auth_option') === 'existing'),

                                // Create New Auth Fields
                                Grid::make(2)
                                    ->schema([
                                        TextInput::make('auth_name')
                                            ->label(__('Auth Name'))
                                            ->helperText(__('Internal name for this authentication.'))
                                            ->placeholder(__('Auth for My Playlist'))
                                            ->required()
                                            ->columnSpan(2),

                                        TextInput::make('auth_username')
                                            ->extraInputAttributes(['class' => 'privacy-sensitive'])
                                            ->label(__('Username'))
                                            ->helperText(__('Username for playlist access.'))
                                            ->required()
                                            ->rules([new UrlSafeCredential])
                                            ->columnSpan(1),

                                        TextInput::make('auth_password')
                                            ->label(__('Password'))
                                            ->password()
                                            ->revealable()
                                            ->helperText(__('Password for playlist access.'))
                                            ->required()
                                            ->rules([new UrlSafeCredential])
                                            ->columnSpan(1),
                                    ])
                                    ->visible(fn (Get $get): bool => $get('auth_option') === 'create'),
                            ]),
                    ]);
            }
        }

        return $wizard;
    }

    /**
     * Whether the auto-merge form has Live or VOD channel merging turned on.
     */
    private static function autoMergesChannels(Get $get): bool
    {
        return (bool) $get('auto_merge_channels_enabled') || (bool) $get('auto_merge_config.merge_vod');
    }

    /**
     * Whether the auto-merge form has any content type turned on.
     */
    private static function autoMergesAnything(Get $get): bool
    {
        return self::autoMergesChannels($get) || (bool) $get('auto_merge_config.merge_series');
    }

    /**
     * Create a toggle with consistent default configuration.
     */
    private static function makeToggle(string $name): Toggle
    {
        return Toggle::make($name)
            ->inline(false)
            ->default(false);
    }

    private static function getPlaylistActionSchema(): array
    {
        return [
            // -- Processing --
            ModalActionGroup::section('Processing', [
                Action::make('process')
                    ->label(__('Sync and Process'))
                    ->color('success')
                    ->icon('heroicon-o-arrow-path')
                    ->action(function ($record) {
                        // For media server playlists, dispatch the media server sync job
                        if (in_array($record->source_type, [
                            PlaylistSourceType::Emby,
                            PlaylistSourceType::Jellyfin,
                            PlaylistSourceType::Plex,
                            PlaylistSourceType::AIOStreams,
                        ])) {
                            $integration = MediaServerIntegration::where('playlist_id', $record->id)->first();
                            if ($integration) {
                                app('Illuminate\Contracts\Bus\Dispatcher')
                                    ->dispatch(new SyncMediaServer($integration->id));

                                return;
                            }
                        }

                        // For regular playlists, use the standard M3U import process
                        $record->update([
                            'status' => Status::Processing,
                            'progress' => 0,
                            'vod_progress' => 0,
                            'resync_attempt' => 0,
                        ]);
                        $syncRun = app(SyncPipelineService::class)->startImport($record, trigger: 'filament_refresh');
                        app('Illuminate\Contracts\Bus\Dispatcher')
                            ->dispatch(new ProcessM3uImport($record, force: true, syncRunId: $syncRun->id));
                    })->after(function ($record) {
                        $isMediaServer = in_array($record->source_type, [
                            PlaylistSourceType::Emby,
                            PlaylistSourceType::Jellyfin,
                            PlaylistSourceType::AIOStreams,
                        ]);
                        $message = $isMediaServer
                            ? 'Media server content is being synced in the background. Depending on the size of your library, this may take several minutes. You will be notified on completion.'
                            : 'Playlist is being processed in the background. Depending on the size of your playlist, this may take a while. You will be notified on completion.';

                        Notification::make()
                            ->success()
                            ->title($isMediaServer ? 'Media server sync started' : 'Playlist is processing')
                            ->body($message)
                            ->duration(10000)
                            ->send();
                    })
                    ->disabled(fn ($record): bool => $record->isProcessing())
                    ->requiresConfirmation()
                    ->icon('heroicon-o-arrow-path')
                    ->modalIcon('heroicon-o-arrow-path')
                    ->modalDescription(function ($record) {
                        $isMediaServer = in_array($record->source_type, [
                            PlaylistSourceType::Emby,
                            PlaylistSourceType::Jellyfin,
                            PlaylistSourceType::Plex,
                            PlaylistSourceType::AIOStreams,
                        ]);

                        return $isMediaServer
                            ? 'Sync content from the media server now? This will fetch all movies, series, and episodes from your media server library.'
                            : 'Process playlist now?';
                    })
                    ->modalSubmitActionLabel(__('Yes, sync now'))
                    ->hidden(fn ($record): bool => $record->is_network_playlist),
                Action::make('reset_processing')
                    ->label(__('Reset Processing State'))
                    ->icon('heroicon-o-arrow-path')
                    ->color('warning')
                    ->requiresConfirmation()
                    ->modalHeading(__('Reset Processing State'))
                    ->modalDescription(__('This will clear any stuck processing locks and allow new syncs to run. Use this if syncs appear stuck.'))
                    ->modalSubmitActionLabel(__('Reset'))
                    ->action(function (Playlist $record) {
                        // Stop the sync still in flight, so a new one doesn't run beside it
                        app(SyncPipelineService::class)->cancelActiveRuns($record);

                        // Clear processing flag
                        $record->update([
                            'processing' => [
                                'live_processing' => false,
                                'vod_processing' => false,
                                'series_processing' => false,
                            ],
                        ]);

                        Notification::make()
                            ->success()
                            ->title(__('Processing state reset'))
                            ->body(__('The playlist is no longer processing. You can now run new syncs.'))
                            ->send();
                    })
                    ->visible(fn (Playlist $record) => ! ($record->is_network_playlist || $record->isMediaServerPlaylist()))
                    ->disabled(fn (Playlist $record) => ! $record->isProcessing()),
                Action::make('process_series')
                    ->label(__('Fetch Provider Series Metadata'))
                    ->icon('heroicon-o-arrow-down-tray')
                    ->schema([
                        Toggle::make('overwrite_existing')
                            ->label(__('Overwrite Existing Metadata'))
                            ->helperText(__('Overwrite existing metadata? Episodes and seasons will always be fetched/updated.'))
                            ->default(false),
                    ])
                    ->action(function ($record, array $data) {
                        $record->update([
                            'status' => Status::Processing,
                            'series_progress' => 0,
                        ]);
                        app('Illuminate\Contracts\Bus\Dispatcher')
                            ->dispatch(new ProcessM3uImportSeries($record, force: true, overwriteExisting: (bool) ($data['overwrite_existing'] ?? false)));
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Playlist is fetching metadata for Series'))
                            ->body(__('Playlist Series are being processed in the background. Depending on the number of enabled Series, this may take a while. You will be notified on completion.'))
                            ->duration(10000)
                            ->send();
                    })
                    ->disabled(fn ($record): bool => $record->isProcessing())
                    ->hidden(fn ($record): bool => ! $record->xtream || $record->is_network_playlist)
                    ->requiresConfirmation()
                    ->icon('heroicon-o-arrow-down-tray')
                    ->modalIcon('heroicon-o-arrow-down-tray')
                    ->modalDescription(__('Fetch Series metadata for this playlist now? Only enabled Series will be included.'))
                    ->modalSubmitActionLabel(__('Yes, process now')),
                Action::make('process_vod')
                    ->label(__('Fetch Provider VOD Metadata'))
                    ->icon('heroicon-o-arrow-down-tray')
                    ->schema([
                        Toggle::make('overwrite_existing')
                            ->label(__('Overwrite Existing Metadata'))
                            ->helperText(__('Overwrite existing metadata? If disabled, it will only fetch and process metadata if it does not already exist.'))
                            ->default(false),
                    ])
                    ->action(function ($record, array $data) {
                        $record->update([
                            'status' => Status::Processing,
                            'progress' => 0,
                        ]);
                        app('Illuminate\Contracts\Bus\Dispatcher')
                            ->dispatch(new ProcessVodChannels(playlist: $record, force: (bool) ($data['overwrite_existing'] ?? false)));
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Playlist is fetching metadata for VOD channels'))
                            ->body(__('Playlist VOD channels are being processed in the background. Depending on the number of enabled VOD channels, this may take a while. You will be notified on completion.'))
                            ->duration(10000)
                            ->send();
                    })
                    ->disabled(fn ($record): bool => $record->isProcessing())
                    ->hidden(fn ($record): bool => ! $record->xtream || $record->is_network_playlist)
                    ->requiresConfirmation()
                    ->icon('heroicon-o-arrow-down-tray')
                    ->modalIcon('heroicon-o-arrow-down-tray')
                    ->modalDescription(__('Fetch VOD metadata for this playlist now? Only enabled VOD channels will be included.'))
                    ->modalSubmitActionLabel(__('Yes, process now')),
                FetchTmdbIdsForGroupsAction::makeForPlaylist('series')
                    ->hidden(fn ($record): bool => ! $record->xtream || $record->is_network_playlist),
                FetchTmdbIdsForGroupsAction::makeForPlaylist('vod')
                    ->hidden(fn ($record): bool => ! $record->xtream || $record->is_network_playlist),
            ]),

            // -- Downloads & Links --
            ModalActionGroup::section('Downloads & Links', [
                Action::make('Download M3U')
                    ->label(__('Download M3U'))
                    ->icon('heroicon-o-arrow-down-tray')
                    ->url(fn ($record) => PlaylistFacade::getUrls($record)['m3u'])
                    ->openUrlInNewTab()
                    ->hidden(fn ($record): bool => $record->source_type === PlaylistSourceType::AIOStreams),
                EpgCacheService::getEpgTableAction()
                    ->cancelParentActions()
                    ->hidden(fn ($record): bool => $record->source_type === PlaylistSourceType::AIOStreams),
                Action::make('HDHomeRun URL')
                    ->label(__('HDHomeRun URL'))
                    ->icon('heroicon-o-arrow-top-right-on-square')
                    ->url(fn ($record) => PlaylistFacade::getUrls($record)['hdhr'])
                    ->openUrlInNewTab()
                    ->hidden(fn ($record): bool => $record->is_network_playlist || $record->source_type === PlaylistSourceType::AIOStreams),
                Action::make('Public URL')
                    ->label(__('Public URL'))
                    ->icon('heroicon-o-arrow-top-right-on-square')
                    ->url(fn ($record) => '/playlist/v/'.$record->uuid)
                    ->openUrlInNewTab()
                    ->hidden(fn ($record): bool => $record->source_type === PlaylistSourceType::AIOStreams),
            ]),

            // -- MediaFlow Proxy --
            ...(PlaylistFacade::mediaFlowProxyEnabled() ? [
                ModalActionGroup::section('MediaFlow Proxy', [
                    Action::make('mf_download_m3u')
                        ->label(__('Download M3U'))
                        ->icon('heroicon-o-arrow-down-tray')
                        ->url(fn ($record) => PlaylistFacade::getMediaFlowProxyUrls($record)['m3u'])
                        ->openUrlInNewTab(),
                    Action::make('mf_download_epg')
                        ->label(__('Download EPG'))
                        ->icon('heroicon-o-arrow-down-tray')
                        ->url(fn ($record) => PlaylistFacade::getMediaFlowProxyUrls($record)['epg'])
                        ->openUrlInNewTab(),
                ]),
            ] : []),

            // -- Playlist Management --
            ModalActionGroup::section('Playlist Management', [
                Action::make('Duplicate')
                    ->label(__('Duplicate'))
                    ->schema([
                        TextInput::make('name')
                            ->label(__('Playlist name'))
                            ->required()
                            ->helperText(__('This will be the name of the duplicated playlist.')),
                    ])
                    ->action(function ($record, $data) {
                        app('Illuminate\Contracts\Bus\Dispatcher')
                            ->dispatch(new DuplicatePlaylist($record, $data['name']));
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Playlist is being duplicated'))
                            ->body(__('Playlist is being duplicated in the background. You will be notified on completion.'))
                            ->duration(3000)
                            ->send();
                    })
                    ->requiresConfirmation()
                    ->icon('heroicon-o-document-duplicate')
                    ->modalIcon('heroicon-o-document-duplicate')
                    ->modalDescription(__('Duplicate playlist now?'))
                    ->modalSubmitActionLabel(__('Yes, duplicate now'))
                    ->hidden(fn ($record): bool => $record->is_network_playlist || $record->isMediaServerPlaylist()),
                Action::make('Copy Changes')
                    ->label(__('Copy Changes'))
                    ->schema([
                        Select::make('target_playlist_id')
                            ->label(__('Target Playlist'))
                            ->options(function ($record) {
                                return Playlist::where('id', '!=', $record->id)
                                    ->where('user_id', auth()->id())
                                    ->orderBy('name')
                                    ->pluck('name', 'id')
                                    ->toArray();
                            })
                            ->searchable()
                            ->required(),
                        Select::make('channel_match_attributes')
                            ->label(__('Channel Match Attributes'))
                            ->options([
                                'name' => 'Name',
                                'title' => 'Title',
                                'url' => 'URL',
                                'stream_id' => 'TVG-ID/Stream ID',
                                'station_id' => 'Station ID (tvc-guide-stationid)',
                                'logo_internal' => 'Logo (tvg-logo)',
                                'channel' => 'Channel Number (tvg-chno/num)',
                            ])
                            ->hintIcon(
                                'heroicon-s-information-circle',
                                tooltip: __('Select the channel attributes to match channels between the source and target playlists. Channels will be matched based on these attributes. If multiple attributes are selected, all must match for a channel to be considered the same.'),
                            )
                            ->multiple()
                            ->required()
                            ->default(['url'])
                            ->columnSpanFull(),
                        Toggle::make('create_missing_channels')
                            ->label(__('Create Missing Channels'))
                            ->live()
                            ->hintIcon(
                                'heroicon-s-information-circle',
                                tooltip: __('If enabled, missing channels will be created in the target playlist. If disabled, only existing matched channels will be updated.'),
                            )
                            ->default(false),
                        Toggle::make('all_attributes')
                            ->label(__('All Attributes'))
                            ->live()
                            ->hintIcon(
                                'heroicon-s-information-circle',
                                tooltip: __('If enabled, all channel attributes will be copied to the target playlist. If disabled, only the selected attributes below will be copied.'),
                            )
                            ->default(true),
                        Select::make('channel_attributes')
                            ->label(__('Channel Attributes to Copy'))
                            ->options([
                                'enabled' => 'Enabled Status',
                                'name' => 'Name',
                                'title' => 'Title',
                                'logo_internal' => 'Logo (tvg-logo)',
                                'stream_id' => 'TVG-ID/Stream ID',
                                'station_id' => 'Station ID (tvc-guide-stationid)',
                                'group' => 'Group (group-title)',
                                'shift' => 'Shift (tvg-shift)',
                                'channel' => 'Channel Number (tvg-chno/num)',
                                'sort' => 'Sort Order',
                            ])
                            ->multiple()
                            ->required()
                            ->helperText(__('Select the channel attributes you want to copy to the target playlist.'))
                            ->hidden(fn ($get) => (bool) $get('all_attributes')),
                        Toggle::make('overwrite')
                            ->label(__('Overwrite Existing Attributes'))
                            ->hintIcon(
                                'heroicon-s-information-circle',
                                tooltip: __('If enabled, existing custom attributes in the target playlist will be overwritten. If disabled, only empty custom attributes will be updated.'),
                            )
                            ->default(true),
                    ])
                    ->action(function ($record, $data) {
                        app('Illuminate\Contracts\Bus\Dispatcher')
                            ->dispatch(new CopyAttributesToPlaylist(
                                source: $record,
                                targetId: $data['target_playlist_id'],
                                channelAttributes: $data['channel_attributes'] ?? [],
                                channelMatchAttributes: $data['channel_match_attributes'] ?? ['url'],
                                createIfMissing: $data['create_missing_channels'] ?? false,
                                allAttributes: $data['all_attributes'] ?? false,
                                overwrite: $data['overwrite'] ?? false,
                            ));
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Playlist settings are being copied'))
                            ->body(__('Playlist settings are being copied in the background. You will be notified on completion.'))
                            ->duration(3000)
                            ->send();
                    })
                    ->requiresConfirmation()
                    ->icon('heroicon-o-clipboard-document')
                    ->modalIcon('heroicon-o-clipboard-document')
                    ->modalDescription(__('Select the target playlist and channel attributes to copy'))
                    ->modalSubmitActionLabel(__('Copy now'))
                    ->hidden(fn ($record): bool => $record->is_network_playlist || $record->isMediaServerPlaylist()),
                Action::make('migrate_provider')
                    ->label(__('Migrate Provider'))
                    ->icon('heroicon-o-arrows-right-left')
                    ->color('gray')
                    ->url(fn (Playlist $record): string => static::getUrl('migrate-provider', ['record' => $record]))
                    ->hidden(fn (Playlist $record): bool => $record->is_network_playlist || $record->isMediaServerPlaylist()),
                Action::make('view_sync_logs')
                    ->label(__('View Sync Logs'))
                    ->color('gray')
                    ->icon('heroicon-m-arrows-right-left')
                    ->url(function (Playlist $record): string {
                        return "/playlists/{$record->id}/playlist-sync-statuses";
                    })
                    ->openUrlInNewTab(false)
                    ->hidden(fn (Playlist $record): bool => $record->is_network_playlist || $record->isMediaServerPlaylist()),
                Action::make('view_sync_runs')
                    ->label(__('View Sync Runs'))
                    ->color('gray')
                    ->icon('heroicon-m-queue-list')
                    ->url(function (Playlist $record): string {
                        return "/playlists/{$record->id}/sync-runs";
                    })
                    ->openUrlInNewTab(false)
                    ->hidden(fn (Playlist $record): bool => $record->is_network_playlist || $record->isMediaServerPlaylist()),
            ]),

            // -- Reset & Delete --
            ModalActionGroup::section('Reset & Delete', [
                Action::make('reset')
                    ->label(__('Reset status'))
                    ->icon('heroicon-o-arrow-uturn-left')
                    ->color('warning')
                    ->action(function ($record) {
                        // Stop the sync still in flight, so a new one doesn't run beside it
                        app(SyncPipelineService::class)->cancelActiveRuns($record);
                        $record->update([
                            'status' => Status::Pending,
                            'processing' => [
                                'live_processing' => false,
                                'vod_processing' => false,
                                'series_processing' => false,
                            ],
                            'progress' => 0,
                            'series_progress' => 0,
                            'vod_progress' => 0,
                            'channels' => 0,
                            'synced' => null,
                            'errors' => null,
                        ]);
                    })->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Playlist status reset'))
                            ->body(__('Playlist status has been reset.'))
                            ->duration(3000)
                            ->send();
                    })
                    ->requiresConfirmation()
                    ->icon('heroicon-o-arrow-uturn-left')
                    ->modalIcon('heroicon-o-arrow-uturn-left')
                    ->modalDescription(__('Reset playlist status so it can be processed again. Only perform this action if you are having problems with the playlist syncing.'))
                    ->modalSubmitActionLabel(__('Yes, reset now'))
                    ->hidden(fn ($record): bool => $record->is_network_playlist || $record->isMediaServerPlaylist()),
                Action::make('purge_series')
                    ->label(__('Purge Series'))
                    ->icon('heroicon-s-trash')
                    ->color('danger')
                    ->action(function ($record) {
                        $record->series()->delete();
                    })
                    ->requiresConfirmation()
                    ->icon('heroicon-s-trash')
                    ->modalIcon('heroicon-s-trash')
                    ->modalDescription(__('This action will permanently delete all series associated with the playlist. Proceed with caution.'))
                    ->modalSubmitActionLabel(__('Purge now'))
                    ->hidden(fn ($record): bool => ! $record->xtream),
                DeleteAction::make()
                    ->cancelParentActions()
                    ->disabled(fn ($record): bool => $record->isProcessing()),
            ]),
        ];
    }
}
