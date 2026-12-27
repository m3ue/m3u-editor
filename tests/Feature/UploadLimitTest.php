<?php

use App\Filament\Pages\Backups;
use App\Filament\Resources\Epgs\Pages\ListEpgs;
use App\Filament\Resources\Playlists\Pages\CreatePlaylist;
use App\Models\User;
use Filament\Forms\Components\FileUpload;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Env;
use Illuminate\Support\Facades\Process;
use Livewire\Livewire;

uses(RefreshDatabase::class);

/**
 * config/livewire.php's upload settings with UPLOAD_MAX_MB set to $megabytes.
 *
 * @return array{rules: list<string>, field_max_size: int, max_upload_time: int}
 */
function uploadSettingsFor(?string $megabytes): array
{
    $repository = Env::getRepository();
    $original = $repository->get('UPLOAD_MAX_MB');

    try {
        $megabytes === null ? $repository->clear('UPLOAD_MAX_MB') : $repository->set('UPLOAD_MAX_MB', $megabytes);

        return (require config_path('livewire.php'))['temporary_file_upload'];
    } finally {
        $original === null ? $repository->clear('UPLOAD_MAX_MB') : $repository->set('UPLOAD_MAX_MB', $original);
    }
}

it('limits uploads to UPLOAD_MAX_MB', function (?string $megabytes, string $rule, int $fieldMaxSize) {
    $settings = uploadSettingsFor($megabytes);

    expect($settings['rules'])->toBe([$rule])
        ->and($settings['field_max_size'])->toBe($fieldMaxSize);
})->with([
    'unset keeps the 1 GB default' => [null, 'max:1024000', 1048576],
    'empty' => ['', 'max:1024000', 1048576],
    'zero' => ['0', 'max:1024000', 1048576],
    'negative' => ['-5', 'max:1024000', 1048576],
    'raised' => ['5120', 'max:5120000', 5242880],
    'lowered' => ['100', 'max:100000', 102400],
]);

it('gives the large file fields the upload limit', function (Closure $field) {
    config(['livewire.temporary_file_upload.field_max_size' => 2048]);
    $this->actingAs(User::factory()->admin()->create());

    expect($field()->getMaxSize())->toBe(2048);
})->with([
    'backup' => [fn (): FileUpload => Livewire::test(Backups::class)->mountAction('Upload Backup')
        ->instance()->getSchema('mountedActionSchema0')->getFlatFields(withHidden: true)['backup']],
    'playlist' => [fn (): FileUpload => Livewire::test(CreatePlaylist::class)
        ->instance()->getSchema('form')->getFlatFields(withHidden: true)['uploads']],
    'epg' => [fn (): FileUpload => Livewire::test(ListEpgs::class)->mountAction('create')
        ->instance()->getSchema('mountedActionSchema0')->getFlatFields(withHidden: true)['uploads']],
]);

it('normalizes UPLOAD_MAX_MB for nginx and PHP on container start', function (string $value, string $expected) {
    preg_match('/^if ! \[\[ "\$\{UPLOAD_MAX_MB.*?^export UPLOAD_MAX_MB=[^\n]+$/ms', file_get_contents(base_path('start-container')), $block);

    $result = Process::env(['UPLOAD_MAX_MB' => $value])
        ->run(['bash', '-c', $block[0]."\nprintf '\\n%s' \"\$UPLOAD_MAX_MB\""]);

    expect(last(explode("\n", $result->output())))->toBe($expected);
})->with([
    'empty' => ['', '1024'],
    'raised' => ['5120', '5120'],
    'zero' => ['0', '1024'],
    'not a number' => ['5GB', '1024'],
    'over a terabyte' => ['9999999', '1024'],
]);

it('passes UPLOAD_MAX_MB to nginx and PHP', function () {
    expect(file_get_contents(base_path('docker/8.4/nginx/nginx.conf')))->toContain('client_max_body_size ${UPLOAD_MAX_MB}M;')
        ->and(file_get_contents(base_path('start-container')))->toMatch('/envsubst \'[^\']*\$\{UPLOAD_MAX_MB\}[^\']*\' < \/etc\/nginx\/nginx\.tmpl/')
        ->and(file_get_contents(base_path('docker/8.4/php.ini')))
        ->toContain('upload_max_filesize = ${UPLOAD_MAX_MB:-1024}M')
        ->toContain('post_max_size = ${UPLOAD_MAX_MB:-1024}M');
});
