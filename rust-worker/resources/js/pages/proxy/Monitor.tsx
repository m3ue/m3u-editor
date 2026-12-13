import { Head, router } from '@inertiajs/react';
import {
    Activity,
    ChartColumn,
    Cpu,
    Download,
    Eye,
    EyeOff,
    Grid2x2,
    Pause,
    Play,
    RefreshCw,
    ShieldCheck,
    Signal,
    Trash2,
    TriangleAlert,
    Upload,
    Users,
    Video,
    Volume2,
    Zap,
} from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';

import { HeaderIconButton } from '@/components/resource/action-button';
import { tones } from '@/components/resource/data-table';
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
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

type Props = PageProps<'proxy/Monitor'>;
type Stream = Props['monitor']['streams'][number];
type Tone = keyof typeof tones;

const INTERVALS = [0, 3, 5, 10, 30];
const INTERVAL_KEY = 'streamMonitor.refreshInterval';
const URLS_KEY = 'streamMonitor.showUrls';

function storedInterval(): number {
    const stored = Number(localStorage.getItem(INTERVAL_KEY));
    return INTERVALS.includes(stored) && localStorage.getItem(INTERVAL_KEY) !== null ? stored : 5;
}

function rate(kbps: number): string {
    return kbps > 1000 ? `${Math.round(kbps / 100) / 10} Mbps` : `${kbps} kbps`;
}

function ToneBadge({ tone, icon, children }: { tone: Tone; icon?: React.ReactNode; children: React.ReactNode }) {
    return (
        <Badge variant="secondary" className={tones[tone]}>
            {icon}
            {children}
        </Badge>
    );
}

function StatCard({ label, value, icon, className }: { label: string; value: React.ReactNode; icon: React.ReactNode; className: string }) {
    return (
        <Card className="py-3">
            <CardContent className="flex items-center gap-3 px-4">
                <div className={cn('rounded-lg p-1.5 [&_svg]:size-5', className)}>{icon}</div>
                <div>
                    <p className="text-xs font-medium text-muted-foreground">{__(label)}</p>
                    <p className="text-xl font-bold">{value}</p>
                </div>
            </CardContent>
        </Card>
    );
}

function Stat({ label, children }: { label: string; children: React.ReactNode }) {
    return (
        <div className="rounded-lg bg-muted/50 p-2">
            <div className="text-xs text-muted-foreground">{__(label)}</div>
            <div className="text-sm font-semibold">{children}</div>
        </div>
    );
}

type Info = Record<string, string | number | boolean | null | undefined>;

/** The input row (`media_info`) or the transcoder's output row (`output_media_info`). */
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
    const live = output || info.is_live === true;

    return (
        <div className="flex flex-wrap items-center gap-1.5 bg-muted/40 p-2">
            <div className="mr-1 flex items-center gap-1 text-xs text-muted-foreground">
                {output ? <Upload className="size-3.5" /> : <Download className="size-3.5" />}
                <span className="font-medium tracking-wide uppercase">{__(output ? 'Output' : 'Input')}</span>
                {live && <span className="ml-1 inline-block size-1.5 animate-pulse rounded-full bg-green-500" />}
            </div>
            {text('resolution') && (
                <ToneBadge tone="info" icon={<Grid2x2 />}>
                    {text('resolution')}
                </ToneBadge>
            )}
            {codec && (
                <Badge variant="secondary" className="bg-primary/10 text-primary">
                    <Cpu />
                    {codec}
                </Badge>
            )}
            {fps && <Badge variant="secondary">{fps} fps</Badge>}
            {bitrate > 0 && <Badge variant="secondary">{bitrate >= 1000 ? `${Math.round(bitrate / 100) / 10} Mbps` : `${bitrate} kbps`}</Badge>}
            {audio && (
                <ToneBadge tone="success" icon={<Volume2 />}>
                    {audio}
                </ToneBadge>
            )}
            {!output && text('audio_bitrate_kbps') && (
                <Badge variant="secondary">{__(':rate kbps audio', { rate: text('audio_bitrate_kbps') ?? '' })}</Badge>
            )}
            {output && text('container') && <Badge variant="secondary">{text('container')}</Badge>}
            {speed !== null && (
                <ToneBadge tone={speed >= 1 ? 'success' : 'warning'} icon={<Zap />}>
                    {speed.toFixed(2)}×
                </ToneBadge>
            )}
        </div>
    );
}

function Url({ hidden, children, className }: { hidden: boolean; children: React.ReactNode; className?: string }) {
    return <span className={cn('font-mono break-all transition-[filter] duration-150', hidden && 'blur-sm select-none', className)}>{children}</span>;
}

type Pending = { kind: 'failover' | 'stop'; stream: Stream } | null;

function StreamCard({
    stream,
    hideUrls,
    onAction,
}: {
    stream: Stream;
    hideUrls: boolean;
    onAction: (kind: 'failover' | 'stop', stream: Stream) => void;
}) {
    const [showClients, setShowClients] = useState(false);
    const [showDetails, setShowDetails] = useState(false);
    const active = stream.status === 'active';
    const epg = stream.epg;
    const progress = epg ? Math.round(epg.progress * 100) : 0;
    const media = stream.media_info as Info | null;
    const output = stream.output_media_info as Info | null;

    return (
        <Card className="py-4">
            <CardContent className="space-y-3 px-4">
                <div className="flex min-w-0 items-center gap-3">
                    <div
                        className={cn(
                            'flex size-8 shrink-0 items-center justify-center rounded-full [&_svg]:size-4',
                            active ? tones.success : tones.info,
                        )}
                    >
                        {active ? <Play /> : <Pause />}
                    </div>
                    {stream.logo && <img src={stream.logo} alt="" className="h-8 w-auto shrink-0 rounded-md object-cover" />}
                    <div className="min-w-0 flex-1">
                        <h3 className="text-base font-semibold">{__('Stream :id', { id: stream.stream_id.slice(-8) })}</h3>
                        <p className="truncate font-mono text-xs text-muted-foreground">
                            {stream.title ?? 'N/A'}
                            {stream.failover_channel && (
                                <>
                                    <span className="mx-1">&rarr;</span>
                                    <span className="font-medium text-orange-600 dark:text-orange-400">{stream.failover_channel}</span>
                                </>
                            )}
                        </p>
                        <p className="truncate text-xs text-muted-foreground">
                            <Url hidden={hideUrls}>{stream.source_url}</Url>
                        </p>
                    </div>
                </div>

                <div className="flex flex-wrap items-center gap-1.5">
                    {stream.alias_name && (
                        <Badge variant="secondary" className="bg-primary/10 text-primary">
                            {__('Alias: :name', { name: stream.alias_name })}
                        </Badge>
                    )}
                    {stream.playlist_name ? (
                        <Badge variant="secondary" className="bg-primary/10 text-primary">
                            {stream.profiles_enabled && stream.provider_profile
                                ? `${stream.playlist_name}: ${__(stream.provider_profile)}`
                                : stream.playlist_name}
                        </Badge>
                    ) : (
                        stream.provider_profile && (
                            <Badge variant="secondary" className="bg-primary/10 text-primary">
                                {__(stream.provider_profile)}
                            </Badge>
                        )
                    )}
                    <ToneBadge tone="info">{stream.format}</ToneBadge>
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
                    {stream.transcoding && <ToneBadge tone="info">{stream.transcoding_format ?? 'N/A'}</ToneBadge>}
                    {stream.transcoding_backend && <ToneBadge tone="success">{stream.transcoding_backend}</ToneBadge>}
                    {stream.using_failover ? (
                        <ToneBadge tone="warning" icon={<RefreshCw />}>
                            {__('Failover Active')}
                        </ToneBadge>
                    ) : (
                        stream.has_failover && (
                            <Badge variant="secondary">
                                <ShieldCheck />
                                {__('Failover Ready')}
                            </Badge>
                        )
                    )}
                    <ToneBadge tone={active ? 'success' : 'info'}>{__(active ? 'Active' : 'Idle')}</ToneBadge>
                </div>

                <div className="grid grid-cols-2 gap-2 md:grid-cols-4">
                    <Stat label="Clients">{stream.client_count}</Stat>
                    <Stat label="Bandwidth">{rate(stream.bandwidth_kbps)}</Stat>
                    <Stat label="Data Transferred">{stream.bytes_transferred}</Stat>
                    <Stat label="Uptime">{stream.uptime}</Stat>
                </div>

                {epg && (
                    <div className="rounded-lg border bg-muted/40 p-2">
                        <div className="mb-1.5 flex flex-wrap items-center gap-1.5">
                            <ToneBadge tone="danger" icon={<Signal />}>
                                {__('Live')}
                            </ToneBadge>
                            <span className="truncate text-sm font-semibold">{epg.title}</span>
                            <span className="text-xs text-muted-foreground">
                                {epg.start} - {epg.stop}
                            </span>
                            <span className="ml-auto text-xs text-muted-foreground">{progress}%</span>
                        </div>
                        <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
                            <div className="h-full rounded-full bg-primary transition-[width] duration-500" style={{ width: `${progress}%` }} />
                        </div>
                        {epg.next_title && (
                            <p className="mt-2 truncate text-xs text-muted-foreground">
                                <span className="font-medium">{__('Next:')}</span> {epg.next_title}
                                {epg.next_start && <span> · {epg.next_start}</span>}
                            </p>
                        )}
                    </div>
                )}

                {(media || output) && (
                    <div className="divide-y overflow-hidden rounded-lg border">
                        {media && <MediaRow info={media} />}
                        {output && <MediaRow info={output} output />}
                    </div>
                )}

                <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex gap-2">
                        <Button variant="outline" size="sm" onClick={() => setShowClients(!showClients)}>
                            {showClients ? __('Hide Clients') : __('Show Clients (:count)', { count: stream.client_count })}
                        </Button>
                        <Button variant="outline" size="sm" onClick={() => setShowDetails(!showDetails)}>
                            {showDetails ? __('Hide Details') : __('Show Details')}
                        </Button>
                    </div>
                    <div className="flex gap-2">
                        {!stream.broadcast && (
                            <Button
                                variant="outline"
                                size="sm"
                                className="text-amber-700 dark:text-amber-400"
                                onClick={() => onAction('failover', stream)}
                            >
                                <TriangleAlert />
                                {__('Trigger Failover')}
                            </Button>
                        )}
                        <Button variant="destructive" size="sm" onClick={() => onAction('stop', stream)}>
                            <Trash2 />
                            {__('Remove Stream')}
                        </Button>
                    </div>
                </div>

                {showClients && (
                    <div className="border-t pt-4">
                        {stream.clients.length === 0 ? (
                            <p className="text-sm text-muted-foreground">{__('No active clients')}</p>
                        ) : (
                            <Table>
                                <TableHeader>
                                    <TableRow>
                                        {['Client IP', 'Username', 'User Agent', 'Connected', 'Duration', 'Data', 'Status'].map((label) => (
                                            <TableHead key={label}>{__(label)}</TableHead>
                                        ))}
                                    </TableRow>
                                </TableHeader>
                                <TableBody>
                                    {stream.clients.map((client, index) => (
                                        <TableRow key={index}>
                                            <TableCell className="font-mono">{client.ip}</TableCell>
                                            <TableCell>{client.username ?? '-'}</TableCell>
                                            <TableCell className="max-w-xs truncate text-xs text-muted-foreground" title={client.user_agent ?? ''}>
                                                {client.user_agent
                                                    ? client.user_agent.length > 40
                                                        ? `${client.user_agent.slice(0, 40)}…`
                                                        : client.user_agent
                                                    : '-'}
                                            </TableCell>
                                            <TableCell className="text-muted-foreground">{client.connected_at}</TableCell>
                                            <TableCell className="text-muted-foreground">{client.duration}</TableCell>
                                            <TableCell className="text-muted-foreground">{client.bytes_received}</TableCell>
                                            <TableCell>
                                                <ToneBadge tone={client.is_active ? 'success' : 'danger'}>
                                                    {__(client.is_active ? 'Active' : 'Inactive')}
                                                </ToneBadge>
                                            </TableCell>
                                        </TableRow>
                                    ))}
                                </TableBody>
                            </Table>
                        )}
                    </div>
                )}

                {showDetails && (
                    <div className="space-y-4 border-t pt-4">
                        <div className="grid grid-cols-2 gap-4 text-sm md:grid-cols-3">
                            <div>
                                <span className="text-muted-foreground">{__('Stream ID:')}</span>
                                <div className="font-mono text-xs break-all">{stream.stream_id}</div>
                            </div>
                            <div>
                                <span className="text-muted-foreground">{__('Started At:')}</span>
                                <div className="font-medium">{stream.started_at ?? 'N/A'}</div>
                            </div>
                            <div>
                                <span className="text-muted-foreground">{__('Process Status:')}</span>
                                <div className="mt-1">
                                    <ToneBadge tone={stream.process_running ? 'success' : 'gray'}>
                                        {__(stream.process_running ? 'Running' : 'Idle')}
                                    </ToneBadge>
                                </div>
                            </div>
                        </div>
                        {stream.has_failover && (
                            <div className="border-t pt-4">
                                <h4 className="mb-3 flex items-center gap-2 text-sm font-semibold">
                                    <RefreshCw className={cn('size-4', stream.using_failover ? 'text-orange-500' : 'text-muted-foreground')} />
                                    {__('Failover Status')}
                                </h4>
                                <div className="grid grid-cols-2 gap-4 md:grid-cols-4">
                                    <Stat label="Failover Attempts">
                                        <span className={cn('text-lg', stream.failover_attempts > 0 && 'text-orange-600 dark:text-orange-400')}>
                                            {stream.failover_attempts}
                                        </span>
                                    </Stat>
                                    <Stat label="Current Source">
                                        <span className="text-lg">
                                            {stream.failover_resolver_url
                                                ? __('Dynamic')
                                                : stream.current_failover_index > 0
                                                  ? __('Backup #:index', { index: stream.current_failover_index })
                                                  : __('Primary')}
                                        </span>
                                    </Stat>
                                    <Stat label="Available Backups">
                                        {stream.failover_resolver_url ? (
                                            __('Dynamic Resolver')
                                        ) : (
                                            <span className="text-lg">{stream.failover_urls.length}</span>
                                        )}
                                    </Stat>
                                    <Stat label="Last Failover">{stream.last_failover_time ?? __('Never')}</Stat>
                                </div>
                                {stream.using_failover && (
                                    <div className="mt-3 flex items-start gap-2 rounded-lg border border-orange-200 bg-orange-50 p-3 dark:border-orange-800 dark:bg-orange-900/20">
                                        <TriangleAlert className="mt-0.5 size-5 shrink-0 text-orange-500" />
                                        <div className="text-xs text-orange-700 dark:text-orange-300">
                                            <p className="text-sm font-medium text-orange-800 dark:text-orange-200">
                                                {__('Stream is using a failover source')}
                                            </p>
                                            <p className="mt-1">
                                                {__('Original URL:')} <Url hidden={hideUrls}>{stream.source_url}</Url>
                                            </p>
                                            {stream.current_url && stream.current_url !== stream.source_url && (
                                                <p>
                                                    {__('Current URL:')} <Url hidden={hideUrls}>{stream.current_url}</Url>
                                                </p>
                                            )}
                                        </div>
                                    </div>
                                )}
                                {stream.failover_urls.length > 0 && (
                                    <details className="mt-3 text-sm">
                                        <summary className="cursor-pointer text-muted-foreground hover:text-foreground">
                                            {__('Show failover URLs (:count)', { count: stream.failover_urls.length })}
                                        </summary>
                                        <ul className="mt-2 ml-4 space-y-1">
                                            {stream.failover_urls.map((url, index) => {
                                                const current = stream.current_failover_index === index + 1;
                                                return (
                                                    <li key={index} className="flex items-center gap-2 text-xs text-muted-foreground">
                                                        <ToneBadge tone={current ? 'warning' : 'gray'}>{index + 1}</ToneBadge>
                                                        <Url
                                                            hidden={hideUrls}
                                                            className={cn(current && 'font-medium text-orange-600 dark:text-orange-400')}
                                                        >
                                                            {url}
                                                        </Url>
                                                        {current && <ToneBadge tone="warning">{__('active')}</ToneBadge>}
                                                    </li>
                                                );
                                            })}
                                        </ul>
                                    </details>
                                )}
                            </div>
                        )}
                    </div>
                )}
            </CardContent>
        </Card>
    );
}

/** The Stream Monitor (`M3uProxyStreamMonitor`). */
export default function Monitor({ monitor, privacy_mode }: Props) {
    const [interval, setIntervalSeconds] = useState(storedInterval);
    const [showUrls, setShowUrls] = useState(() => localStorage.getItem(URLS_KEY) !== '0');
    const [pending, setPending] = useState<Pending>(null);
    const [refreshing, setRefreshing] = useState(false);
    const hideUrls = privacy_mode || !showUrls;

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
            <Head title={__('M3U Proxy Stream Monitor')} />
            <PageHeader
                title={__('M3U Proxy Stream Monitor')}
                actions={
                    <HeaderIconButton label={__('Refresh')} onClick={refresh} disabled={refreshing}>
                        <RefreshCw className={cn(refreshing && 'animate-spin')} />
                    </HeaderIconButton>
                }
            />
            <div className="space-y-4 p-4">
                <div className="grid grid-cols-1 gap-3 md:grid-cols-4">
                    <StatCard label="Active Streams" value={monitor.active_streams} icon={<Signal />} className="bg-blue-500/10 text-blue-600" />
                    <StatCard label="Total Clients" value={monitor.total_clients} icon={<Users />} className="bg-green-500/10 text-green-600" />
                    <StatCard
                        label="Total Bandwidth"
                        value={rate(monitor.total_bandwidth_kbps)}
                        icon={<Zap />}
                        className="bg-purple-500/10 text-purple-600"
                    />
                    <StatCard
                        label="Avg Clients/Stream"
                        value={monitor.avg_clients_per_stream}
                        icon={<ChartColumn />}
                        className="bg-indigo-500/10 text-indigo-600"
                    />
                </div>

                <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-3">
                        <label className="flex items-center gap-2 text-sm text-muted-foreground">
                            {__('Auto-refresh')}
                            <Select value={String(interval)} onValueChange={(value) => setIntervalSeconds(Number(value))}>
                                <SelectTrigger size="sm" className="w-20" aria-label={__('Auto-refresh interval')}>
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
                        </label>
                        <Badge variant="secondary">
                            {__('Last updated:')} {new Date(monitor.updated_at).toLocaleTimeString()}
                        </Badge>
                    </div>
                    {!privacy_mode && (
                        <Button variant="outline" size="sm" onClick={toggleUrls} aria-label={__('Toggle URL visibility')}>
                            {showUrls ? <EyeOff /> : <Eye />}
                            {showUrls ? __('Hide URLs') : __('Show URLs')}
                        </Button>
                    )}
                </div>

                {monitor.connection_error ? (
                    <Card className="border-destructive/40 py-6">
                        <CardContent className="flex items-start gap-4 px-6">
                            <div className={cn('rounded-lg p-3', tones.danger)}>
                                <TriangleAlert className="size-8" />
                            </div>
                            <div className="flex-1 text-sm">
                                <h3 className="mb-2 text-lg font-semibold text-destructive">{__('Unable to Connect to m3u proxy')}</h3>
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
                    <Card className="py-8">
                        <CardContent className="flex flex-col items-center text-center text-muted-foreground">
                            <Activity className="mb-4 size-12" />
                            <p className="text-lg font-medium">{__('No active streams')}</p>
                            <p className="text-sm">{__('Streams will appear here when clients connect')}</p>
                        </CardContent>
                    </Card>
                ) : (
                    <div className="space-y-3">
                        {monitor.streams.map((stream) => (
                            <StreamCard
                                key={stream.stream_id}
                                stream={stream}
                                hideUrls={hideUrls}
                                onAction={(kind, picked) => setPending({ kind, stream: picked })}
                            />
                        ))}
                    </div>
                )}
            </div>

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
