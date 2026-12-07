<?php

namespace App\Panel;

use App\Models\User;
use App\Services\RustPanel;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Support\Facades\Gate;
use Illuminate\Support\Facades\Validator;

/**
 * One action of the panel API: what a Filament action does, as the Rust app serves it at
 * `/internal/panel/{PATH}` (rust-worker/src/http/panel.rs). This class is the PHP side of
 * the same contract, which the SQLite tests run in-process and the Rust app hands back to.
 * It returns data, never UI: the Filament action builds its own notification from it.
 *
 * Implementations declare `public const PATH`, their path under `/internal/panel/`; every
 * one under app/Panel is routed (routes/panel.php). A Filament action calls `::run()`.
 */
abstract class PanelAction
{
    /**
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    abstract public function handle(User $user, array $input): array;

    /**
     * Run the action on the Rust app, as the signed-in user unless another is given.
     *
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public static function run(array $input, ?User $user = null): array
    {
        return app(RustPanel::class)->run(static::class, $input, $user);
    }

    /**
     * The records of `$model` that `$input['ids']` names, in that order, once the user may
     * `$ability` each: a missing one is a 404, a refused one a 403.
     *
     * @template TModel of Model
     *
     * @param  array<string, mixed>  $input
     * @param  class-string<TModel>  $model
     * @return Collection<int, TModel>
     */
    protected function authorized(User $user, array $input, string $model, string $ability = 'update'): Collection
    {
        $ids = $this->ids($input);
        $found = $model::query()->whereKey($ids)->get()->keyBy(fn (Model $record) => $record->getKey());
        $records = new Collection;
        foreach ($ids as $id) {
            $record = $found->get($id) ?? abort(404, class_basename($model).' not found.');
            Gate::forUser($user)->authorize($ability, $record);
            $records->push($record);
        }

        return $records;
    }

    /**
     * `$input['ids']` once the user owns each of those `$model` records (or is an admin), as
     * the model's owner policy decides: a missing one is a 404, a refused one a 403, the
     * first in `ids` order deciding. Checked as a set, in chunks, for selections too large
     * to load and authorize record by record (a Filament "select all").
     *
     * @param  array<string, mixed>  $input
     * @param  class-string<Model>  $model
     * @return list<int>
     */
    protected function owned(User $user, array $input, string $model): array
    {
        $ids = $this->ids($input);
        $owners = [];
        foreach (array_chunk($ids, 1000) as $chunk) {
            $owners += $model::query()->whereKey($chunk)->pluck('user_id', (new $model)->getKeyName())->all();
        }

        foreach ($ids as $id) {
            if (! array_key_exists($id, $owners)) {
                abort(404, class_basename($model).' not found.');
            }
            if (! $user->isAdmin() && (int) $owners[$id] !== $user->id) {
                abort(403, 'This action is unauthorized.');
            }
        }

        return array_map(intval(...), $ids);
    }

    /**
     * The validated `ids` of the records an action is for.
     *
     * @param  array<string, mixed>  $input
     * @return list<int|string>
     */
    private function ids(array $input): array
    {
        return Validator::make($input, [
            'ids' => ['required', 'array', 'min:1'],
            'ids.*' => ['required', 'integer', 'distinct'],
        ])->validate()['ids'];
    }
}
