<?php

namespace App\Http\Middleware;

use Illuminate\Foundation\Http\Middleware\PreventRequestForgery as Middleware;

/**
 * Laravel's CSRF check, without its `XSRF-TOKEN` cookie: the Rust app's UI sets one of its own
 * at the same path, and nothing here reads PHP's (Livewire sends the page's token instead).
 */
class PreventRequestForgery extends Middleware
{
    /**
     * @var bool
     */
    protected $addHttpCookie = false;
}
