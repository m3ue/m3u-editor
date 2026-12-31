<?php

declare(strict_types=1);

namespace App\Filament\CopilotTools\Support;

use App\Models\User;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Schema;

/**
 * What the Copilot's tools may write for a user who isn't an admin. The tools write columns
 * directly, past the checks the app's forms make, so only plain values and links to the
 * user's own records are taken here; anything a form validates (addresses, folders, commands,
 * JSON settings, secrets) is left to its page.
 */
final class WriteGuard
{
    /** The tables a write may reach, and the permission their page needs. */
    private const TABLES = [
        'playlists' => null,
        'merged_playlists' => null,
        'custom_playlists' => null,
        'playlist_aliases' => null,
        'playlist_auths' => null,
        'epgs' => null,
        'epg_maps' => null,
        'epg_channels' => null,
        'channels' => null,
        'groups' => null,
        'series' => null,
        'categories' => null,
        'aed_profiles' => null,
        'networks' => 'use_integrations',
        'media_server_integrations' => 'use_integrations',
        'stream_profiles' => 'use_proxy',
        'stream_file_settings' => 'use_stream_file_sync',
        'post_processes' => 'use_tools',
        'channel_scrubbers' => 'use_scrubber',
    ];

    /** The permission the page needs of a table no write may reach. */
    private const PAGES = [
        'dvr_settings' => 'use_dvr',
        'dvr_recordings' => 'use_dvr',
        'dvr_recording_rules' => 'use_dvr',
        'aio_streams_match_profiles' => 'use_integrations',
        'arr_integrations' => 'use_integrations',
        'arr_queue_events' => 'use_integrations',
        'emby_library_mappings' => 'use_integrations',
        'watch_history_integrations' => 'use_integrations',
        'stream_watch_sessions' => 'use_proxy',
    ];

    /** The columns linking to another record, and its table. */
    private const LINKS = [
        'playlist_id' => 'playlists',
        'network_playlist_id' => 'playlists',
        'custom_playlist_id' => 'custom_playlists',
        'merged_playlist_id' => 'merged_playlists',
        'epg_id' => 'epgs',
        'epg_channel_id' => 'epg_channels',
        'group_id' => 'groups',
        'category_id' => 'categories',
        'network_id' => 'networks',
        'catchup_channel_id' => 'channels',
        'aed_profile_id' => 'aed_profiles',
        'stream_file_setting_id' => 'stream_file_settings',
        'stream_profile_id' => 'stream_profiles',
        'vod_stream_profile_id' => 'stream_profiles',
        'else_stream_profile_id' => 'stream_profiles',
        'media_server_integration_id' => 'media_server_integrations',
        'aiostreams_integration_id' => 'media_server_integrations',
        'aio_integration_id' => 'media_server_integrations',
        'tv_client_profile_id' => 'tv_client_profiles',
    ];

    /** The text columns that are only ever shown or matched on. */
    private const TEXT = [
        'name', 'name_custom', 'title', 'title_custom', 'display_name', 'display_name_custom', 'description',
        'stream_id_custom', 'group', 'group_name', 'lang', 'country', 'year', 'rating', 'edition',
        'plot', 'genre', 'release_date', 'cast', 'director', 'youtube_trailer', 'tmdb_id', 'tvdb_id', 'imdb_id',
        'title_regex', 'time_regex', 'time_format', 'source_timezone', 'date_regex', 'date_format',
        'team_delimiter', 'output_timezone', 'title_format', 'description_format', 'no_event_format',
        'pre_event_format', 'post_event_format', 'category', 'sports_title_format',
    ];

    /** Numbers and switches the app keeps for itself, or that are part of an address. */
    private const INTERNAL = [
        'broadcast_pid', 'is_aio_failover_clone', 'is_merged', 'is_network_playlist', 'port',
    ];

    private const PLAIN_TYPES = [
        'bool', 'boolean', 'tinyint', 'smallint', 'integer', 'int', 'bigint', 'int2', 'int4', 'int8',
        'numeric', 'decimal', 'real', 'float', 'double', 'float4', 'float8',
        'date', 'time', 'datetime', 'timestamp', 'timestamptz',
    ];

    /**
     * Whether the user has the permission a table's own page needs.
     */
    public static function mayOpen(string $table, ?User $user): bool
    {
        $permission = self::TABLES[$table] ?? self::PAGES[$table] ?? null;

        return $permission === null || (bool) $user?->hasPermission($permission);
    }

    /**
     * Why this write may not happen, or null when it may.
     *
     * @param  array<string, mixed>  $data
     */
    public static function refusal(string $table, array $data, ?User $user): ?string
    {
        if ($user?->isAdmin()) {
            return null;
        }

        if (! $user || ! array_key_exists($table, self::TABLES) || ! self::mayOpen($table, $user)) {
            return "Only admins can change '{$table}' this way.";
        }

        $writable = self::writable($table);

        foreach ($data as $column => $value) {
            if (! in_array($column, $writable, true)) {
                return "'{$column}' can't be set this way. Point the user to the record's page instead.";
            }

            if (isset(self::LINKS[$column]) && $value !== null
                && (! is_numeric($value) || ! DB::table(self::LINKS[$column])
                    ->where('id', (int) $value)
                    ->where('user_id', $user->id)
                    ->exists())) {
                return "'{$column}' must be the ID of one of the user's own records.";
            }
        }

        return null;
    }

    /**
     * The table's columns a user who isn't an admin may set.
     *
     * @return list<string>
     */
    public static function writable(string $table): array
    {
        return collect(Schema::getColumns($table))
            ->filter(function (array $column): bool {
                $name = $column['name'];

                return match (true) {
                    isset(self::LINKS[$name]), in_array($name, self::TEXT, true) => true,
                    str_ends_with($name, '_id'), in_array($name, ['id', 'created_at', 'updated_at', 'deleted_at'], true),
                    in_array($name, self::INTERNAL, true) => false,
                    default => in_array($column['type_name'], self::PLAIN_TYPES, true),
                };
            })
            ->pluck('name')
            ->values()
            ->all();
    }
}
