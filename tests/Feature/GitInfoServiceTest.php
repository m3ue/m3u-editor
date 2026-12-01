<?php

use App\Services\GitInfoService;
use Illuminate\Support\Facades\File;

beforeEach(function () {
    // Point base_path() at an empty directory so neither a .git-info file
    // nor a .git directory takes precedence over the config fallback.
    $this->basePath = storage_path('framework/testing/git-info-'.uniqid());
    File::ensureDirectoryExists($this->basePath);
    $this->originalBasePath = $this->app->basePath();
    $this->app->setBasePath($this->basePath);
});

afterEach(function () {
    $this->app->setBasePath($this->originalBasePath);
    File::deleteDirectory($this->basePath);
});

it('reads git info from config so it survives config caching', function () {
    config(['dev.git' => ['branch' => 'dev', 'commit' => 'abc123', 'tag' => 'v1.2.3']]);

    expect(app(GitInfoService::class)->getGitInfo())->toBe([
        'source' => 'environment',
        'branch' => 'dev',
        'commit' => 'abc123',
        'tag' => 'v1.2.3',
        'build_date' => null,
    ]);
});

it('falls back to master when no git info is configured', function () {
    config(['dev.git' => ['branch' => null, 'commit' => null, 'tag' => null]]);

    expect(app(GitInfoService::class)->getGitInfo())
        ->source->toBe('none')
        ->branch->toBe('master');
});
