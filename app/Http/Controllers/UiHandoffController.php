<?php

namespace App\Http\Controllers;

use App\Models\User;
use App\Providers\Filament\AdminPanelProvider;
use Illuminate\Http\RedirectResponse;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Auth;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Str;

/**
 * Moves a signed-in user between the Rust app's UI and this panel (under `/prev`) while pages
 * are ported, with one-time tokens (a minute long) in the shared cache, so signing in or out of
 * one does the same in the other.
 */
class UiHandoffController extends Controller
{
    /**
     * The UI's user (`ui-handoff:{token}`), signed in here, then on to their page in the panel.
     */
    public function signIn(Request $request, string $token): RedirectResponse
    {
        $user = $this->handedOver("ui-handoff:{$token}");
        if ($user && Auth::id() !== $user->id) {
            Auth::login($user);
            $request->session()->regenerate();
        }

        $target = (string) $request->query('to', '');
        $panel = '/'.AdminPanelProvider::PATH;
        if ($target !== $panel && ! Str::startsWith($target, "{$panel}/")) {
            $target = $panel;
        }

        return redirect()->to($target);
    }

    /**
     * The UI signed its user out (`ui-handoff:{token}`): signs them out here too, then back to
     * the sign-in page.
     */
    public function signOut(Request $request, string $token): RedirectResponse
    {
        $user = $this->handedOver("ui-handoff:{$token}");
        if ($user && Auth::id() === $user->id) {
            Auth::logout();
            $request->session()->invalidate();
            $request->session()->regenerateToken();
        }

        return redirect()->to('/'.trim(config('app.login_path', 'login'), '/'));
    }

    /**
     * The panel's user, handed to the UI (`ui-handoff-in:{token}`): how users who sign in here
     * (with SSO or two-factor) reach it. Guests sign in first and come back.
     */
    public function toUi(): RedirectResponse
    {
        if (! Auth::check()) {
            return redirect()->guest(filament()->getPanel('admin')->getLoginUrl());
        }

        $token = Str::random(40);
        Cache::put("ui-handoff-in:{$token}", Auth::id(), 60);

        return redirect()->to("/handoff/{$token}");
    }

    private function handedOver(string $key): ?User
    {
        $userId = Cache::pull($key);

        return $userId ? User::query()->find((int) $userId) : null;
    }
}
