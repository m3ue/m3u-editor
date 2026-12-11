<?php

namespace App\Panel;

use App\Models\Playlist;
use App\Models\User;
use App\Services\RustPanel;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Gate;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\Rule;
use ReflectionClass;

/**
 * One action of the panel API: what a Filament action does, as the Rust app serves it at
 * `/internal/panel/{PATH}` (rust-worker/src/http/handlers/panel.rs). This class is the PHP side of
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
     * Every action under app/Panel, by its `PATH`.
     *
     * @return array<string, class-string<PanelAction>>
     */
    public static function all(): array
    {
        static $actions = null;
        if ($actions !== null) {
            return $actions;
        }

        $actions = [];
        foreach (File::allFiles(app_path('Panel')) as $file) {
            $action = 'App\\Panel\\'.str_replace(['/', '.php'], ['\\', ''], $file->getRelativePathname());
            if (is_subclass_of($action, self::class) && ! (new ReflectionClass($action))->isAbstract()) {
                $actions[$action::PATH] = $action;
            }
        }

        return $actions;
    }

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
     * The records of an admin-only resource's `$model` that `$input['ids']` names, in that
     * order: anyone but an admin is refused (403), and a missing record is a 404.
     *
     * @template TModel of Model
     *
     * @param  array<string, mixed>  $input
     * @param  class-string<TModel>  $model
     * @return Collection<int, TModel>
     */
    protected function administered(User $user, array $input, string $model): Collection
    {
        $ids = $this->ids($input);
        abort_unless($user->isAdmin(), 403, 'This action is unauthorized.');
        $found = $model::query()->whereKey($ids)->get()->keyBy(fn (Model $record) => $record->getKey());

        $records = new Collection;
        foreach ($ids as $id) {
            $records->push($found->get($id) ?? abort(404, class_basename($model).' not found.'));
        }

        return $records;
    }

    /**
     * The one record of `$model` with key `$id`, once the user may `$ability` it: a 404 when
     * it's missing, a 403 when refused.
     *
     * @template TModel of Model
     *
     * @param  class-string<TModel>  $model
     * @return TModel
     */
    protected function authorizedOne(User $user, mixed $id, string $model, string $ability = 'update'): Model
    {
        return $this->authorized($user, ['ids' => [$id]], $model, $ability)->firstOrFail();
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
     * A bulk action's scope, checked: the selected `$model` records (`ids`), one playlist's
     * (`playlist_id`), or all the user's (`all_playlists`).
     *
     * @param  array<string, mixed>  $input
     * @param  class-string<Model>  $model
     * @return array{ids?: list<int>, playlist_id?: int|string|null, all_playlists?: bool|int|string}
     */
    protected function scope(User $user, array $input, string $model): array
    {
        $scope = Validator::make($input, [
            'all_playlists' => ['sometimes', 'boolean'],
            'playlist_id' => [
                Rule::requiredIf(! array_key_exists('ids', $input) && ! ($input['all_playlists'] ?? false)),
                'nullable',
                'integer',
            ],
        ])->validate();
        if (array_key_exists('ids', $input)) {
            return ['ids' => $this->owned($user, $input, $model)];
        }
        if (! ($scope['all_playlists'] ?? false)) {
            $this->authorizedOne($user, $scope['playlist_id'], Playlist::class);
        }

        return $scope;
    }

    /**
     * The validated `ids` of the records an action is for.
     *
     * @param  array<string, mixed>  $input
     * @return list<int|string>
     */
    protected function ids(array $input): array
    {
        return Validator::make($input, [
            'ids' => ['required', 'array', 'min:1'],
            'ids.*' => ['required', 'integer', 'distinct'],
        ])->validate()['ids'];
    }
}
