<?php

namespace App\Filament\Resources\EpgChannels;

use App\Filament\Actions\AssetPickerAction;
use App\Filament\Concerns\HasCopilotSupport;
use App\Filament\Resources\EpgChannelResource\Pages;
use App\Filament\Resources\EpgChannels\Pages\ListEpgChannels;
use App\Jobs\EpgChannelFindAndReplace;
use App\Jobs\EpgChannelFindAndReplaceReset;
use App\Models\EpgChannel;
use App\Services\DateFormatService;
use App\Traits\HasUserFiltering;
use EslamRedaDiv\FilamentCopilot\Contracts\CopilotResource;
use Filament\Actions\BulkAction;
use Filament\Actions\BulkActionGroup;
use Filament\Actions\EditAction;
use Filament\Forms\Components\Select;
use Filament\Forms\Components\TextInput;
use Filament\Forms\Components\Toggle;
use Filament\Notifications\Notification;
use Filament\Resources\Resource;
use Filament\Schemas\Components\Utilities\Get;
use Filament\Schemas\Schema;
use Filament\Tables;
use Filament\Tables\Columns\ImageColumn;
use Filament\Tables\Columns\TextColumn;
use Filament\Tables\Columns\TextInputColumn;
use Filament\Tables\Enums\RecordActionsPosition;
use Filament\Tables\Filters\SelectFilter;
use Filament\Tables\Table;
use Illuminate\Database\Eloquent\Collection;

class EpgChannelResource extends Resource implements CopilotResource
{
    use HasCopilotSupport;
    use HasUserFiltering;

    protected static ?string $model = EpgChannel::class;

    //    protected static ?string $recordTitleAttribute = 'name';

    public static function getGloballySearchableAttributes(): array
    {
        return ['name', 'display_name'];
    }

    protected static ?string $label = 'EPG Channel';

    protected static ?string $pluralLabel = 'EPG Channels';

    public static function getNavigationGroup(): ?string
    {
        return __('EPG');
    }

    public static function getModelLabel(): string
    {
        return __('EPG Channel');
    }

    public static function getPluralModelLabel(): string
    {
        return __('EPG Channels');
    }

    public static function getNavigationSort(): ?int
    {
        return 5;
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
        return $table
            ->filtersTriggerAction(function ($action) {
                return $action->button()->label(__('Filters'));
            })
            ->deferLoading()
            ->paginated([10, 25, 50, 100])
            ->defaultPaginationPageOption(25)
            ->recordAction(null)
            ->columns([
                ImageColumn::make('logo')
                    ->label(__('Logo'))
                    ->checkFileExistence(false)
                    ->size('inherit')
                    ->extraImgAttributes(fn ($record): array => [
                        'style' => 'height:2.5rem !important; width:auto !important; border-radius:4px;', // Live channel style
                    ])
                    ->getStateUsing(fn ($record) => $record->icon_custom ?? $record->icon)
                    ->toggleable(),
                TextInputColumn::make('display_name_custom')
                    ->label(__('Display Name'))
                    ->rules(['min:0', 'max:255'])
                    ->tooltip(fn ($record) => $record->display_name)
                    ->placeholder(fn ($record) => $record->display_name)
                    ->searchable()
                    ->toggleable(),
                TextInputColumn::make('name_custom')
                    ->label(__('Name'))
                    ->rules(['min:0', 'max:255'])
                    ->tooltip(fn ($record) => $record->name)
                    ->placeholder(fn ($record) => $record->name)
                    ->searchable()
                    ->toggleable(),
                TextColumn::make('lang')
                    ->sortable()
                    ->toggleable()
                    ->searchable(),
                TextColumn::make('channel_id')
                    ->sortable()
                    ->toggleable()
                    ->searchable(),
                // WARNING! Slows table load quite a bit...
                // Tables\Columns\TextColumn::make('programmes_count')
                //     ->label(__('Programs'))
                //     ->counts('programmes')
                //     ->sortable(),
                TextColumn::make('epg.name')
                    ->sortable()
                    ->numeric()
                    ->toggleable()
                    ->sortable(),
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
                SelectFilter::make('epg')
                    ->relationship('epg', 'name', fn ($query) => $query->where('user_id', auth()->id()))
                    ->hidden(fn () => $relationId)
                    ->multiple()
                    ->preload()
                    ->searchable(),
            ])
            ->recordActions([
                EditAction::make()
                    ->slideOver()
                    ->button()
                    ->hiddenLabel(),
            ], position: RecordActionsPosition::BeforeCells)
            ->toolbarActions([
                BulkActionGroup::make([
                    BulkAction::make('find-replace')
                        ->label(__('Find & Replace'))
                        ->schema([
                            Toggle::make('use_regex')
                                ->label(__('Use Regex'))
                                ->live()
                                ->helperText(__('Use regex patterns to find and replace. If disabled, will use direct string comparison.'))
                                ->default(true),
                            Select::make('column')
                                ->label(__('Column to modify'))
                                ->options([
                                    'icon' => 'Channel Icon',
                                    'name' => 'Channel Name',
                                    'display_name' => 'Display Name',
                                ])
                                ->default('icon')
                                ->required()
                                ->columnSpan(1),
                            TextInput::make('find_replace')
                                ->label(fn (Get $get) => ! $get('use_regex') ? 'String to replace' : 'Pattern to replace')
                                ->required()
                                ->placeholder(
                                    fn (Get $get) => $get('use_regex')
                                        ? '^(US- |UK- |CA- )'
                                        : 'US -'
                                )->helperText(
                                    fn (Get $get) => ! $get('use_regex')
                                        ? 'This is the string you want to find and replace.'
                                        : 'This is the regex pattern you want to find. Make sure to use valid regex syntax.'
                                ),
                            TextInput::make('replace_with')
                                ->label(__('Replace with (optional)'))
                                ->placeholder(__('Leave empty to remove')),

                        ])
                        ->action(function (Collection $records, array $data): void {
                            app('Illuminate\Contracts\Bus\Dispatcher')
                                ->dispatch(new EpgChannelFindAndReplace(
                                    user_id: auth()->id(), // The ID of the user who owns the content
                                    use_regex: $data['use_regex'] ?? true,
                                    column: $data['column'] ?? 'title',
                                    find_replace: $data['find_replace'] ?? null,
                                    replace_with: $data['replace_with'] ?? '',
                                    channels: $records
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
                        ->modalDescription(__('Select what you would like to find and replace in the selected epg channels.'))
                        ->modalSubmitActionLabel(__('Replace now')),
                    BulkAction::make('find-replace-reset')
                        ->label(__('Undo Find & Replace'))
                        ->schema([
                            Select::make('column')
                                ->label(__('Column to reset'))
                                ->options([
                                    'icon' => 'Channel Icon',
                                    'name' => 'Channel Name',
                                    'display_name' => 'Display Name',
                                ])
                                ->default('icon')
                                ->required()
                                ->columnSpan(1),
                        ])
                        ->action(function (Collection $records, array $data): void {
                            app('Illuminate\Contracts\Bus\Dispatcher')
                                ->dispatch(new EpgChannelFindAndReplaceReset(
                                    user_id: auth()->id(), // The ID of the user who owns the content
                                    column: $data['column'] ?? 'title',
                                    channels: $records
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
                        ->modalDescription(__('Reset Find & Replace results back to epg defaults for the selected epg channels. This will remove any custom values set in the selected column.'))
                        ->modalSubmitActionLabel(__('Reset now')),
                ]),
            ]);
    }

    public static function getRelations(): array
    {
        return [
            //
        ];
    }

    public static function getPages(): array
    {
        return [
            'index' => ListEpgChannels::route('/'),
            // 'create' => Pages\CreateEpgChannel::route('/create'),
            // 'edit' => Pages\EditEpgChannel::route('/{record}/edit'),
        ];
    }

    public static function getForm(): array
    {
        return [
            TextInput::make('icon_custom')
                ->label(__('Icon'))
                ->columnSpan(1)
                ->prefixIcon('heroicon-m-globe-alt')
                ->placeholder(fn ($record) => $record?->icon)
                ->helperText(__('Leave empty to use provider icon.'))
                ->type('url')
                ->suffixActions([
                    AssetPickerAction::upload('icon_custom'),
                    AssetPickerAction::browse('icon_custom'),
                ]),
            TextInput::make('display_name_custom')
                ->label(__('Display Name'))
                ->columnSpan(1)
                ->placeholder(fn ($record) => $record?->display_name)
                ->helperText(__('Leave empty to use provider display name.')),
            TextInput::make('name_custom')
                ->label(__('Name'))
                ->columnSpan(2)
                ->placeholder(fn ($record) => $record?->name)
                ->helperText(__('Leave empty to use provider name.')),
        ];
    }
}
