<?php

namespace App\Panel\Epgs;

use App\Models\Epg;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\SchedulesDirectService;
use Illuminate\Support\Facades\Validator;

/**
 * Retry SchedulesDirect Login: clears the login block on every EPG of the provider account,
 * then processes this one.
 */
class RetrySchedulesDirectLogin extends PanelAction
{
    public const PATH = 'epgs/retry-sd-login';

    public function __construct(private SchedulesDirectService $schedulesDirect) {}

    /**
     * @param  array<string, mixed>  $input
     * @return array{processing: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $id = Validator::make($input, ['id' => ['required', 'integer']])->validate()['id'];
        /** @var Epg $epg */
        $epg = $this->authorizedOne($user, $id, Epg::class);

        $this->schedulesDirect->clearAuthBlock($epg);
        ProcessEpgs::startImport($epg);

        return ['processing' => [$epg->getKey()]];
    }
}
