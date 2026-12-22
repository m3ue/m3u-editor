<?php

namespace App\Listeners;

use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Str;
use RuntimeException;
use Wnx\LaravelBackupRestore\Events\DatabaseReset;

/**
 * pg_dump writes `COMMENT ON EXTENSION ...` for every extension it dumps, but
 * only the extension's owner may run it. The embedded database creates
 * `fuzzystrmatch` and `pg_trgm` as the `postgres` superuser, while the restore
 * runs as the app's own role, so the comment fails and (with `ON_ERROR_STOP=1`)
 * aborts the import right after `--reset` has dropped every table.
 *
 * The comments are cosmetic, so drop them from the unpacked plain-SQL dumps
 * before the import starts. New backups are dumped with `--no-comments`; this
 * keeps backups taken before that change restorable. Runs synchronously: the
 * `DatabaseReset` event fires after the archive is unpacked and before import.
 */
class StripExtensionCommentsFromBackupDumps
{
    /**
     * A complete single-line `COMMENT ON EXTENSION` statement, as pg_dump
     * writes it. Multi-line comment literals are left alone rather than cut in
     * half.
     */
    protected const string EXTENSION_COMMENT_PATTERN = "/^COMMENT ON EXTENSION [^\\s;]+ IS '(?:[^']|'')*';\\s*$/";

    public function handle(DatabaseReset $event): void
    {
        $pendingRestore = $event->pendingRestore;

        if (DB::connection($pendingRestore->connection)->getDriverName() !== 'pgsql') {
            return;
        }

        $disk = Storage::disk($pendingRestore->restoreDisk);

        // Compressed and custom-format dumps are skipped: the app writes
        // neither, and pg_restore reports a failed comment without aborting.
        $pendingRestore->getAvailableDbDumps()
            ->filter(fn (string $dump): bool => Str::endsWith($dump, '.sql'))
            ->each(fn (string $dump) => $this->stripExtensionComments($disk->path($dump)));
    }

    /**
     * Rewrite a plain-SQL dump without its `COMMENT ON EXTENSION` statements,
     * streaming line by line so large dumps are never held in memory.
     */
    public function stripExtensionComments(string $dumpPath): void
    {
        $input = fopen($dumpPath, 'rb');

        if ($input === false) {
            throw new RuntimeException("Unable to open database dump [{$dumpPath}] for reading.");
        }

        if (fread($input, 5) === 'PGDMP') {
            fclose($input);

            return;
        }

        rewind($input);

        $temporaryPath = $dumpPath.'.tmp';
        $output = fopen($temporaryPath, 'wb');

        if ($output === false) {
            fclose($input);

            throw new RuntimeException("Unable to open [{$temporaryPath}] for writing.");
        }

        $inCopyData = false;
        $strippedAny = false;

        try {
            while (($line = fgets($input)) !== false) {
                // COPY rows are table data, never statements.
                if ($inCopyData) {
                    $inCopyData = rtrim($line, "\r\n") !== '\.';
                } elseif (preg_match('/^COPY\s.*\sFROM\s+stdin;\s*$/i', $line) === 1) {
                    $inCopyData = true;
                } elseif (preg_match(static::EXTENSION_COMMENT_PATTERN, $line) === 1) {
                    $strippedAny = true;

                    continue;
                }

                fwrite($output, $line);
            }
        } finally {
            fclose($input);
            fclose($output);
        }

        if ($strippedAny) {
            rename($temporaryPath, $dumpPath);
        } else {
            unlink($temporaryPath);
        }
    }
}
