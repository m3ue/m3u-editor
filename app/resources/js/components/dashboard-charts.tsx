import { Link } from '@inertiajs/react';
import { History } from 'lucide-react';
import { useMemo, useState } from 'react';
import { Area, AreaChart, Bar, BarChart, CartesianGrid, LabelList, XAxis, YAxis } from 'recharts';

import { Button } from '@/components/ui/button';
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { type ChartConfig, ChartContainer, ChartLegend, ChartLegendContent, ChartTooltip, ChartTooltipContent } from '@/components/ui/chart';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type DashboardCharts as Charts } from '@/wayfinder/pages';

const RANGES = [
    { days: 90, label: 'Last 3 months' },
    { days: 30, label: 'Last 30 days' },
    { days: 7, label: 'Last 7 days' },
] as const;

// Light mode takes the stat cards' colors (grays wash out on white); dark mode keeps the theme's grays
const watchConfig = {
    live: { label: 'Live TV', theme: { light: '#f43f5e', dark: 'var(--chart-1)' } },
    vod: { label: 'Movies', theme: { light: '#8b5cf6', dark: 'var(--chart-2)' } },
    episode: { label: 'Series', theme: { light: '#f59e0b', dark: 'var(--chart-3)' } },
} satisfies ChartConfig;

const syncConfig = {
    completed: { label: 'Completed', theme: { light: '#10b981', dark: 'var(--chart-2)' } },
    failed: { label: 'Failed', color: 'var(--destructive)' },
} satisfies ChartConfig;

const titlesConfig = {
    minutes: { label: 'Watched', theme: { light: '#8b5cf6', dark: 'var(--chart-2)' } },
} satisfies ChartConfig;

/** A chart's series with their labels in the user's language. */
function translated<T extends ChartConfig>(config: T): T {
    return Object.fromEntries(Object.entries(config).map(([key, series]) => [key, { ...series, label: __(String(series.label)) }])) as T;
}

/** Minutes as `2h 5m`, `45m` or `0m`. */
function duration(minutes: number) {
    const hours = Math.floor(minutes / 60);
    const rest = minutes % 60;
    return hours > 0 ? (rest > 0 ? `${hours}h ${rest}m` : `${hours}h`) : `${rest}m`;
}

/** A `YYYY-MM-DD` day as `Dec 14`, read as a calendar day (not shifted by the browser's timezone). */
function day(value: string) {
    const [year, month, date] = value.split('-').map(Number);
    return new Date(year, month - 1, date).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

/**
 * The dashboard's activity: the user's watch time and source syncs over a range they pick, and
 * their most watched titles of the last 30 days. The watch charts show only while the proxy
 * records Watch History.
 */
export function DashboardCharts({ charts }: { charts: Charts }) {
    const [range, setRange] = useState<number>(30);
    const watch = useMemo(() => charts.watch.slice(-range), [charts.watch, range]);
    const syncs = useMemo(() => charts.syncs.slice(-range), [charts.syncs, range]);
    const watched = watch.reduce((total, row) => total + row.live + row.vod + row.episode, 0);
    const synced = syncs.reduce((total, row) => total + row.completed + row.failed, 0);
    const failed = syncs.reduce((total, row) => total + row.failed, 0);
    const label = RANGES.find((each) => each.days === range)?.label ?? RANGES[1].label;

    return (
        <section className="grid gap-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
                <h2 className="text-lg font-semibold tracking-tight">{__('Activity')}</h2>
                <Tabs value={String(range)} onValueChange={(value) => setRange(Number(value))}>
                    <TabsList>
                        {RANGES.map((each) => (
                            <TabsTrigger key={each.days} value={String(each.days)}>
                                {__(each.label)}
                            </TabsTrigger>
                        ))}
                    </TabsList>
                </Tabs>
            </div>
            {charts.watch_history_url && (
                <Card className="gap-4 pb-4">
                    <CardHeader>
                        <CardTitle>{__('Watch time')}</CardTitle>
                        <CardDescription>
                            {__(':time watched through the proxy, :range', { time: duration(watched), range: __(label).toLowerCase() })}
                        </CardDescription>
                        <CardAction>
                            <Button variant="ghost" size="sm" asChild>
                                <Link href={charts.watch_history_url}>
                                    <History />
                                    {__('Watch History')}
                                </Link>
                            </Button>
                        </CardAction>
                    </CardHeader>
                    <CardContent className="px-2 sm:px-6">
                        <ChartContainer config={translated(watchConfig)} className="aspect-auto h-64 w-full">
                            <AreaChart data={watch} margin={{ left: 0, right: 8 }}>
                                <defs>
                                    {Object.keys(watchConfig).map((key) => (
                                        <linearGradient key={key} id={`fill-${key}`} x1="0" y1="0" x2="0" y2="1">
                                            <stop offset="5%" stopColor={`var(--color-${key})`} stopOpacity={0.7} />
                                            <stop offset="95%" stopColor={`var(--color-${key})`} stopOpacity={0.05} />
                                        </linearGradient>
                                    ))}
                                </defs>
                                <CartesianGrid vertical={false} />
                                <XAxis dataKey="date" tickLine={false} axisLine={false} tickMargin={8} minTickGap={32} tickFormatter={day} />
                                <YAxis hide />
                                <ChartTooltip
                                    cursor={false}
                                    content={
                                        <ChartTooltipContent
                                            indicator="dot"
                                            labelFormatter={(value) => day(String(value))}
                                            formatter={(value, name, item) => (
                                                <div className="flex w-full items-center gap-2">
                                                    <span className="size-2.5 shrink-0 rounded-[2px]" style={{ background: item.color }} />
                                                    <span className="text-muted-foreground">
                                                        {__(watchConfig[name as keyof typeof watchConfig].label)}
                                                    </span>
                                                    <span className="ml-auto font-mono font-medium tabular-nums">{duration(Number(value))}</span>
                                                </div>
                                            )}
                                        />
                                    }
                                />
                                {(['episode', 'vod', 'live'] as const).map((key) => (
                                    <Area
                                        key={key}
                                        dataKey={key}
                                        type="natural"
                                        stackId="watch"
                                        fill={`url(#fill-${key})`}
                                        stroke={`var(--color-${key})`}
                                    />
                                ))}
                                <ChartLegend content={<ChartLegendContent />} />
                            </AreaChart>
                        </ChartContainer>
                    </CardContent>
                </Card>
            )}
            <div className={cn('grid gap-3', charts.watch_history_url && 'lg:grid-cols-2')}>
                <Card className="gap-4 pb-4">
                    <CardHeader>
                        <CardTitle>{__('Source syncs')}</CardTitle>
                        <CardDescription>
                            {synced === 0
                                ? __('No syncs :range', { range: __(label).toLowerCase() })
                                : __(':count syncs, :failed failed', { count: synced, failed })}
                        </CardDescription>
                    </CardHeader>
                    <CardContent className="px-2 sm:px-6">
                        <ChartContainer config={translated(syncConfig)} className="aspect-auto h-48 w-full">
                            <BarChart data={syncs} margin={{ left: 0, right: 8 }}>
                                <CartesianGrid vertical={false} />
                                <XAxis dataKey="date" tickLine={false} axisLine={false} tickMargin={8} minTickGap={32} tickFormatter={day} />
                                <YAxis hide allowDecimals={false} />
                                <ChartTooltip cursor={false} content={<ChartTooltipContent labelFormatter={(value) => day(String(value))} />} />
                                <Bar dataKey="completed" stackId="syncs" fill="var(--color-completed)" />
                                <Bar dataKey="failed" stackId="syncs" fill="var(--color-failed)" radius={[3, 3, 0, 0]} />
                            </BarChart>
                        </ChartContainer>
                    </CardContent>
                </Card>
                {charts.watch_history_url && (
                    <Card className="gap-4 pb-4">
                        <CardHeader>
                            <CardTitle>{__('Most watched')}</CardTitle>
                            <CardDescription>{__('Last 30 days')}</CardDescription>
                        </CardHeader>
                        <CardContent className="px-2 sm:px-6">
                            {charts.top_titles.length === 0 ? (
                                <div className="flex h-48 items-center justify-center text-sm text-muted-foreground">
                                    {__('Nothing watched through the proxy yet.')}
                                </div>
                            ) : (
                                <ChartContainer config={translated(titlesConfig)} className="aspect-auto h-48 w-full">
                                    <BarChart data={charts.top_titles} layout="vertical" margin={{ left: 0, right: 48 }}>
                                        <XAxis type="number" dataKey="minutes" hide />
                                        <YAxis type="category" dataKey="title" hide />
                                        <ChartTooltip
                                            cursor={false}
                                            content={
                                                <ChartTooltipContent
                                                    hideIndicator
                                                    formatter={(value) => <span className="font-mono tabular-nums">{duration(Number(value))}</span>}
                                                />
                                            }
                                        />
                                        <Bar dataKey="minutes" fill="var(--color-minutes)" radius={4}>
                                            <LabelList dataKey="title" position="insideLeft" offset={8} className="fill-background" fontSize={12} />
                                            <LabelList
                                                dataKey="minutes"
                                                position="right"
                                                offset={8}
                                                className="fill-foreground"
                                                fontSize={12}
                                                formatter={(value: unknown) => duration(Number(value))}
                                            />
                                        </Bar>
                                    </BarChart>
                                </ChartContainer>
                            )}
                        </CardContent>
                    </Card>
                )}
            </div>
        </section>
    );
}
