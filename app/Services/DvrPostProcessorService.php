<?php

namespace App\Services;

use App\Models\DvrRecording;
use Exception;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;

/**
 * DvrPostProcessorService - A recording's library file name.
 *
 * The Rust app post-processes finished recordings (`dvr.post_process`, its
 * `src/dvr/post_process.rs`): the HLS download, the join, comskip and the library
 * hand-off. These are the naming rules it ports, kept for `dvr:seed-demo`, which files
 * its demo clips the same way. A change here must land there too.
 */
class DvrPostProcessorService
{
    /**
     * Build the final output path for the recording (relative to the dvr disk).
     *
     * Pattern: library/{Year}/{Title}/Title - SXXEYY.{ext}
     * or:       library/{Year}/{Title}/Title - YYYY-MM-DD.{ext}
     *
     * The extension is derived from the DvrSetting's dvr_output_format (mp4, mkv, ts).
     */
    public function buildOutputPath(DvrRecording $recording): string
    {
        $title = $this->sanitizeFileName($recording->title);
        $year = ($recording->programme_start ?? $recording->scheduled_start)?->format('Y') ?? now()->format('Y');
        $ext = $recording->dvrSetting?->dvr_output_format ?? 'mp4';

        if ($recording->season !== null && $recording->episode !== null) {
            $episode = sprintf('%s - S%02dE%02d', $title, $recording->season, $recording->episode);
        } else {
            $date = ($recording->programme_start ?? $recording->scheduled_start)?->format('Y-m-d') ?? now()->format('Y-m-d');
            $episode = "{$title} - {$date}";
        }

        return "library/{$year}/{$title}/{$episode}.{$ext}";
    }

    /**
     * Pick and claim a library path for this recording that no other recording uses.
     *
     * buildOutputPath() is only unique per title + date (or season/episode), so two
     * recordings of the same programme on the same day, or two jobs post-processing
     * at once, used to write the same file, the later one silently replacing the
     * earlier while both rows kept pointing at it. The first recording keeps the plain
     * name; later ones get " (2)", " (3)", ... before the extension.
     *
     * A name is claimed by creating the file exclusively (fopen 'x'), which is atomic
     * even when several post-processing workers race, and the claim is saved to
     * file_path straight away so a retried job reuses its own reservation instead of
     * taking another name.
     *
     * @throws Exception when no free name can be claimed
     */
    public function reserveOutputPath(DvrRecording $recording, string $disk): string
    {
        $storage = Storage::disk($disk);

        // A previous attempt of this same recording already claimed a name. Reuse it only
        // if no other recording uses it: a legacy file shared by two rows (from before
        // names were unique) belongs to the other row too, so a reprocessed row gets its own.
        // The saved extension must also match the current output format: if the format was
        // changed before a re-run, fall through and build a fresh path with the new one.
        $outputExtension = strtolower($recording->dvrSetting?->dvr_output_format ?? 'mp4');
        if ($recording->file_path && str_starts_with($recording->file_path, 'library/')
            && strtolower(pathinfo($recording->file_path, PATHINFO_EXTENSION)) === $outputExtension
            && ! DvrRecording::where('file_path', $recording->file_path)->whereKeyNot($recording->getKey())->exists()) {
            $dir = dirname($storage->path($recording->file_path));
            if (! is_dir($dir) && ! @mkdir($dir, 0755, true) && ! is_dir($dir)) {
                throw new Exception("Could not create output directory: {$dir}");
            }

            return $recording->file_path;
        }

        $base = $this->buildOutputPath($recording);
        $dir = dirname($storage->path($base));
        if (! is_dir($dir) && ! @mkdir($dir, 0755, true) && ! is_dir($dir)) {
            throw new Exception("Could not create output directory: {$dir}");
        }

        for ($n = 1; $n <= 999; $n++) {
            $candidate = $n === 1 ? $base : preg_replace('/(\.[^.\/]+)$/', " ({$n})$1", $base);

            // Taken by another recording row (its file may even be missing right now).
            if (DvrRecording::where('file_path', $candidate)->whereKeyNot($recording->getKey())->exists()) {
                continue;
            }

            // Taken on disk (another recording, a worker racing us, or a stray file).
            $handle = @fopen($storage->path($candidate), 'x');
            if ($handle === false) {
                continue;
            }
            fclose($handle);

            $recording->update(['file_path' => $candidate]);

            if ($n > 1) {
                Log::info('DVR post-processing: output name already in use, using a numbered name', [
                    'recording_id' => $recording->id,
                    'wanted' => $base,
                    'file_path' => $candidate,
                ]);
            }

            return $candidate;
        }

        throw new Exception("Could not reserve a free output file name for {$base}");
    }

    /**
     * Sanitize a string for use as a file/directory name.
     */
    private function sanitizeFileName(string $name): string
    {
        // Remove characters not suitable for file names
        $name = preg_replace('/[\/\\\\:*?"<>|]/', '', $name);
        $name = trim($name, '. ');

        return $name ?: 'Unknown';
    }
}
