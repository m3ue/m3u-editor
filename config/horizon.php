<?php

use Illuminate\Support\Str;

// Horizon pool settings below accept env overrides for maxProcesses/maxTime/maxJobs/memory.
// env() returns the raw string when set, so a blank or non-numeric value (e.g. an empty
// line in a templated .env) would silently cast to 0 via (int) and stop that queue's
// workers dead. This falls back to the default instead in that case.
$horizonIntEnv = static function (string $key, int $default): int {
    $value = env($key);

    return is_numeric($value) ? (int) $value : $default;
};

$config = [

    /*
    |--------------------------------------------------------------------------
    | Horizon Domain
    |--------------------------------------------------------------------------
    |
    | This is the subdomain where Horizon will be accessible from. If this
    | setting is null, Horizon will reside under the same domain as the
    | application. Otherwise, this value will serve as the subdomain.
    |
    */

    'domain' => env('HORIZON_DOMAIN'),

    /*
    |--------------------------------------------------------------------------
    | Horizon Path
    |--------------------------------------------------------------------------
    |
    | This is the URI path where Horizon will be accessible from. Feel free
    | to change this path to anything you like. Note that the URI will not
    | affect the paths of its internal API that aren't exposed to users.
    |
    */

    'path' => env('HORIZON_PATH', 'laravel-horizon'),

    /*
    |--------------------------------------------------------------------------
    | Horizon Redis Connection
    |--------------------------------------------------------------------------
    |
    | This is the name of the Redis connection where Horizon will store the
    | meta information required for it to function. It includes the list
    | of supervisors, failed jobs, job metrics, and other information.
    |
    */

    'use' => 'default',

    /*
    |--------------------------------------------------------------------------
    | Horizon Redis Prefix
    |--------------------------------------------------------------------------
    |
    | This prefix will be used when storing all Horizon data in Redis. You
    | may modify the prefix when you are running multiple installations
    | of Horizon on the same server so that they don't have problems.
    |
    */

    'prefix' => env(
        'HORIZON_PREFIX',
        Str::slug(env('APP_NAME', 'laravel'), '_').'_horizon:'
    ),

    /*
    |--------------------------------------------------------------------------
    | Horizon Route Middleware
    |--------------------------------------------------------------------------
    |
    | These middleware will get attached onto each Horizon route, giving you
    | the chance to add your own middleware to this list or change any of
    | the existing middleware. Or, you can simply stick with this list.
    |
    */

    'middleware' => ['web'],

    /*
    |--------------------------------------------------------------------------
    | Queue Wait Time Thresholds
    |--------------------------------------------------------------------------
    |
    | This option allows you to configure when the LongWaitDetected event
    | will be fired. Every connection / queue combination may have its
    | own, unique threshold (in seconds) before this event is fired.
    |
    */

    'waits' => [
        'redis:default' => 60,
    ],

    /*
    |--------------------------------------------------------------------------
    | Job Trimming Times
    |--------------------------------------------------------------------------
    |
    | Here you can configure for how long (in minutes) you desire Horizon to
    | persist the recent and failed jobs. Typically, recent jobs are kept
    | for one hour while all failed jobs are stored for an entire week.
    |
    */

    'trim' => [
        'recent' => 60,
        'pending' => 60,
        'completed' => 60,
        'recent_failed' => 10080,
        'failed' => 10080,
        'monitored' => 10080,
    ],

    /*
    |--------------------------------------------------------------------------
    | Silenced Jobs
    |--------------------------------------------------------------------------
    |
    | Silencing a job will instruct Horizon to not place the job in the list
    | of completed jobs within the Horizon dashboard. This setting may be
    | used to fully remove any noisy jobs from the completed jobs list.
    |
    */

    'silenced' => [
        // App\Jobs\ExampleJob::class,
    ],

    /*
    |--------------------------------------------------------------------------
    | Metrics
    |--------------------------------------------------------------------------
    |
    | Here you can configure how many snapshots should be kept to display in
    | the metrics graph. This will get used in combination with Horizon's
    | `horizon:snapshot` schedule to define how long to retain metrics.
    |
    */

    'metrics' => [
        'trim_snapshots' => [
            'job' => 24,
            'queue' => 24,
        ],
    ],

    /*
    |--------------------------------------------------------------------------
    | Fast Termination
    |--------------------------------------------------------------------------
    |
    | When this option is enabled, Horizon's "terminate" command will not
    | wait on all of the workers to terminate unless the --wait option
    | is provided. Fast termination can shorten deployment delay by
    | allowing a new instance of Horizon to start while the last
    | instance will continue to terminate each of its workers.
    |
    */

    'fast_termination' => false,

    /*
    |--------------------------------------------------------------------------
    | Memory Limit (MB)
    |--------------------------------------------------------------------------
    |
    | This value describes the maximum amount of memory the Horizon master
    | supervisor may consume before it is terminated and restarted. For
    | configuring these limits on your workers, see the next section.
    |
    */

    'memory_limit' => 128,

    /*
    |--------------------------------------------------------------------------
    | Queue Worker Configuration
    |--------------------------------------------------------------------------
    |
    | Here you may define the queue worker settings used by your application
    | in all environments. These supervisors and settings handle all your
    | queued jobs and will be provisioned by Horizon during deployment.
    |
    */

    'defaults' => [
        'm3u-editor-queue' => [
            'connection' => 'redis',
            'queue' => ['default', 'import', 'file_sync'],
            'balance' => 'auto',
            'autoScalingStrategy' => 'time',
            // Set maxProcesses to 1 if using SQLite to avoid database locks
            'maxProcesses' => $horizonIntEnv('HORIZON_QUEUE_MAX_PROCESSES', env('DB_CONNECTION', 'sqlite') === 'sqlite' ? 1 : 12),
            // maxTime/maxJobs recycle a worker between jobs (never mid-job) to bound long-running memory growth.
            'maxTime' => $horizonIntEnv('HORIZON_QUEUE_MAX_TIME', 3600), // recycle worker hourly
            'maxJobs' => $horizonIntEnv('HORIZON_QUEUE_MAX_JOBS', 250),
            // memory recycles a worker after a job leaves it above this many MB. PHP keeps memory
            // a job used, so a worker would otherwise hold an import's peak until maxTime. It only
            // decides recycling, not how much a job may use; an idle worker uses about 50 MB.
            'memory' => $horizonIntEnv('HORIZON_QUEUE_MEMORY', 128), // MB
            'tries' => 3, // Number of times to attempt a job before marking it as failed
            'timeout' => 60 * 125, // Must stay shorter than the retry_after value set in queue.php
            'nice' => 0,
        ],

        'm3u-editor-plugin-queue' => [
            'connection' => 'plugin',
            'queue' => ['plugin-invocations'],
            'balance' => 'simple',
            'maxProcesses' => $horizonIntEnv('HORIZON_PLUGIN_MAX_PROCESSES', 1),
            'maxTime' => $horizonIntEnv('HORIZON_PLUGIN_MAX_TIME', 3600),
            'maxJobs' => $horizonIntEnv('HORIZON_PLUGIN_MAX_JOBS', 50),
            'memory' => $horizonIntEnv('HORIZON_PLUGIN_MEMORY', 128),
            'tries' => 1,
            // Must stay shorter than the 'plugin' connection retry_after in config/queue.php.
            'timeout' => $horizonIntEnv('HORIZON_PLUGIN_TIMEOUT', 60 * 60 * 6),
            'nice' => 5,
        ],

        // SchedulesDirect syncs ran here exclusively; the Rust worker's single-process
        // rust-sd-queue runs them now. maxProcesses defaults to 1 regardless of DB driver so
        // only one SD sync runs at a time across all accounts/EPGs - SD blocks accounts
        // that make concurrent/duplicate requests for the same station+date.
        'm3u-editor-sd-queue' => [
            'connection' => 'redis',
            'queue' => ['schedules-direct'],
            'balance' => 'simple',
            'maxProcesses' => $horizonIntEnv('HORIZON_SD_MAX_PROCESSES', 1),
            'maxTime' => $horizonIntEnv('HORIZON_SD_MAX_TIME', 3600), // recycle worker hourly
            'maxJobs' => $horizonIntEnv('HORIZON_SD_MAX_JOBS', 250),
            'memory' => $horizonIntEnv('HORIZON_SD_MEMORY', 128), // MB
            'tries' => 3,
            'timeout' => 60 * 125,
            'nice' => 0,
        ],

        'dvr-queue' => [
            'connection' => 'redis',
            'queue' => ['dvr', 'dvr-post', 'dvr-meta'],
            'balance' => 'auto',
            'autoScalingStrategy' => 'time',
            // Set maxProcesses to 1 if using SQLite to avoid database locks
            'maxProcesses' => $horizonIntEnv('HORIZON_DVR_MAX_PROCESSES', env('DB_CONNECTION', 'sqlite') === 'sqlite' ? 1 : 4),
            // Recordings can run up to the 1-hour timeout below, so maxTime is set to survive
            // two back-to-back recordings before recycling rather than churning after every job.
            'maxTime' => $horizonIntEnv('HORIZON_DVR_MAX_TIME', 7200),
            'maxJobs' => $horizonIntEnv('HORIZON_DVR_MAX_JOBS', 50),
            'memory' => $horizonIntEnv('HORIZON_DVR_MEMORY', 128), // MB
            'tries' => 2, // DVR jobs get fewer retries to avoid duplicate recordings
            'timeout' => 60 * 60, // 1 hour (long-running recordings)
            'nice' => 5,
        ],

        // ResolveAioStreamsChannel/ResolveAioStreamsEpisode run here exclusively, kept
        // low-concurrency and isolated from the general queue on purpose: bursts of
        // resolution jobs (e.g. bulk-add, or many exhausted failover chains around the
        // same time) hit AIOStreams and, transitively, debrid backends that penalize
        // aggressive/concurrent request patterns. Auto balancing idles at one worker
        // and adds the second only while jobs are waiting ('simple' kept both running).
        'aiostreams-queue' => [
            'connection' => 'redis',
            'queue' => ['aiostreams-resolve'],
            'balance' => 'auto',
            'autoScalingStrategy' => 'time',
            'minProcesses' => 1,
            'maxProcesses' => $horizonIntEnv('HORIZON_AIOSTREAMS_MAX_PROCESSES', 2),
            'maxTime' => $horizonIntEnv('HORIZON_AIOSTREAMS_MAX_TIME', 1800), // recycle every 30 min, jobs are short
            'maxJobs' => $horizonIntEnv('HORIZON_AIOSTREAMS_MAX_JOBS', 300),
            'memory' => $horizonIntEnv('HORIZON_AIOSTREAMS_MEMORY', 128), // MB
            'tries' => 1, // jobs handle their own empty-result retry/backoff internally
            'timeout' => 60 * 5,
            'nice' => 5,
        ],

        // Cached content downloads (DownloadCachedContentFile) run here only, so a
        // slow provider or a 1-hour download can't stall import/sync work. The job
        // itself allows one download per playlist at a time; maxProcesses caps
        // downloads across playlists. SQLite deployments collapse to 1 process.
        'cache-queue' => [
            'connection' => 'redis',
            'queue' => ['cache'],
            'balance' => 'auto',
            'autoScalingStrategy' => 'time',
            'minProcesses' => $horizonIntEnv('HORIZON_CACHE_MIN_PROCESSES', 1),
            'maxProcesses' => $horizonIntEnv('HORIZON_CACHE_MAX_PROCESSES', env('DB_CONNECTION', 'sqlite') === 'sqlite' ? 1 : 4),
            'maxTime' => $horizonIntEnv('HORIZON_CACHE_MAX_TIME', 3600),
            'maxJobs' => $horizonIntEnv('HORIZON_CACHE_MAX_JOBS', 50),
            'memory' => $horizonIntEnv('HORIZON_CACHE_MEMORY', 128),
            'tries' => 3,
            'timeout' => 60 * 60, // 1 hour - cached files can be multi-GB
            'nice' => 5,
        ],
    ],

    'environments' => [
        '*' => [
            // ...
        ],
    ],
];

// Horizon can't scale a queue below one worker, so with DVR switched off the DVR
// supervisor would still keep an idle worker on each of its three queues. Mirrors
// the global DVR gate (User::canUseDvr): DVR_ENABLED and proxy integration.
if (! (env('DVR_ENABLED', true) && env('M3U_PROXY_INTEGRATION_ENABLED', true))) {
    unset($config['defaults']['dvr-queue']);
}

// Same for the optional features: switching one off (which also hides it in the app
// and stops its background work) drops its supervisor, saving the supervisor plus its
// idle worker. Each mirrors the feature's own config flag, where only an explicit
// false disables it; unset, blank or other values keep it on.
$optionalFeatureSupervisors = [
    'PLUGINS_ENABLED' => 'm3u-editor-plugin-queue', // config('plugins.enabled')
    'SCHEDULES_DIRECT_ENABLED' => 'm3u-editor-sd-queue', // config('services.schedules_direct.enabled')
    'AIOSTREAMS_ENABLED' => 'aiostreams-queue', // config('services.aiostreams.enabled')
    'CACHED_CONTENT_ENABLED' => 'cache-queue', // config('cached_content.enabled')
];

foreach ($optionalFeatureSupervisors as $envKey => $supervisor) {
    if (env($envKey, true) === false) {
        unset($config['defaults'][$supervisor]);
    }
}

return $config;
