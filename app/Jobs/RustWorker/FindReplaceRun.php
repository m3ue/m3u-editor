<?php

namespace App\Jobs\RustWorker;

use App\Jobs\CategoryFindAndReplace;
use App\Jobs\CategoryFindAndReplaceReset;
use App\Jobs\ChannelFindAndReplace;
use App\Jobs\ChannelFindAndReplaceReset;
use App\Jobs\EpgChannelFindAndReplace;
use App\Jobs\EpgChannelFindAndReplaceReset;
use App\Jobs\GroupFindAndReplace;
use App\Jobs\GroupFindAndReplaceReset;
use App\Jobs\SeriesFindAndReplace;
use App\Services\RustWorker;
use Exception;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `default` queue by the Rust worker once it ran a Find & Replace job or its
 * reset (`find-replace`): sends the PHP job's notification and resumes the chain the job was
 * part of. When the run failed, runs the chain's catch callbacks instead, as the failed PHP job
 * would.
 */
class FindReplaceRun
{
    /**
     * The jobs that hand their work to the worker.
     */
    public const JOBS = [
        ChannelFindAndReplace::class,
        ChannelFindAndReplaceReset::class,
        SeriesFindAndReplace::class,
        GroupFindAndReplace::class,
        GroupFindAndReplaceReset::class,
        CategoryFindAndReplace::class,
        CategoryFindAndReplaceReset::class,
        EpgChannelFindAndReplace::class,
        EpgChannelFindAndReplaceReset::class,
    ];

    /**
     * @param  array{result: array{updated: int, completed_in: float|int}, context: array{job: string, user_id: int, notify: bool, chain: ?string}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        if ($context['notify'] && in_array($context['job'], self::JOBS, true)) {
            $context['job']::notifyCompleted($context['user_id'], (int) $data['result']['updated'], (float) $data['result']['completed_in']);
        }

        app(RustWorker::class)->resumeChain($context['chain']);
        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array{job: string, user_id: int, notify: bool, chain: ?string}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        Log::error("Rust worker {$data['context']['job']} run failed: {$data['result']['message']}");
        app(RustWorker::class)->failChain($data['context']['chain'], new Exception($data['result']['message']));
        $job->delete();
    }
}
