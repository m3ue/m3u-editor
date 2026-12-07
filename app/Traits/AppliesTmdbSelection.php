<?php

namespace App\Traits;

use App\Panel\Tmdb\ApplyTmdbMatch;
use Filament\Notifications\Notification;
use Illuminate\Auth\Access\AuthorizationException;
use Illuminate\Support\Facades\Log;
use Symfony\Component\HttpKernel\Exception\HttpException;

/**
 * Livewire handlers for the manual TMDB search modal.
 *
 * The `manual_tmdb_search` action (defined in VodResource/SeriesResource
 * table actions) renders the tmdb-search-results component, whose result
 * buttons call `applyTmdbSelection` on the hosting Livewire component.
 * Every page or relation manager that can mount that action must use this
 * trait, otherwise clicking a search result throws a Livewire
 * MethodNotFoundException. The match itself is applied by the
 * `tmdb/apply` panel action.
 */
trait AppliesTmdbSelection
{
    public function applyTmdbSelection(int $tmdbId, string $type, ?int $recordId, string $recordType): void
    {
        if (! $recordId) {
            Log::error('Manual TMDB search: Record ID is null', [
                'tmdb_id' => $tmdbId,
                'type' => $type,
                'recordType' => $recordType,
            ]);

            Notification::make()
                ->danger()
                ->title(__('Error'))
                ->body(__('Could not determine the record to update. Please close the modal and try again.'))
                ->send();

            return;
        }

        $isSeries = $type === 'tv' && $recordType === 'series';
        if (! $isSeries && ! ($type === 'movie' && $recordType === 'vod')) {
            Notification::make()
                ->danger()
                ->title(__('Error'))
                ->body(__('Failed to apply TMDB selection.'))
                ->send();

            return;
        }

        try {
            $result = ApplyTmdbMatch::run(['type' => $recordType, 'id' => $recordId, 'tmdb_id' => $tmdbId]);
        } catch (AuthorizationException|HttpException $e) {
            if ($e instanceof HttpException && $e->getStatusCode() !== 404) {
                $this->notifyTmdbSelectionError($e, $tmdbId);

                return;
            }

            Notification::make()
                ->danger()
                ->title(__('Error'))
                ->body($isSeries ? __('Series record not found.') : __('VOD record not found.'))
                ->send();

            return;
        } catch (\Throwable $e) {
            $this->notifyTmdbSelectionError($e, $tmdbId);

            return;
        }

        if (! $result['applied']) {
            Notification::make()
                ->danger()
                ->title(__('Error'))
                ->body($isSeries ? __('Failed to fetch TMDB data for this series.') : __('Failed to fetch TMDB data for this movie.'))
                ->send();

            return;
        }

        Notification::make()
            ->success()
            ->title(__('TMDB Metadata Applied'))
            ->body($isSeries
                ? "Successfully linked \"{$result['name']}\" to TMDB: {$result['tmdb_id']} with full metadata."
                : "Successfully linked \"{$result['name']}\" to \"{$result['title']}\" (TMDB: {$result['tmdb_id']}) with full metadata.")
            ->send();

        $this->unmountAction();
    }

    private function notifyTmdbSelectionError(\Throwable $e, int $tmdbId): void
    {
        Log::error('Manual TMDB search: Error applying selection', [
            'error' => $e->getMessage(),
            'trace' => $e->getTraceAsString(),
            'tmdb_id' => $tmdbId,
        ]);

        Notification::make()
            ->danger()
            ->title(__('Error'))
            ->body('An error occurred: '.$e->getMessage())
            ->send();
    }
}
