<?php

namespace App\Exceptions;

use RuntimeException;

/**
 * The provider answered with a response that can never be cached as-is
 * (a partial range, an unsupported encoding, a malformed length). Retrying
 * would only download the same unusable response again.
 */
class UnusableCacheResponse extends RuntimeException
{
    //
}
