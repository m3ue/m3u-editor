<?php

namespace App\Panel\Channels;

use App\Jobs\SyncPlexDvrJob;
use App\Models\Channel;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\EpgCacheService;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Support\Facades\Validator;

/**
 * The Channels table's column bulk actions (enable, preferred icon, timeshift, stream
 * profile, ...), live and VOD (`vod`): one column of `values` set on every selected channel, in batches of 100
 * ids so a "select all" over 100k+ rows never loads them. Some columns carry the side
 * effects their Filament action had: see `handle()`.
 */
class UpdateChannels extends PanelAction
{
    public const PATH = 'channels/update';

    /**
     * The columns a bulk update may set, and the rules for each one's value.
     *
     * @var array<string, list<string>>
     */
    public const COLUMNS = [
        'enabled' => ['required', 'boolean'],
        'epg_map_enabled' => ['required', 'boolean'],
        'can_merge' => ['required', 'boolean'],
        'probe_enabled' => ['required', 'boolean'],
        'logo_type' => ['required', 'in:channel,epg'],
        'logo' => ['nullable', 'string'],
        'aed_profile_id' => ['nullable', 'integer'],
        'shift' => ['required', 'integer', 'min:0'],
        'tvg_shift' => ['required', 'numeric'],
        'stream_id_custom' => ['nullable', 'string', 'max:255'],
        'tvg_type' => ['nullable', 'string', 'max:255'],
        'stream_profile_id' => ['nullable', 'integer'],
    ];

    /**
     * @param  array<string, mixed>  $input
     * @return array{updated: int}
     */
    public function handle(User $user, array $input): array
    {
        $rules = [
            'values' => ['required', 'array:'.implode(',', array_keys(self::COLUMNS)), 'size:1'],
            'overwrite' => ['sometimes', 'boolean'],
            'vod' => ['sometimes', 'boolean'],
        ];
        foreach (self::COLUMNS as $column => $columnRules) {
            $rules["values.{$column}"] = ['sometimes', ...$columnRules];
        }
        $options = Validator::make($input, $rules)->validate();
        $ids = $this->owned($user, $input, Channel::class);

        $column = array_key_first($options['values']);
        $value = $this->stored($column, $options['values'][$column]);
        $overwrite = (bool) ($options['overwrite'] ?? false);

        $updated = 0;
        foreach (array_chunk($ids, 100) as $chunk) {
            $updated += $this->scoped(Channel::query()->whereKey($chunk), $column, $value, $overwrite)->update([$column => $value]);
            if ($column === 'aed_profile_id') {
                // A query update skips the Channel::updated cache clear.
                EpgCacheService::clearForChannelIds($chunk);
            }
        }

        if ($column === 'enabled') {
            $kind = ($options['vod'] ?? false) ? 'vod' : 'channel';
            SyncPlexDvrJob::dispatchIfConfigured(trigger: $kind.($value ? '_bulk_enable' : '_bulk_disable'));
        }

        return ['updated' => $updated];
    }

    /**
     * The value as the column stores it, as each Filament action wrote it.
     */
    private function stored(string $column, mixed $value): mixed
    {
        return match ($column) {
            'enabled', 'epg_map_enabled', 'can_merge', 'probe_enabled' => (bool) $value,
            'shift' => (int) $value,
            'tvg_shift' => (string) $value,
            'logo' => empty($value) ? null : $value,
            'stream_id_custom', 'tvg_type' => trim((string) $value) ?: null,
            'stream_profile_id' => empty($value) ? null : (int) $value,
            default => $value,
        };
    }

    /**
     * The batch without the channels a column's update skips: AIOStreams-managed channels
     * can't be merged or probed, a stream profile only fills blanks unless `overwrite`, and
     * the columns their Filament action saved model by model only change where they differ
     * (so `updated_at` only moves on a real change, as a model save does).
     *
     * @param  Builder<Channel>  $query
     * @return Builder<Channel>
     */
    private function scoped(Builder $query, string $column, mixed $value, bool $overwrite): Builder
    {
        return match (true) {
            in_array($column, ['can_merge', 'probe_enabled'], true) && $value === true => $query->notAioManaged(),
            $column === 'stream_profile_id' && ! $overwrite => $query->whereNull('stream_profile_id'),
            $column === 'epg_map_enabled', $column === 'can_merge' => $query->where($column, '!=', $value),
            default => $query,
        };
    }
}
