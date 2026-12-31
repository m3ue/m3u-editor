<?php

use App\Filament\Resources\StreamProfiles\Pages\ListStreamProfiles;
use App\Models\StreamProfile;
use App\Models\User;
use App\Services\M3uProxyService;
use Filament\Actions\EditAction;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\Client\Request;
use Illuminate\Support\Facades\Http;
use Livewire\Livewire;

uses(RefreshDatabase::class);

it('has the proxy restrict FFmpeg profiles that an admin did not write', function (bool $isAdmin) {
    Http::fake(['*' => Http::response(['stream_id' => 'abc'])]);
    $profile = StreamProfile::factory()->create([
        'user_id' => User::factory()->create(['is_admin' => $isAdmin])->id,
        'backend' => 'ffmpeg',
        'args' => '-i {input_url} -f mpegts {output_args}',
    ]);

    $create = new ReflectionMethod(M3uProxyService::class, 'createTranscodedStream');
    $create->invoke(app(M3uProxyService::class), 'http://provider.test/1.ts', $profile);

    Http::assertSent(fn (Request $request) => str_ends_with($request->url(), '/transcode')
        && $request['restrict_profile'] === ! $isAdmin);
})->with(['admin' => true, 'other user' => false]);

it('lets only admins set a cookies file on the proxy', function (bool $isAdmin) {
    Http::fake(['*' => Http::response([])]);
    config(['proxy.m3u_proxy_host' => 'http://localhost', 'proxy.m3u_proxy_token' => 'test-token']);
    $user = User::factory()->create(['is_admin' => $isAdmin, 'permissions' => ['use_proxy']]);
    // Shared by an admin, with its cookies
    $profile = StreamProfile::factory()->for($user)->streamlink()->create(['cookies_path' => '/app/shared.txt']);
    $this->actingAs($user);

    Livewire::test(ListStreamProfiles::class)
        ->mountTableAction(EditAction::class, $profile)
        ->{$isAdmin ? 'assertFormFieldVisible' : 'assertFormFieldHidden'}('cookies_path')
        ->setTableActionData(['name' => 'Renamed', 'cookies_path' => '/app/other.txt'])
        ->callMountedTableAction()
        ->assertHasNoTableActionErrors();

    expect($profile->refresh())
        ->name->toBe('Renamed')
        ->cookies_path->toBe($isAdmin ? '/app/other.txt' : '/app/shared.txt');
})->with(['admin' => true, 'other user' => false]);
