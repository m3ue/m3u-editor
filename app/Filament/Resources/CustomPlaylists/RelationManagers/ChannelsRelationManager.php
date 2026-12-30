<?php

namespace App\Filament\Resources\CustomPlaylists\RelationManagers;

use App\Facades\SortFacade;
use App\Filament\Resources\Channels\ChannelResource;
use App\Filament\Resources\CustomPlaylists\RelationManagers\Concerns\AuthorizesItemCells;
use App\Filament\Resources\CustomPlaylists\RelationManagers\Concerns\ReordersCustomPlaylistPivotSort;
use App\Jobs\AddItemsToCustomPlaylist;
use App\Jobs\DetachItemsFromCustomPlaylist;
use App\Jobs\SyncPlexDvrJob;
use App\Models\Channel;
use App\Services\PlaylistService;
use App\Support\ChannelNumber;
use Filament\Actions\AttachAction;
use Filament\Actions\BulkAction;
use Filament\Actions\CreateAction;
use Filament\Actions\DetachAction;
use Filament\Forms;
use Filament\Forms\Components\Select;
use Filament\Notifications\Notification;
use Filament\Resources\RelationManagers\RelationManager;
use Filament\Schemas\Components\Tabs\Tab;
use Filament\Schemas\Schema;
use Filament\Tables;
use Filament\Tables\Columns\SpatieTagsColumn;
use Filament\Tables\Columns\TextInputColumn;
use Filament\Tables\Enums\RecordActionsPosition;
use Filament\Tables\Filters\SelectFilter;
use Filament\Tables\Grouping\Group;
use Filament\Tables\Table;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Support\Facades\DB;

class ChannelsRelationManager extends RelationManager
{
    use AuthorizesItemCells;
    use ReordersCustomPlaylistPivotSort;

    protected static string $relationship = 'channels';

    protected static ?string $label = 'Live Channels';

    protected static ?string $pluralLabel = 'Live Channels';

    protected static ?string $title = 'Live Channels';

    public static function getNavigationLabel(): string
    {
        return __('Live Channels');
    }

    public function isReadOnly(): bool
    {
        return false;
    }

    public static function getTabComponent(Model $ownerRecord, string $pageClass): Tab
    {
        return Tab::make(__('Live Channels'))
            ->badge($ownerRecord->channels()->where('is_vod', false)->count())
            ->icon('heroicon-m-film');
    }

    public function form(Schema $schema): Schema
    {
        return $schema
            ->components([]);
    }

    public function infolist(Schema $schema): Schema
    {
        return ChannelResource::infolist($schema);
    }

    public function table(Table $table): Table
    {
        $ownerRecord = $this->ownerRecord;

        $groupColumn = SpatieTagsColumn::make('tags')
            ->label(__('Playlist Group'))
            ->type($ownerRecord->uuid)
            ->toggleable()->searchable(query: function (Builder $query, string $search) use ($ownerRecord): Builder {
                return $query->whereHas('tags', function (Builder $query) use ($search, $ownerRecord) {
                    $query->where('tags.type', $ownerRecord->uuid);

                    // Cross-database compatible JSON search
                    $connection = $query->getConnection();
                    $driver = $connection->getDriverName();

                    switch ($driver) {
                        case 'pgsql':
                            // PostgreSQL uses ->> operator for JSON; tags.name is a translatable
                            // JSON object ({"en": "..."}), so the key must be the locale, not "$"
                            $query->whereRaw('LOWER(tags.name->>\'en\') LIKE ?', ['%'.strtolower($search).'%']);
                            break;
                        case 'mysql':
                            // MySQL uses JSON_EXTRACT + JSON_UNQUOTE to read the "en" locale key
                            $query->whereRaw('LOWER(JSON_UNQUOTE(JSON_EXTRACT(tags.name, "$.en"))) LIKE ?', ['%'.strtolower($search).'%']);
                            break;
                        case 'sqlite':
                            // SQLite uses json_extract to read the "en" locale key
                            $query->whereRaw('LOWER(json_extract(tags.name, "$.en")) LIKE ?', ['%'.strtolower($search).'%']);
                            break;
                        default:
                            // Fallback - try to search the JSON as text
                            $query->where(DB::raw('LOWER(CAST(tags.name AS TEXT))'), 'LIKE', '%'.strtolower($search).'%');
                            break;
                    }
                });
            })
            ->sortable(query: function (Builder $query, string $direction) use ($ownerRecord): Builder {
                $connection = $query->getConnection();
                $driver = $connection->getDriverName();

                // Build the ORDER BY clause based on database type
                $orderByClause = match ($driver) {
                    'pgsql' => 'tags.name->>\'en\'',
                    'mysql' => 'JSON_UNQUOTE(JSON_EXTRACT(tags.name, "$.en"))',
                    'sqlite' => 'json_extract(tags.name, "$.en")',
                    default => 'CAST(tags.name AS TEXT)'
                };

                // Order by a correlated subquery rather than joining taggables/tags: one row per
                // item, so no DISTINCT over json columns (which Postgres cannot compare) and no
                // duplicate rows for items carrying more than one tag. The inner orderBy makes the
                // limit(1) pick deterministic when an item carries more than one relevant tag.
                return $query->orderBy(
                    DB::table('taggables')
                        ->join('tags', 'taggables.tag_id', '=', 'tags.id')
                        ->selectRaw($orderByClause)
                        ->whereColumn('taggables.taggable_id', 'channels.id')
                        ->where('taggables.taggable_type', Channel::class)
                        ->where('tags.type', $ownerRecord->uuid)
                        ->orderBy('tags.id')
                        ->limit(1),
                    $direction,
                );
            });
        $defaultColumns = ChannelResource::getTableColumns(showGroup: true, showPlaylist: true);

        // Replace the global editable "channel" column with a custom-playlist pivot channel number column
        foreach ($defaultColumns as $i => $column) {
            if (method_exists($column, 'getName') && $column->getName() === 'channel') {
                $defaultColumns[$i] = TextInputColumn::make('custom_channel_number')
                    ->label(__('Channel'))
                    ->rules(['nullable', 'regex:'.ChannelNumber::PATTERN])
                    ->validationMessages(['regex' => __('Use a whole number, or a sub-channel like 5.1.')])
                    ->placeholder(fn ($record) => (string) $record->resolveChannelNumber())
                    ->getStateUsing(function ($record) {
                        return ChannelNumber::format($record->pivot?->channel_number, $record->pivot?->channel_minor);
                    })
                    ->updateStateUsing(function ($record, $state) use ($ownerRecord): void {
                        $ownerRecord->channels()->updateExistingPivot(
                            $record->id,
                            ChannelNumber::toPivotAttributes($state)
                        );
                    })
                    ->sortable(query: function (Builder $query, string $direction): Builder {
                        return $query->orderBy('channel_custom_playlist.channel_number', $direction)
                            ->orderByRaw('COALESCE(channel_custom_playlist.channel_minor, 0) '.($direction === 'desc' ? 'desc' : 'asc'));
                    });
            }
            if (method_exists($column, 'getName') && $column->getName() === 'sort') {
                $defaultColumns[$i] = TextInputColumn::make('sort')
                    ->label(__('Sort Order'))
                    ->type('number')
                    ->rules(['nullable', 'numeric', 'min:0'])
                    ->placeholder(fn ($record) => (string) $record->sort)
                    ->getStateUsing(function ($record) {
                        return $record->pivot?->sort ?? null;
                    })
                    ->updateStateUsing(function ($record, $state) use ($ownerRecord): void {
                        $ownerRecord->channels()->updateExistingPivot(
                            $record->id,
                            ['sort' => ($state !== '' && $state !== null) ? (float) $state : null]
                        );
                    })
                    ->sortable(query: function (Builder $query, string $direction): Builder {
                        return $query->orderBy('channel_custom_playlist.sort', $direction);
                    });
            }
        }

        // Inject the custom group column after the group column
        array_splice($defaultColumns, 14, 0, [$groupColumn]);

        return $table->persistFiltersInSession()
            ->persistSortInSession()
            ->recordTitleAttribute('title')
            ->filtersTriggerAction(function ($action) {
                return $action->button()->label(__('Filters'));
            })
            ->reorderRecordsTriggerAction(function ($action) {
                return $action->button()->label(__('Sort'));
            })
            ->modifyQueryUsing(function (Builder $query) use ($ownerRecord) {
                $query->with(['tags' => function ($tagQuery) use ($ownerRecord) {
                    $tagQuery->where('type', $ownerRecord->uuid);
                }, 'epgChannel', 'playlist'])
                    ->withCount(['failovers'])
                    ->where('is_vod', false); // Only show live channels
            })
            ->paginated([10, 25, 50, 100])
            ->defaultPaginationPageOption(25)
            ->defaultSort(fn (Builder $query, string $direction): Builder => $query->orderByRaw("COALESCE(channel_custom_playlist.sort, channels.sort) {$direction}"))
            ->reorderable('channel_custom_playlist.sort')
            ->columns($defaultColumns)
            ->filters([
                ...ChannelResource::getTableFilters(showPlaylist: true),
                SelectFilter::make('playlist_group')
                    ->label(__('Custom Group'))
                    ->options(function () use ($ownerRecord) {
                        return $ownerRecord->tags()
                            ->where('type', $ownerRecord->uuid)
                            ->get()
                            ->mapWithKeys(fn ($tag) => [$tag->getAttributeValue('name') => $tag->getAttributeValue('name')])
                            ->toArray();
                    })
                    ->query(function (Builder $query, array $data) use ($ownerRecord): Builder {
                        if (empty($data['values'])) {
                            return $query;
                        }

                        return $query->where(function ($query) use ($data, $ownerRecord) {
                            foreach ($data['values'] as $groupName) {
                                $query->orWhereHas('tags', function ($tagQuery) use ($groupName, $ownerRecord) {
                                    $tagQuery->where('type', $ownerRecord->uuid)
                                        ->where('name->en', $groupName);
                                });
                            }
                        });
                    })
                    ->multiple()
                    ->searchable(),
            ])
            ->headerActions([
                CreateAction::make()
                    ->label(__('Create Custom Channel'))
                    ->schema(ChannelResource::getForm(customPlaylist: $ownerRecord))
                    ->modalHeading(__('New Custom Channel'))
                    ->modalDescription(__('NOTE: Custom channels need to be associated with a Playlist or Custom Playlist.'))
                    ->using(fn (array $data, string $model): Model => ChannelResource::createCustomChannel(
                        data: $data,
                        model: $model,
                    ))
                    ->slideOver(),
                AttachAction::make()
                    // Not the query it's given: that one is DISTINCT, which PostgreSQL refuses on json columns
                    ->recordSelectOptionsQuery(fn (): Builder => Channel::query()->where('channels.user_id', auth()->id()))
                    ->schema(fn (AttachAction $action): array => [
                        $action
                            ->getRecordSelect()
                            ->getSearchResultsUsing(function (string $search) {
                                $searchLower = strtolower($search);
                                $channels = auth()->user()->channels()
                                    ->withoutEagerLoads()
                                    ->with('playlist')
                                    ->where('is_vod', false) // Only live channels
                                    ->where(function ($query) use ($searchLower) {
                                        $query->whereRaw('LOWER(title) LIKE ?', ["%{$searchLower}%"])
                                            ->orWhereRaw('LOWER(title_custom) LIKE ?', ["%{$searchLower}%"])
                                            ->orWhereRaw('LOWER(name) LIKE ?', ["%{$searchLower}%"])
                                            ->orWhereRaw('LOWER(name_custom) LIKE ?', ["%{$searchLower}%"])
                                            ->orWhereRaw('LOWER(stream_id) LIKE ?', ["%{$searchLower}%"])
                                            ->orWhereRaw('LOWER(stream_id_custom) LIKE ?', ["%{$searchLower}%"]);
                                    })
                                    ->limit(50)
                                    ->get();

                                // Create options array
                                $options = [];
                                foreach ($channels as $channel) {
                                    $displayTitle = $channel->title_custom ?: $channel->title;
                                    $playlistName = $channel->getEffectivePlaylist()->name ?? 'Unknown';
                                    $options[$channel->id] = "{$displayTitle} [{$playlistName}]";
                                }

                                return $options;
                            })
                            ->getOptionLabelFromRecordUsing(function ($record) {
                                $displayTitle = $record->title_custom ?: $record->title;
                                $playlistName = $record->getEffectivePlaylist()->name ?? 'Unknown';

                                return "{$displayTitle} [{$playlistName}]";
                            }),
                    ])
                    ->after(function () use ($ownerRecord): void {
                        // Auto-enable proxy if the custom playlist now contains channels from pooled playlists
                        if ($ownerRecord->hasPooledSourcePlaylists() && ! $ownerRecord->enable_proxy) {
                            $ownerRecord->update(['enable_proxy' => true]);

                            Notification::make()
                                ->title(__('Proxy Enabled'))
                                ->body(__('Proxy mode was automatically enabled because this playlist now contains channels from source playlists with Provider Profiles enabled.'))
                                ->info()
                                ->persistent()
                                ->send();
                        }
                    }),

                // Advanced attach when adding pivot values:
                // Tables\Actions\AttachAction::make()->schema(fn(Tables\Actions\AttachAction $action): array => [
                //     $action->getRecordSelect(),
                //     Forms\Components\TextInput::make('title')
                //         ->label(__('Title'))
                //         ->required(),
                // ]),
            ])
            ->recordActions([
                DetachAction::make()
                    ->color('danger')
                    ->button()->hiddenLabel()
                    ->icon('heroicon-o-x-circle')
                    ->action(function (Model $record) use ($ownerRecord): void {
                        $tags = $ownerRecord->groupTags()->get();
                        $record->detachTags($tags);
                        $ownerRecord->channels()->detach($record->id);
                    })
                    ->size('sm'),
                ...ChannelResource::getTableActions(),
            ], position: RecordActionsPosition::BeforeCells)
            ->toolbarActions([
                ...ChannelResource::getTableBulkActions(addToCustom: false, includeRecount: false),
                BulkAction::make('recount_custom')
                    ->label(__('Renumber Channels'))
                    ->icon('heroicon-o-hashtag')
                    ->schema([
                        Forms\Components\TextInput::make('start')
                            ->label(__('Start Number'))
                            ->numeric()
                            ->default(1)
                            ->required(),
                    ])
                    ->action(function (Collection $records, array $data) use ($ownerRecord): void {
                        $start = (int) $data['start'];
                        SortFacade::bulkRecountCustomPlaylistChannels($ownerRecord, $records, $start);
                        SyncPlexDvrJob::dispatchIfConfigured(trigger: 'custom_playlist_recount');
                    })
                    ->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Custom Playlist Channels Renumbered'))
                            ->body(__('The selected channels were renumbered for this custom playlist only.'))
                            ->send();
                    })
                    ->requiresConfirmation()
                    ->modalIcon('heroicon-o-hashtag')
                    ->modalDescription(__('Renumber the selected channels only inside this custom playlist. The original channel numbers will not change.'))
                    ->modalSubmitActionLabel(__('Renumber now')),
                BulkAction::make('sort_alpha_custom')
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
                    ->action(function (Collection $records, array $data) use ($ownerRecord): void {
                        $order = $data['sort'] ?? 'ASC';
                        $column = $data['column'] ?? 'title';
                        SortFacade::bulkSortAlphaCustomPlaylistChannels($ownerRecord, $records, $order, $column);
                    })
                    ->after(function () {
                        Notification::make()
                            ->success()
                            ->title(__('Channels Sorted'))
                            ->body(__('The selected channels have been sorted alphabetically.'))
                            ->send();
                    })
                    ->deselectRecordsAfterCompletion()
                    ->requiresConfirmation()
                    ->modalIcon('heroicon-o-bars-arrow-down')
                    ->modalDescription(__('Sort the selected channels alphabetically? This will update their sort order within this custom playlist.'))
                    ->modalSubmitActionLabel(__('Sort now')),
                BulkAction::make('detach')
                    ->label(__('Detach Selected'))
                    ->fetchSelectedRecords(false)
                    ->action(function (Builder $recordsQuery) use ($ownerRecord): void {
                        DetachItemsFromCustomPlaylist::dispatch(
                            userId: auth()->id(),
                            itemIds: PlaylistService::selectedRecordIds($recordsQuery),
                            customPlaylistId: $ownerRecord->id,
                            type: 'channel',
                        );

                        Notification::make()
                            ->info()
                            ->title(__('Detaching from playlist'))
                            ->body(__('The selected channels are being detached from the custom playlist in the background. You will be notified when complete.'))
                            ->send();
                    })
                    ->color('danger')
                    ->deselectRecordsAfterCompletion()
                    ->requiresConfirmation()
                    ->icon('heroicon-o-x-mark')
                    ->modalIcon('heroicon-o-x-mark')
                    ->modalDescription(__('Detach selected channels from custom playlist'))
                    ->modalSubmitActionLabel(__('Detach Selected')),
                BulkAction::make('add_to_group')
                    ->label(__('Add to custom group'))
                    ->schema([
                        Select::make('group')
                            ->label(__('Select group'))
                            ->native(false)
                            ->options(
                                $ownerRecord->groupTags()->get()
                                    ->map(fn ($name) => [
                                        'id' => $name->getAttributeValue('name'),
                                        'name' => $name->getAttributeValue('name'),
                                    ])->pluck('id', 'name')
                            )
                            ->searchable()
                            ->required(),
                    ])
                    ->fetchSelectedRecords(false)
                    ->action(function (Builder $recordsQuery, array $data) use ($ownerRecord): void {
                        AddItemsToCustomPlaylist::dispatch(
                            userId: auth()->id(),
                            itemIds: PlaylistService::selectedRecordIds($recordsQuery),
                            customPlaylistId: $ownerRecord->id,
                            data: ['mode' => 'select', 'category' => $data['group']],
                            type: 'channel',
                        );

                        Notification::make()
                            ->info()
                            ->title(__('Adding to group'))
                            ->body(__('The selected channels are being added to the custom group in the background. You will be notified when complete.'))
                            ->send();
                    })
                    ->deselectRecordsAfterCompletion()
                    ->requiresConfirmation()
                    ->icon('heroicon-o-squares-plus')
                    ->modalIcon('heroicon-o-squares-plus')
                    ->modalDescription(__('Add to group'))
                    ->modalSubmitActionLabel(__('Yes, add to group')),
            ]);
    }

    public function getTabs(): array
    {
        // Lets group the tabs by Custom Playlist tags
        $ownerRecord = $this->ownerRecord;
        $liveChannelIds = $ownerRecord->channels()->where('is_vod', false)->select('channels.id');
        $tags = $ownerRecord->tags()
            ->where('type', $ownerRecord->uuid)
            ->whereIn('id', function ($query) use ($liveChannelIds) {
                $query->select('tag_id')
                    ->from('taggables')
                    ->where('taggable_type', Channel::class)
                    ->whereIn('taggable_id', $liveChannelIds);
            })
            ->get();
        $tabs = $tags->map(
            fn ($tag) => Tab::make($tag->name)
                ->modifyQueryUsing(fn ($query) => $query->whereHas('tags', function ($tagQuery) use ($tag) {
                    $tagQuery->where('type', $tag->type)
                        ->where('name->en', $tag->name);
                }))
                ->badge($ownerRecord->channels()->where('is_vod', false)->withAnyTags([$tag], $tag->type)->count())
        )->toArray();

        // Add an "All" tab to show all channels
        array_unshift(
            $tabs,
            Tab::make(__('All'))
                ->badge($ownerRecord->channels()->where('is_vod', false)->count())
        );
        array_push(
            $tabs,
            Tab::make(__('Uncategorized'))
                ->modifyQueryUsing(fn ($query) => $query->whereDoesntHave('tags', function ($tagQuery) use ($ownerRecord) {
                    $tagQuery->where('type', $ownerRecord->uuid);
                }))
                ->badge($ownerRecord->channels()->where('is_vod', false)->whereDoesntHave('tags', function ($tagQuery) use ($ownerRecord) {
                    $tagQuery->where('type', $ownerRecord->uuid);
                })->count())
        );

        return $tabs;
    }
}
