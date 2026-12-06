<?php

namespace App\Filament\Resources\ChannelScrubbers\Pages;

use App\Filament\Resources\ChannelScrubbers\ChannelScrubberResource;
use App\Models\ChannelScrubber;
use Filament\Actions\Action;
use Filament\Actions\DeleteAction;
use Filament\Actions\EditAction;
use Filament\Infolists;
use Filament\Resources\Pages\ViewRecord;
use Filament\Schemas\Components\Section;
use Filament\Schemas\Schema;
use Illuminate\Contracts\Support\Htmlable;

class ViewChannelScrubber extends ViewRecord
{
    protected static string $resource = ChannelScrubberResource::class;

    public function getTitle(): string|Htmlable
    {
        return $this->record->name;
    }

    protected function getHeaderActions(): array
    {
        return [
            EditAction::make(),
            Action::make('resetRecoveryChannels')
                ->label(__('resources.scrubber.reset_recovery'))
                ->modalDescription(__('resources.scrubber.reset_recovery_help'))
                ->requiresConfirmation()
                ->visible(fn (ChannelScrubber $record): bool => $record->scan_in_use)
                ->disabled(fn (ChannelScrubber $record): bool => $record->processing)
                ->action(function (ChannelScrubber $record): void {
                    abort_if($record->fresh()->processing, 409);
                    $record->recoveryChannels()->detach();
                }),
            DeleteAction::make(),
        ];
    }

    public function infolist(Schema $schema): Schema
    {
        return $schema->components([
            Section::make(__('Scrubber Details'))
                ->columns(4)
                ->compact()
                ->collapsed(true)
                ->schema([
                    Infolists\Components\TextEntry::make('name'),
                    Infolists\Components\TextEntry::make('status')
                        ->badge()
                        ->color(fn ($state) => $state->getColor()),
                    Infolists\Components\TextEntry::make('check_method')
                        ->label(__('Check Method'))
                        ->formatStateUsing(fn (string $state): string => strtoupper($state))
                        ->badge()
                        ->color(fn (string $state): string => $state === 'ffprobe' ? 'warning' : 'info'),
                    Infolists\Components\TextEntry::make('dead_count')
                        ->label(__('Last Dead Links'))
                        ->badge()
                        ->color(fn ($state) => $state > 0 ? 'danger' : 'success'),
                    Infolists\Components\TextEntry::make('channel_count')
                        ->label(__('Last Channels Checked')),
                    Infolists\Components\IconEntry::make('include_vod')
                        ->label(__('Includes VOD'))
                        ->boolean(),
                    Infolists\Components\IconEntry::make('scan_all')
                        ->label(__('Scans All Channels'))
                        ->visible(fn (ChannelScrubber $record): bool => ! $record->scan_in_use)
                        ->boolean(),
                    Infolists\Components\IconEntry::make('scan_in_use')
                        ->label(__('resources.scrubber.scan_in_use'))
                        ->boolean(),
                    Infolists\Components\IconEntry::make('recurring')
                        ->label(__('Recurring'))
                        ->boolean(),
                    Infolists\Components\TextEntry::make('sync_time')
                        ->label(__('Last Runtime'))
                        ->formatStateUsing(fn ($state): string => $state ? gmdate('H:i:s', (int) $state) : '-'),
                    Infolists\Components\TextEntry::make('last_run_at')
                        ->label(__('Last Ran'))
                        ->since(),
                ]),
        ]);
    }
}
