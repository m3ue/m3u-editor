import { Head, router } from '@inertiajs/react';
import {
    Activity,
    ArrowRight,
    Clock,
    Copy,
    Cpu,
    Download,
    Ellipsis,
    Eye,
    EyeOff,
    Gauge,
    Info,
    RefreshCw,
    ShieldCheck,
    Signal,
    Timer,
    Trash2,
    TriangleAlert,
    Tv,
    Upload,
    Users,
    Video,
    Volume2,
    Zap,
} from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';

import { HeaderIconButton } from '@/components/resource/action-button';
import { tones } from '@/components/resource/data-table';
import { copyText } from '@/lib/clipboard';
import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

type Props = PageProps<'proxy/Monitor'>;
type Stream = Props['monitor']['streams'][number];
type Tone = keyof typeof tones;
type Info = Record<string, string | number | boolean | null | undefined>;
type Pending = { kind: 'failover' | 'stop'; stream: Stream } | null;

const INTERVALS = [0, 3, 5, 10, 30];
const INTERVAL_KEY = 'streamMonitor.refreshInterval';
const URLS_KEY = 'streamMonitor.showUrls';

function storedInterval(): number {
    const stored = Number(localStorage.getItem(INTERVAL_KEY));
    return INTERVALS.includes(stored) && localStorage.getItem(INTERVAL_KEY) !== null ? stored : 5;
}

function rate(kbps: number): string {
    return kbps >= 1000 ? `${Math.round(kbps / 100) / 10} Mbps` : `${Math.round(kbps)} kbps`;
}

function ToneBadge({ tone, icon, children }: { tone: Tone; icon?: React.ReactNode; children: React.ReactNode }) {
    return (
        <Badge variant="secondary" className={tones[tone]}>
            {icon}
            {children}
        </Badge>
    );
}

function Url({ hidden, children, className }: { hidden: boolean; children: React.ReactNode; className?: string }) {
    return <span className={cn('font-mono break-all transition-[filter] duration-150', hidden && 'blur-sm select-none', className)}>{children}</span>;
}

/** A summary tile: a muted icon beside the label and value. */
function SummaryTile({ label, value, icon }: { label: string; value: React.ReactNode; icon: React.ReactNode }) {
    return (
        <Card className="py-4">
            <CardContent className="flex items-center gap-3 px-4">
                <div className="flex size-10 shrink-0 items-center justify-center rounded-lg bg-muted text-muted-foreground [&_svg]:size-5">
                    {icon}
                </div>
                <div className="min-w-0">
                    <p className="truncate text-xs text-muted-foreground">{__(label)}</p>
                    <p className="text-2xl font-semibold tabular-nums">{value}</p>
                </div>
            </CardContent>
        </Card>
    );
}

/** A live dot and label: pulsing green while the stream is active. */
function StatusPill({ active }: { active: boolean }) {
    return (
        <span className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
            <span className="relative flex size-2">
                {active && <span className="absolute inline-flex size-full animate-ping rounded-full bg-green-500 opacity-60" />}
                <span className={cn('relative inline-flex size-2 rounded-full', active ? 'bg-green-500' : 'bg-muted-foreground/40')} />
            </span>
            {__(active ? 'Active' : 'Idle')}
        </span>
    );
}

/** One of a card's four figures. */
function Metric({ icon, label, children }: { icon: React.ReactNode; label: string; children: React.ReactNode }) {
    return (
        <div className="min-w-0 px-3 py-2 first:pl-0 last:pr-0">
            <div className="flex items-center gap-1 text-[11px] text-muted-foreground [&_svg]:size-3">
                {icon}
                <span className="truncate">{__(label)}</span>
            </div>
            <div className="truncate text-sm font-semibold tabular-nums">{children}</div>
        </div>
    );
}

/** The input (`media_info`) or the transcoder's output (`output_media_info`) as a row of chips. */
function MediaRow({ info, output }: { info: Info; output?: boolean }) {
    const text = (key: string) => (info[key] === null || info[key] === undefined || info[key] === '' ? null : String(info[key]));
    const upper = (key: string) => text(key)?.toUpperCase() ?? null;
    let codec = upper('video_codec');
    if (codec && !output && text('video_profile')) {
        codec += ` · ${text('video_profile')}`;
    }
    let audio = upper('audio_codec');
    if (audio && text('audio_channels')) {
        audio += ` · ${text('audio_channels')}`;
    }
    if (audio && !output && text('audio_language')) {
        audio += ` [${upper('audio_language')}]`;
    }
    const bitrate = Number(info[output ? 'bitrate_kbps' : 'video_bitrate_kbps'] ?? 0);
    const fps = text(output ? 'fps' : 'source_fps');
    const speed = output && info.speed ? Number(info.speed) : null;

    return (
        <div className="flex flex-wrap items-center gap-1.5">
            <span className="mr-1 flex w-16 items-center gap-1 text-xs font-medium text-muted-foreground uppercase">
                {output ? <Upload className="size-3.5" /> : <Download className="size-3.5" />}
                {__(output ? 'Output' : 'Input')}
            </span>
            {text('resolution') && <Badge variant="outline">{text('resolution')}</Badge>}
            {codec && (
                <Badge variant="outline">
                    <Cpu />
                    {codec}
                </Badge>
            )}
            {fps && <Badge variant="outline">{fps} fps</Badge>}
            {bitrate > 0 && <Badge variant="outline">{rate(bitrate)}</Badge>}
            {audio && (
                <Badge variant="outline">
                    <Volume2 />
                    {audio}
                </Badge>
            )}
            {!output && text('audio_bitrate_kbps') && (
                <Badge variant="outline">{__(':rate kbps audio', { rate: text('audio_bitrate_kbps') ?? '' })}</Badge>
            )}
            {output && text('container') && <Badge variant="outline">{text('container')}</Badge>}
            {speed !== null && (
                <ToneBadge tone={speed >= 1 ? 'success' : 'warning'} icon={<Zap />}>
                    {speed.toFixed(2)}×
                </ToneBadge>
            )}
        </div>
    );
}

/** Where the stream comes from: its playlist (and provider profile), alias and failover channel. */
function sourceLine(stream: Stream): string {
    const parts = [
        stream.alias_name,
        stream.playlist_name && stream.profiles_enabled && stream.provider_profile
            ? `${stream.playlist_name} (${__(stream.provider_profile)})`
            : (stream.playlist_name ?? (stream.provider_profile ? __(stream.provider_profile) : null)),
    ];
    return parts.filter(Boolean).join(' · ');
}

function StreamCard({
    stream,
    hideUrls,
    onAction,
    onOpen,
}: {
    stream: Stream;
    hideUrls: boolean;
    onAction: (kind: 'failover' | 'stop', stream: Stream) => void;
    onOpen: (stream: Stream) => void;
}) {
    const active = stream.status === 'active';
    const epg = stream.epg;
    const progress = epg ? Math.round(epg.progress * 100) : 0;
    const source = sourceLine(stream);

    return (
        <Card className="gap-0 overflow-hidden py-0">
            <CardContent className="space-y-3 p-4">
                <div className="flex min-w-0 items-start gap-3">
                    <button
                        type="button"
                        onClick={() => onOpen(stream)}
                        className="flex size-12 shrink-0 items-center justify-center overflow-hidden rounded-md bg-muted text-muted-foreground"
                        aria-label={__('Show Details')}
                    >
                        {stream.logo ? <img src={stream.logo} alt="" className="size-full object-contain p-1" /> : <Tv className="size-5" />}
                    </button>
                    <div className="min-w-0 flex-1">
                        <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                            <button type="button" onClick={() => onOpen(stream)} className="min-w-0 max-w-full text-left">
                                <h3 className="truncate font-semibold hover:underline">
                                    {stream.title || __('Stream :id', { id: stream.stream_id.slice(-8) })}
                                </h3>
                            </button>
                            <div className="flex flex-wrap items-center gap-1 [&_[data-slot=badge]]:h-5 [&_[data-slot=badge]]:px-1.5 [&_[data-slot=badge]]:text-[10px] [&_[data-slot=badge]_svg]:size-3">
                                <Badge variant="outline" className="uppercase">
                                    {stream.format}
                                </Badge>
                                {stream.transcoding && (
                                    <Badge variant="outline">
                                        <Cpu />
                                        {stream.transcoding_format ?? __('Transcoding')}
                                        {stream.transcoding_backend && <span className="text-muted-foreground">· {stream.transcoding_backend}</span>}
                                    </Badge>
                                )}
                                {stream.broadcast &&
                                    (stream.is_dvr ? (
                                        <ToneBadge tone="danger" icon={<Video />}>
                                            {__('DVR Recording')}
                                        </ToneBadge>
                                    ) : (
                                        <ToneBadge tone="info" icon={<Signal />}>
                                            {__('Broadcast')}
                                        </ToneBadge>
                                    ))}
                                {stream.using_failover ? (
                                    <ToneBadge tone="warning" icon={<RefreshCw />}>
                                        {__('Failover Active')}
                                    </ToneBadge>
                                ) : (
                                    stream.has_failover && (
                                        <Badge variant="outline">
                                            <ShieldCheck />
                                            {__('Failover Ready')}
                                        </Badge>
                                    )
                                )}
                                {stream.error_count > 0 && (
                                    <ToneBadge tone="danger" icon={<TriangleAlert />}>
                                        {stream.error_count}
                                    </ToneBadge>
                                )}
                            </div>
                        </div>
                        {stream.failover_channel && (
                            <p className="flex items-center gap-1 truncate text-xs text-orange-600 dark:text-orange-400">
                                <ArrowRight className="size-3" />
                                {stream.failover_channel}
                            </p>
                        )}
                        {source && <p className="truncate text-xs text-muted-foreground">{source}</p>}
                    </div>
                    <div className="flex shrink-0 items-center gap-1">
                        <StatusPill active={active} />
                        <Button
                            variant="ghost"
                            size="icon-sm"
                            aria-label={__('Show Details')}
                            title={__('Show Details')}
                            onClick={() => onOpen(stream)}
                        >
                            <Info />
                        </Button>
                        <DropdownMenu>
                            <DropdownMenuTrigger asChild>
                                <Button variant="ghost" size="icon-sm" aria-label={__('Actions')}>
                                    <Ellipsis />
                                </Button>
                            </DropdownMenuTrigger>
                            <DropdownMenuContent align="end">
                                <DropdownMenuItem onSelect={() => void copyText(stream.stream_id)}>
                                    <Copy />
                                    {__('Copy stream ID')}
                                </DropdownMenuItem>
                                <DropdownMenuSeparator />
                                {!stream.broadcast && (
                                    <DropdownMenuItem onSelect={() => onAction('failover', stream)}>
                                        <TriangleAlert />
                                        {__('Trigger Failover')}
                                    </DropdownMenuItem>
                                )}
                                <DropdownMenuItem variant="destructive" onSelect={() => onAction('stop', stream)}>
                                    <Trash2 />
                                    {__('Remove Stream')}
                                </DropdownMenuItem>
                            </DropdownMenuContent>
                        </DropdownMenu>
                    </div>
                </div>

                {epg && (
                    <div className="space-y-1.5">
                        <div className="flex items-baseline gap-2 text-sm">
                            <span className="truncate font-medium">{epg.title}</span>
                            <span className="ml-auto shrink-0 text-xs text-muted-foreground tabular-nums">
                                {epg.start} - {epg.stop}
                            </span>
                        </div>
                        <div className="h-1 w-full overflow-hidden rounded-full bg-muted">
                            <div className="h-full rounded-full bg-primary transition-[width] duration-500" style={{ width: `${progress}%` }} />
                        </div>
                        {epg.next_title && (
                            <p className="truncate text-xs text-muted-foreground">
                                {__('Next:')} {epg.next_title}
                                {epg.next_start && <span> · {epg.next_start}</span>}
                            </p>
                        )}
                    </div>
                )}
            </CardContent>
            <div className="grid grid-cols-4 divide-x border-t bg-muted/30 px-4">
                <Metric icon={<Users />} label="Clients">
                    {stream.client_count}
                </Metric>
                <Metric icon={<Gauge />} label="Bandwidth">
                    {rate(stream.bandwidth_kbps)}
                </Metric>
                <Metric icon={<Download />} label="Data Transferred">
                    {stream.bytes_transferred}
                </Metric>
                <Metric icon={<Clock />} label="Uptime">
                    {stream.uptime}
                </Metric>
            </div>
        </Card>
    );
}

/** A label and its value, in the details dialog. */
function Fact({ label, children }: { label: string; children: React.ReactNode }) {
    return (
        <div className="min-w-0">
            <div className="text-xs text-muted-foreground">{__(label)}</div>
            <div className="text-sm font-medium break-words">{children}</div>
        </div>
    );
}

/** A stream's clients, media, failover and IDs, in a dialog. */
function StreamDialog({ stream, hideUrls, onClose }: { stream: Stream | null; hideUrls: boolean; onClose: () => void }) {
    const media = stream?.media_info as Info | null;
    const output = stream?.output_media_info as Info | null;
    return (
        <Dialog open={stream !== null} onOpenChange={(open) => !open && onClose()}>
            <DialogContent className="flex max-h-[85vh] flex-col gap-0 overflow-hidden p-0 sm:max-w-3xl">
                {stream && (
                    <>
                        <DialogHeader className="border-b p-6 pr-12">
                            <DialogTitle className="truncate">{stream.title || __('Stream :id', { id: stream.stream_id.slice(-8) })}</DialogTitle>
                            <DialogDescription className="truncate">{sourceLine(stream) || stream.stream_id}</DialogDescription>
                        </DialogHeader>
                        <Tabs defaultValue="overview" className="min-h-0 flex-1 overflow-y-auto p-6">
                            <TabsList>
                                <TabsTrigger value="overview">{__('Overview')}</TabsTrigger>
                                <TabsTrigger value="clients">{__('Clients (:count)', { count: stream.clients.length })}</TabsTrigger>
                                {stream.has_failover && <TabsTrigger value="failover">{__('Failover')}</TabsTrigger>}
                            </TabsList>

                            <TabsContent value="overview" className="space-y-5 pt-2">
                                <div className="grid grid-cols-2 gap-4">
                                    <Fact label="Status">
                                        <StatusPill active={stream.status === 'active'} />
                                    </Fact>
                                    <Fact label="Process Status">{__(stream.process_running ? 'Running' : 'Idle')}</Fact>
                                    <Fact label="Started At">{stream.started_at ?? 'N/A'}</Fact>
                                    <Fact label="Segments Served">{stream.segments_served}</Fact>
                                    <Fact label="Stream ID">
                                        <span className="font-mono text-xs">{stream.stream_id}</span>
                                    </Fact>
                                </div>
                                {(media || output) && (
                                    <div className="space-y-2">
                                        <h4 className="text-sm font-semibold">{__('Media')}</h4>
                                        {media && <MediaRow info={media} />}
                                        {output && <MediaRow info={output} output />}
                                    </div>
                                )}
                                <div className="space-y-2">
                                    <h4 className="text-sm font-semibold">{__('Source URL')}</h4>
                                    <p className="text-xs text-muted-foreground">
                                        <Url hidden={hideUrls}>{stream.source_url}</Url>
                                    </p>
                                    {stream.current_url && stream.current_url !== stream.source_url && (
                                        <>
                                            <h4 className="text-sm font-semibold">{__('Current URL')}</h4>
                                            <p className="text-xs text-muted-foreground">
                                                <Url hidden={hideUrls}>{stream.current_url}</Url>
                                            </p>
                                        </>
                                    )}
                                </div>
                            </TabsContent>

                            <TabsContent value="clients" className="pt-2">
                                {stream.clients.length === 0 ? (
                                    <p className="py-6 text-center text-sm text-muted-foreground">{__('No active clients')}</p>
                                ) : (
                                    <Table>
                                        <TableHeader>
                                            <TableRow>
                                                {['Client', 'Connected', 'Duration', 'Data'].map((label) => (
                                                    <TableHead key={label}>{__(label)}</TableHead>
                                                ))}
                                            </TableRow>
                                        </TableHeader>
                                        <TableBody>
                                            {stream.clients.map((client, index) => (
                                                <TableRow key={index}>
                                                    <TableCell className="max-w-56">
                                                        <div className="flex items-center gap-1.5">
                                                            <span
                                                                className={cn(
                                                                    'size-1.5 shrink-0 rounded-full',
                                                                    client.is_active ? 'bg-green-500' : 'bg-red-500',
                                                                )}
                                                                title={__(client.is_active ? 'Active' : 'Inactive')}
                                                            />
                                                            <span className="font-mono text-xs">{client.ip}</span>
                                                            {client.username && <span className="truncate text-xs">{client.username}</span>}
                                                        </div>
                                                        {client.user_agent && (
                                                            <div className="truncate text-xs text-muted-foreground" title={client.user_agent}>
                                                                {client.user_agent}
                                                            </div>
                                                        )}
                                                    </TableCell>
                                                    <TableCell className="text-xs text-muted-foreground">{client.connected_at}</TableCell>
                                                    <TableCell className="text-xs text-muted-foreground">{client.duration}</TableCell>
                                                    <TableCell className="text-xs text-muted-foreground">{client.bytes_received}</TableCell>
                                                </TableRow>
                                            ))}
                                        </TableBody>
                                    </Table>
                                )}
                            </TabsContent>

                            {stream.has_failover && (
                                <TabsContent value="failover" className="space-y-4 pt-2">
                                    <div className="grid grid-cols-2 gap-4">
                                        <Fact label="Current Source">
                                            {stream.failover_resolver_url
                                                ? __('Dynamic')
                                                : stream.current_failover_index > 0
                                                  ? __('Backup #:index', { index: stream.current_failover_index })
                                                  : __('Primary')}
                                        </Fact>
                                        <Fact label="Failover Attempts">{stream.failover_attempts}</Fact>
                                        <Fact label="Available Backups">
                                            {stream.failover_resolver_url ? __('Dynamic Resolver') : stream.failover_urls.length}
                                        </Fact>
                                        <Fact label="Last Failover">{stream.last_failover_time ?? __('Never')}</Fact>
                                    </div>
                                    {stream.using_failover && (
                                        <div className="flex items-start gap-2 rounded-lg border border-orange-200 bg-orange-50 p-3 text-sm text-orange-800 dark:border-orange-800 dark:bg-orange-900/20 dark:text-orange-200">
                                            <TriangleAlert className="mt-0.5 size-4 shrink-0" />
                                            {__('Stream is using a failover source')}
                                        </div>
                                    )}
                                    {stream.failover_urls.length > 0 && (
                                        <ol className="space-y-1.5">
                                            {stream.failover_urls.map((url, index) => {
                                                const current = stream.current_failover_index === index + 1;
                                                return (
                                                    <li key={index} className="flex items-start gap-2 text-xs text-muted-foreground">
                                                        <ToneBadge tone={current ? 'warning' : 'gray'}>{index + 1}</ToneBadge>
                                                        <Url
                                                            hidden={hideUrls}
                                                            className={cn(current && 'font-medium text-orange-600 dark:text-orange-400')}
                                                        >
                                                            {url}
                                                        </Url>
                                                    </li>
                                                );
                                            })}
                                        </ol>
                                    )}
                                </TabsContent>
                            )}
                        </Tabs>
                    </>
                )}
            </DialogContent>
        </Dialog>
    );
}

/** The Stream Monitor (`M3uProxyStreamMonitor`). */
export default function Monitor({ monitor, privacy_mode }: Props) {
    const [interval, setIntervalSeconds] = useState(storedInterval);
    const [showUrls, setShowUrls] = useState(() => localStorage.getItem(URLS_KEY) !== '0');
    const [pending, setPending] = useState<Pending>(null);
    const [openId, setOpenId] = useState<string | null>(null);
    const [refreshing, setRefreshing] = useState(false);
    const hideUrls = privacy_mode || !showUrls;
    // The dialog follows its stream through refreshes, and closes once it ends
    const opened = monitor.streams.find((stream) => stream.stream_id === openId) ?? null;

    const refresh = useCallback(() => {
        setRefreshing(true);
        router.reload({ only: ['monitor'], onFinish: () => setRefreshing(false) });
    }, []);

    useEffect(() => {
        localStorage.setItem(INTERVAL_KEY, String(interval));
        if (interval <= 0) {
            return;
        }
        const timer = setInterval(() => {
            if (document.visibilityState === 'visible') {
                router.reload({ only: ['monitor'] });
            }
        }, interval * 1000);
        const onVisible = () => document.visibilityState === 'visible' && router.reload({ only: ['monitor'] });
        document.addEventListener('visibilitychange', onVisible);
        return () => {
            clearInterval(timer);
            document.removeEventListener('visibilitychange', onVisible);
        };
    }, [interval]);

    const toggleUrls = () => {
        localStorage.setItem(URLS_KEY, showUrls ? '0' : '1');
        setShowUrls(!showUrls);
    };

    const confirm = () => {
        if (!pending) {
            return;
        }
        router.post(
            `/m3u-proxy-stream-monitor/${pending.kind}`,
            { stream_id: pending.stream.stream_id },
            { preserveScroll: true, preserveState: true },
        );
        setPending(null);
    };

    return (
        <>
            <Head title={__('Stream Monitor')} />
            <PageHeader
                title={__('Stream Monitor')}
                actions={
                    <div className="flex items-center gap-2">
                        <span className="hidden text-xs text-muted-foreground tabular-nums sm:inline">
                            {__('Last updated:')} {new Date(monitor.updated_at).toLocaleTimeString()}
                        </span>
                        <Select value={String(interval)} onValueChange={(value) => setIntervalSeconds(Number(value))}>
                            <SelectTrigger size="sm" className="w-24" aria-label={__('Auto-refresh interval')}>
                                <Timer />
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                {INTERVALS.map((seconds) => (
                                    <SelectItem key={seconds} value={String(seconds)}>
                                        {seconds === 0 ? __('Off') : `${seconds}s`}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                        {!privacy_mode && (
                            <HeaderIconButton label={showUrls ? __('Hide URLs') : __('Show URLs')} onClick={toggleUrls}>
                                {showUrls ? <EyeOff /> : <Eye />}
                            </HeaderIconButton>
                        )}
                        <HeaderIconButton label={__('Refresh')} onClick={refresh} disabled={refreshing}>
                            <RefreshCw className={cn(refreshing && 'animate-spin')} />
                        </HeaderIconButton>
                    </div>
                }
            />
            <div className="space-y-4 p-4">
                <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
                    <SummaryTile label="Active Streams" value={monitor.active_streams} icon={<Signal />} />
                    <SummaryTile label="Total Clients" value={monitor.total_clients} icon={<Users />} />
                    <SummaryTile label="Total Bandwidth" value={rate(monitor.total_bandwidth_kbps)} icon={<Zap />} />
                    <SummaryTile label="Avg Clients/Stream" value={monitor.avg_clients_per_stream} icon={<Activity />} />
                </div>

                {monitor.connection_error ? (
                    <Card className="border-destructive/40 py-6">
                        <CardContent className="flex items-start gap-4 px-6">
                            <div className={cn('rounded-lg p-3', tones.danger)}>
                                <TriangleAlert className="size-6" />
                            </div>
                            <div className="flex-1 text-sm">
                                <h3 className="mb-2 text-base font-semibold text-destructive">{__('Unable to Connect to m3u proxy')}</h3>
                                <p className="mb-3">{monitor.connection_error}</p>
                                <p className="mb-2 font-medium">{__('Please verify:')}</p>
                                <ul className="ml-2 list-inside list-disc space-y-1 text-muted-foreground">
                                    <li>{__('The m3u-proxy server is running')}</li>
                                    <li>
                                        {__('The proxy URL is configured correctly:')}{' '}
                                        <code className="rounded bg-muted px-1 py-0.5 text-xs">
                                            <Url hidden={privacy_mode}>{monitor.proxy_url}</Url>
                                        </code>
                                    </li>
                                    <li>{__('There are no firewall or network issues blocking the connection')}</li>
                                </ul>
                            </div>
                        </CardContent>
                    </Card>
                ) : monitor.streams.length === 0 ? (
                    <Card className="border-dashed py-12">
                        <CardContent className="flex flex-col items-center text-center text-muted-foreground">
                            <div className="mb-4 flex size-12 items-center justify-center rounded-full bg-muted">
                                <Activity className="size-6" />
                            </div>
                            <p className="font-medium text-foreground">{__('No active streams')}</p>
                            <p className="text-sm">{__('Streams will appear here when clients connect')}</p>
                        </CardContent>
                    </Card>
                ) : (
                    <div className="grid gap-3 xl:grid-cols-2">
                        {monitor.streams.map((stream) => (
                            <StreamCard
                                key={stream.stream_id}
                                stream={stream}
                                hideUrls={hideUrls}
                                onAction={(kind, picked) => setPending({ kind, stream: picked })}
                                onOpen={(picked) => setOpenId(picked.stream_id)}
                            />
                        ))}
                    </div>
                )}
            </div>

            <StreamDialog stream={opened} hideUrls={hideUrls} onClose={() => setOpenId(null)} />

            <AlertDialog open={pending !== null} onOpenChange={(open) => !open && setPending(null)}>
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>{__(pending?.kind === 'failover' ? 'Trigger Failover' : 'Remove Stream')}</AlertDialogTitle>
                        <AlertDialogDescription>
                            {pending?.kind === 'failover'
                                ? __('Are you sure you want to trigger a failover for this stream?')
                                : __('Are you sure you want to remove this stream? This will disconnect all active clients.')}
                        </AlertDialogDescription>
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel>{__('Cancel')}</AlertDialogCancel>
                        <AlertDialogAction variant={pending?.kind === 'stop' ? 'destructive' : 'default'} onClick={confirm}>
                            {__('Confirm')}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </>
    );
}
