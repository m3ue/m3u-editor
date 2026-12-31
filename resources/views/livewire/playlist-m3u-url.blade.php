@php($urls = \App\Facades\PlaylistFacade::getUrls($this->record))
@php($m3uUrl = $urls['m3u'])
@php($hdhrUrl = $urls['hdhr'])
<div class="space-y-6">
    <x-output-url-field
        label="M3U URL"
        :enabled="$this->record->m3u_enabled"
        :url="$m3uUrl"
        suffix=".m3u"
        qr-body="M3U URL"
        :record-name="$this->record->name"
        description="Access playlist in M3U format."
        :disabled-description="__('M3U output is disabled for this playlist. Enable it in the playlist settings to generate a URL.')"
    />

    <x-output-url-field
        label="HDHR URL"
        :enabled="$this->record->hdhr_enabled"
        :url="$hdhrUrl"
        suffix="hdhr"
        qr-body="HDHR URL"
        :record-name="$this->record->name"
        description="Access playlist in HDHR format, for players like Plex and Jellyfin."
        :disabled-description="__('HDHR output is disabled for this playlist. Enable it in the playlist settings to generate a URL.')"
    />
</div>
