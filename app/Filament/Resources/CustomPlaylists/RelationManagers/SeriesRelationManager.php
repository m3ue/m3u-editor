<?php

namespace App\Filament\Resources\CustomPlaylists\RelationManagers;

use App\Filament\Resources\CustomPlaylists\RelationManagers\Concerns\AuthorizesItemCells;
use App\Filament\Resources\CustomPlaylists\RelationManagers\Concerns\ReordersCustomPlaylistPivotSort;
use App\Filament\Resources\Series\SeriesResource;
use App\Jobs\AddItemsToCustomPlaylist;
use App\Jobs\DetachItemsFromCustomPlaylist;
use App\Models\Series;
use App\Services\PlaylistService;
use App\Traits\AppliesTmdbSelection;
use Filament\Actions\AttachAction;
use Filament\Actions\BulkAction;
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
use Illuminate\Database\Eloquent\Model;
use Illuminate\Support\Facades\DB;

class SeriesRelationManager extends RelationManager
{
    use AppliesTmdbSelection;
    use AuthorizesItemCells;
    use ReordersCustomPlaylistPivotSort;

    protected static string $relationship = 'series';

    public function isReadOnly(): bool
    {
        return false;
    }

    public static function getTabComponent(Model $ownerRecord, string $pageClass): Tab
    {
        return Tab::make(__('Series'))
            ->badge($ownerRecord->series()->count())
            ->icon('heroicon-m-video-camera');
    }

    public function form(Schema $schema): Schema
    {
        return $schema
            ->components([]);
    }

    public function infolist(Schema $schema): Schema
    {
        return SeriesResource::infolist($schema);
    }

    public function table(Table $table): Table
    {
        $ownerRecord = $this->ownerRecord;

        $groupColumn = SpatieTagsColumn::make('tags')
            ->label(__('Playlist Category'))
            ->type($ownerRecord->uuid.'-category')
            ->toggleable()->searchable(query: function (Builder $query, string $search) use ($ownerRecord): Builder {
                return $query->whereHas('tags', function (Builder $query) use ($search, $ownerRecord) {
                    $query->where('tags.type', $ownerRecord->uuid.'-category');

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
                        ->whereColumn('taggables.taggable_id', 'series.id')
                        ->where('taggables.taggable_type', Series::class)
                        ->where('tags.type', $ownerRecord->uuid.'-category')
                        ->orderBy('tags.id')
                        ->limit(1),
                    $direction,
                );
            });
        $defaultColumns = SeriesResource::getTableColumns(showCategory: true, showPlaylist: true);

        // Replace the global sort column with a pivot-aware version
        foreach ($defaultColumns as $i => $column) {
            if (method_exists($column, 'getName') && $column->getName() === 'sort') {
                $defaultColumns[$i] = TextInputColumn::make('sort')
                    ->label(__('Sort Order'))
                    ->type('number')
                    ->rules(['nullable', 'numeric', 'min:0'])
                    ->placeholder(fn ($record) => (string) $record->sort)
                    ->getStateUsing(fn ($record) => $record->pivot?->sort ?? null)
                    ->updateStateUsing(function ($record, $state) use ($ownerRecord): void {
                        $ownerRecord->series()->updateExistingPivot(
                            $record->id,
                            ['sort' => ($state !== '' && $state !== null) ? (float) $state : null]
                        );
                    })
                    ->sortable(query: function (Builder $query, string $direction): Builder {
                        return $query->orderBy('series_custom_playlist.sort', $direction);
                    });
            }
        }

        // Inject the custom category column after the group column
        array_splice($defaultColumns, 10, 0, [$groupColumn]);

        return $table->persistFiltersInSession()
            ->persistSortInSession()
            ->recordTitleAttribute('name')
            ->filtersTriggerAction(function ($action) {
                return $action->button()->label(__('Filters'));
            })
            ->reorderRecordsTriggerAction(function ($action) {
                return $action->button()->label(__('Sort'));
            })
            ->paginated([10, 25, 50, 100])
            ->defaultPaginationPageOption(25)
            ->defaultSort(fn (Builder $query, string $direction): Builder => $query->orderByRaw(
                'COALESCE(series_custom_playlist.sort, series.sort) '.($direction === 'desc' ? 'desc' : 'asc')
            ))
            ->reorderable('series_custom_playlist.sort')
            ->columns($defaultColumns)
            ->filters([
                ...SeriesResource::getTableFilters(showPlaylist: true),
                SelectFilter::make('playlist_category')
                    ->label(__('Custom Category'))
                    ->options(function () use ($ownerRecord) {
                        return $ownerRecord->tags()
                            ->where('type', $ownerRecord->uuid.'-category')
                            ->get()
                            ->mapWithKeys(fn ($tag) => [$tag->getAttributeValue('name') => $tag->getAttributeValue('name')])
                            ->toArray();
                    })
                    ->query(function (Builder $query, array $data) use ($ownerRecord): Builder {
                        if (empty($data['values'])) {
                            return $query;
                        }

                        return $query->where(function ($query) use ($data, $ownerRecord) {
                            foreach ($data['values'] as $categoryName) {
                                $query->orWhereHas('tags', function ($tagQuery) use ($categoryName, $ownerRecord) {
                                    $tagQuery->where('type', $ownerRecord->uuid.'-category')
                                        ->where('name->en', $categoryName);
                                });
                            }
                        });
                    })
                    ->multiple()
                    ->searchable(),
            ])
            ->headerActions([
                AttachAction::make()
                    // Not the query it's given: that one is DISTINCT, which PostgreSQL refuses on json columns
                    ->recordSelectOptionsQuery(fn (): Builder => Series::query()->where('series.user_id', auth()->id()))
                    ->schema(fn (AttachAction $action): array => [
                        $action
                            ->getRecordSelect()
                            ->getSearchResultsUsing(function (string $search) {
                                $searchLower = strtolower($search);
                                $series = auth()->user()->series()
                                    ->withoutEagerLoads()
                                    ->with('playlist')
                                    ->where(function ($query) use ($searchLower) {
                                        $query->whereRaw('LOWER(series.name) LIKE ?', ["%{$searchLower}%"])
                                            ->orWhereRaw('LOWER(series.cast) LIKE ?', ["%{$searchLower}%"])
                                            ->orWhereRaw('LOWER(series.plot) LIKE ?', ["%{$searchLower}%"])
                                            ->orWhereRaw('LOWER(series.genre) LIKE ?', ["%{$searchLower}%"]);
                                    })
                                    ->limit(50)
                                    ->get();

                                // Create options array
                                $options = [];
                                foreach ($series as $seriesItem) {
                                    $displayTitle = $seriesItem->name;
                                    $playlistName = $seriesItem->playlist->name ?? 'Unknown';
                                    $options[$seriesItem->id] = "{$displayTitle} [{$playlistName}]";
                                }

                                return $options;
                            })
                            ->getOptionLabelFromRecordUsing(function ($record) {
                                $displayTitle = $record->title_custom ?: $record->title;
                                $playlistName = $record->getEffectivePlaylist()->name ?? 'Unknown';

                                return "{$displayTitle} [{$playlistName}]";
                            }),
                    ]),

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
                        $tags = $ownerRecord->categoryTags()->get();
                        $record->detachTags($tags);
                        $ownerRecord->series()->detach($record->id);
                    })
                    ->size('sm'),
                ...SeriesResource::getTableActions(),
            ], position: RecordActionsPosition::BeforeCells)
            ->toolbarActions([
                ...SeriesResource::getTableBulkActions(addToCustom: false),
                BulkAction::make('detach')
                    ->label(__('Detach Selected'))
                    ->fetchSelectedRecords(false)
                    ->action(function (Builder $recordsQuery) use ($ownerRecord): void {
                        DetachItemsFromCustomPlaylist::dispatch(
                            userId: auth()->id(),
                            itemIds: PlaylistService::selectedRecordIds($recordsQuery),
                            customPlaylistId: $ownerRecord->id,
                            type: 'series',
                        );

                        Notification::make()
                            ->info()
                            ->title(__('Detaching from playlist'))
                            ->body(__('The selected series are being detached from the custom playlist in the background. You will be notified when complete.'))
                            ->send();
                    })
                    ->color('danger')
                    ->deselectRecordsAfterCompletion()
                    ->requiresConfirmation()
                    ->icon('heroicon-o-x-mark')
                    ->modalIcon('heroicon-o-x-mark')
                    ->modalDescription(__('Detach selected series from custom playlist'))
                    ->modalSubmitActionLabel(__('Detach Selected')),
                BulkAction::make('add_to_category')
                    ->label(__('Add to custom category'))
                    ->schema([
                        Select::make('category')
                            ->label(__('Select category'))
                            ->native(false)
                            ->options(
                                $ownerRecord->categoryTags()->get()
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
                            data: ['mode' => 'select', 'category' => $data['category']],
                            type: 'series',
                        );

                        Notification::make()
                            ->info()
                            ->title(__('Adding to category'))
                            ->body(__('The selected series are being added to the custom category in the background. You will be notified when complete.'))
                            ->send();
                    })
                    ->deselectRecordsAfterCompletion()
                    ->requiresConfirmation()
                    ->icon('heroicon-o-squares-plus')
                    ->modalIcon('heroicon-o-squares-plus')
                    ->modalDescription(__('Add to category'))
                    ->modalSubmitActionLabel(__('Yes, add to category')),
            ]);
    }

    public function getTabs(): array
    {
        // Lets group the tabs by Custom Playlist tags
        $ownerRecord = $this->ownerRecord;
        $tags = $ownerRecord->tags()->where('type', $ownerRecord->uuid.'-category')->get();
        $tabs = $tags->map(
            fn ($tag) => Tab::make($tag->name)
                ->modifyQueryUsing(fn ($query) => $query->whereHas('tags', function ($tagQuery) use ($tag) {
                    $tagQuery->where('type', $tag->type)
                        ->where('name->en', $tag->name);
                }))
                ->badge($ownerRecord->series()->withAnyTags([$tag], $tag->type)->count())
        )->toArray();

        // Add an "All" tab to show all series
        array_unshift(
            $tabs,
            Tab::make(__('All'))
                ->badge($ownerRecord->series()->count())
        );
        array_push(
            $tabs,
            Tab::make(__('Uncategorized'))
                ->modifyQueryUsing(fn ($query) => $query->whereDoesntHave('tags', function ($tagQuery) use ($ownerRecord) {
                    $tagQuery->where('type', $ownerRecord->uuid);
                }))
                ->badge($ownerRecord->series()->whereDoesntHave('tags', function ($tagQuery) use ($ownerRecord) {
                    $tagQuery->where('type', $ownerRecord->uuid.'-category');
                })->count())
        );

        return $tabs;
    }
}
