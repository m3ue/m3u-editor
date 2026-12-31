<?php

use App\Providers\AppServiceProvider;
use App\Providers\Filament\AdminPanelProvider;
use App\Providers\HorizonServiceProvider;
use App\Providers\LogoServiceProvider;
use App\Providers\QueueMonitorServiceProvider;
use App\Providers\VersionServiceProvider;

return [
    AppServiceProvider::class,
    AdminPanelProvider::class,
    HorizonServiceProvider::class,
    LogoServiceProvider::class,
    QueueMonitorServiceProvider::class,
    VersionServiceProvider::class,
];
