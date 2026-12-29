<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    public $withinTransaction = false;

    private const INDEX = 'channels_xtream_live_id_unique';

    public function up(): void
    {
        $driver = DB::getDriverName();
        $columns = ['url', 'source_id', 'playlist_id', 'custom_playlist_id', 'user_id', 'is_vod', 'network_id', 'aio_integration_id'];
        $randomId = match ($driver) {
            'pgsql' => "replace(gen_random_uuid()::text, '-', '')",
            'sqlite' => 'lower(hex(randomblob(16)))',
            'mysql', 'mariadb' => "replace(uuid(), '-', '')",
        };

        // Install before backfilling so concurrent imports cannot insert without
        // an identity, or replace a backfilled source under the same identity.
        DB::transaction(function () use ($driver, $columns, $randomId): void {
            if (! Schema::hasColumn('channels', 'xtream_live_id')) {
                Schema::table('channels', function (Blueprint $table): void {
                    $table->string('xtream_live_id', 32)->nullable();
                });
            }
            $this->dropTriggers($driver);

            // Observers cannot see the importer upserts and other bulk writes.
            // A raw source change is not proof of continuity. An editor's URL
            // override (url_custom) explicitly edits the existing source instead.
            if ($driver === 'pgsql') {
                $changed = implode(' OR ', array_map(fn (string $c): string => "OLD.$c IS DISTINCT FROM NEW.$c", $columns));
                DB::unprepared(<<<SQL
                    CREATE FUNCTION set_xtream_live_id() RETURNS trigger LANGUAGE plpgsql AS $$
                    BEGIN
                        IF TG_OP = 'INSERT' OR ($changed) THEN
                            NEW.xtream_live_id := CASE WHEN NEW.is_vod = false THEN $randomId END;
                        END IF;
                        RETURN NEW;
                    END;
                    $$
                    SQL);
                DB::unprepared('CREATE TRIGGER channels_xtream_live_id BEFORE INSERT OR UPDATE OF '.implode(', ', $columns).' ON channels FOR EACH ROW EXECUTE FUNCTION set_xtream_live_id()');
            } elseif ($driver === 'sqlite') {
                $changed = implode(' OR ', array_map(fn (string $c): string => "OLD.$c IS NOT NEW.$c", $columns));
                $assign = "UPDATE channels SET xtream_live_id = CASE WHEN NEW.is_vod = 0 THEN $randomId END WHERE id = NEW.id;";
                DB::unprepared("CREATE TRIGGER channels_xtream_live_id_insert AFTER INSERT ON channels BEGIN $assign END");
                DB::unprepared('CREATE TRIGGER channels_xtream_live_id_update AFTER UPDATE OF '.implode(', ', $columns)." ON channels WHEN $changed BEGIN $assign END");
            } else {
                $changed = implode(' OR ', array_map(fn (string $c): string => "NOT (BINARY OLD.$c <=> BINARY NEW.$c)", $columns));
                $assign = "SET NEW.xtream_live_id = CASE WHEN NEW.is_vod = 0 THEN $randomId END;";
                DB::unprepared("CREATE TRIGGER channels_xtream_live_id_insert BEFORE INSERT ON channels FOR EACH ROW BEGIN $assign END");
                DB::unprepared("CREATE TRIGGER channels_xtream_live_id_update BEFORE UPDATE ON channels FOR EACH ROW BEGIN IF $changed THEN $assign END IF; END");
            }
        });

        // Bound each update and never overwrite an identity assigned by a concurrent write.
        DB::table('channels')->where('is_vod', false)->whereNull('xtream_live_id')->select('id')->chunkById(1000, function ($rows) use ($randomId): void {
            DB::table('channels')->whereIn('id', $rows->pluck('id'))->where('is_vod', false)->whereNull('xtream_live_id')
                ->update(['xtream_live_id' => DB::raw($randomId)]);
        });

        if ($driver === 'pgsql') {
            if (DB::table('pg_index')->whereRaw('indexrelid = to_regclass(?)', [self::INDEX])->where('indisvalid', false)->exists()) {
                DB::statement('DROP INDEX CONCURRENTLY '.self::INDEX);
            }
            DB::statement('CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS '.self::INDEX.' ON channels (xtream_live_id)');
        } elseif (! Schema::hasIndex('channels', self::INDEX)) {
            Schema::table('channels', function (Blueprint $table): void {
                $table->unique('xtream_live_id', self::INDEX);
            });
        }
    }

    public function down(): void
    {
        $driver = DB::getDriverName();
        $this->dropTriggers($driver);
        if ($driver === 'pgsql') {
            DB::statement('DROP INDEX CONCURRENTLY IF EXISTS '.self::INDEX);
        } else {
            Schema::table('channels', fn (Blueprint $table) => $table->dropUnique(self::INDEX));
        }
        Schema::table('channels', fn (Blueprint $table) => $table->dropColumn('xtream_live_id'));
    }

    private function dropTriggers(string $driver): void
    {
        if ($driver === 'pgsql') {
            DB::unprepared('DROP TRIGGER IF EXISTS channels_xtream_live_id ON channels');
            DB::unprepared('DROP FUNCTION IF EXISTS set_xtream_live_id()');
        } else {
            DB::unprepared('DROP TRIGGER IF EXISTS channels_xtream_live_id_insert');
            DB::unprepared('DROP TRIGGER IF EXISTS channels_xtream_live_id_update');
        }
    }
};
