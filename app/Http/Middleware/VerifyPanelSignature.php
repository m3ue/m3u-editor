<?php

namespace App\Http\Middleware;

use App\Models\User;
use App\Services\RustPanel;
use Closure;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Auth;
use Symfony\Component\HttpFoundation\Response;

/**
 * The panel API's caller is the editor itself: the request must carry a fresh signature
 * (App\Services\RustPanel::signature()) over its user, method, path and body. The user it
 * names is the one the action runs as.
 */
class VerifyPanelSignature
{
    public function handle(Request $request, Closure $next): Response
    {
        $userId = (string) $request->header('X-Panel-User', '');
        $timestamp = (string) $request->header('X-Panel-Timestamp', '');
        $signature = (string) $request->header('X-Panel-Signature', '');

        $fresh = ctype_digit($timestamp) && abs(time() - (int) $timestamp) <= RustPanel::SIGNATURE_LEEWAY;
        $valid = $fresh && ctype_digit($userId) && hash_equals(
            RustPanel::signature($timestamp, (int) $userId, $request->getMethod(), '/'.$request->path(), $request->getContent()),
            $signature,
        );
        $user = $valid ? User::find((int) $userId) : null;
        if (! $user) {
            return response()->json(['message' => 'Invalid panel signature.'], 401);
        }
        Auth::setUser($user);

        return $next($request);
    }
}
