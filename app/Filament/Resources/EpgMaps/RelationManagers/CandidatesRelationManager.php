<?php

namespace App\Filament\Resources\EpgMaps\RelationManagers;

use App\Enums\EpgMapCandidateStatus;
use App\Models\EpgChannel;
use App\Models\EpgMapCandidate;
use App\Panel\EpgMaps\ApplyEpgMapCandidates;
use App\Panel\EpgMaps\ChangeEpgMapCandidate;
use App\Panel\EpgMaps\SkipEpgMapCandidates;
use Filament\Actions\Action;
use Filament\Actions\BulkAction;
use Filament\Actions\BulkActionGroup;
use Filament\Actions\DeleteBulkAction;
use Filament\Forms\Components\Radio;
use Filament\Forms\Components\Select;
use Filament\Notifications\Notification;
use Filament\Resources\RelationManagers\RelationManager;
use Filament\Schemas\Components\Section;
use Filament\Schemas\Components\Tabs\Tab;
use Filament\Schemas\Components\Utilities\Set;
use Filament\Support\Enums\Width;
use Filament\Tables\Columns\IconColumn;
use Filament\Tables\Columns\TextColumn;
use Filament\Tables\Enums\RecordActionsPosition;
use Filament\Tables\Filters\TernaryFilter;
use Filament\Tables\Table;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Database\Eloquent\Model;

class CandidatesRelationManager extends RelationManager
{
    protected static string $relationship = 'candidates';

    protected static ?string $title = 'Review Candidates';

    protected static bool $isBadgeDeferred = true;

    public function isReadOnly(): bool
    {
        return false;
    }

    public static function getBadge(Model $ownerRecord, string $pageClass): ?string
    {
        return (string) $ownerRecord->candidates()->count();
    }

    public function getTabs(): array
    {
        $tabs = [];

        // Pending first — it's the default landing tab for reviewers and the
        // most actionable state. The remainder follow the enum's declared
        // order (Applied → Skipped → Stale), with an "All" tab last.
        foreach (EpgMapCandidateStatus::cases() as $status) {
            $tabs[$status->value] = Tab::make($status->getLabel())
                ->badge(fn () => $this->ownerRecord->candidates()->where('status', $status)->count())
                ->query(fn (Builder $query) => $query->where('status', $status));
        }

        $tabs['pending']?->icon('heroicon-s-clock');
        $tabs['stale']?->icon('heroicon-s-exclamation-triangle');
        $tabs['applied']?->icon('heroicon-s-check-circle');
        $tabs['skipped']?->icon('heroicon-s-minus-circle');

        $tabs['all'] = Tab::make(__('All'))
            ->badge(fn () => $this->ownerRecord->candidates()->count())
            ->icon('heroicon-s-squares-2x2');

        return $tabs;
    }

    public function table(Table $table): Table
    {
        return $table
            ->heading(__('Candidate review'))
            ->description(__('Built from EPG candidates for unresolved channels in this map. Use bulk actions to confirm the top match for many rows at once, or change the candidate for a single channel.'))
            ->deferLoading()
            ->defaultSort('top_confidence', 'desc')
            ->filtersTriggerAction(function ($action) {
                return $action->button()->label(__('Filters'));
            })
            ->defaultPaginationPageOption(25)
            ->paginated([10, 25, 50, 100, 200])
            ->columns([
                TextColumn::make('original_name')
                    ->label(__('Channel'))
                    ->description(fn (EpgMapCandidate $record): ?string => $record->normalized_name ?: null)
                    ->searchable()
                    ->sortable(),
                TextColumn::make('top_matched_value')
                    ->label(__('Matched EPG value'))
                    ->description(fn (EpgMapCandidate $record): ?string => $record->top_normalized_value ?: null)
                    ->searchable()
                    ->toggleable(),
                TextColumn::make('top_confidence')
                    ->label(__('Confidence'))
                    ->badge()
                    ->color(fn (EpgMapCandidate $record): string => match (true) {
                        $record->top_confidence >= 80 => 'success',
                        $record->top_confidence >= 60 => 'warning',
                        default => 'gray',
                    })
                    ->formatStateUsing(fn (EpgMapCandidate $record): string => "{$record->top_confidence}%")
                    ->sortable(),
                TextColumn::make('top_reason')
                    ->label(__('Reason'))
                    ->toggleable(),
                IconColumn::make('is_exact')
                    ->label(__('Exact'))
                    ->boolean()
                    ->toggleable(),
                IconColumn::make('automatic_match')
                    ->label(__('Auto match'))
                    ->boolean()
                    ->toggleable(),
                TextColumn::make('alternatives')
                    ->label(__('Alternatives'))
                    ->state(fn (EpgMapCandidate $record): int => count($record->alternatives ?? []))
                    ->badge()
                    ->color('gray'),
                TextColumn::make('status')
                    ->label(__('Status'))
                    ->badge()
                    ->color(fn (EpgMapCandidateStatus $state): string => $state->getColor())
                    ->formatStateUsing(fn (EpgMapCandidateStatus $state): string => $state->getLabel())
                    ->sortable(),
                TextColumn::make('applied_at')
                    ->label(__('Applied'))
                    ->dateTime()
                    ->since()
                    ->toggleable(),
            ])
            ->recordActions([
                Action::make('apply')
                    ->label(__('Apply'))
                    ->icon('heroicon-s-check')
                    ->button()
                    ->requiresConfirmation()
                    ->modalDescription(fn (EpgMapCandidate $record): string => __('Set :channel to :epg?', [
                        'channel' => $record->original_name,
                        'epg' => $record->top_matched_value ?: $record->epgChannel?->display_name ?: $record->epgChannel?->name ?: __('the matched EPG channel'),
                    ]))
                    ->visible(fn (EpgMapCandidate $record): bool => $record->epg_channel_id !== null
                        && $record->status === EpgMapCandidateStatus::Pending
                        && static::canReview($record))
                    ->action(fn (EpgMapCandidate $record) => static::applyCandidate($record)),
                Action::make('changeCandidate')
                    ->label(__('Change'))
                    ->icon('heroicon-s-arrow-path')
                    ->button()
                    ->color('gray')
                    ->modalWidth(Width::TwoExtraLarge)
                    ->modalHeading(fn (EpgMapCandidate $record): string => $record->original_name)
                    ->modalSubmitActionLabel(__('Apply selected candidate'))
                    ->schema(fn (EpgMapCandidate $record): array => static::alternativeSchema($record))
                    ->visible(fn (EpgMapCandidate $record): bool => $record->epg_channel_id !== null
                        && count($record->alternatives ?? []) > 0
                        && $record->status === EpgMapCandidateStatus::Pending
                        && static::canReview($record))
                    ->action(function (array $data, EpgMapCandidate $record): void {
                        $isManual = filled($data['manual_epg_channel_id'] ?? null);
                        $epgChannelId = $isManual
                            ? (int) $data['manual_epg_channel_id']
                            : (int) ($data['epg_channel_id'] ?? 0);
                        static::applyAlternative($record, $epgChannelId, $isManual);
                    }),
                Action::make('skip')
                    ->label(__('Skip'))
                    ->icon('heroicon-s-x-mark')
                    ->color('gray')
                    ->requiresConfirmation()
                    ->modalDescription(fn (EpgMapCandidate $record): string => __('Mark :channel as skipped? You can build candidates again later if needed.', [
                        'channel' => $record->original_name,
                    ]))
                    ->visible(fn (EpgMapCandidate $record): bool => $record->status === EpgMapCandidateStatus::Pending
                        && static::canReview($record))
                    ->action(fn (EpgMapCandidate $record) => SkipEpgMapCandidates::run(['map' => $record->epg_map_id, 'ids' => [$record->getKey()]])),
            ], position: RecordActionsPosition::BeforeColumns)
            ->toolbarActions([
                BulkActionGroup::make([
                    BulkAction::make('applyTop')
                        ->label(__('Apply top candidate'))
                        ->icon('heroicon-s-check')
                        ->requiresConfirmation()
                        ->modalDescription(__('Apply the top-ranked EPG channel to every selected channel. Existing mappings are never overwritten.'))
                        ->visible(fn (): bool => static::ownerMatchesAuth($this->ownerRecord))
                        ->action(fn (Collection $records) => $this->applyMany($records)),
                    BulkAction::make('skip')
                        ->label(__('Mark as skipped'))
                        ->icon('heroicon-s-x-mark')
                        ->color('gray')
                        ->requiresConfirmation()
                        ->visible(fn (): bool => static::ownerMatchesAuth($this->ownerRecord))
                        ->action(fn (Collection $records) => $this->skipMany($records)),
                    DeleteBulkAction::make()
                        ->visible(fn (): bool => static::ownerMatchesAuth($this->ownerRecord)),
                ]),
            ])
            ->filters([
                TernaryFilter::make('automatic_match')
                    ->label(__('Automatic match')),
                TernaryFilter::make('is_exact')
                    ->label(__('Exact normalized')),
                TernaryFilter::make('has_alternatives')
                    ->label(__('Has alternatives'))
                    ->placeholder(__('Any'))
                    ->trueLabel(__('Yes'))
                    ->falseLabel(__('No'))
                    ->query(fn (Builder $query, mixed $state): Builder => match ($state) {
                        true => $query->whereNotNull('alternatives'),
                        false => $query->whereNull('alternatives'),
                        default => $query,
                    }),
            ]);
    }

    protected static function ownerMatchesAuth($ownerRecord): bool
    {
        return $ownerRecord !== null
            && $ownerRecord->user_id === auth()->id()
            && $ownerRecord->epg?->user_id === auth()->id()
            && $ownerRecord->playlist_id !== null;
    }

    protected static function canReview(EpgMapCandidate $record): bool
    {
        $map = $record->epgMap;

        return $map !== null
            && $map->user_id === auth()->id()
            && $map->epg?->user_id === auth()->id()
            && $map->playlist_id !== null;
    }

    /** @return array<int, mixed> */
    protected static function alternativeSchema(EpgMapCandidate $record): array
    {
        $topRow = [
            'epg_channel_id' => $record->epg_channel_id,
            'display_name' => $record->top_matched_value,
            'confidence' => $record->top_confidence,
            'reason' => $record->top_reason,
            'normalized_value' => $record->top_normalized_value,
        ];

        $allCandidates = collect([$topRow, ...($record->alternatives ?? [])])
            ->filter(fn (array $c): bool => $c['epg_channel_id'] !== null);

        $options = $allCandidates->mapWithKeys(fn (array $candidate): array => [
            $candidate['epg_channel_id'] => __(':name - :confidence% - :reason', [
                'name' => $candidate['display_name'] ?: __('(no name)'),
                'confidence' => $candidate['confidence'],
                'reason' => $candidate['reason'],
            ]),
        ])->all();

        $epgId = $record->epgMap?->epg_id;

        return [
            Section::make(__('Suggested Matches'))
                ->compact()
                ->schema([
                    Radio::make('epg_channel_id')
                        ->hiddenLabel()
                        ->options($options)
                        ->default($record->epg_channel_id)
                        ->live()
                        ->afterStateUpdated(fn (Set $set) => $set('manual_epg_channel_id', null)),
                ]),
            Section::make(__('Manual Override'))
                ->compact()
                ->description(__('Search the EPG source directly. Selecting a channel here clears the suggestion above.'))
                ->schema([
                    Select::make('manual_epg_channel_id')
                        ->label(__('EPG Channel'))
                        ->placeholder(__('Search by name, display name, or channel ID…'))
                        ->searchable()
                        ->live()
                        ->afterStateUpdated(fn (Set $set) => $set('epg_channel_id', null))
                        ->getSearchResultsUsing(function (string $search) use ($epgId): array {
                            $searchLower = strtolower($search);

                            return EpgChannel::query()
                                ->where('user_id', auth()->id())
                                ->when($epgId, fn ($q) => $q->where('epg_id', $epgId))
                                ->where(function ($query) use ($searchLower): void {
                                    $query->whereRaw('LOWER(name) LIKE ?', ["%{$searchLower}%"])
                                        ->orWhereRaw('LOWER(display_name) LIKE ?', ["%{$searchLower}%"])
                                        ->orWhereRaw('LOWER(channel_id) LIKE ?', ["%{$searchLower}%"]);
                                })
                                ->limit(50)
                                ->get()
                                ->mapWithKeys(fn (EpgChannel $channel): array => [
                                    $channel->getKey() => $channel->name.' ['.($channel->epg?->name ?? 'Unknown').']',
                                ])
                                ->all();
                        })
                        ->getOptionLabelUsing(function (mixed $value): ?string {
                            $channel = EpgChannel::with('epg')->find($value);

                            return $channel ? $channel->name.' ['.($channel->epg?->name ?? 'Unknown').']' : null;
                        }),
                ]),
        ];
    }

    protected static function applyCandidate(EpgMapCandidate $record): void
    {
        if (! static::canReview($record) || $record->epg_channel_id === null) {
            return;
        }

        ApplyEpgMapCandidates::run(['map' => $record->epg_map_id, 'ids' => [$record->getKey()]]);

        Notification::make()
            ->success()
            ->title(__('Mapping applied'))
            ->body(__(':channel mapped.', ['channel' => $record->original_name]))
            ->send();
    }

    /**
     * @param  Collection<int, EpgMapCandidate>  $records
     */
    protected function applyMany(Collection $records): void
    {
        $applied = ApplyEpgMapCandidates::run(['map' => $this->ownerRecord->getKey(), 'ids' => $records->modelKeys()])['applied'];
        if ($applied === 0) {
            Notification::make()
                ->warning()
                ->title(__('Nothing to apply'))
                ->body(__('Only pending rows with a top candidate are eligible.'))
                ->send();

            return;
        }

        Notification::make()
            ->success()
            ->title(trans_choice(':count mapping applied.|:count mappings applied.', $applied, ['count' => $applied]))
            ->send();
    }

    protected static function applyAlternative(EpgMapCandidate $record, int $epgChannelId, bool $isManual = false): void
    {
        if (! static::canReview($record) || $epgChannelId <= 0) {
            return;
        }

        $status = ChangeEpgMapCandidate::run([
            'map' => $record->epg_map_id,
            'candidate' => $record->getKey(),
            'epg_channel_id' => $epgChannelId,
            'manual' => $isManual,
        ])['status'];

        match ($status) {
            'invalid_selection' => Notification::make()
                ->danger()
                ->title(__('Invalid selection'))
                ->body(__('That EPG channel could not be found.'))
                ->send(),
            'invalid_candidate' => Notification::make()
                ->danger()
                ->title(__('Invalid candidate'))
                ->body(__('That EPG channel is not part of this candidate review row.'))
                ->send(),
            default => Notification::make()
                ->success()
                ->title(__('Mapping applied'))
                ->body(__(':channel mapped.', ['channel' => $record->original_name]))
                ->send(),
        };
    }

    /**
     * @param  Collection<int, EpgMapCandidate>  $records
     */
    protected function skipMany(Collection $records): void
    {
        $skipped = SkipEpgMapCandidates::run(['map' => $this->ownerRecord->getKey(), 'ids' => $records->modelKeys()])['skipped'];
        if ($skipped === 0) {
            return;
        }

        Notification::make()
            ->success()
            ->title(trans_choice(':count row marked skipped.|:count rows marked skipped.', $skipped, ['count' => $skipped]))
            ->send();
    }
}
