<?php

namespace App\Panel\StreamProfiles;

use App\Models\StreamProfile;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Generate Default Profiles: the stock transcoding and resolver profiles, created for the user
 * (who can use the proxy, as the Stream Profiles list requires).
 */
class GenerateDefaultStreamProfiles extends PanelAction
{
    public const PATH = 'stream-profiles/generate-defaults';

    /**
     * The profiles created, in order.
     *
     * @var list<array{name: string, description: string, backend: string, format: string, args: string}>
     */
    public const DEFAULTS = [
        [
            'name' => 'Default Live Profile',
            'description' => 'Optimized for live streaming content with CBR encoding.',
            'backend' => 'ffmpeg',
            'format' => 'ts',
            'args' => '-fflags +genpts -i {input_url} -c:v libx264 -preset faster -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|2500k} -c:a aac -b:a {audio_bitrate|128k} -f mpegts {output_args|pipe:1}',
        ],
        [
            'name' => 'Default HLS Profile',
            'description' => 'Optimized for live streaming with low latency, better buffering, and CBR encoding.',
            'backend' => 'ffmpeg',
            'format' => 'm3u8',
            'args' => '-fflags +genpts -i {input_url} -c:v libx264 -preset faster -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|2500k} -c:a aac -b:a {audio_bitrate|128k} -hls_time 2 -hls_list_size 30 -hls_flags program_date_time -f hls {output_args|index.m3u8}',
        ],
        [
            'name' => 'Default HLS fMP4 Profile',
            'description' => 'HLS with fragmented MP4 (CMAF) segments - required for Apple AVKit on tvOS to play HEVC/H.265 streams.',
            'backend' => 'ffmpeg',
            'format' => 'm3u8',
            'args' => '-fflags +genpts -i {input_url} -c:v libx264 -preset faster -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|2500k} -c:a aac -b:a {audio_bitrate|128k} -hls_time 2 -hls_list_size 30 -hls_flags program_date_time -hls_segment_type fmp4 -f hls {output_args|index.m3u8}',
        ],
        [
            'name' => 'HDHomeRun / OTA Live',
            'description' => 'For ATSC OTA broadcasts (HDHomeRun). Deinterlaces MPEG-2, encodes to H.264 High Profile Level 4.1 with superfast preset, and converts audio to AAC stereo.',
            'backend' => 'ffmpeg',
            'format' => 'ts',
            'args' => '-fflags +genpts -i {input_url} -max_muxing_queue_size 1024 -vf yadif=1:-1:0 -c:v libx264 -preset superfast -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|5000k} -fps_mode vfr -profile:v high -level 41 -c:a aac -b:a {audio_bitrate|128k} -ac 2 -f mpegts {output_args|pipe:1}',
        ],
        [
            'name' => 'Default Streamlink Profile',
            'description' => 'For platforms like Twitch and YouTube - extracts the stream directly without re-encoding.',
            'backend' => 'streamlink',
            'format' => 'ts',
            'args' => 'best --hls-live-edge 3',
        ],
        [
            'name' => 'Default yt-dlp Profile',
            'description' => 'For platforms supported by yt-dlp - extracts the best available quality without re-encoding.',
            'backend' => 'ytdlp',
            'format' => 'ts',
            'args' => 'bestvideo+bestaudio/best --no-playlist',
        ],
    ];

    /**
     * @param  array<string, mixed>  $input
     * @return array{created: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        abort_unless($user->canUseProxy(), 403, 'This action is unauthorized.');

        $created = [];
        foreach (self::DEFAULTS as $profile) {
            $created[] = StreamProfile::query()->create(['user_id' => $user->id, ...$profile])->id;
        }

        return ['created' => $created];
    }
}
