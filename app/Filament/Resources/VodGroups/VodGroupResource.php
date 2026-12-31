<?php

namespace App\Filament\Resources\VodGroups;

use App\Facades\SortFacade;
use App\Filament\Actions\FetchTmdbIdsForGroupsAction;
use App\Filament\Concerns\HasCopilotSupport;
use App\Filament\Resources\Groups\RelationManagers\ChildGroupsRelationManager;
use App\Filament\Resources\VodGroups\Pages\EditVodGroup;
use App\Filament\Resources\VodGroups\Pages\ListVodGroups;
use App\Filament\Resources\VodGroups\RelationManagers\VodRelationManager;
use App\Jobs\GroupFindAndReplace;
use App\Jobs\GroupFindAndReplaceReset;
use App\Jobs\ProcessVodChannels;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\StreamProfile;
use App\Services\DateFormatService;
use App\Services\FindReplaceService;
use App\Services\GenreGroupReclassifyService;
use App\Services\GroupChannelStateService;
use App\Services\MergedGroupService;
use App\Services\PlaylistService;
use App\Services\TmdbService;
use App\Traits\HasUserFiltering;
use EslamRedaDiv\FilamentCopilot\Contracts\CopilotResource;
use Filament\Actions\Action;
use Filament\Actions\ActionGroup;
use Filament\Actions\BulkAction;
use Filament\Actions\BulkActionGroup;
use Filament\Actions\DeleteAction;
use Filament\Actions\EditAction;
use Filament\Forms\Components\Select;
use Filament\Forms\Components\TextInput;
use Filament\Forms\Components\Toggle;
use Filament\Notifications\Notification;
use Filament\Resources\Resource;
use Filament\Schemas\Components\Group as ComponentsGroup;
use Filament\Schemas\Components\Section;
use Filament\Schemas\Components\Utilities\Get;
use Filament\Schemas\Schema;
use Filament\Tables\Columns\IconColumn;
use Filament\Tables\Columns\TextColumn;
use Filament\Tables\Columns\TextInputColumn;
use Filament\Tables\Columns\ToggleColumn;
use Filament\Tables\Contracts\HasTable;
use Filament\Tables\Enums\RecordActionsPosition;
use Filament\Tables\Filters\TernaryFilter;
use Filament\Tables\Table;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Support\Facades\DB;

class VodGroupResource extends Resource implements CopilotResource
{
    use HasCopilotSupport;
    use HasUserFiltering;

    protected static ?string $model = Group::class;

    protected static ?string $recordTitleAttribute = 'name';

    protected static ?string $label = 'VOD Group';

    protected static ?string $pluralLabel = 'Groups';

    public static function getGloballySearchableAttributes(): array
    {
        return ['name', 'name_internal'];
    }

    public static function getNavigationGroup(): ?string
    {
        return __('VOD Channels');
    }

    public static function getModelLabel(): string
    {
        return __('VOD Group');
    }

    public static function getPluralModelLabel(): string
    {
        return __('Groups');
    }

    public static function getNavigationSort(): ?int
    {
        return 2;
    }

    public static function form(Schema $schema): Schema
    {
        return $schema
            ->components(self::getForm());
    }

    public static function table(Table $table): Table
    {
        return $table->persistFiltersInSession()
            ->persistSortInSession()
            ->modifyQueryUsing(function (Builder $query, HasTable $livewire) {
                $query->with(['parent', 'playlist'])
                    ->withCount('vod_channels')
                    ->withCount('enabled_vod_channels')
                    ->withCount('children')
                    ->withCount([
                        'descendantChannels as descendant_vod_channels_count' => fn (Builder $subQuery) => $subQuery->where('channels.is_vod', true),
                        'descendantChannels as enabled_descendant_vod_channels_count' => fn (Builder $subQuery) => $subQuery->where('channels.is_vod', true)->where('channels.enabled', true),
                    ])
                    ->where('groups.type', 'vod');

                // Filament can't lock single rows from dragging, so sort mode only lists
                // groups the next sync won't renumber (custom, or Group Auto Sort off).
                if ($livewire->isTableReordering()) {
                    $query->sortOrderUnlocked();
                }
            })
            ->filtersTriggerAction(function ($action) {
                return $action->button()->label(__('Filters'));
            })
            ->reorderRecordsTriggerAction(function ($action) {
                return $action->button()->label(__('Sort'));
            })
            ->paginated([10, 25, 50, 100])
            ->defaultPaginationPageOption(25)
            ->defaultSort('sort_order', 'asc')
            ->reorderable('sort_order')
            ->columns([
                TextInputColumn::make('name')
                    ->label(__('Name'))
                    ->rules(['min:0', 'max:255'])
                    ->placeholder(fn ($record) => $record->name_internal)
                    ->searchable()
                    ->sortable(query: function (Builder $query, string $direction): Builder {
                        return $query
                            ->orderBy('name_internal', $direction)
                            ->orderBy('name', $direction);
                    })
                    ->toggleable(),
                TextInputColumn::make('sort_order')
                    ->label(__('Sort Order'))
                    ->rules(['min:0'])
                    ->type('number')
                    ->placeholder(__('Sort Order'))
                    ->sortable()
                    ->disabled(fn (Group $record): bool => $record->isSortOrderLockedToProvider())
                    ->tooltip(fn (Group $record): string => $record->isSortOrderLockedToProvider()
                        ? __('Auto sort is on for this playlist, so this group follows the provider order.')
                        : __('Group sort order'))
                    ->toggleable(),
                ToggleColumn::make('enabled')
                    ->label(__('Auto Enable'))
                    ->toggleable()
                    ->tooltip(fn ($record) => $record->playlist?->enable_vod_channels ? __('Playlist "Enable new VOD channels" is on, so all new channels added to this group will be enabled on sync.') : __('Auto enable newly added group channels'))
                    ->disabled(fn ($record) => (bool) $record->playlist?->enable_vod_channels)
                    ->getStateUsing(fn ($record) => $record->playlist?->enable_vod_channels ? true : $record->enabled)
                    ->sortable(),
                TextColumn::make('name_internal')
                    ->label(__('Default name'))
                    ->searchable()
                    ->sortable(),
                TextColumn::make('vod_channels_count')
                    ->label(__('VOD Channels'))
                    ->state(fn (Group $record): int => $record->is_merged
                        ? (int) $record->descendant_vod_channels_count
                        : (int) $record->vod_channels_count)
                    ->description(fn (Group $record): string => 'Enabled: '.($record->is_merged
                        ? (int) $record->enabled_descendant_vod_channels_count
                        : (int) $record->enabled_vod_channels_count))
                    ->toggleable()
                    ->sortable(),
                IconColumn::make('custom')
                    ->label(__('Custom'))
                    ->icon(fn (string $state): string => match ($state) {
                        '1' => 'heroicon-o-check-circle',
                        '0' => 'heroicon-o-minus-circle',
                        '' => 'heroicon-o-minus-circle',
                    })->color(fn (string $state): string => match ($state) {
                        '1' => 'success',
                        '0' => 'danger',
                        '' => 'danger',
                    })->toggleable()->sortable(),
                IconColumn::make('is_merged')
                    ->label(__('Merged Group'))
                    ->boolean()
                    ->tooltip(fn (Group $record): ?string => $record->is_merged ? __('This group combines the groups merged into it.') : null)
                    ->toggleable()
                    ->sortable(),
                TextColumn::make('parent.name')
                    ->label(__('Parent'))
                    ->placeholder('-')
                    ->badge()
                    ->color('gray')
                    ->searchable()
                    ->sortable(query: function (Builder $query, string $direction): Builder {
                        return $query->orderBy(
                            DB::table('groups as parent_groups')
                                ->select('parent_groups.name')
                                ->whereColumn('parent_groups.id', 'groups.parent_id'),
                            $direction,
                        );
                    })
                    ->toggleable(),
                TextColumn::make('children_count')
                    ->label(__('Children'))
                    ->state(fn (Group $record): ?int => $record->is_merged ? (int) $record->children_count : null)
                    ->placeholder('-')
                    ->badge()
                    ->color('gray')
                    ->sortable()
                    ->toggleable(),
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
                TernaryFilter::make('is_merged')
                    ->label(__('Merged groups'))
                    ->placeholder(__('All groups'))
                    ->trueLabel(__('Merged groups only'))
                    ->falseLabel(__('Exclude merged groups')),
            ])
            ->recordActions([
                ActionGroup::make([
                    PlaylistService::getAddGroupsToPlaylistAction('add', 'vod'),
                    PlaylistService::getAddGroupsToBouquetAction(type: 'vod'),
                    MergedGroupService::manageChildrenAction(),
                    Action::make('move')
                        ->label(__('Move Channels to Group'))
                        ->schema([
                            Select::make('group')
                                ->required()
                                ->live()
                                ->label(__('Group'))
                                ->helperText(__('Select the group you would like to move the channels to.'))
                                ->options(fn (Get $get, $record) => Group::query()->assignableTarget()->where([
                                    'type' => 'vod',
                                    'user_id' => auth()->id(),
                                    'playlist_id' => $record->playlist_id,
                                ])->get(['name', 'id'])->pluck('name', 'id'))
                                ->searchable(),
                        ])
                        ->action(function ($record, array $data): void {
                            $group = Group::findOrFail($data['group']);
                            $record->channels()->update([
                                'group' => $group->name,
                                'group_id' => $group->id,
                            ]);
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Channels moved to group'))
                                ->body(__('The group channels have been moved to the chosen group.'))
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->icon('heroicon-o-arrows-right-left')
                        ->modalIcon('heroicon-o-arrows-right-left')
                        ->modalDescription(__('Move the group channels to the another group.'))
                        ->modalSubmitActionLabel(__('Move now')),

                    Action::make('set-stream-profile')
                        ->label(__('Set Stream Profile'))
                        ->schema([
                            Select::make('stream_profile_id')
                                ->label(__('Stream Profile'))
                                ->options(fn () => StreamProfile::where('user_id', auth()->id())->pluck('name', 'id'))
                                ->searchable()
                                ->preload()
                                ->nullable()
                                ->placeholder(__('None (clear profile)')),
                            Toggle::make('overwrite_existing')
                                ->label(__('Overwrite existing channel assignments'))
                                ->helperText(__('When off, only channels without a stream profile will be updated. When on, all VOD channels in this group will be overwritten.'))
                                ->default(false),
                            Toggle::make('apply_to_new_channels')
                                ->label(__('Apply to channels added later'))
                                ->helperText(__('Save this profile on the group so future channels added to it inherit the assignment automatically. Disable to leave the saved group default unchanged.'))
                                ->default(false),
                        ])
                        ->action(function (Group $record, array $data): void {
                            $profileId = ! empty($data['stream_profile_id']) ? (int) $data['stream_profile_id'] : null;
                            $overwrite = (bool) ($data['overwrite_existing'] ?? false);
                            $persist = (bool) ($data['apply_to_new_channels'] ?? false);

                            $query = $record->vod_channels();
                            if (! $overwrite) {
                                $query->whereNull('stream_profile_id');
                            }
                            $updated = $query->update(['stream_profile_id' => $profileId]);

                            if ($persist) {
                                $record->update(['stream_profile_id' => $profileId]);
                            }

                            Notification::make()
                                ->success()
                                ->title(__('Stream profile updated'))
                                ->body(trans_choice(':count channel updated|:count channels updated', $updated, ['count' => $updated]))
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->icon('heroicon-o-cog-6-tooth')
                        ->modalIcon('heroicon-o-cog-6-tooth')
                        ->modalDescription(__('Assign a stream profile to all VOD channels in this group.'))
                        ->modalSubmitActionLabel(__('Apply')),

                    Action::make('recount')
                        ->label(__('Renumber This Group'))
                        ->icon('heroicon-o-hashtag')
                        ->schema([
                            TextInput::make('start')
                                ->label(__('Start Number'))
                                ->numeric()
                                ->default(1)
                                ->required(),
                            Toggle::make('active_only')
                                ->label(__('Active channels only'))
                                ->helperText(__('When enabled, only active channels are renumbered; disabled channels keep their current numbers.'))
                                ->default(false),
                        ])
                        ->action(function (Group $record, array $data): void {
                            SortFacade::bulkRecountGroupChannels($record, (int) $data['start'], (bool) ($data['active_only'] ?? false));
                        })
                        ->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Channels Renumbered'))
                                ->body(__('The channels in this group have been renumbered.'))
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->modalIcon('heroicon-o-hashtag')
                        ->modalDescription(__('Renumber channels only in this group sequentially. Channel numbers will be assigned based on the current sort order of this group.')),
                    Action::make('sort_alpha')
                        ->label(__('Sort Alpha'))
                        ->icon('heroicon-o-bars-arrow-down')
                        ->schema([
                            Select::make('column')
                                ->label(__('Sort By'))
                                ->options([
                                    'title' => 'Title (or override if set)',
                                    'name' => 'Name (or override if set)',
                                    'stream_id' => 'ID (or override if set)',
                                    'channel' => 'Channel No.',
                                ])
                                ->default('title')
                                ->required(),
                            Select::make('sort')
                                ->label(__('Sort Order'))
                                ->options([
                                    'ASC' => 'A to Z or 0 to 9',
                                    'DESC' => 'Z to A or 9 to 0',
                                ])
                                ->default('ASC')
                                ->required(),
                        ])
                        ->action(function (Group $record, array $data): void {
                            $order = $data['sort'] ?? 'ASC';
                            $column = $data['column'] ?? 'title';
                            SortFacade::bulkSortGroupChannels($record, $order, $column);
                        })
                        ->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Channels Sorted'))
                                ->body(__('The channels in this group have been sorted alphabetically.'))
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->modalIcon('heroicon-o-bars-arrow-down')
                        ->modalDescription(__('Sort all channels in this group alphabetically? This will update the sort order.')),

                    Action::make('sort_release_date')
                        ->label(__('Sort by Release Date'))
                        ->icon('heroicon-o-calendar-days')
                        ->schema([
                            Select::make('sort')
                                ->label(__('Sort Order'))
                                ->options([
                                    'DESC' => 'Newest first (2026 to 1950)',
                                    'ASC' => 'Oldest first (1950 to 2026)',
                                ])
                                ->default('DESC')
                                ->required(),
                        ])
                        ->action(function (Group $record, array $data): void {
                            SortFacade::bulkSortGroupChannelsByReleaseDate($record, $data['sort'] ?? 'DESC');
                        })
                        ->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Channels Sorted by Release Date'))
                                ->body(__('The channels in this group have been sorted by release date.'))
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->modalIcon('heroicon-o-calendar-days')
                        ->modalDescription(__('Sort all channels in this group by release date? This will update the sort order.')),

                    Action::make('process_vod')
                        ->label(__('Fetch Provider Metadata'))
                        ->icon('heroicon-o-arrow-down-tray')
                        ->schema([
                            Toggle::make('overwrite_existing')
                                ->label(__('Overwrite Existing Metadata'))
                                ->helperText(__('Overwrite existing metadata? If disabled, it will only fetch and process metadata if it does not already exist.'))
                                ->default(false),
                        ])
                        ->action(function ($record, array $data) {
                            foreach ($record->enabled_channels as $channel) {
                                app('Illuminate\Contracts\Bus\Dispatcher')
                                    ->dispatch(new ProcessVodChannels(
                                        channel: $channel,
                                        force: $data['overwrite_existing'] ?? false,
                                    ));
                            }
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Fetching VOD metadata for channel'))
                                ->body(__('The VOD metadata fetching and processing has been started for the group channels. Only enabled channels will be processed. You will be notified when it is complete.'))
                                ->duration(10000)
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->icon('heroicon-o-arrow-down-tray')
                        ->modalIcon('heroicon-o-arrow-down-tray')
                        ->modalDescription(__('Fetch and process VOD metadata for the group channels.'))
                        ->modalSubmitActionLabel(__('Yes, process now')),

                    FetchTmdbIdsForGroupsAction::make('vod'),

                    Action::make('reclassify_tmdb_genres')
                        ->label(__('Reclassify to TMDB Genres'))
                        ->icon('heroicon-o-tag')
                        ->action(function (Group $record, Action $action): void {
                            if (! app(TmdbService::class)->isConfigured()) {
                                Notification::make()
                                    ->danger()
                                    ->title(__('TMDB API Key Required'))
                                    ->body(__('Please configure your TMDB API key in Settings > TMDB before using this feature.'))
                                    ->duration(10000)
                                    ->send();
                                $action->halt();
                            }

                            GenreGroupReclassifyService::reclassifyVodGroups($record->playlist);
                        })
                        ->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Groups Reclassified'))
                                ->body(__('Channels in non-genre-matching groups have been moved to Uncategorized.'))
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->modalIcon('heroicon-o-tag')
                        ->modalDescription(__('Reclassify this playlist\'s VOD groups to TMDB genres now? Channels in non-genre-matching groups will be moved to Uncategorized. Groups protected by an Auto-Add to Custom Playlist rule are skipped.')),

                    Action::make('sync_vod')
                        ->label(__('Sync VOD .strm file'))
                        ->action(function ($record) {
                            $channelIds = $record->enabled_channels->pluck('id')->all();
                            if (empty($channelIds)) {
                                return;
                            }
                            app('Illuminate\Contracts\Bus\Dispatcher')
                                ->dispatch(new SyncVodStrmFiles(
                                    user_id: auth()->id(),
                                    channel_ids: $channelIds,
                                ));
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('.strm files are being synced for the group channels. Only enabled channels will be synced.'))
                                ->body(__('You will be notified once complete.'))
                                ->duration(10000)
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->icon('heroicon-o-document-arrow-down')
                        ->modalIcon('heroicon-o-document-arrow-down')
                        ->modalDescription(__('Sync group VOD channels .strm files now? This will generate .strm files for the group channels.'))
                        ->modalSubmitActionLabel(__('Yes, sync now')),

                    Action::make('enable')
                        ->label(__('Enable group channels'))
                        ->action(fn (Group $record) => app(GroupChannelStateService::class)->enable($record))
                        ->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Group channels enabled'))
                                ->body(__('The group channels have been enabled.'))
                                ->send();
                        })
                        ->color('success')
                        ->requiresConfirmation()
                        ->icon('heroicon-o-check-circle')
                        ->modalIcon('heroicon-o-check-circle')
                        ->modalDescription(__('Enable group channels now?'))
                        ->modalSubmitActionLabel(__('Yes, enable now')),
                    Action::make('disable')
                        ->label(__('Disable group channels'))
                        ->action(fn (Group $record) => app(GroupChannelStateService::class)->disable($record))
                        ->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Group channels disabled'))
                                ->body(__('The group channels have been disabled.'))
                                ->send();
                        })
                        ->color('warning')
                        ->requiresConfirmation()
                        ->icon('heroicon-o-x-circle')
                        ->modalIcon('heroicon-o-x-circle')
                        ->modalDescription(__('Disable group channels now?'))
                        ->modalSubmitActionLabel(__('Yes, disable now')),

                    DeleteAction::make()
                        ->hidden(fn ($record) => ! $record->custom)
                        ->using(fn ($record) => $record->forceDelete()),
                ])->button()->hiddenLabel()->size('sm'),
                EditAction::make()
                    ->button()->hiddenLabel()->size('sm'),
            ], position: RecordActionsPosition::BeforeCells)
            ->toolbarActions([
                BulkActionGroup::make([
                    PlaylistService::getAddGroupsToPlaylistBulkAction('add', 'vod'),
                    PlaylistService::getAddGroupsToBouquetBulkAction(type: 'vod'),
                    BulkAction::make('move')
                        ->label(__('Move Channels to Group'))
                        ->schema([
                            Select::make('group')
                                ->required()
                                ->live()
                                ->label(__('Group'))
                                ->helperText(__('Select the group you would like to move the channels to.'))
                                ->options(
                                    fn () => Group::query()
                                        ->assignableTarget()
                                        ->with(['playlist'])
                                        ->where(['user_id' => auth()->id(), 'type' => 'vod'])
                                        ->get(['name', 'id', 'playlist_id'])
                                        ->transform(fn ($group) => [
                                            'id' => $group->id,
                                            'name' => $group->name.' ('.$group->playlist->name.')',
                                        ])->pluck('name', 'id')
                                )->searchable(),
                        ])
                        ->action(function (Collection $records, array $data): void {
                            $group = Group::findOrFail($data['group']);
                            foreach ($records as $record) {
                                // Update the channels to the new group
                                // This will change the group and group_id for the channels in the database
                                // to reflect the new group
                                if ($group->playlist_id !== $record->playlist_id) {
                                    Notification::make()
                                        ->warning()
                                        ->title(__('Warning'))
                                        ->body("Cannot move \"{$group->name}\" to \"{$record->name}\" as they belong to different playlists.")
                                        ->persistent()
                                        ->send();

                                    continue;
                                }
                                $record->channels()->update([
                                    'group' => $group->name,
                                    'group_id' => $group->id,
                                ]);
                            }
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Channels moved to group'))
                                ->body(__('The group channels have been moved to the chosen group.'))
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->icon('heroicon-o-arrows-right-left')
                        ->modalIcon('heroicon-o-arrows-right-left')
                        ->modalDescription(__('Move the group channels to the another group.'))
                        ->modalSubmitActionLabel(__('Move now')),
                    MergedGroupService::addToMergedGroupBulkAction('vod'),
                    BulkAction::make('set-stream-profile')
                        ->label(__('Set Stream Profile'))
                        ->schema([
                            Select::make('stream_profile_id')
                                ->label(__('Stream Profile'))
                                ->options(fn () => StreamProfile::where('user_id', auth()->id())->pluck('name', 'id'))
                                ->searchable()
                                ->preload()
                                ->nullable()
                                ->placeholder(__('None (clear profile)')),
                            Toggle::make('overwrite_existing')
                                ->label(__('Overwrite existing channel assignments'))
                                ->helperText(__('When off, only channels without a stream profile will be updated. When on, all VOD channels in the selected groups will be overwritten.'))
                                ->default(false),
                            Toggle::make('apply_to_new_channels')
                                ->label(__('Apply to channels added later'))
                                ->helperText(__('Save this profile on the group so future channels added to it inherit the assignment automatically. Disable to leave the saved group default unchanged.'))
                                ->default(false),
                        ])
                        ->action(function (Collection $records, array $data): void {
                            $profileId = ! empty($data['stream_profile_id']) ? (int) $data['stream_profile_id'] : null;
                            $overwrite = (bool) ($data['overwrite_existing'] ?? false);
                            $persist = (bool) ($data['apply_to_new_channels'] ?? false);
                            $updated = 0;

                            foreach ($records as $group) {
                                $query = $group->vod_channels();
                                if (! $overwrite) {
                                    $query->whereNull('stream_profile_id');
                                }
                                $updated += $query->update(['stream_profile_id' => $profileId]);

                                if ($persist) {
                                    $group->update(['stream_profile_id' => $profileId]);
                                }
                            }

                            Notification::make()
                                ->success()
                                ->title(__('Stream profile updated'))
                                ->body(trans_choice(':count channel updated|:count channels updated', $updated, ['count' => $updated]))
                                ->send();
                        })
                        ->deselectRecordsAfterCompletion()
                        ->requiresConfirmation()
                        ->icon('heroicon-o-cog-6-tooth')
                        ->modalIcon('heroicon-o-cog-6-tooth')
                        ->modalDescription(__('Assign a stream profile to all VOD channels in the selected group(s).'))
                        ->modalSubmitActionLabel(__('Apply')),
                    BulkAction::make('enable')
                        ->label(__('Enable Group Channels'))
                        ->action(function (Collection $records): void {
                            foreach ($records as $record) {
                                app(GroupChannelStateService::class)->enable($record, dispatchSync: false);
                            }
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Selected group channels enabled'))
                                ->body(__('The selected group channels have been enabled.'))
                                ->send();
                        })
                        ->deselectRecordsAfterCompletion()
                        ->requiresConfirmation()
                        ->icon('heroicon-o-check-circle')
                        ->modalIcon('heroicon-o-check-circle')
                        ->modalDescription(__('Enable the selected group(s) channels now?'))
                        ->modalSubmitActionLabel(__('Yes, enable now')),
                    BulkAction::make('disable')
                        ->label(__('Disable Group Channels'))
                        ->action(function (Collection $records): void {
                            foreach ($records as $record) {
                                app(GroupChannelStateService::class)->disable($record, dispatchSync: false);
                            }
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Selected group channels disabled'))
                                ->body(__('The selected group channels have been disabled.'))
                                ->send();
                        })
                        ->deselectRecordsAfterCompletion()
                        ->requiresConfirmation()
                        ->icon('heroicon-o-x-circle')
                        ->modalIcon('heroicon-o-x-circle')
                        ->modalDescription(__('Disable the selected group(s) channels now?'))
                        ->modalSubmitActionLabel(__('Yes, disable now')),

                    BulkAction::make('sort_release_date_bulk')
                        ->label(__('Sort by Release Date'))
                        ->icon('heroicon-o-calendar-days')
                        ->schema([
                            Select::make('sort')
                                ->label(__('Sort Order'))
                                ->options([
                                    'DESC' => 'Newest first (2026 to 1950)',
                                    'ASC' => 'Oldest first (1950 to 2026)',
                                ])
                                ->default('DESC')
                                ->required(),
                        ])
                        ->action(function (Collection $records, array $data): void {
                            foreach ($records as $record) {
                                SortFacade::bulkSortGroupChannelsByReleaseDate($record, $data['sort'] ?? 'DESC');
                            }
                        })
                        ->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Channels Sorted by Release Date'))
                                ->body(__('The channels in the selected groups have been sorted by release date.'))
                                ->send();
                        })
                        ->deselectRecordsAfterCompletion()
                        ->requiresConfirmation()
                        ->modalIcon('heroicon-o-calendar-days')
                        ->modalDescription(__('Sort all channels in the selected groups by release date? This will update the sort order.')),

                    BulkAction::make('reclassify_tmdb_genres')
                        ->label(__('Reclassify to TMDB Genres'))
                        ->icon('heroicon-o-tag')
                        ->action(function (Collection $records, BulkAction $action): void {
                            if (! app(TmdbService::class)->isConfigured()) {
                                Notification::make()
                                    ->danger()
                                    ->title(__('TMDB API Key Required'))
                                    ->body(__('Please configure your TMDB API key in Settings > TMDB before using this feature.'))
                                    ->duration(10000)
                                    ->send();
                                $action->halt();
                            }

                            // Per-playlist scope: reclassify the whole playlist's groups, not
                            // just the selected rows. Mirrors the GenreGroupReclassifyService
                            // contract.
                            foreach ($records->pluck('playlist_id')->unique() as $playlistId) {
                                $playlist = Playlist::find($playlistId);
                                if ($playlist) {
                                    GenreGroupReclassifyService::reclassifyVodGroups($playlist);
                                }
                            }
                        })
                        ->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Groups Reclassified'))
                                ->body(__('Channels in non-genre-matching groups have been moved to Uncategorized.'))
                                ->send();
                        })
                        ->deselectRecordsAfterCompletion()
                        ->requiresConfirmation()
                        ->modalIcon('heroicon-o-tag')
                        ->modalDescription(__('Reclassify the selected playlists\' VOD groups to TMDB genres now? Channels in non-genre-matching groups will be moved to Uncategorized. Groups protected by an Auto-Add to Custom Playlist rule are skipped.')),

                    BulkAction::make('process_bulk_vod')
                        ->label(__('Fetch Provider Metadata'))
                        ->icon('heroicon-o-arrow-down-tray')
                        ->schema([
                            Toggle::make('overwrite_existing')
                                ->label(__('Overwrite Existing Metadata'))
                                ->helperText(__('Overwrite existing metadata? If disabled, it will only fetch and process metadata if it does not already exist.'))
                                ->default(false),
                        ])
                        ->action(function (Collection $records, array $data) {
                            foreach ($records as $record) {
                                foreach ($record->enabled_channels as $channel) {
                                    app('Illuminate\Contracts\Bus\Dispatcher')
                                        ->dispatch(new ProcessVodChannels(
                                            channel: $channel,
                                            force: $data['overwrite_existing'] ?? false,
                                        ));
                                }
                            }
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Fetching VOD metadata for selected group channels'))
                                ->body(__('The VOD metadata fetching and processing has been started for the selected group channels. Only enabled channels will be processed. You will be notified when it is complete.'))
                                ->duration(10000)
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->icon('heroicon-o-arrow-down-tray')
                        ->modalIcon('heroicon-o-arrow-down-tray')
                        ->modalDescription(__('Fetch and process VOD metadata for the selected group channels.'))
                        ->modalSubmitActionLabel(__('Yes, process now')),

                    FetchTmdbIdsForGroupsAction::makeBulk('vod'),

                    BulkAction::make('sync_bulk_vod')
                        ->label(__('Sync VOD .strm file'))
                        ->action(function (Collection $records) {
                            $channelIds = $records
                                ->flatMap(fn ($record) => $record->enabled_channels->pluck('id'))
                                ->unique()
                                ->values()
                                ->all();
                            if (empty($channelIds)) {
                                return;
                            }
                            app('Illuminate\Contracts\Bus\Dispatcher')
                                ->dispatch(new SyncVodStrmFiles(
                                    user_id: auth()->id(),
                                    channel_ids: $channelIds,
                                ));
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('.strm files are being synced for the selected group channels. Only enabled channels will be synced.'))
                                ->body(__('You will be notified once complete.'))
                                ->duration(10000)
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->icon('heroicon-o-document-arrow-down')
                        ->modalIcon('heroicon-o-document-arrow-down')
                        ->modalDescription(__('Sync selected group VOD channels .strm files now? This will generate .strm files for the group channels.'))
                        ->modalSubmitActionLabel(__('Yes, sync now')),

                    BulkAction::make('enable_groups')
                        ->label(__('Enable Groups'))
                        ->action(function (Collection $records): void {
                            foreach ($records as $record) {
                                $record->update([
                                    'enabled' => true,
                                ]);
                            }
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Selected groups enabled'))
                                ->body(__('The selected groups have been enabled.'))
                                ->send();
                        })
                        ->color('success')
                        ->deselectRecordsAfterCompletion()
                        ->requiresConfirmation()
                        ->icon('heroicon-o-check-circle')
                        ->modalIcon('heroicon-o-check-circle')
                        ->modalDescription(__('Enable the selected group(s) now?'))
                        ->modalSubmitActionLabel(__('Yes, enable now')),
                    BulkAction::make('disable_groups')
                        ->label(__('Disable Groups'))
                        ->action(function (Collection $records): void {
                            foreach ($records as $record) {
                                $record->update([
                                    'enabled' => false,
                                ]);
                            }
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Selected groups disabled'))
                                ->body(__('The selected groups have been disabled.'))
                                ->send();
                        })
                        ->color('warning')
                        ->deselectRecordsAfterCompletion()
                        ->requiresConfirmation()
                        ->icon('heroicon-o-x-circle')
                        ->modalIcon('heroicon-o-x-circle')
                        ->modalDescription(__('Disable the selected group(s) now?'))
                        ->modalSubmitActionLabel(__('Yes, disable now')),
                    BulkAction::make('recount_channels')
                        ->label(__('Renumber Selected Groups'))
                        ->icon('heroicon-o-hashtag')
                        ->schema([
                            TextInput::make('start')
                                ->label(__('Start Number'))
                                ->numeric()
                                ->default(1)
                                ->required(),
                            Toggle::make('active_only')
                                ->label(__('Active channels only'))
                                ->helperText(__('When enabled, only active channels are renumbered; disabled channels keep their current numbers.'))
                                ->default(false),
                        ])
                        ->action(function (Collection $records, array $data): void {
                            SortFacade::bulkRecountGroupsByOrder(
                                $records,
                                (int) $data['start'],
                                (bool) ($data['active_only'] ?? false)
                            );
                        })
                        ->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Channels Renumbered'))
                                ->body(__('The channels in the selected groups have been renumbered sequentially.'))
                                ->send();
                        })
                        ->deselectRecordsAfterCompletion()
                        ->requiresConfirmation()
                        ->modalIcon('heroicon-o-hashtag')
                        ->modalDescription(__('Renumber channels across the selected groups. Groups are processed by sort order, then name, then id, while channels in each group are processed by sort.')),
                    BulkAction::make('find-replace')
                        ->label(__('Find & Replace'))
                        ->schema(fn () => FindReplaceService::getBulkActionSchema('vod_groups'))
                        ->action(function (Collection $records, array $data): void {
                            app('Illuminate\Contracts\Bus\Dispatcher')
                                ->dispatch(new GroupFindAndReplace(
                                    user_id: auth()->id(),
                                    use_regex: $data['use_regex'] ?? true,
                                    find_replace: $data['find_replace'] ?? '',
                                    replace_with: $data['replace_with'] ?? '',
                                    groups: $records,
                                ));
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Find & Replace started'))
                                ->body(__('Find & Replace working in the background. You will be notified once the process is complete.'))
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->icon('heroicon-o-magnifying-glass')
                        ->color('gray')
                        ->modalIcon('heroicon-o-magnifying-glass')
                        ->modalDescription(__('Select what you would like to find and replace in the selected group names.'))
                        ->modalSubmitActionLabel(__('Replace now')),
                    BulkAction::make('find-replace-reset')
                        ->label(__('Undo Find & Replace'))
                        ->action(function (Collection $records): void {
                            app('Illuminate\Contracts\Bus\Dispatcher')
                                ->dispatch(new GroupFindAndReplaceReset(
                                    user_id: auth()->id(),
                                    groups: $records,
                                ));
                        })->after(function () {
                            Notification::make()
                                ->success()
                                ->title(__('Find & Replace reset started'))
                                ->body(__('Find & Replace reset working in the background. You will be notified once the process is complete.'))
                                ->send();
                        })
                        ->requiresConfirmation()
                        ->icon('heroicon-o-arrow-uturn-left')
                        ->color('warning')
                        ->modalIcon('heroicon-o-arrow-uturn-left')
                        ->modalDescription(__('Reset group names back to their original imported values? This will undo any find & replace changes.'))
                        ->modalSubmitActionLabel(__('Reset now')),
                ]),
            ]);
    }

    public static function getRelations(): array
    {
        return [
            VodRelationManager::class,
            ChildGroupsRelationManager::class,
        ];
    }

    public static function getPages(): array
    {
        return [
            'index' => ListVodGroups::route('/'),
            // 'create' => Pages\CreateVodGroup::route('/create'),
            'edit' => EditVodGroup::route('/{record}/edit'),
        ];
    }

    public static function getForm(): array
    {
        $fields = [
            TextInput::make('name')
                ->required()
                ->maxLength(255),
            Toggle::make('enabled')
                ->inline(false)
                ->label(__('Auto Enable New Channels'))
                ->helperText(__('Automatically enable newly added channels to this group.'))
                ->default(true)
                ->hidden(fn (?Group $record): bool => (bool) $record?->is_merged),
            Select::make('playlist_id')
                ->required()
                ->label(__('Playlist'))
                ->relationship(name: 'playlist', titleAttribute: 'name', modifyQueryUsing: fn (Builder $query) => $query->where('user_id', auth()->id()))
                ->helperText(__('Select the playlist you would like to add the group to.'))
                ->preload()
                ->hiddenOn(['edit'])
                ->searchable(),
            TextInput::make('sort_order')
                ->label(__('Sort Order'))
                ->numeric()
                ->default(9999)
                ->helperText(__('Enter a number to define the sort order (e.g., 1, 2, 3). Lower numbers appear first.'))
                ->rules(['integer', 'min:0']),
            Select::make('stream_file_setting_id')
                ->label(__('Stream File Setting'))
                ->searchable()
                ->relationship('streamFileSetting', 'name', fn ($query) => $query->forVod()->where('user_id', auth()->id())
                )
                ->nullable()
                ->helperText(__('Select a Stream File Setting profile for all VOD channels in this group. VOD-level settings take priority. Leave empty to use global settings.'))
                ->hidden(fn (?Group $record): bool => (bool) $record?->is_merged),
        ];

        return [
            Section::make(__('Group Settings'))
                ->compact()
                ->columns(2)
                ->icon('heroicon-s-cog')
                ->collapsed(true)
                ->schema($fields)
                ->hiddenOn(['create']),
            ComponentsGroup::make($fields)
                ->columnSpanFull()
                ->columns(2)
                ->hiddenOn(['edit']),
        ];
    }
}
