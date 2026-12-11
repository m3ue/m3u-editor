<?php

use App\Models\User;
use Illuminate\Support\Facades\Crypt;
use Illuminate\Support\Facades\DB;

function runTwoFactorColumnsMigrationAgain(): void
{
    $migration = require database_path('migrations/2026_12_11_090000_add_two_factor_columns_to_users_table.php');
    $migration->down();
    $migration->up();
}

it('moves a panel app authentication secret to Fortify as confirmed', function () {
    $user = User::factory()->create(['app_authentication_secret' => 'JBSWY3DPEHPK3PXP']);
    $other = User::factory()->create();

    runTwoFactorColumnsMigrationAgain();

    $row = DB::table('users')->where('id', $user->id)->first();
    expect(Crypt::decrypt($row->two_factor_secret))->toBe('JBSWY3DPEHPK3PXP')
        ->and($row->two_factor_confirmed_at)->not->toBeNull()
        ->and($row->two_factor_recovery_codes)->toBeNull()
        ->and($row->app_authentication_secret)->not->toBeNull();

    $untouched = DB::table('users')->where('id', $other->id)->first();
    expect($untouched->two_factor_secret)->toBeNull()
        ->and($untouched->two_factor_confirmed_at)->toBeNull();
});

it('skips a panel secret it cannot decrypt', function () {
    $user = User::factory()->create();
    DB::table('users')->where('id', $user->id)->update(['app_authentication_secret' => 'not-encrypted']);

    runTwoFactorColumnsMigrationAgain();

    expect(DB::table('users')->where('id', $user->id)->value('two_factor_secret'))->toBeNull();
});
