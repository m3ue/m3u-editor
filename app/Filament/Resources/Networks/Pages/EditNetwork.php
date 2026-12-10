<?php

namespace App\Filament\Resources\Networks\Pages;

use App\Filament\Resources\Networks\NetworkResource;
use App\Filament\Resources\Playlists\PlaylistResource;
use App\Models\Network;
use App\Panel\Networks\GenerateNetworkSchedules;
use App\Services\RustWorker;
use Filament\Actions\Action;
use Filament\Actions\ActionGroup;
use Filament\Actions\DeleteAction;
use Filament\Notifications\Notification;
use Filament\Resources\Pages\EditRecord;

class EditNetwork extends EditRecord
{
    protected static string $resource = NetworkResource::class;

    protected function getHeaderActions(): array
    {
        return [
            Action::make('startBroadcast')
                ->label(__('Start Broadcast'))
                ->tooltip(__('Start continuous HLS broadcasting'))
                ->icon('heroicon-s-play')
                ->color('success')
                ->hiddenLabel()
                ->requiresConfirmation()
                ->modalHeading(__('Start Broadcasting'))
                ->modalDescription(function (Network $record): string {
                    $base = 'Start continuous HLS broadcasting for this network. The stream will be available at the network\'s HLS URL.';

                    if ($record->broadcast_schedule_enabled && $record->broadcast_scheduled_start && now()->lt($record->broadcast_scheduled_start)) {
                        return $base."\n\nNote: Broadcast is scheduled to start at ".$record->broadcast_scheduled_start->format('M j, Y H:i:s').' ('.$record->broadcast_scheduled_start->diffForHumans().')';
                    }

                    return $base;
                })
                ->visible(fn (Network $record): bool => $record->broadcast_enabled && ! $record->isBroadcasting())
                ->disabled(fn (Network $record): bool => $record->network_playlist_id === null || $record->programmes()->count() === 0)
                ->tooltip(function (Network $record): ?string {
                    if ($record->network_playlist_id === null) {
                        return 'Assign to a playlist first';
                    }
                    if ($record->programmes()->count() === 0) {
                        return 'Generate schedule first';
                    }

                    return null;
                })
                ->action(function (Network $record) {
                    // Mark as requested so worker will start it when time comes
                    $record->update(['broadcast_requested' => true]);

                    if ($record->broadcast_schedule_enabled && $record->broadcast_scheduled_start && now()->lt($record->broadcast_scheduled_start)) {
                        Notification::make()
                            ->info()
                            ->title(__('Broadcast Scheduled'))
                            ->body("Broadcast will start at {$record->broadcast_scheduled_start->format('M j, Y H:i:s')} ({$record->broadcast_scheduled_start->diffForHumans()})")
                            ->send();
                    } else {
                        // The worker starts it and notifies the owner how it went
                        app(RustWorker::class)->controlNetworkBroadcast($record, 'start_now', notify: true);

                        Notification::make()
                            ->info()
                            ->title(__('Starting Broadcast'))
                            ->body(__('The broadcast for :name is starting. You will be notified when it is on air or if it fails to start.', ['name' => $record->name]))
                            ->send();
                    }
                }),

            Action::make('stopBroadcast')
                ->label(__('Stop Broadcast'))
                ->tooltip(__('Stop the current broadcast'))
                ->icon('heroicon-s-stop')
                ->color('danger')
                ->hiddenLabel()
                ->requiresConfirmation()
                ->modalHeading(__('Stop Broadcasting'))
                ->modalDescription(__('Stop the current broadcast. Viewers will be disconnected.'))
                ->visible(fn (Network $record): bool => $record->isBroadcasting())
                ->action(function (Network $record) {
                    app(RustWorker::class)->controlNetworkBroadcast($record, 'stop');

                    Notification::make()
                        ->warning()
                        ->title(__('Broadcast Stopped'))
                        ->body("Broadcasting stopped for {$record->name}")
                        ->send();
                }),

            DeleteAction::make(),

            ActionGroup::make([
                Action::make('generateSchedule')
                    ->label(__('Generate Schedule'))
                    ->icon('heroicon-o-calendar')
                    ->color('gray')
                    ->requiresConfirmation()
                    ->modalHeading(__('Generate Schedule'))
                    ->modalDescription(fn (): string => 'This will generate a '.($this->record->schedule_window_days ?? 7).'-day programme schedule for this network. Existing future programmes will be replaced.')
                    ->disabled(fn (): bool => $this->record->network_playlist_id === null)
                    ->tooltip(fn (): ?string => $this->record->network_playlist_id === null ? 'Assign to a playlist first' : null)
                    ->visible(fn (): bool => $this->record->schedule_type !== 'manual')
                    ->action(function () {
                        GenerateNetworkSchedules::run(['ids' => [$this->getRecord()->getKey()]]);

                        Notification::make()
                            ->info()
                            ->title(__('Generating Schedule'))
                            ->body(__('The schedule for :name is being generated. You will be notified when it is ready.', ['name' => $this->record->name]))
                            ->send();
                    }),

                Action::make('viewPlaylist')
                    ->label(__('View Playlist'))
                    ->icon('heroicon-o-eye')
                    ->visible(fn (Network $record): bool => $record->network_playlist_id !== null)
                    ->url(fn (Network $record): string => PlaylistResource::getUrl('view', ['record' => $record->network_playlist_id])),

            ])->button(),
        ];
    }
}
