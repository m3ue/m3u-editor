<?php

namespace App\Services;

use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Auth\Access\AuthorizationException;
use Illuminate\Support\Facades\Http;
use Illuminate\Validation\ValidationException;
use Symfony\Component\HttpKernel\Exception\HttpException;

/**
 * Runs the panel's actions on the Rust app: a signed POST to its `/internal/panel/{PATH}`
 * (rust-worker/src/http/handlers/panel.rs), as the signed-in user. A request the Rust app hands back
 * (its `X-Accel-Redirect: /@php`, which nginx would otherwise act on) runs the PHP action
 * here instead, as do the SQLite tests, where the worker isn't enabled.
 *
 * Validation errors, refusals and missing records come back as the exceptions the PHP
 * action would have thrown, so a Filament action handles them the same way either way.
 */
class RustPanel
{
    /** Seconds a signature stays valid, either side of the server's clock. */
    public const SIGNATURE_LEEWAY = 300;

    public function __construct(private RustWorker $rustWorker) {}

    /**
     * @param  class-string<PanelAction>  $action
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public function run(string $action, array $input, ?User $user = null): array
    {
        $user ??= auth()->user();
        if (! $user instanceof User) {
            throw new AuthorizationException;
        }
        if (! $this->rustWorker->isEnabled()) {
            return app($action)->handle($user, $input);
        }

        $path = '/internal/panel/'.$action::PATH;
        $body = json_encode((object) $input, JSON_THROW_ON_ERROR);
        $timestamp = (string) time();
        $response = Http::baseUrl(rtrim((string) config('services.rust_worker.http_url'), '/'))
            ->withHeaders([
                'X-Panel-User' => (string) $user->id,
                'X-Panel-Timestamp' => $timestamp,
                'X-Panel-Signature' => self::signature($timestamp, $user->id, 'POST', $path, $body),
            ])
            ->acceptJson()
            ->timeout(600)
            ->withBody($body, 'application/json')
            ->post($path);

        if ($response->header('X-Accel-Redirect') !== '') {
            return app($action)->handle($user, $input);
        }

        return match ($response->status()) {
            200 => (array) $response->json(),
            422 => throw ValidationException::withMessages((array) $response->json('errors')),
            403 => throw new AuthorizationException((string) $response->json('message')),
            default => throw new HttpException($response->status(), (string) $response->json('message')),
        };
    }

    /**
     * The HMAC (SHA-256, with the app key) a panel request carries: its timestamp, acting
     * user, method, path and body, one per line.
     */
    public static function signature(string $timestamp, int $userId, string $method, string $path, string $body): string
    {
        return hash_hmac('sha256', implode("\n", [$timestamp, $userId, $method, $path, $body]), (string) config('app.key'));
    }
}
