<?php

namespace App\Services;

use App\Models\Category;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\Series;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Support\Facades\DB;

class SortService
{
    private function isPostgres(string $driver): bool
    {
        return str_starts_with($driver, 'pgsql') || $driver === 'postgresql' || $driver === 'postgres';
    }

    /**
     * Zero-pads every run of digits in $value to a fixed width (after
     * lower-casing), so a plain string comparison of the result sorts
     * numeric runs numerically instead of lexicographically — "channel 2"
     * and "channel 10" become "channel 000000000002" / "channel 000000000010",
     * which compare correctly as strings.
     *
     * This is the single source of truth for natural-sort ordering: MySQL and
     * Postgres get an equivalent SQL stored function (see the
     * add_natural_sort_key_function migration) so ROW_NUMBER() can sort
     * entirely inside the database; SQLite gets this exact function
     * registered as a UDF at runtime (registerSqliteNaturalSortFunction());
     * any other driver falls back to computing it here in PHP.
     */
    public static function naturalSortKey(?string $value): ?string
    {
        if ($value === null) {
            return null;
        }

        return preg_replace_callback(
            '/[0-9]+/',
            fn (array $m) => str_pad($m[0], 12, '0', STR_PAD_LEFT),
            mb_strtolower($value)
        );
    }

    /**
     * Registers m3u_natural_sort_key() as a UDF on the current SQLite
     * connection. SQLite has no persistent server-side functions, so this
     * has to happen per-connection rather than via a migration (unlike
     * MySQL/Postgres).
     */
    private function registerSqliteNaturalSortFunction(): void
    {
        DB::getPdo()->sqliteCreateFunction('m3u_natural_sort_key', [self::class, 'naturalSortKey'], 1);
    }

    /**
     * Wraps $column in m3u_natural_sort_key(), casting to text first.
     *
     * Postgres does not implicitly cast integer columns (e.g. the 'channel'
     * sort column) to TEXT for user-defined function calls — MySQL and
     * SQLite are lenient about this, but Postgres raises "function ...
     * does not exist" without an explicit cast. Casting text columns again
     * is a harmless no-op, so this always casts rather than special-casing
     * which columns need it. Each driver has different CAST syntax, so this
     * has to happen per call site rather than in a single shared expression.
     */
    private function naturalSortKeyExpr(string $driver, string $column): string
    {
        $cast = match (true) {
            $driver === 'mysql' => "CAST({$column} AS CHAR)",
            $this->isPostgres($driver) => "({$column})::text",
            $driver === 'sqlite' => "CAST({$column} AS TEXT)",
            default => $column,
        };

        return "m3u_natural_sort_key({$cast})";
    }

    /**
     * Bulk-update channels' sort order using DB window functions when available,
     * falling back to a single CASE-based UPDATE to avoid N queries.
     *
     * Ordering uses m3u_natural_sort_key() rather than a plain SQL string
     * ORDER BY, so titles containing numbers (e.g. "Channel 2" vs "Channel 10")
     * sort the way a user expects. See naturalSortKey() for why.
     */
    public function bulkSortGroupChannels(Group $record, string $order = 'ASC', ?string $column = 'title'): void
    {
        $direction = strtoupper($order) === 'DESC' ? 'DESC' : 'ASC';
        $driver = DB::getPdo()->getAttribute(\PDO::ATTR_DRIVER_NAME);

        // IMPORTANT: $column is whitelisted here because its value is interpolated
        // directly into raw SQL below; never fall through unknown values.
        $orderByColumn = match ($column) {
            'title', null => 'COALESCE(title_custom, title)',
            'name' => 'COALESCE(name_custom, name)',
            'stream_id' => 'COALESCE(stream_id_custom, stream_id)',
            'channel' => 'channel',
            default => throw new \InvalidArgumentException('Invalid sort column provided.'),
        };

        // Sub-channels ("5.1", "5.2") follow their major number; the id then breaks any tie,
        // in the sort's direction as naturalSortIds() does, so equal keys keep a stable order
        $tiebreak = ($column === 'channel' ? ", COALESCE(channel_minor, 0) {$direction}" : '').", id {$direction}";

        // MySQL (8+)
        if ($driver === 'mysql') {
            $sortKeyExpr = $this->naturalSortKeyExpr($driver, $orderByColumn);
            DB::statement("UPDATE channels c JOIN (SELECT id, ROW_NUMBER() OVER (ORDER BY {$sortKeyExpr} {$direction}{$tiebreak}) AS rn FROM channels WHERE group_id = ?) t ON c.id = t.id SET c.sort = t.rn", [$record->id]);

            return;
        }

        // Postgres
        if ($this->isPostgres($driver)) {
            $sortKeyExpr = $this->naturalSortKeyExpr($driver, $orderByColumn);
            DB::statement("UPDATE channels SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {$sortKeyExpr} {$direction}{$tiebreak}) AS rn FROM channels WHERE group_id = ?) t WHERE channels.id = t.id", [$record->id]);

            return;
        }

        // SQLite
        if ($driver === 'sqlite') {
            $this->registerSqliteNaturalSortFunction();
            $sortKeyExpr = $this->naturalSortKeyExpr($driver, $orderByColumn);
            DB::statement("WITH ranked AS (SELECT id, ROW_NUMBER() OVER (ORDER BY {$sortKeyExpr} {$direction}{$tiebreak}) AS rn FROM channels WHERE group_id = ?) UPDATE channels SET sort = (SELECT rn FROM ranked WHERE ranked.id = channels.id) WHERE group_id = ?", [$record->id, $record->id]);

            return;
        }

        // Fallback for other drivers: stream rows (no natural-sort SQL function
        // available), sort in PHP, persist with a single CASE update.
        $rows = [];
        foreach ($record->channels()->select(['id', DB::raw("{$orderByColumn} as value")])->cursor() as $channel) {
            $rows[] = ['id' => (int) $channel->id, 'value' => (string) $channel->value];
        }

        $ids = $this->naturalSortIds($rows, $direction);
        if (empty($ids)) {
            return;
        }

        $this->persistSortColumn('channels', 'sort', $ids);
    }

    /**
     * Order [id, value] pairs by natural, case-insensitive comparison of
     * 'value' with an 'id' tiebreaker, and return the ordered list of ids.
     * Only used by the PHP-side fallback for drivers without
     * m3u_natural_sort_key() (i.e. not MySQL, Postgres, or SQLite).
     *
     * @param  array<int, array{id: int, value: string}>  $rows
     * @return array<int, int>
     */
    private function naturalSortIds(array $rows, string $direction): array
    {
        usort($rows, function (array $a, array $b): int {
            $comparison = strnatcasecmp($a['value'], $b['value']);

            return $comparison !== 0 ? $comparison : $a['id'] <=> $b['id'];
        });

        if ($direction === 'DESC') {
            $rows = array_reverse($rows);
        }

        return array_map(fn (array $row) => (int) $row['id'], $rows);
    }

    /**
     * Persist a 1..N ordering for $ids into $column on $table via a single
     * CASE-based UPDATE. Only used by PHP-side fallback paths.
     *
     * @param  array<int, int>  $ids
     */
    private function persistSortColumn(string $table, string $column, array $ids): void
    {
        if (empty($ids)) {
            return;
        }

        $cases = [];
        foreach ($ids as $i => $id) {
            $cases[] = "WHEN {$id} THEN ".($i + 1);
        }

        $casesSql = implode(' ', $cases);
        $idsSql = implode(',', $ids);

        DB::statement("UPDATE {$table} SET {$column} = CASE id {$casesSql} END WHERE id IN ({$idsSql})");
    }

    /**
     * Bulk-update VOD channels' sort order within a group by release date.
     * Mirrors the COALESCE expression used in VodResource::sortByVodReleaseDate().
     */
    public function bulkSortGroupChannelsByReleaseDate(Group $record, string $order = 'ASC'): void
    {
        $direction = strtoupper($order) === 'DESC' ? 'DESC' : 'ASC';
        $driver = DB::getPdo()->getAttribute(\PDO::ATTR_DRIVER_NAME);

        if ($driver === 'mysql' || $driver === 'mariadb') {
            $expression = "COALESCE(
                NULLIF(JSON_UNQUOTE(JSON_EXTRACT(info, '$.release_date')), ''),
                NULLIF(JSON_UNQUOTE(JSON_EXTRACT(info, '$.releasedate')), ''),
                NULLIF(JSON_UNQUOTE(JSON_EXTRACT(movie_data, '$.release_date')), ''),
                NULLIF(JSON_UNQUOTE(JSON_EXTRACT(movie_data, '$.releasedate')), ''),
                CAST(year AS CHAR),
                ''
            )";
            DB::statement("UPDATE channels c JOIN (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM channels WHERE group_id = ?) t ON c.id = t.id SET c.sort = t.rn", [$record->id]);

            return;
        }

        if ($this->isPostgres($driver)) {
            $expression = "COALESCE(
                NULLIF(info->>'release_date', ''),
                NULLIF(info->>'releasedate', ''),
                NULLIF(movie_data->>'release_date', ''),
                NULLIF(movie_data->>'releasedate', ''),
                year::text,
                ''
            )";
            DB::statement("UPDATE channels SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM channels WHERE group_id = ?) t WHERE channels.id = t.id", [$record->id]);

            return;
        }

        if ($driver === 'sqlite') {
            $expression = "COALESCE(
                NULLIF(json_extract(info, '$.release_date'), ''),
                NULLIF(json_extract(info, '$.releasedate'), ''),
                NULLIF(json_extract(movie_data, '$.release_date'), ''),
                NULLIF(json_extract(movie_data, '$.releasedate'), ''),
                CAST(year AS TEXT),
                ''
            )";
            DB::statement("WITH ranked AS (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM channels WHERE group_id = ?) UPDATE channels SET sort = (SELECT rn FROM ranked WHERE ranked.id = channels.id) WHERE group_id = ?", [$record->id, $record->id]);

            return;
        }

        // Fallback: CASE update
        $expression = "COALESCE(
            NULLIF(json_extract(info, '$.release_date'), ''),
            NULLIF(json_extract(info, '$.releasedate'), ''),
            NULLIF(json_extract(movie_data, '$.release_date'), ''),
            NULLIF(json_extract(movie_data, '$.releasedate'), ''),
            CAST(year AS TEXT),
            ''
        )";
        $ids = $record->channels()->orderByRaw("{$expression} {$direction}")->orderBy('id', strtolower($direction))->pluck('id')->all();
        if (empty($ids)) {
            return;
        }

        $cases = [];
        $i = 1;
        foreach ($ids as $id) {
            $cases[] = "WHEN {$id} THEN {$i}";
            $i++;
        }

        $casesSql = implode(' ', $cases);
        $idsSql = implode(',', $ids);

        DB::statement("UPDATE channels SET sort = CASE id {$casesSql} END WHERE id IN ({$idsSql})");
    }

    /**
     * Bulk-update series' sort order within a category by release date.
     */
    public function bulkSortCategorySeriesByReleaseDate(Category $record, string $order = 'ASC'): void
    {
        $direction = strtoupper($order) === 'DESC' ? 'DESC' : 'ASC';
        $driver = DB::getPdo()->getAttribute(\PDO::ATTR_DRIVER_NAME);

        $expression = "COALESCE(NULLIF(release_date, ''), '')";

        if ($driver === 'mysql' || $driver === 'mariadb') {
            DB::statement("UPDATE series s JOIN (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM series WHERE category_id = ?) t ON s.id = t.id SET s.sort = t.rn", [$record->id]);

            return;
        }

        if ($this->isPostgres($driver)) {
            DB::statement("UPDATE series SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM series WHERE category_id = ?) t WHERE series.id = t.id", [$record->id]);

            return;
        }

        if ($driver === 'sqlite') {
            DB::statement("WITH ranked AS (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM series WHERE category_id = ?) UPDATE series SET sort = (SELECT rn FROM ranked WHERE ranked.id = series.id) WHERE category_id = ?", [$record->id, $record->id]);

            return;
        }

        // Fallback: CASE update
        $ids = $record->series()->orderByRaw("{$expression} {$direction}")->orderBy('id', strtolower($direction))->pluck('id')->all();
        if (empty($ids)) {
            return;
        }

        $cases = [];
        $i = 1;
        foreach ($ids as $id) {
            $cases[] = "WHEN {$id} THEN {$i}";
            $i++;
        }

        $casesSql = implode(' ', $cases);
        $idsSql = implode(',', $ids);

        DB::statement("UPDATE series SET sort = CASE id {$casesSql} END WHERE id IN ({$idsSql})");
    }

    /**
     * Sort ALL VOD channels in a playlist globally by release date.
     * Assigns unique sort numbers 1..N across all groups so there are no collisions.
     */
    public function bulkSortPlaylistVodByReleaseDate(Playlist $playlist, string $order = 'DESC'): void
    {
        $direction = strtoupper($order) === 'DESC' ? 'DESC' : 'ASC';
        $driver = DB::getPdo()->getAttribute(\PDO::ATTR_DRIVER_NAME);

        if ($driver === 'mysql' || $driver === 'mariadb') {
            $expression = "COALESCE(
                NULLIF(JSON_UNQUOTE(JSON_EXTRACT(info, '$.release_date')), ''),
                NULLIF(JSON_UNQUOTE(JSON_EXTRACT(info, '$.releasedate')), ''),
                NULLIF(JSON_UNQUOTE(JSON_EXTRACT(movie_data, '$.release_date')), ''),
                NULLIF(JSON_UNQUOTE(JSON_EXTRACT(movie_data, '$.releasedate')), ''),
                CAST(year AS CHAR),
                ''
            )";
            DB::statement("UPDATE channels c JOIN (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM channels WHERE playlist_id = ? AND is_vod = 1) t ON c.id = t.id SET c.sort = t.rn", [$playlist->id]);

            return;
        }

        if ($this->isPostgres($driver)) {
            $expression = "COALESCE(
                NULLIF(info->>'release_date', ''),
                NULLIF(info->>'releasedate', ''),
                NULLIF(movie_data->>'release_date', ''),
                NULLIF(movie_data->>'releasedate', ''),
                year::text,
                ''
            )";
            DB::statement("UPDATE channels SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM channels WHERE playlist_id = ? AND is_vod = true) t WHERE channels.id = t.id", [$playlist->id]);

            return;
        }

        if ($driver === 'sqlite') {
            $expression = "COALESCE(
                NULLIF(json_extract(info, '$.release_date'), ''),
                NULLIF(json_extract(info, '$.releasedate'), ''),
                NULLIF(json_extract(movie_data, '$.release_date'), ''),
                NULLIF(json_extract(movie_data, '$.releasedate'), ''),
                CAST(year AS TEXT),
                ''
            )";
            DB::statement("WITH ranked AS (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM channels WHERE playlist_id = ? AND is_vod = 1) UPDATE channels SET sort = (SELECT rn FROM ranked WHERE ranked.id = channels.id) WHERE playlist_id = ? AND is_vod = 1", [$playlist->id, $playlist->id]);

            return;
        }

        // Fallback: ORDER BY SELECT then CASE update
        $expression = "COALESCE(
            NULLIF(json_extract(info, '$.release_date'), ''),
            NULLIF(json_extract(info, '$.releasedate'), ''),
            NULLIF(json_extract(movie_data, '$.release_date'), ''),
            NULLIF(json_extract(movie_data, '$.releasedate'), ''),
            CAST(year AS TEXT),
            ''
        )";
        $ids = Channel::where('playlist_id', $playlist->id)
            ->where('is_vod', true)
            ->orderByRaw("{$expression} {$direction}")->orderBy('id', strtolower($direction))
            ->pluck('id')
            ->map(fn ($id) => (int) $id)
            ->all();

        if (empty($ids)) {
            return;
        }

        $cases = [];
        foreach ($ids as $i => $id) {
            $cases[] = "WHEN {$id} THEN ".($i + 1);
        }

        $casesSql = implode(' ', $cases);
        $idsSql = implode(',', $ids);

        DB::statement("UPDATE channels SET sort = CASE id {$casesSql} END WHERE id IN ({$idsSql})");
    }

    /**
     * Sort ALL series in a playlist globally by release date.
     * Assigns unique sort numbers 1..N across all categories so there are no collisions.
     */
    public function bulkSortPlaylistSeriesByReleaseDate(Playlist $playlist, string $order = 'DESC'): void
    {
        $direction = strtoupper($order) === 'DESC' ? 'DESC' : 'ASC';
        $driver = DB::getPdo()->getAttribute(\PDO::ATTR_DRIVER_NAME);

        $expression = "COALESCE(NULLIF(release_date, ''), '')";

        if ($driver === 'mysql' || $driver === 'mariadb') {
            DB::statement("UPDATE series s JOIN (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM series WHERE playlist_id = ?) t ON s.id = t.id SET s.sort = t.rn", [$playlist->id]);

            return;
        }

        if ($this->isPostgres($driver)) {
            DB::statement("UPDATE series SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM series WHERE playlist_id = ?) t WHERE series.id = t.id", [$playlist->id]);

            return;
        }

        if ($driver === 'sqlite') {
            DB::statement("WITH ranked AS (SELECT id, ROW_NUMBER() OVER (ORDER BY {$expression} {$direction}, id {$direction}) AS rn FROM series WHERE playlist_id = ?) UPDATE series SET sort = (SELECT rn FROM ranked WHERE ranked.id = series.id) WHERE playlist_id = ?", [$playlist->id, $playlist->id]);

            return;
        }

        // Fallback: ORDER BY SELECT then CASE update
        $ids = Series::where('playlist_id', $playlist->id)
            ->orderByRaw("{$expression} {$direction}")->orderBy('id', strtolower($direction))
            ->pluck('id')
            ->map(fn ($id) => (int) $id)
            ->all();

        if (empty($ids)) {
            return;
        }

        $cases = [];
        foreach ($ids as $i => $id) {
            $cases[] = "WHEN {$id} THEN ".($i + 1);
        }

        $casesSql = implode(' ', $cases);
        $idsSql = implode(',', $ids);

        DB::statement("UPDATE series SET sort = CASE id {$casesSql} END WHERE id IN ({$idsSql})");
    }

    /**
     * Bulk recount channel numbers.
     *
     * When $activeOnly is true, only enabled channels are renumbered via SQL;
     * disabled channels are not touched.
     */
    public function bulkRecountGroupChannels(Group $record, int $start = 1, bool $activeOnly = false): void
    {
        $offset = max(0, $start - 1);
        $driver = DB::getPdo()->getAttribute(\PDO::ATTR_DRIVER_NAME);

        if ($driver === 'mysql') {
            $where = $activeOnly ? 'group_id = ? AND enabled = 1' : 'group_id = ?';
            DB::statement("UPDATE channels c JOIN (SELECT id, ROW_NUMBER() OVER (ORDER BY sort, id) AS rn FROM channels WHERE {$where}) t ON c.id = t.id SET c.channel = t.rn + ?, c.channel_minor = NULL", [$record->id, $offset]);
        } elseif ($this->isPostgres($driver)) {
            $where = $activeOnly ? 'group_id = ? AND enabled = true' : 'group_id = ?';
            DB::statement("UPDATE channels SET channel = t.rn + ?, channel_minor = NULL FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY sort, id) AS rn FROM channels WHERE {$where}) t WHERE channels.id = t.id", [$offset, $record->id]);
        } elseif ($driver === 'sqlite') {
            $where = $activeOnly ? 'group_id = ? AND enabled = 1' : 'group_id = ?';
            DB::statement("WITH ranked AS (SELECT id, ROW_NUMBER() OVER (ORDER BY sort, id) AS rn FROM channels WHERE {$where}) UPDATE channels SET channel = (SELECT rn FROM ranked WHERE ranked.id = channels.id) + ?, channel_minor = NULL WHERE id IN (SELECT id FROM ranked)", [$record->id, $offset]);
        } else {
            // Fallback: CASE update
            $query = $record->channels()->orderBy('sort')->orderBy('id');
            if ($activeOnly) {
                $query->where('enabled', true);
            }
            $ids = array_map('intval', $query->pluck('id')->all());
            if (empty($ids)) {
                return;
            }

            $cases = [];
            $i = $start;
            foreach ($ids as $id) {
                $cases[] = "WHEN {$id} THEN {$i}";
                $i++;
            }

            $casesSql = implode(' ', $cases);
            $idsSql = implode(',', $ids);

            DB::statement("UPDATE channels SET channel = CASE id {$casesSql} END, channel_minor = NULL WHERE id IN ({$idsSql})");
        }

        EpgCacheService::clearForGroup($record->id, $record->playlist_id);
    }

    /**
     * Bulk recount multiple groups in deterministic sort order.
     *
     * When $activeOnly is true, only enabled channels are renumbered;
     * disabled channels keep their existing channel numbers.
     */
    public function bulkRecountGroupsByOrder(Collection $groups, int $start = 1, bool $activeOnly = false): void
    {
        $currentStart = max(1, $start);

        $orderedGroups = $groups
            ->sort(function (Group $first, Group $second): int {
                $sortOrderComparison = ((float) $first->sort_order) <=> ((float) $second->sort_order);

                if ($sortOrderComparison !== 0) {
                    return $sortOrderComparison;
                }

                $nameComparison = strcasecmp($first->name, $second->name);

                if ($nameComparison !== 0) {
                    return $nameComparison;
                }

                return $first->id <=> $second->id;
            })
            ->values();

        foreach ($orderedGroups as $record) {
            $channelCount = $activeOnly
                ? $record->enabled_channels()->count()
                : $record->channels()->count();

            if ($channelCount === 0) {
                continue;
            }

            $this->bulkRecountGroupChannels($record, $currentStart, $activeOnly);
            $currentStart += $channelCount;
        }
    }

    public function bulkRecountChannels(Collection $channels, $start = 1): void
    {
        $offset = max(0, $start - 1);
        $driver = DB::getPdo()->getAttribute(\PDO::ATTR_DRIVER_NAME);

        $ids = $channels->sortBy([['sort', 'asc'], ['id', 'asc']])->pluck('id')->all();
        if (empty($ids)) {
            return;
        }

        $ids = array_map('intval', $ids);
        $idsSql = implode(',', $ids);

        if ($driver === 'mysql') {
            DB::statement("UPDATE channels c JOIN (SELECT id, ROW_NUMBER() OVER (ORDER BY sort, id) AS rn FROM channels WHERE id IN ({$idsSql})) t ON c.id = t.id SET c.channel = t.rn + ?, c.channel_minor = NULL", [$offset]);
        } elseif ($this->isPostgres($driver)) {
            DB::statement("UPDATE channels SET channel = t.rn + ?, channel_minor = NULL FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY sort, id) AS rn FROM channels WHERE id IN ({$idsSql})) t WHERE channels.id = t.id", [$offset]);
        } elseif ($driver === 'sqlite') {
            DB::statement("WITH ranked AS (SELECT id, ROW_NUMBER() OVER (ORDER BY sort, id) AS rn FROM channels WHERE id IN ({$idsSql})) UPDATE channels SET channel = (SELECT rn FROM ranked WHERE ranked.id = channels.id) + ?, channel_minor = NULL WHERE id IN ({$idsSql})", [$offset]);
        } else {
            // Fallback: CASE update
            $cases = [];
            $i = $start;
            foreach ($ids as $id) {
                $cases[] = "WHEN {$id} THEN {$i}";
                $i++;
            }

            $casesSql = implode(' ', $cases);
            DB::statement("UPDATE channels SET channel = CASE id {$casesSql} END, channel_minor = NULL WHERE id IN ({$idsSql})");
        }

        EpgCacheService::clearForChannelIds($ids);
    }

    /**
     * Rank rows in $table by a driver-specific expression via ROW_NUMBER()
     * on MySQL/Postgres/SQLite, or a PHP-side ORDER BY + persistSortColumn()
     * pass on any other driver.
     *
     * NULL ordering: rows where the driver's "null" expression is NULL sink
     * to the bottom regardless of $direction, so an unrated/undated row is
     * never what a "sort by X" user wants at the top of an ASC sort.
     *
     * $joinSql lets the ranking subquery read from $table plus a joined
     * derived table (e.g. per-series episode aggregates). The joined source
     * must not expose an `id` column, so `id` and $whereSql stay unambiguous.
     *
     * @param  array{mysql: string, pgsql: string, sqlite: string}  $isNullExprByDriver  driver => expression to test IS NULL (unrated detection)
     * @param  array{mysql: string, pgsql: string, sqlite: string}  $valueExprByDriver  driver => expression to order by
     * @param  array<int, mixed>  $whereBindings  positional bindings for $whereSql, reused verbatim on every branch
     * @param  \Closure(): Builder  $fallbackQuery  builds the already-scoped (and already-joined) fallback query for drivers with no window-function support
     * @param  array{mysql: string, pgsql: string, sqlite: string}|null  $joinSqlByDriver  driver => JOIN clause appended to the ranking subquery's FROM
     * @param  array<int, mixed>  $joinBindings  positional bindings for $joinSqlByDriver, bound before $whereBindings
     */
    private function bulkSortByExpression(
        string $table,
        string $whereSql,
        array $whereBindings,
        array $isNullExprByDriver,
        array $valueExprByDriver,
        string $direction,
        \Closure $fallbackQuery,
        ?array $joinSqlByDriver = null,
        array $joinBindings = [],
    ): void {
        $driver = DB::getPdo()->getAttribute(\PDO::ATTR_DRIVER_NAME);
        $rankBindings = array_merge($joinBindings, $whereBindings);

        if ($driver === 'mysql' || $driver === 'mariadb') {
            $orderBy = "{$isNullExprByDriver['mysql']} IS NULL ASC, {$valueExprByDriver['mysql']} {$direction}, id";
            $join = $joinSqlByDriver['mysql'] ?? '';
            DB::statement("UPDATE {$table} t1 JOIN (SELECT id, ROW_NUMBER() OVER (ORDER BY {$orderBy}) AS rn FROM {$table} {$join} WHERE {$whereSql}) t2 ON t1.id = t2.id SET t1.sort = t2.rn", $rankBindings);

            return;
        }

        if ($this->isPostgres($driver)) {
            $orderBy = "{$isNullExprByDriver['pgsql']} IS NULL ASC, {$valueExprByDriver['pgsql']} {$direction}, id";
            $join = $joinSqlByDriver['pgsql'] ?? '';
            DB::statement("UPDATE {$table} SET sort = t.rn FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY {$orderBy}) AS rn FROM {$table} {$join} WHERE {$whereSql}) t WHERE {$table}.id = t.id", $rankBindings);

            return;
        }

        if ($driver === 'sqlite') {
            $orderBy = "{$isNullExprByDriver['sqlite']} IS NULL ASC, {$valueExprByDriver['sqlite']} {$direction}, id";
            $join = $joinSqlByDriver['sqlite'] ?? '';
            DB::statement("WITH ranked AS (SELECT id, ROW_NUMBER() OVER (ORDER BY {$orderBy}) AS rn FROM {$table} {$join} WHERE {$whereSql}) UPDATE {$table} SET sort = (SELECT rn FROM ranked WHERE ranked.id = {$table}.id) WHERE {$whereSql}", array_merge($rankBindings, $whereBindings));

            return;
        }

        // Fallback for other drivers: reuse the SQLite-flavored expressions
        // (no window-function support to lean on either way), sort via the
        // query builder, and persist with a single CASE update.
        $ids = $fallbackQuery()
            ->orderByRaw("{$isNullExprByDriver['sqlite']} IS NULL ASC")
            ->orderByRaw("{$valueExprByDriver['sqlite']} {$direction}")
            ->orderBy('id')
            ->pluck('id')
            ->map(fn ($id) => (int) $id)
            ->all();

        $this->persistSortColumn($table, 'sort', $ids);
    }

    /**
     * Rating expressions shared by every channel-rating sort: prefers the
     * TMDB-enriched `info->rating` JSON (populated by FetchTmdbIds), falling
     * back to the provider-supplied `channels.rating` column when no TMDB
     * rating has been fetched yet. Both sides are NULLIF-wrapped so an empty
     * string on either source is treated the same as a missing value.
     *
     * @return array{isNull: array{mysql: string, pgsql: string, sqlite: string}, value: array{mysql: string, pgsql: string, sqlite: string}}
     */
    private function channelRatingExprs(): array
    {
        $raw = [
            'mysql' => "COALESCE(NULLIF(JSON_UNQUOTE(JSON_EXTRACT(info, '$.rating')), ''), NULLIF(CAST(rating AS CHAR), ''))",
            'pgsql' => "COALESCE(NULLIF(info->>'rating', ''), NULLIF(rating::text, ''))",
            'sqlite' => "COALESCE(NULLIF(json_extract(info, '$.rating'), ''), NULLIF(CAST(rating AS TEXT), ''))",
        ];

        return [
            'isNull' => $raw,
            'value' => [
                'mysql' => "CAST(COALESCE({$raw['mysql']}, '0') AS DECIMAL(4,2))",
                'pgsql' => "COALESCE({$raw['pgsql']}, '0')::numeric",
                'sqlite' => "CAST(COALESCE({$raw['sqlite']}, '0') AS REAL)",
            ],
        ];
    }

    /**
     * Rating expressions shared by every series-rating sort: `series.rating`
     * (string column storing decimal text like "7.5"), NULLIF-wrapped so an
     * empty string is treated as unrated rather than sorting as 0.
     *
     * @return array{isNull: array{mysql: string, pgsql: string, sqlite: string}, value: array{mysql: string, pgsql: string, sqlite: string}}
     */
    private function seriesRatingExprs(): array
    {
        $raw = "NULLIF(rating, '')";

        return [
            'isNull' => ['mysql' => $raw, 'pgsql' => $raw, 'sqlite' => $raw],
            'value' => [
                'mysql' => "CAST(COALESCE({$raw}, '0') AS DECIMAL(4,2))",
                'pgsql' => "COALESCE({$raw}, '0')::numeric",
                'sqlite' => "CAST(COALESCE({$raw}, '0') AS REAL)",
            ],
        ];
    }

    /**
     * Bulk-update VOD channels' sort order within a group by rating.
     */
    public function bulkSortGroupChannelsByRating(Group $record, string $order = 'DESC'): void
    {
        $exprs = $this->channelRatingExprs();

        $this->bulkSortByExpression(
            table: 'channels',
            whereSql: 'group_id = ?',
            whereBindings: [$record->id],
            isNullExprByDriver: $exprs['isNull'],
            valueExprByDriver: $exprs['value'],
            direction: strtoupper($order) === 'DESC' ? 'DESC' : 'ASC',
            fallbackQuery: fn () => $record->channels(),
        );
    }

    /**
     * Bulk-update series' sort order within a category by rating.
     */
    public function bulkSortCategorySeriesByRating(Category $record, string $order = 'DESC'): void
    {
        $exprs = $this->seriesRatingExprs();

        $this->bulkSortByExpression(
            table: 'series',
            whereSql: 'category_id = ?',
            whereBindings: [$record->id],
            isNullExprByDriver: $exprs['isNull'],
            valueExprByDriver: $exprs['value'],
            direction: strtoupper($order) === 'DESC' ? 'DESC' : 'ASC',
            fallbackQuery: fn () => $record->series(),
        );
    }

    /**
     * Sort ALL VOD channels in a playlist globally by rating.
     * Assigns unique sort numbers 1..N across all groups so there are no collisions.
     */
    public function bulkSortPlaylistVodByRating(Playlist $playlist, string $order = 'DESC'): void
    {
        $exprs = $this->channelRatingExprs();

        $this->bulkSortByExpression(
            table: 'channels',
            whereSql: 'playlist_id = ? AND is_vod IS TRUE',
            whereBindings: [$playlist->id],
            isNullExprByDriver: $exprs['isNull'],
            valueExprByDriver: $exprs['value'],
            direction: strtoupper($order) === 'DESC' ? 'DESC' : 'ASC',
            fallbackQuery: fn () => Channel::where('playlist_id', $playlist->id)->where('is_vod', true),
        );
    }

    /**
     * Sort ALL series in a playlist globally by rating.
     * Assigns unique sort numbers 1..N across all categories so there are no collisions.
     */
    public function bulkSortPlaylistSeriesByRating(Playlist $playlist, string $order = 'DESC'): void
    {
        $exprs = $this->seriesRatingExprs();

        $this->bulkSortByExpression(
            table: 'series',
            whereSql: 'playlist_id = ?',
            whereBindings: [$playlist->id],
            isNullExprByDriver: $exprs['isNull'],
            valueExprByDriver: $exprs['value'],
            direction: strtoupper($order) === 'DESC' ? 'DESC' : 'ASC',
            fallbackQuery: fn () => Series::where('playlist_id', $playlist->id),
        );
    }

    /**
     * Driver-specific pieces for the "most recent activity" series sort: each
     * series ranks by the air date of its most recently released episode,
     * falling back to series.release_date when none of its episodes carry a
     * date (e.g. episodes not fetched yet). Series with neither sink to the
     * bottom via bulkSortByExpression()'s NULL handling.
     *
     * Episode dates come from whichever source populated them: provider or
     * media-server `info->release_date`, TMDB `info->releasedate`, or the
     * AIOStreams `aio_air_date` column. Episode and series dates alike are
     * cut to their YYYY-MM-DD prefix so mixed date/datetime formats rank
     * consistently, and dates after today are ignored so scheduled (unaired)
     * episodes or upcoming premieres don't count as activity.
     *
     * The joined derived table takes two `?` bindings for today's date
     * (episode guard, then series guard) followed by $seriesScopeSql's.
     *
     * @param  string  $seriesScopeSql  WHERE clause on the `s` (series) alias, with `?` placeholders
     * @return array{isNull: array{mysql: string, pgsql: string, sqlite: string}, value: array{mysql: string, pgsql: string, sqlite: string}, join: array{mysql: string, pgsql: string, sqlite: string}, activity: array{mysql: string, pgsql: string, sqlite: string}}
     */
    private function seriesRecentActivityExprs(string $seriesScopeSql): array
    {
        $episodeDate = [
            // JSON_UNQUOTE() turns a stored JSON null into the string 'null', so filter that out too.
            'mysql' => "SUBSTR(COALESCE(
                NULLIF(NULLIF(JSON_UNQUOTE(JSON_EXTRACT(e.info, '$.release_date')), ''), 'null'),
                NULLIF(NULLIF(JSON_UNQUOTE(JSON_EXTRACT(e.info, '$.releasedate')), ''), 'null'),
                CAST(e.aio_air_date AS CHAR)
            ), 1, 10)",
            'pgsql' => "SUBSTR(COALESCE(
                NULLIF(e.info->>'release_date', ''),
                NULLIF(e.info->>'releasedate', ''),
                e.aio_air_date::text
            ), 1, 10)",
            'sqlite' => "SUBSTR(COALESCE(
                NULLIF(json_extract(e.info, '$.release_date'), ''),
                NULLIF(json_extract(e.info, '$.releasedate'), ''),
                CAST(e.aio_air_date AS TEXT)
            ), 1, 10)",
        ];
        $seriesDate = "SUBSTR(NULLIF(s.release_date, ''), 1, 10)";

        $activity = [];
        $join = [];
        $raw = [];
        foreach ($episodeDate as $driver => $expr) {
            $activity[$driver] = "COALESCE(MAX(CASE WHEN {$expr} <= ? THEN {$expr} END), CASE WHEN {$seriesDate} <= ? THEN {$seriesDate} END)";
            $join[$driver] = "LEFT JOIN (SELECT s.id AS series_id, {$activity[$driver]} AS latest_activity_date FROM series s LEFT JOIN episodes e ON e.series_id = s.id WHERE {$seriesScopeSql} GROUP BY s.id, s.release_date) series_activity ON series_activity.series_id = series.id";
            $raw[$driver] = 'series_activity.latest_activity_date';
        }

        return ['isNull' => $raw, 'value' => $raw, 'join' => $join, 'activity' => $activity];
    }

    /**
     * Bulk-update series' sort order within a category by most recent
     * activity (latest released episode). See seriesRecentActivityExprs().
     */
    public function bulkSortCategorySeriesByRecentActivity(Category $record, string $order = 'DESC'): void
    {
        $this->bulkSortSeriesByRecentActivity(
            whereSql: 'category_id = ?',
            whereBindings: [$record->id],
            seriesScopeSql: 's.category_id = ?',
            direction: strtoupper($order) === 'DESC' ? 'DESC' : 'ASC',
            fallbackQuery: fn () => Series::where('category_id', $record->id),
        );
    }

    /**
     * Sort ALL series in a playlist globally by most recent activity (latest
     * released episode). Assigns unique sort numbers 1..N across all
     * categories so there are no collisions.
     */
    public function bulkSortPlaylistSeriesByRecentActivity(Playlist $playlist, string $order = 'DESC'): void
    {
        $this->bulkSortSeriesByRecentActivity(
            whereSql: 'playlist_id = ?',
            whereBindings: [$playlist->id],
            seriesScopeSql: 's.playlist_id = ?',
            direction: strtoupper($order) === 'DESC' ? 'DESC' : 'ASC',
            fallbackQuery: fn () => Series::where('playlist_id', $playlist->id),
        );
    }

    /**
     * Shared body of the two recent-activity sorts. $seriesScopeSql takes the
     * same bindings as $whereSql (the category or playlist id).
     *
     * @param  array<int, mixed>  $whereBindings
     * @param  \Closure(): Builder  $fallbackQuery
     */
    private function bulkSortSeriesByRecentActivity(string $whereSql, array $whereBindings, string $seriesScopeSql, string $direction, \Closure $fallbackQuery): void
    {
        $exprs = $this->seriesRecentActivityExprs($seriesScopeSql);
        $today = now()->toDateString();

        $this->bulkSortByExpression(
            table: 'series',
            whereSql: $whereSql,
            whereBindings: $whereBindings,
            isNullExprByDriver: $exprs['isNull'],
            valueExprByDriver: $exprs['value'],
            direction: $direction,
            fallbackQuery: fn () => $fallbackQuery()->leftJoinSub(
                DB::table('series as s')
                    ->leftJoin('episodes as e', 'e.series_id', '=', 's.id')
                    ->selectRaw("s.id AS series_id, {$exprs['activity']['sqlite']} AS latest_activity_date", [$today, $today])
                    ->whereRaw($seriesScopeSql, $whereBindings)
                    ->groupBy('s.id', 's.release_date'),
                'series_activity',
                'series_activity.series_id',
                '=',
                'series.id',
            ),
            joinSqlByDriver: $exprs['join'],
            joinBindings: [$today, $today, ...$whereBindings],
        );
    }

    /**
     * Sort channels INSIDE a CustomPlaylist only (pivot table),
     * without touching channels.sort (global).
     *
     * Ordering uses m3u_natural_sort_key() rather than a plain SQL string
     * ORDER BY — see naturalSortKey() for why. Sorting happens via a single
     * DB-side query on MySQL/Postgres/SQLite; only unsupported drivers fall
     * back to pulling rows into PHP.
     */
    public function bulkSortAlphaCustomPlaylistChannels(CustomPlaylist $playlist, Collection $channels, string $order = 'ASC', string $column = 'title'): void
    {
        $direction = strtoupper($order) === 'DESC' ? 'DESC' : 'ASC';
        $driver = DB::getPdo()->getAttribute(\PDO::ATTR_DRIVER_NAME);

        $orderByColumn = match ($column) {
            'title', null => 'COALESCE(c.title_custom, c.title)',
            'name' => 'COALESCE(c.name_custom, c.name)',
            'stream_id' => 'COALESCE(c.stream_id_custom, c.stream_id)',
            'channel' => 'COALESCE(ccp2.channel_number, c.channel)',
            default => throw new \InvalidArgumentException('Invalid sort column provided.'),
        };

        // Sub-channels follow their major number, taken from the same source as it
        $tiebreak = ($column === 'channel'
            ? ", COALESCE(CASE WHEN ccp2.channel_number IS NOT NULL THEN ccp2.channel_minor ELSE c.channel_minor END, 0) {$direction}"
            : '').", ccp2.channel_id {$direction}";

        $ids = $channels->pluck('id')->map(fn ($id) => (int) $id)->unique()->values()->all();
        if (empty($ids)) {
            return;
        }

        $idsSql = implode(',', $ids);
        $sortKeyExpr = $this->naturalSortKeyExpr($driver, $orderByColumn);

        // MySQL (8+)
        if ($driver === 'mysql') {
            DB::statement(
                "UPDATE channel_custom_playlist ccp
                 JOIN (
                    SELECT ccp2.channel_id,
                           ROW_NUMBER() OVER (ORDER BY {$sortKeyExpr} {$direction}{$tiebreak}) AS rn
                    FROM channel_custom_playlist ccp2
                    JOIN channels c ON c.id = ccp2.channel_id
                    WHERE ccp2.custom_playlist_id = ?
                      AND ccp2.channel_id IN ({$idsSql})
                 ) t ON t.channel_id = ccp.channel_id
                 SET ccp.sort = t.rn
                 WHERE ccp.custom_playlist_id = ?
                   AND ccp.channel_id IN ({$idsSql})",
                [$playlist->id, $playlist->id]
            );
        } elseif ($this->isPostgres($driver)) {
            // PostgreSQL
            DB::statement(
                "UPDATE channel_custom_playlist ccp
                 SET sort = t.rn
                 FROM (
                    SELECT ccp2.channel_id,
                           ROW_NUMBER() OVER (ORDER BY {$sortKeyExpr} {$direction}{$tiebreak}) AS rn
                    FROM channel_custom_playlist ccp2
                    JOIN channels c ON c.id = ccp2.channel_id
                    WHERE ccp2.custom_playlist_id = ?
                      AND ccp2.channel_id IN ({$idsSql})
                 ) t
                 WHERE ccp.custom_playlist_id = ?
                   AND ccp.channel_id = t.channel_id
                   AND ccp.channel_id IN ({$idsSql})",
                [$playlist->id, $playlist->id]
            );
        } elseif ($driver === 'sqlite') {
            // SQLite
            $this->registerSqliteNaturalSortFunction();
            DB::statement(
                "WITH ranked AS (
                    SELECT ccp2.channel_id,
                           ROW_NUMBER() OVER (ORDER BY {$sortKeyExpr} {$direction}{$tiebreak}) AS rn
                    FROM channel_custom_playlist ccp2
                    JOIN channels c ON c.id = ccp2.channel_id
                    WHERE ccp2.custom_playlist_id = ?
                      AND ccp2.channel_id IN ({$idsSql})
                 )
                 UPDATE channel_custom_playlist
                 SET sort = (SELECT rn FROM ranked WHERE ranked.channel_id = channel_custom_playlist.channel_id)
                 WHERE custom_playlist_id = ?
                   AND channel_id IN ({$idsSql})",
                [$playlist->id, $playlist->id]
            );
        } else {
            // Fallback for other drivers: no natural-sort SQL function available,
            // so stream rows, sort in PHP, and persist with a single CASE update.
            // The subquery alias used above is ccp2; substitute before reuse here.
            $fallbackOrderByColumn = str_replace('ccp2.', 'ccp.', $orderByColumn);

            $rows = [];
            foreach (
                DB::table('channel_custom_playlist as ccp')
                    ->join('channels as c', 'c.id', '=', 'ccp.channel_id')
                    ->where('ccp.custom_playlist_id', $playlist->id)
                    ->whereIn('ccp.channel_id', $ids)
                    ->select(['ccp.channel_id as id', DB::raw("{$fallbackOrderByColumn} as value")])
                    ->cursor() as $row
            ) {
                $rows[] = ['id' => (int) $row->id, 'value' => (string) $row->value];
            }

            $orderedIds = $this->naturalSortIds($rows, $direction);
            if (empty($orderedIds)) {
                return;
            }

            $cases = [];
            foreach ($orderedIds as $i => $id) {
                $cases[] = "WHEN {$id} THEN ".($i + 1);
            }

            $casesSql = implode(' ', $cases);
            $orderedIdsSql = implode(',', $orderedIds);

            DB::statement(
                "UPDATE channel_custom_playlist
                 SET sort = CASE channel_id {$casesSql} END
                 WHERE custom_playlist_id = {$playlist->id}
                   AND channel_id IN ({$orderedIdsSql})"
            );
        }

        EpgCacheService::clearForCustomPlaylistId($playlist->id);
    }

    /**
     * Recount channel numbers INSIDE a CustomPlaylist only (pivot table),
     * without touching channels.channel (global).
     */
    public function bulkRecountCustomPlaylistChannels(CustomPlaylist $playlist, Collection $channels, int $start = 1): void
    {
        $offset = max(0, $start - 1);
        $driver = DB::getPdo()->getAttribute(\PDO::ATTR_DRIVER_NAME);

        $ids = $channels->pluck('id')->map(fn ($id) => (int) $id)->unique()->values()->all();
        if (empty($ids)) {
            return;
        }

        $idsSql = implode(',', $ids);

        // MySQL (8+)
        if ($driver === 'mysql') {
            DB::statement(
                "UPDATE channel_custom_playlist ccp
                 JOIN (
                    SELECT ccp2.channel_id,
                           ROW_NUMBER() OVER (ORDER BY COALESCE(ccp2.sort, c.sort), c.channel, c.id) AS rn
                    FROM channel_custom_playlist ccp2
                    JOIN channels c ON c.id = ccp2.channel_id
                    WHERE ccp2.custom_playlist_id = ?
                      AND ccp2.channel_id IN ({$idsSql})
                 ) t ON t.channel_id = ccp.channel_id
                 SET ccp.channel_number = t.rn + ?, ccp.channel_minor = NULL
                 WHERE ccp.custom_playlist_id = ?
                   AND ccp.channel_id IN ({$idsSql})",
                [$playlist->id, $offset, $playlist->id]
            );
        } elseif ($this->isPostgres($driver)) {
            // Postgres
            DB::statement(
                "UPDATE channel_custom_playlist ccp
                 SET channel_number = t.rn + ?, channel_minor = NULL
                 FROM (
                    SELECT ccp2.channel_id,
                           ROW_NUMBER() OVER (ORDER BY COALESCE(ccp2.sort, c.sort), c.channel, c.id) AS rn
                    FROM channel_custom_playlist ccp2
                    JOIN channels c ON c.id = ccp2.channel_id
                    WHERE ccp2.custom_playlist_id = ?
                      AND ccp2.channel_id IN ({$idsSql})
                 ) t
                 WHERE ccp.custom_playlist_id = ?
                   AND ccp.channel_id = t.channel_id
                   AND ccp.channel_id IN ({$idsSql})",
                [$offset, $playlist->id, $playlist->id]
            );
        } elseif ($driver === 'sqlite') {
            // SQLite
            DB::statement(
                "WITH ranked AS (
                    SELECT ccp2.channel_id AS channel_id,
                           ROW_NUMBER() OVER (ORDER BY COALESCE(ccp2.sort, c.sort), c.channel, c.id) AS rn
                    FROM channel_custom_playlist ccp2
                    JOIN channels c ON c.id = ccp2.channel_id
                    WHERE ccp2.custom_playlist_id = ?
                      AND ccp2.channel_id IN ({$idsSql})
                 )
                 UPDATE channel_custom_playlist
                 SET channel_number = (SELECT rn FROM ranked WHERE ranked.channel_id = channel_custom_playlist.channel_id) + ?, channel_minor = NULL
                 WHERE custom_playlist_id = ?
                   AND channel_id IN ({$idsSql})",
                [$playlist->id, $offset, $playlist->id]
            );
        } else {
            // Fallback: CASE update (other DB drivers)
            $orderedIds = DB::table('channel_custom_playlist as ccp')
                ->join('channels as c', 'c.id', '=', 'ccp.channel_id')
                ->where('ccp.custom_playlist_id', $playlist->id)
                ->whereIn('ccp.channel_id', $ids)
                ->orderByRaw('COALESCE(ccp.sort, c.sort)')
                ->orderBy('c.channel')
                ->orderBy('c.id')
                ->pluck('ccp.channel_id')
                ->map(fn ($id) => (int) $id)
                ->all();

            if (empty($orderedIds)) {
                return;
            }

            $cases = [];
            $i = $start;
            foreach ($orderedIds as $id) {
                $cases[] = "WHEN {$id} THEN {$i}";
                $i++;
            }

            $casesSql = implode(' ', $cases);
            $orderedIdsSql = implode(',', $orderedIds);

            DB::statement(
                "UPDATE channel_custom_playlist
                 SET channel_number = CASE channel_id {$casesSql} END, channel_minor = NULL
                 WHERE custom_playlist_id = {$playlist->id}
                   AND channel_id IN ({$orderedIdsSql})"
            );
        }

        EpgCacheService::clearForCustomPlaylistId($playlist->id);
    }
}
