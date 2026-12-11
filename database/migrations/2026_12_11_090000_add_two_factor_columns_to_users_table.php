<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Crypt;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    /**
     * Fortify's two-factor columns, which the UI's sign-in and profile read. Users who set up
     * app authentication in the panel keep it: their secret moves over, encrypted the way
     * Fortify stores it (serialized), and counts as confirmed. Their recovery codes are bcrypt
     * hashes Fortify can't check, so they're not carried over; a user generates new ones from
     * the profile page. The panel's own columns stay as they are.
     */
    public function up(): void
    {
        Schema::table('users', function (Blueprint $table): void {
            $table->text('two_factor_secret')->nullable();
            $table->text('two_factor_recovery_codes')->nullable();
            $table->timestamp('two_factor_confirmed_at')->nullable();
        });

        DB::table('users')
            ->whereNotNull('app_authentication_secret')
            ->select(['id', 'app_authentication_secret'])
            ->lazyById()
            ->each(function (object $user): void {
                try {
                    $secret = Crypt::decryptString($user->app_authentication_secret);
                } catch (Throwable) {
                    return;
                }

                DB::table('users')->where('id', $user->id)->update([
                    'two_factor_secret' => Crypt::encrypt($secret),
                    'two_factor_confirmed_at' => now(),
                ]);
            });
    }

    public function down(): void
    {
        Schema::table('users', function (Blueprint $table): void {
            $table->dropColumn(['two_factor_secret', 'two_factor_recovery_codes', 'two_factor_confirmed_at']);
        });
    }
};
