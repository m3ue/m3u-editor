<?php

namespace App\Filament\GuestPanel\Pages;

use App\Facades\PlaylistFacade;
use App\Filament\Concerns\FiltersFilmographyByPlaylist;
use App\Filament\GuestPanel\Pages\Concerns\HasGuestAuth;
use App\Filament\GuestPanel\Resources\Series\SeriesResource as GuestSeriesResource;
use App\Filament\GuestPanel\Resources\Vods\VodResource as GuestVodResource;
use App\Models\ArrIntegration;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\PlaylistAuth;
use App\Models\PlaylistRequestSetting;
use App\Services\TmdbService;
use Filament\Pages\Page;
use Illuminate\Contracts\Support\Htmlable;
use Livewire\Attributes\Locked;

class GuestActorFilmography extends Page
{
    use FiltersFilmographyByPlaylist;
    use HasGuestAuth;

    protected string $view = 'filament.guest-panel.pages.actor-filmography';

    protected static bool $shouldRegisterNavigation = false;

    public int $personId = 0;

    public string $name = '';

    public ?array $person = null;

    public array $filmography = [];

    /** @var array<int> Guest-enabled Arr integration IDs for the playlist owner. */
    #[Locked]
    public array $guestIntegrationIds = [];

    /** The guest's PlaylistAuth, so requests from this page wait for approval too. Null for the owner's login. */
    #[Locked]
    public ?int $playlistAuthId = null;

    /** Cached playlist_id resolved from $this->playlistUuid at mount() time. 0 = no scope. */
    protected ?int $resolvedFilmographyPlaylistId = null;

    public function getTitle(): string|Htmlable
    {
        return $this->name !== '' ? $this->name : __('Actor Filmography');
    }

    public static function getUrl(
        array $parameters = [],
        bool $isAbsolute = true,
        ?string $panel = null,
        $tenant = null,
        bool $shouldGuessMissingParameters = false,
        ?string $configuration = null
    ): string {
        $parameters['uuid'] = static::getCurrentUuid();

        return parent::getUrl($parameters, $isAbsolute, $panel, $tenant, $shouldGuessMissingParameters, $configuration);
    }

    public static function canAccess(): bool
    {
        if (! static::isSessionAuthenticated()) {
            return false;
        }

        return static::getCurrentUuid() !== null;
    }

    public function mount(): void
    {
        // Filament's getUrl() generates query-string params, but they aren't
        // auto-bound to public properties on plain Pages. Read them explicitly.
        $this->personId = (int) (request()->query('personId', $this->personId));
        $this->name = (string) (request()->query('name', $this->name));

        // The HasGuestAuth trait normally fills $playlistUuid from the route,
        // but our mount() overrides the trait's, so populate it here too.
        if (empty($this->playlistUuid)) {
            $this->playlistUuid = static::getCurrentUuid();
        }

        // Resolve uuid → playlist_id once for the trait to read. HasGuestAuth
        // already validated the guest authenticated against this playlist, so
        // no further ownership check is required at the trait boundary.
        $this->resolvedFilmographyPlaylistId = ! empty($this->playlistUuid)
            ? $this->resolvePlaylistIdFromUuid($this->playlistUuid) ?? 0
            : 0;

        $service = app(TmdbService::class);

        if ($this->personId <= 0 && $this->name !== '') {
            $this->personId = (int) $service->searchPersonIdByName($this->name);
        }

        if ($this->personId <= 0) {
            return;
        }

        $this->person = $service->getPersonDetails($this->personId);
        $this->filmography = $service->getPersonCombinedCredits($this->personId);
        $this->filmography = $this->filterFilmographyToPlaylist($this->filmography);

        $this->guestIntegrationIds = $this->resolveGuestIntegrationIds();
        $this->playlistAuthId = $this->resolvePlaylistAuthId();
    }

    public function openFilmographyItem(int $tmdbId, string $mediaType): void
    {
        if ($tmdbId <= 0) {
            return;
        }

        $url = $this->resolveLocalItemUrl($tmdbId, $mediaType);
        if ($url) {
            $this->redirect($url);

            return;
        }
        // No local match (or no playlist scope) - fall through to existing ArrSearch
        // dispatch so the item is still reachable via the ArrIntegration request flow.
        $title = null;
        foreach ($this->filmography as $item) {
            if ((int) ($item['tmdb_id'] ?? 0) === $tmdbId) {
                $title = $item['title'] ?? null;
                break;
            }
        }

        $this->dispatch('request-from-discover', tmdbId: $tmdbId, mediaType: $mediaType, title: $title);
    }

    /**
     * Trait accessor: returns the playlist_id resolved from $this->playlistUuid.
     * HasGuestAuth has already validated the guest authenticated against this
     * playlist, so no extra ownership check is needed here.
     *
     * $resolvedFilmographyPlaylistId is cached by mount() on the initial request,
     * but as a protected property it is not part of the Livewire snapshot, so it
     * reverts to null on follow-up requests (e.g. openFilmographyItem's click).
     * Re-resolve from the public $playlistUuid, which Livewire does persist, so
     * subsequent requests keep the correct scope instead of falling back to 0.
     */
    protected function filmographyPlaylistId(): int
    {
        if ($this->resolvedFilmographyPlaylistId === null) {
            $this->resolvedFilmographyPlaylistId = ! empty($this->playlistUuid)
                ? $this->resolvePlaylistIdFromUuid($this->playlistUuid) ?? 0
                : 0;
        }

        return $this->resolvedFilmographyPlaylistId;
    }

    protected function filmographySeriesResource(): string
    {
        return GuestSeriesResource::class;
    }

    protected function filmographyVodResource(): string
    {
        return GuestVodResource::class;
    }

    private function resolvePlaylistIdFromUuid(string $uuid): ?int
    {
        $playlist = PlaylistFacade::resolvePlaylistByUuid($uuid);
        if (! $playlist) {
            return null;
        }

        $playlistId = $playlist instanceof PlaylistAlias ? $playlist->playlist_id : $playlist->id;

        return $playlistId ? (int) $playlistId : null;
    }

    /**
     * Resolve guest-enabled Arr integration IDs for the playlist owner,
     * but only when this guest may use the Request Content page.
     *
     * @return array<int>
     */
    private function resolveGuestIntegrationIds(): array
    {
        if (! GuestRequestContent::canAccess()) {
            return [];
        }

        $uuid = static::getCurrentUuid();
        if (! $uuid) {
            return [];
        }

        $playlist = PlaylistFacade::resolvePlaylistByUuid($uuid);
        if (! $playlist) {
            return [];
        }

        $playlistId = $playlist instanceof PlaylistAlias ? $playlist->playlist_id : $playlist->id;
        $actualPlaylist = $playlist instanceof PlaylistAlias ? Playlist::find($playlistId) : $playlist;

        if (! $actualPlaylist) {
            return [];
        }

        $requestSetting = PlaylistRequestSetting::where('playlist_id', $actualPlaylist->id)->first();
        if (! $requestSetting?->enabled) {
            return [];
        }

        return ArrIntegration::query()
            ->where('user_id', $actualPlaylist->user_id)
            ->enabled()
            ->guestEnabled()
            ->pluck('id')
            ->all();
    }

    private function resolvePlaylistAuthId(): ?int
    {
        $uuid = static::getCurrentUuid();
        $prefix = $uuid ? base64_encode($uuid).'_' : '';
        $username = session("{$prefix}guest_auth_username");
        $password = session("{$prefix}guest_auth_password");

        if (! $username || ! $password) {
            return null;
        }

        return PlaylistAuth::where('username', $username)->where('password', $password)->value('id');
    }
}
