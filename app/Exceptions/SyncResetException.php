<?php

namespace App\Exceptions;

use RuntimeException;

/**
 * Ends a running import whose sync the user reset meanwhile. Not a failure: it
 * is never reported, and nothing is written for it.
 */
class SyncResetException extends RuntimeException
{
    public function __construct()
    {
        parent::__construct('The sync was reset');
    }
}
