import { Head } from '@inertiajs/react';
import { Eye, EyeOff } from 'lucide-react';
import { useEffect, useState } from 'react';

import { EpgViewer } from '@/components/epg-viewer';
import { HeaderActions } from '@/components/resource/action-button';
import { CopyButton } from '@/components/resource/form-field';
import { icons } from '@/components/resource/icons';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A count with its thousands separators; anything else ("0/∞", "184 days") as it is. */
function formatStat(value: string): string {
    return /^-?\d+$/.test(value) ? Number(value).toLocaleString() : value;
}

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

/** A count tile: its label, value and the line below with its icon. */
function StatCard({ stat }: { stat: PageProps<'playlists/Show'>['stats'][number] }) {
    const Icon = icons[stat.icon];
    return (
        <Card>
            <CardHeader>
                <CardDescription>{stat.label}</CardDescription>
                <CardTitle className="text-3xl tabular-nums">{formatStat(stat.value)}</CardTitle>
                <CardDescription className="flex items-center gap-2">
                    <Icon className="size-4" />
                    {stat.description}
                </CardDescription>
            </CardHeader>
        </Card>
    );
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

/** A playlist's view page (Sources, Merged and Custom Playlists, and Aliases, which have no counts): its counts, links, Xtream API login and guide. */
export default function Show({
    title,
    actions,
    stats,
    streaming: initialStreaming = [],
    streaming_url,
    links,
    xtream,
    viewer,
}: PageProps<'playlists/Show'>) {
    const streaming = useLiveStreaming(initialStreaming, streaming_url ?? null);
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <Tabs defaultValue={stats.length > 0 ? 'details' : 'links'}>
                    <TabsList className="self-center">
                        {stats.length > 0 && <TabsTrigger value="details">{__('Details')}</TabsTrigger>}
                        <TabsTrigger value="links">{__('Links')}</TabsTrigger>
                        {xtream && <TabsTrigger value="xtream">{__('Xtream API')}</TabsTrigger>}
                    </TabsList>
                    <TabsContent value="details">
                        <div className="grid gap-4">
                            {[stats, streaming]
                                .filter((row) => row.length > 0)
                                .map((row, index) => (
                                    <div key={index} className="grid grid-cols-[repeat(auto-fit,minmax(14rem,1fr))] gap-4">
                                        {row.map((stat) => (
                                            <StatCard key={stat.label} stat={stat} />
                                        ))}
                                    </div>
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
                </Tabs>
                <EpgViewer viewer={viewer} />
            </div>
        </>
    );
}
