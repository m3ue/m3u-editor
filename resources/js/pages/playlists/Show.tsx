import { Head } from '@inertiajs/react';
import { Eye, EyeOff, ShieldAlert } from 'lucide-react';
import { useEffect, useState } from 'react';

import { EpgViewer } from '@/components/epg-viewer';
import { HeaderActions } from '@/components/resource/action-button';
import { CopyButton } from '@/components/resource/form-field';
import { StatCards } from '@/components/resource/stats';
import { ScrollTabsList } from '@/components/scroll-tabs-list';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Tabs, TabsContent, TabsTrigger } from '@/components/ui/tabs';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

type StatProps = PageProps<'playlists/Show'>['stats'];

/** How often a source's streaming tiles check again while the page is visible (the panel's `wire:poll.5s.visible`). */
const STREAMING_POLL_MS = 5_000;

/** A source's streaming tiles, kept current by polling `url` while the tab is visible. */
function useLiveStreaming(initial: StatProps, url: string | null): StatProps {
    const [streaming, setStreaming] = useState(initial);
    useEffect(() => setStreaming(initial), [initial]);
    useEffect(() => {
        if (!url) {
            return;
        }
        let cancelled = false;
        const check = () => {
            if (document.visibilityState !== 'visible') {
                return;
            }
            fetch(url, { headers: { Accept: 'application/json' } })
                .then((response) => (response.ok ? response.json() : null))
                .then((tiles: StatProps | null) => !cancelled && tiles && setStreaming(tiles))
                .catch(() => undefined);
        };
        const timer = window.setInterval(check, STREAMING_POLL_MS);
        document.addEventListener('visibilitychange', check);
        return () => {
            cancelled = true;
            window.clearInterval(timer);
            document.removeEventListener('visibilitychange', check);
        };
    }, [url]);
    return streaming;
}

/** A read-only value with a copy button, and a show/hide button when it's secret. */
function CopyField({ label, value, secret = false }: { label: string; value: string; secret?: boolean }) {
    const [revealed, setRevealed] = useState(false);
    return (
        <div className="grid gap-1.5">
            <Label>{label}</Label>
            <div className="flex items-center gap-1">
                <Input readOnly value={value} type={secret && !revealed ? 'password' : 'text'} className="font-mono text-xs privacy-sensitive" />
                {secret && (
                    <Button
                        type="button"
                        variant="ghost"
                        size="icon-xs"
                        aria-label={revealed ? __('Hide password') : __('Show password')}
                        onClick={() => setRevealed(!revealed)}
                    >
                        {revealed ? <EyeOff /> : <Eye />}
                    </Button>
                )}
                <CopyButton text={value} />
            </div>
        </div>
    );
}

/** One Xtream API login through MediaFlow Proxy: its name over its username and password. */
function MediaFlowLogin({ login }: { login: { name: string; username: string; password: string } }) {
    return (
        <div className="grid gap-2">
            <p className="text-sm font-medium">{login.name}</p>
            <div className="grid gap-4 md:grid-cols-2">
                <CopyField label={__('Username')} value={login.username} />
                <CopyField label={__('Password')} value={login.password} secret />
            </div>
        </div>
    );
}

/** A playlist's view page (Sources, Merged and Custom Playlists, and Aliases, which have no counts): its counts, links, Xtream API login and guide. */
export default function Show({
    title,
    actions,
    stats,
    streaming: initialStreaming = [],
    streaming_url,
    links,
    xtream,
    mediaflow,
    viewer,
}: PageProps<'playlists/Show'>) {
    const streaming = useLiveStreaming(initialStreaming, streaming_url ?? null);
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <Tabs defaultValue={stats.length > 0 ? 'details' : 'links'}>
                    <ScrollTabsList>
                        {stats.length > 0 && <TabsTrigger value="details">{__('Details')}</TabsTrigger>}
                        <TabsTrigger value="links">{__('Links')}</TabsTrigger>
                        {xtream && <TabsTrigger value="xtream">{__('Xtream API')}</TabsTrigger>}
                        {mediaflow && <TabsTrigger value="mediaflow">{__('MediaFlow Proxy')}</TabsTrigger>}
                    </ScrollTabsList>
                    <TabsContent value="details">
                        <div className="grid gap-4">
                            {[stats, streaming]
                                .filter((row) => row.length > 0)
                                .map((row, index) => (
                                    <StatCards
                                        key={index}
                                        stats={row}
                                        className="sm:grid-cols-[repeat(auto-fit,minmax(14rem,1fr))] xl:grid-cols-[repeat(auto-fit,minmax(14rem,1fr))]"
                                    />
                                ))}
                        </div>
                    </TabsContent>
                    <TabsContent value="links">
                        <Card>
                            <CardContent className="grid gap-4 md:grid-cols-2">
                                {links.map((link) => (
                                    <CopyField key={link.label} label={link.label} value={link.url} />
                                ))}
                            </CardContent>
                        </Card>
                    </TabsContent>
                    {xtream && (
                        <TabsContent value="xtream">
                            <Card>
                                <CardContent className="grid gap-4 md:grid-cols-3">
                                    <CopyField label={__('URL')} value={xtream.url} />
                                    <CopyField label={__('Username')} value={xtream.username} />
                                    <CopyField label={__('Password')} value={xtream.password} secret />
                                </CardContent>
                            </Card>
                        </TabsContent>
                    )}
                    {mediaflow && (
                        <TabsContent value="mediaflow">
                            <div className="grid gap-4">
                                {!mediaflow.enabled && (
                                    <Alert variant="destructive">
                                        <ShieldAlert />
                                        <AlertDescription>
                                            {__(
                                                'MediaFlow Proxy access is disabled because Xtream API output is disabled for this playlist. Enable it in the playlist settings to allow access.',
                                            )}
                                        </AlertDescription>
                                    </Alert>
                                )}
                                <Card>
                                    <CardContent className="grid gap-4 md:grid-cols-2">
                                        <CopyField label={__('M3U URL')} value={mediaflow.m3u} />
                                        <CopyField label={__('EPG URL')} value={mediaflow.epg} />
                                    </CardContent>
                                </Card>
                                <Card>
                                    <CardContent className="grid gap-4">
                                        <p className="text-sm text-muted-foreground">
                                            {__('Use these logins in any Xtream API player to stream through MediaFlow Proxy.')}
                                        </p>
                                        <CopyField label={__('Server')} value={mediaflow.server} />
                                        {mediaflow.default ? (
                                            <MediaFlowLogin login={mediaflow.default} />
                                        ) : (
                                            <p className="text-sm text-muted-foreground">
                                                {__('The default login is disabled for this playlist. Use one of its Playlist Auths to log in.')}
                                            </p>
                                        )}
                                        {mediaflow.auths.map((login, index) => (
                                            <MediaFlowLogin key={index} login={login} />
                                        ))}
                                    </CardContent>
                                </Card>
                                <p className="text-center text-sm text-muted-foreground">
                                    {__('Clear the MediaFlow Proxy settings to turn it off.')}
                                </p>
                            </div>
                        </TabsContent>
                    )}
                </Tabs>
                <EpgViewer viewer={viewer} />
            </div>
        </>
    );
}
