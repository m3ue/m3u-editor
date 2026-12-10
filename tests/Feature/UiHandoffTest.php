<?php

declare(strict_types=1);

use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Cache;

uses(RefreshDatabase::class);

beforeEach(function () {
    // The default store is Redis; keep the tokens out of a real one
    config(['cache.default' => 'array']);
});

it('signs the UI user in to the panel once, then goes on to their page', function () {
    $user = User::factory()->create();
    Cache::put('ui-handoff:token-1', $user->id, 60);

    $this->get('/prev/handoff/token-1?to='.rawurlencode('/prev/playlists?tab=output'))
        ->assertRedirect('/prev/playlists?tab=output');
    $this->assertAuthenticatedAs($user);
    expect(Cache::has('ui-handoff:token-1'))->toBeFalse();
});

it('ignores unknown tokens and pages outside the panel', function () {
    $this->get('/prev/handoff/unknown?to='.rawurlencode('https://evil.test/prev'))
        ->assertRedirect('/prev');
    $this->assertGuest();

    $this->get('/prev/handoff/unknown?to='.rawurlencode('/prevent'))
        ->assertRedirect('/prev');
});

it('signs the panel user out when the UI does', function () {
    $user = User::factory()->create();
    Cache::put('ui-handoff:token-2', $user->id, 60);

    $this->actingAs($user)
        ->get('/prev/handoff/token-2/sign-out')
        ->assertRedirect('/login');
    $this->assertGuest();
});

it('leaves another user signed in to the panel', function () {
    $user = User::factory()->create();
    $other = User::factory()->create();
    Cache::put('ui-handoff:token-3', $other->id, 60);

    $this->actingAs($user)->get('/prev/handoff/token-3/sign-out');
    $this->assertAuthenticatedAs($user);
});

it('hands the panel user to the UI', function () {
    $user = User::factory()->create();

    $response = $this->actingAs($user)->get('/prev/to-ui');

    $token = str((string) $response->headers->get('Location'))->afterLast('/handoff/')->toString();
    $response->assertRedirect("/handoff/{$token}");
    expect(Cache::get("ui-handoff-in:{$token}"))->toBe($user->id);
});

it('sends guests to the panel sign-in before handing them to the UI', function () {
    $this->get('/prev/to-ui')->assertRedirect('/prev/login');
    expect(session('url.intended'))->toEndWith('/prev/to-ui');
});

it('auto signs in the configured user before any admin', function () {
    User::factory()->admin()->create();
    $configured = User::factory()->create(['email' => 'auto@example.com']);
    config(['auth.auto_login' => true, 'auth.auto_login_email' => 'auto@example.com']);

    $this->get('/prev/to-ui');

    $this->assertAuthenticatedAs($configured);
});

it('keeps the panel sign-in private when guests are not redirected to it', function () {
    config(['app.redirect_guest_to_login' => false]);

    $this->get('/prev/playlists')->assertRedirect('/not-found');
    $this->get('/prev/login')->assertOk();
});
