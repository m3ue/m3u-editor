<?php

namespace App\Exceptions;

use Exception;

/**
 * Thrown when Schedules Direct rejects the token: TOKEN_EXPIRED (4006), or an
 * HTTP 403 token error such as TOKEN_MISSING (1004), TOKEN_INVALID (1010) or
 * INVALID_USER (4003) on a data or /image endpoint.
 *
 * The stored token has already been cleared by the time this is thrown, so a
 * caller may perform exactly one controlled re-authentication and retry.
 */
class SchedulesDirectTokenExpiredException extends Exception
{
    //
}
