<?php

namespace App\Filament\Resources\StreamProfiles\Pages;

use App\Filament\Resources\StreamProfiles\StreamProfileResource;
use App\Models\StreamProfile;
use App\Panel\StreamProfiles\GenerateDefaultStreamProfiles;
use Filament\Actions;
use Filament\Notifications\Notification;
use Filament\Resources\Pages\ListRecords;
use Filament\Schemas\Components\Tabs\Tab;
use Illuminate\Contracts\Support\Htmlable;
use Illuminate\Database\Eloquent\Builder;

class ListStreamProfiles extends ListRecords
{
    protected static string $resource = StreamProfileResource::class;

    public function getSubheading(): string|Htmlable|null
    {
        return __('Stream profiles are used to define how streams are transcoded by the proxy. They can be assigned to playlists to enable transcoding for those playlists. If a playlist does not have a stream profile assigned, direct stream proxying will be used.');
    }

    protected function getHeaderActions(): array
    {
        return [
            Actions\Action::make('generate_default_profiles')
                ->label(__('Generate Default Profiles'))
                ->requiresConfirmation()
                ->action(fn () => GenerateDefaultStreamProfiles::run([]))
                ->after(function () {
                    Notification::make()
                        ->title(__('Default stream profiles have been generated!'))
                        ->success()
                        ->send();
                })
                ->color('success')
                ->icon('heroicon-o-check-badge'),
            Actions\CreateAction::make()
                ->label(__('New Profile'))
                ->slideOver(),
        ];
    }

    /**
     * @deprecated Override the `table()` method to configure the table.
     */
    protected function getTableQuery(): ?Builder
    {
        return static::getResource()::getEloquentQuery()
            ->where('user_id', auth()->id());
    }

    public function getTabs(): array
    {
        $counts = StreamProfile::where('user_id', auth()->id())
            ->selectRaw('backend, COUNT(*) as cnt')
            ->groupBy('backend')
            ->pluck('cnt', 'backend');

        $adaptiveCount = (int) $counts->get('adaptive', 0);
        $totalCount = (int) $counts->sum();
        $transcodingCount = $totalCount - $adaptiveCount;

        return [
            'all' => Tab::make(__('All'))
                ->badge($totalCount),
            'transcoding' => Tab::make(__('Transcoding'))
                ->modifyQueryUsing(fn (Builder $query) => $query->where('backend', '!=', 'adaptive'))
                ->badge($transcodingCount),
            'adaptive' => Tab::make(__('Adaptive'))
                ->modifyQueryUsing(fn (Builder $query) => $query->where('backend', 'adaptive'))
                ->badge($adaptiveCount)
                ->badgeColor('success'),
        ];
    }
}
