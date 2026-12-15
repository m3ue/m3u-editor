import { Head, router } from '@inertiajs/react';
import {
    ArrowLeftRight,
    Calendar,
    ChevronLeft,
    ChevronRight,
    CirclePlay,
    Flag,
    Monitor,
    MonitorOff,
    RefreshCw,
    Scale,
    ShieldCheck,
    User,
    X,
} from 'lucide-react';
import { type CSSProperties, useCallback, useEffect, useMemo, useState } from 'react';

import { DatePicker } from '@/components/date-picker';
import { playFrom } from '@/components/player/store';
import { TableSelect } from '@/components/resource/table-select';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Spinner } from '@/components/ui/spinner';
import { PageHeader } from '@/layouts/app-layout';
import { fetchJson } from '@/lib/http';
import { __, trans_choice } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

type Side = 'home' | 'away';

type Team = {
    display_name?: string;
    short_name?: string;
    abbreviation?: string;
    logo?: string | null;
    color?: string | null;
    alternate_color?: string | null;
};

type Game = {
    id: string;
    league_id: string;
    state: 'live' | 'scheduled' | 'finished' | 'postponed' | string;
    status_detail: string;
    start: string;
    start_time?: string;
    start_long?: string;
    sides: [Side, Side];
    league_logo?: string | null;
    broadcasts?: string[];
    home?: { team?: Team; score?: string | null; winner?: boolean };
    away?: { team?: Team; score?: string | null; winner?: boolean };
};

type Leader = { name: string; photo?: string | null; value: string | null } | null;

type Details = {
    fixture: Partial<Game>;
    info?: Record<string, unknown>;
    line_score: { periods: string[]; home: string[]; away: string[] } | null;
    events: { time: string; kind: string; side: Side | null; text: string; home_score: string | null; away_score: string | null }[];
    stats: { label: string; home: string; away: string }[];
    leaders: { label: string; home: Leader; away: Leader }[];
};

type GameChannel = { id: number; title: string; group: string | null; logo: string; program_title: string | null };

const watchable = (game: Game) => game.state === 'live' || game.state === 'scheduled';
const scored = (game: Game) => game.state === 'live' || game.state === 'finished';
const keyOf = (game: Game) => `${game.league_id}:${game.id}`;

/** `SportsGameDisplay::teamColor()`: a team's color, or its alternate, unless too dark or light to show. */
function teamColor(team: Team | undefined): number[] | null {
    for (const hex of [team?.color, team?.alternate_color]) {
        if (typeof hex !== 'string' || !/^[0-9a-fA-F]{6}$/.test(hex)) {
            continue;
        }
        const rgb = [0, 2, 4].map((offset) => parseInt(hex.slice(offset, offset + 2), 16));
        const [red, green, blue] = rgb.map((channel) => {
            const value = channel / 255;
            return value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
        });
        const luminance = 0.2126 * red + 0.7152 * green + 0.0722 * blue;
        if (luminance >= 0.02 && luminance <= 0.85) {
            return rgb;
        }
    }
    return null;
}

function sideColors(game: Game): (number[] | null)[] {
    return game.sides.map((side) => teamColor(game[side]?.team));
}

/** `washStyle()`: the two teams' colors washed across the card. */
function washStyle(game: Game): CSSProperties {
    const colors = sideColors(game);
    if (colors[0] === null && colors[1] === null) {
        return {};
    }
    const stops = colors.map((rgb) => (rgb === null ? 'transparent' : `rgb(${rgb.join(' ')} / 0.32)`));
    return { backgroundImage: `linear-gradient(90deg, ${stops[0]}, ${stops[1]})` };
}

/** `barColors()`: the teams' colors for a stat bar, else the theme's. */
function barColors(game: Game): [string, string] {
    const [first, second] = sideColors(game);
    if (first === null || second === null || first.join() === second.join()) {
        return ['var(--primary)', 'var(--destructive)'];
    }
    return [`rgb(${first.join(' ')})`, `rgb(${second.join(' ')})`];
}

/** `shares()`: two stats as percentages of their sum, when both are numbers. */
function shares(first: string, second: string): [number, number] | null {
    const a = Number(first.trim().replace('%', ''));
    const b = Number(second.trim().replace('%', ''));
    if (first.trim() === '' || second.trim() === '' || Number.isNaN(a) || Number.isNaN(b) || a < 0 || b < 0 || a + b <= 0) {
        return null;
    }
    const share = (a / (a + b)) * 100;
    return [share, 100 - share];
}

function Crest({ url, className }: { url?: string | null; className: string }) {
    return url ? (
        <img src={url} alt="" loading="lazy" className={cn(className, 'object-contain')} />
    ) : (
        <ShieldCheck className={cn(className, 'text-muted-foreground')} />
    );
}

/** A league's logo: providers' artwork is made for dark backgrounds, so light mode gets a dark tile. */
function LeagueLogo({ url, className }: { url?: string | null; className: string }) {
    return url ? (
        <img
            src={url}
            alt=""
            loading="lazy"
            className={cn(className, 'box-content shrink-0 rounded-md bg-gray-900 object-contain p-1 dark:bg-transparent dark:p-0')}
        />
    ) : null;
}

/** A game's state: the live badge and clock, final, postponed or its start. */
function Status({ game }: { game: Game }) {
    if (game.state === 'live') {
        return (
            <>
                <Badge variant="destructive">{__('LIVE')}</Badge>
                {game.status_detail !== '' && (
                    <span className="min-w-0 truncate text-xs text-muted-foreground" title={game.status_detail}>
                        {game.status_detail}
                    </span>
                )}
            </>
        );
    }
    if (game.state === 'finished') {
        return <span className="text-sm font-bold">{__('Final')}</span>;
    }
    if (game.state === 'postponed') {
        return <Badge className="bg-amber-500 text-white">{__('Postponed')}</Badge>;
    }
    return <span className="text-sm font-bold">{game.start_time}</span>;
}

function GameCard({
    game,
    channels,
    channelsLoaded,
    league,
    onOpen,
}: {
    game: Game;
    channels: GameChannel[] | undefined;
    channelsLoaded: boolean;
    league: string | null;
    onOpen: () => void;
}) {
    const count = channels?.length ?? 0;
    return (
        <button
            type="button"
            onClick={onOpen}
            style={washStyle(game)}
            className="flex w-full flex-col gap-3 rounded-xl border bg-card p-4 text-start shadow-sm transition hover:ring-2 hover:ring-ring focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
        >
            <div className="flex min-h-7 w-full items-center gap-2">
                <Status game={game} />
                <div className="ms-auto flex shrink-0 items-center gap-2">
                    {watchable(game) && channelsLoaded && (
                        <Badge variant={count > 0 ? 'default' : 'secondary'} className="gap-1">
                            {count > 0 ? <Monitor className="size-3" /> : <MonitorOff className="size-3" />}
                            {count > 0 ? trans_choice('{1} :count channel|[2,*] :count channels', count, { count }) : __('No channel')}
                        </Badge>
                    )}
                    {league !== null && (
                        <span className="flex items-center gap-1.5 text-xs text-muted-foreground">
                            <LeagueLogo url={game.league_logo} className="size-5" />
                            {league}
                        </span>
                    )}
                </div>
            </div>
            <div className="w-full space-y-2">
                {game.sides
                    .filter((side) => game[side] !== undefined)
                    .map((side) => (
                        <div key={side} className="flex items-center gap-3">
                            <Crest url={game[side]?.team?.logo} className="size-12 shrink-0" />
                            <span className={cn('min-w-0 flex-1 truncate text-sm', game[side]?.winner ? 'font-bold' : 'font-medium')}>
                                {game[side]?.team?.display_name}
                            </span>
                            {scored(game) && <span className="text-sm font-semibold tabular-nums">{game[side]?.score ?? ''}</span>}
                        </div>
                    ))}
            </div>
        </button>
    );
}

function Panel({ title, children }: { title: string; children: React.ReactNode }) {
    return (
        // grid-cols-1 is minmax(0, 1fr): an auto column grows to its longest line and pushes rows off screen
        <section className="grid grid-cols-1 gap-3 rounded-lg border bg-background/70 p-3">
            <h3 className="text-sm font-semibold">{title}</h3>
            {children}
        </section>
    );
}

/** A game's details slide-over: the score, the playlist's channels showing it, and the provider's stats. */
function GameSheet({
    listed,
    leagueName,
    channels,
    channelsLoaded,
    onClose,
}: {
    listed: Game | null;
    leagueName: string;
    channels: GameChannel[];
    channelsLoaded: boolean;
    onClose: () => void;
}) {
    const [details, setDetails] = useState<Details | null>(null);
    const [loading, setLoading] = useState(false);

    useEffect(() => {
        if (listed === null) {
            setDetails(null);
            return;
        }
        let current = true;
        const load = (first: boolean) => {
            if (first) {
                setLoading(true);
            }
            fetchJson(`/sports-games/details?${new URLSearchParams({ league: listed.league_id, fixture: listed.id })}`).then(async (response) => {
                const found = response.ok ? (((await response.json()) as { details: Details | null }).details ?? null) : null;
                if (current) {
                    setDetails(found);
                    setLoading(false);
                }
            });
        };
        load(true);
        // Refreshes itself while the game is on
        const timer = listed.state === 'live' ? setInterval(() => load(false), 30_000) : undefined;
        return () => {
            current = false;
            clearInterval(timer);
        };
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [listed?.league_id, listed?.id]);

    const game: Game | null =
        listed === null
            ? null
            : details === null
              ? listed
              : ({
                    ...listed,
                    ...details.fixture,
                    sides: listed.sides,
                    broadcasts: details.fixture.broadcasts?.length ? details.fixture.broadcasts : (listed.broadcasts ?? []),
                    league_logo: details.fixture.league_logo ?? listed.league_logo ?? null,
                } as Game);
    const muted = 'text-xs text-muted-foreground';

    return (
        <Sheet open={listed !== null} onOpenChange={(open) => !open && onClose()}>
            <SheetContent className="w-full gap-0 overflow-y-auto sm:max-w-3xl">
                <SheetHeader>
                    <SheetTitle>{__('Game')}</SheetTitle>
                    <SheetDescription className="sr-only">{leagueName}</SheetDescription>
                </SheetHeader>
                {game !== null &&
                    (() => {
                        const [first, second] = game.sides;
                        const upcoming = game.state === 'scheduled';
                        const info = (details?.info ?? {}) as Record<string, unknown>;
                        const venue = [info.venue, info.location].filter(Boolean).join(', ');
                        const colors = barColors(game);
                        const shows = watchable(game);
                        return (
                            <div style={washStyle(game)} className="mx-4 mb-6 space-y-5 rounded-xl p-4">
                                <div>
                                    <div className="mb-3 flex items-center justify-center gap-2">
                                        <LeagueLogo url={game.league_logo} className="size-5" />
                                        <span className="text-sm font-medium">{leagueName}</span>
                                    </div>
                                    <div className="grid grid-cols-3 items-start gap-2">
                                        {[first, null, second].map((side, index) =>
                                            side === null ? (
                                                <div key={index} className="flex flex-col items-center gap-1 pt-3 text-center">
                                                    {upcoming ? (
                                                        <span className="text-2xl font-bold tabular-nums">{game.start_time}</span>
                                                    ) : (
                                                        <>
                                                            {scored(game) && (
                                                                <span className="text-3xl font-bold tabular-nums">
                                                                    {game[first]?.score ?? '-'} - {game[second]?.score ?? '-'}
                                                                </span>
                                                            )}
                                                            <div className="flex flex-wrap items-center justify-center gap-2">
                                                                <Status game={game} />
                                                            </div>
                                                        </>
                                                    )}
                                                </div>
                                            ) : (
                                                <div key={side} className="flex flex-col items-center gap-1 text-center">
                                                    <Crest url={game[side]?.team?.logo} className="size-16" />
                                                    <span className="text-sm font-semibold">{game[side]?.team?.display_name ?? ''}</span>
                                                    {typeof info[`${side}_record`] === 'string' && info[`${side}_record`] !== '' && (
                                                        <span className={muted}>{String(info[`${side}_record`])}</span>
                                                    )}
                                                </div>
                                            ),
                                        )}
                                    </div>
                                </div>

                                {shows && (
                                    <Panel title={__('On Your Channels')}>
                                        {!channelsLoaded ? (
                                            <div className="flex justify-center py-2">
                                                <Spinner className="size-5" />
                                            </div>
                                        ) : channels.length === 0 ? (
                                            <p className={muted}>{__('No channel in this playlist is showing this game.')}</p>
                                        ) : (
                                            <div className="-mx-2 space-y-1">
                                                {channels.map((channel) => {
                                                    const detail = [channel.program_title, channel.group].filter(Boolean).join(' · ');
                                                    return (
                                                        <div key={channel.id} className="flex items-center gap-3 rounded-lg p-2">
                                                            <img
                                                                src={channel.logo}
                                                                alt=""
                                                                loading="lazy"
                                                                className="h-9 w-12 shrink-0 object-contain"
                                                            />
                                                            <div className="min-w-0 flex-1">
                                                                <div className="line-clamp-2 text-sm font-medium break-words" title={channel.title}>
                                                                    {channel.title}
                                                                </div>
                                                                {detail !== '' && (
                                                                    <div className={cn('line-clamp-2 break-words', muted)} title={detail}>
                                                                        {detail}
                                                                    </div>
                                                                )}
                                                            </div>
                                                            <Button
                                                                type="button"
                                                                variant="ghost"
                                                                size="icon-sm"
                                                                className="shrink-0"
                                                                aria-label={__('Play Channel')}
                                                                title={__('Play Channel')}
                                                                onClick={() => playFrom(`/player/items/channel/${channel.id}`)}
                                                            >
                                                                <CirclePlay />
                                                            </Button>
                                                        </div>
                                                    );
                                                })}
                                            </div>
                                        )}
                                    </Panel>
                                )}

                                {loading && details === null ? (
                                    <div className="flex justify-center py-2">
                                        <Spinner className="size-5" />
                                    </div>
                                ) : details === null ? (
                                    <p className="py-2 text-center text-sm text-muted-foreground">
                                        {__('No more details are available for this game yet.')}
                                    </p>
                                ) : (
                                    <>
                                        {details.line_score !== null && (
                                            <Panel title={__('Score by period')}>
                                                <div className="overflow-x-auto">
                                                    <table className="text-sm tabular-nums">
                                                        <thead>
                                                            <tr className={muted}>
                                                                <th className="px-2 py-1" />
                                                                {details.line_score.periods.map((period, index) => (
                                                                    <th key={index} className="px-2 py-1 text-center font-medium">
                                                                        {period}
                                                                    </th>
                                                                ))}
                                                                <th className="px-2 py-1 text-center font-medium">{__('T')}</th>
                                                            </tr>
                                                        </thead>
                                                        <tbody>
                                                            {game.sides.map((side) => (
                                                                <tr key={side}>
                                                                    <td className="px-2 py-1 font-semibold">
                                                                        {game[side]?.team?.abbreviation || game[side]?.team?.short_name || ''}
                                                                    </td>
                                                                    {(details.line_score?.[side] ?? []).map((score, index) => (
                                                                        <td key={index} className="px-2 py-1 text-center">
                                                                            {score}
                                                                        </td>
                                                                    ))}
                                                                    <td className="px-2 py-1 text-center font-bold">{game[side]?.score ?? '-'}</td>
                                                                </tr>
                                                            ))}
                                                        </tbody>
                                                    </table>
                                                </div>
                                            </Panel>
                                        )}

                                        {details.events.length > 0 && (
                                            <Panel title={__('Key moments')}>
                                                <div className="space-y-3">
                                                    {details.events.map((event, index) => (
                                                        <div key={index} className="flex items-start gap-2">
                                                            <span className={cn('w-16 shrink-0', muted)}>{event.time}</span>
                                                            <span className="flex w-5 shrink-0 justify-center pt-0.5">
                                                                {event.kind === 'yellow_card' ? (
                                                                    <span className="h-4 w-3 rounded-sm bg-yellow-400" />
                                                                ) : event.kind === 'red_card' ? (
                                                                    <span className="h-4 w-3 rounded-sm bg-destructive" />
                                                                ) : event.kind === 'substitution' ? (
                                                                    <ArrowLeftRight className="size-4 text-muted-foreground" />
                                                                ) : event.kind === 'penalty' ? (
                                                                    <Scale className="size-4 text-muted-foreground" />
                                                                ) : (
                                                                    <Flag className="size-4 text-primary" />
                                                                )}
                                                            </span>
                                                            {event.side !== null && (
                                                                <Crest url={game[event.side]?.team?.logo} className="size-5 shrink-0" />
                                                            )}
                                                            <span className="min-w-0 flex-1 text-sm">{event.text}</span>
                                                            {event.home_score !== null && event.away_score !== null && (
                                                                <span className="text-sm font-bold tabular-nums">
                                                                    {event[`${first}_score`]}-{event[`${second}_score`]}
                                                                </span>
                                                            )}
                                                        </div>
                                                    ))}
                                                </div>
                                            </Panel>
                                        )}

                                        {details.stats.length > 0 && (
                                            // Before a game, the provider's numbers are its season so far
                                            <Panel title={upcoming ? __('Season stats') : __('Team stats')}>
                                                <div className="space-y-3">
                                                    {details.stats.map((stat, index) => {
                                                        const split = shares(stat[first], stat[second]);
                                                        return (
                                                            <div key={index}>
                                                                <div className={cn('mb-1 text-center', muted)}>{stat.label}</div>
                                                                <div className="flex items-center gap-3 text-sm font-semibold tabular-nums">
                                                                    <span>{stat[first]}</span>
                                                                    <div className="flex h-1.5 min-w-0 flex-1 gap-0.5 overflow-hidden rounded-full bg-foreground/10">
                                                                        {split !== null && (
                                                                            <>
                                                                                <div style={{ width: `${split[0]}%`, backgroundColor: colors[0] }} />
                                                                                <div style={{ width: `${split[1]}%`, backgroundColor: colors[1] }} />
                                                                            </>
                                                                        )}
                                                                    </div>
                                                                    <span>{stat[second]}</span>
                                                                </div>
                                                            </div>
                                                        );
                                                    })}
                                                </div>
                                            </Panel>
                                        )}

                                        {details.leaders.length > 0 && (
                                            <Panel title={upcoming ? __('Season leaders') : __('Top performers')}>
                                                <div className="space-y-4">
                                                    {details.leaders.map((category, index) => (
                                                        <div key={index}>
                                                            <div className={cn('mb-2', muted)}>{category.label}</div>
                                                            <div className="grid grid-cols-2 gap-3">
                                                                {game.sides.map((side) => {
                                                                    const leader = category[side];
                                                                    const ring = teamColor(game[side]?.team);
                                                                    return (
                                                                        <div key={side} className="flex items-start gap-2">
                                                                            {leader !== null && (
                                                                                <>
                                                                                    {/* Headshots are cut-outs, so the team's color fills in behind them */}
                                                                                    <div
                                                                                        className="flex size-12 shrink-0 items-center justify-center overflow-hidden rounded-full border-2 border-border bg-foreground/10"
                                                                                        style={
                                                                                            ring !== null
                                                                                                ? {
                                                                                                      borderColor: `rgb(${ring.join(' ')})`,
                                                                                                      backgroundColor: `rgb(${ring.join(' ')} / 0.2)`,
                                                                                                  }
                                                                                                : undefined
                                                                                        }
                                                                                    >
                                                                                        {leader.photo ? (
                                                                                            <img
                                                                                                src={leader.photo}
                                                                                                alt=""
                                                                                                loading="lazy"
                                                                                                className="size-full object-cover"
                                                                                            />
                                                                                        ) : (
                                                                                            <User className="size-6 text-muted-foreground" />
                                                                                        )}
                                                                                    </div>
                                                                                    <div className="min-w-0">
                                                                                        <div className="text-sm font-semibold">{leader.name}</div>
                                                                                        {leader.value !== null && (
                                                                                            <div className={muted}>{leader.value}</div>
                                                                                        )}
                                                                                    </div>
                                                                                </>
                                                                            )}
                                                                        </div>
                                                                    );
                                                                })}
                                                            </div>
                                                        </div>
                                                    ))}
                                                </div>
                                            </Panel>
                                        )}
                                    </>
                                )}

                                <Panel title={__('Game info')}>
                                    <dl className="grid grid-cols-[7rem_1fr] gap-x-3 gap-y-2 text-sm">
                                        <dt className={muted}>{__('Start time')}</dt>
                                        <dd>{game.start_long}</dd>
                                        {venue !== '' && (
                                            <>
                                                <dt className={muted}>{__('Venue')}</dt>
                                                <dd>{venue}</dd>
                                            </>
                                        )}
                                        {Boolean(info.attendance) && (
                                            <>
                                                <dt className={muted}>{__('Attendance')}</dt>
                                                <dd>{Number(info.attendance).toLocaleString()}</dd>
                                            </>
                                        )}
                                        {(game.broadcasts?.length ?? 0) > 0 && (
                                            <>
                                                <dt className={muted}>{__('Broadcast')}</dt>
                                                <dd>{game.broadcasts?.join(', ')}</dd>
                                            </>
                                        )}
                                        {Boolean(info.series) && (
                                            <>
                                                <dt className={muted}>{__('Series')}</dt>
                                                <dd>{String(info.series)}</dd>
                                            </>
                                        )}
                                        {Array.isArray(info.officials) && info.officials.length > 0 && (
                                            <>
                                                <dt className={muted}>{__('Officials')}</dt>
                                                <dd>{info.officials.join(', ')}</dd>
                                            </>
                                        )}
                                    </dl>
                                </Panel>
                            </div>
                        );
                    })()}
                {listed === null && (
                    <div className="py-8 text-center text-sm text-muted-foreground">{__('No more details are available for this game yet.')}</div>
                )}
            </SheetContent>
        </Sheet>
    );
}

function GameSection({ title, logo, count, children }: { title: string; logo?: string | null; count: number; children: React.ReactNode }) {
    return (
        <Card>
            <CardHeader className="flex flex-row items-center justify-between gap-3">
                <CardTitle className="flex items-center gap-2">
                    <LeagueLogo url={logo} className="size-6" />
                    {title}
                </CardTitle>
                <Badge variant="secondary">{trans_choice('{1} :count game|[2,*] :count games', count, { count })}</Badge>
            </CardHeader>
            <CardContent>
                <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">{children}</div>
            </CardContent>
        </Card>
    );
}

function shiftDay(day: string, days: number): string {
    const date = new Date(`${day}T12:00:00Z`);
    date.setUTCDate(date.getUTCDate() + days);
    return date.toISOString().slice(0, 10);
}

/** Sports (`SportsGames`): a day's games for one playlist, with live scores and the channels carrying each game. */
export default function Index({
    playlists,
    playlist_id,
    day,
    today,
    min_day,
    max_day,
    leagues,
    league_ids,
    columns,
}: PageProps<'sports-games/Index'>) {
    const [games, setGames] = useState<Game[] | null>(null);
    const [channels, setChannels] = useState<Record<string, GameChannel[]>>({});
    const [channelsLoaded, setChannelsLoaded] = useState(false);
    const [opened, setOpened] = useState<string | null>(null);
    const query = new URLSearchParams({ ...(playlist_id !== null ? { playlist: String(playlist_id) } : {}), day }).toString();
    const leagueKey = league_ids.join(',');

    const visit = (values: { playlist?: number | null; day?: string }) => {
        const next = { playlist: values.playlist ?? playlist_id, day: values.day ?? day };
        router.get(
            '/sports-games',
            { ...(next.playlist !== null ? { playlist: next.playlist } : {}), day: next.day },
            { preserveState: true, preserveScroll: true, replace: true },
        );
    };

    const loadChannels = useCallback(async () => {
        setChannelsLoaded(false);
        const response = await fetchJson(`/sports-games/channels?${query}`);
        setChannels(response.ok ? ((await response.json()) as Record<string, GameChannel[]>) : {});
        setChannelsLoaded(true);
    }, [query]);

    // The games first, then their channels (matching reads the guide)
    useEffect(() => {
        let current = true;
        setGames(null);
        setChannels({});
        setChannelsLoaded(false);
        if (playlist_id === null || league_ids.length === 0) {
            return;
        }
        fetchJson(`/sports-games/games?${query}`).then(async (response) => {
            const found = response.ok ? ((await response.json()) as Game[]) : [];
            if (!current) {
                return;
            }
            setGames(found);
            if (found.some(watchable)) {
                loadChannels();
            } else {
                setChannelsLoaded(true);
            }
        });
        return () => {
            current = false;
        };
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [query, leagueKey]);

    const live = useMemo(() => (games ?? []).filter((game) => game.state === 'live'), [games]);

    // Scores change while a game is on; nothing else here does
    useEffect(() => {
        if (live.length === 0) {
            return;
        }
        const timer = setInterval(async () => {
            const response = await fetchJson(`/sports-games/games?${query}`);
            if (response.ok) {
                setGames((await response.json()) as Game[]);
            }
        }, 30_000);
        return () => clearInterval(timer);
    }, [live.length, query]);

    // Games under way, then the rest under their league, in the catalog's order
    const groups = useMemo(() => {
        const byLeague = new Map<string, Game[]>();
        for (const game of games ?? []) {
            if (game.state !== 'live') {
                byLeague.set(game.league_id, [...(byLeague.get(game.league_id) ?? []), game]);
            }
        }
        return leagues.filter((league) => byLeague.has(league.id)).map((league) => ({ league, games: byLeague.get(league.id) ?? [] }));
    }, [games, leagues]);

    const names = useMemo(() => Object.fromEntries(leagues.map((league) => [league.id, league.name])), [leagues]);
    const abbreviations = useMemo(() => Object.fromEntries(leagues.map((league) => [league.id, league.abbreviation])), [leagues]);
    const openedGame = (games ?? []).find((game) => keyOf(game) === opened) ?? null;
    const watchableGames = (games ?? []).some(watchable);

    const pickLeagues = (picked: string[]) =>
        router.post('/sports-games/leagues', { league_ids: picked }, { preserveState: true, preserveScroll: true });

    return (
        <>
            <Head title={__('Sports')} />
            <PageHeader title={__('Sports')} />
            <div className="grid gap-5 p-4">
                <p className="text-sm text-muted-foreground">{__('Scores and stats for each game, and the channels in this playlist showing it.')}</p>
                <div className="grid gap-4 md:grid-cols-3">
                    <div className="grid content-start gap-1.5">
                        <div className="flex h-6 items-center justify-between gap-2">
                            <Label>{__('Playlist')}</Label>
                            {watchableGames && (
                                <Button
                                    variant="ghost"
                                    size="xs"
                                    disabled={!channelsLoaded}
                                    onClick={async () => {
                                        setChannelsLoaded(false);
                                        await fetchJson(`/sports-games/rematch?${query}`, { method: 'POST' });
                                        loadChannels();
                                    }}
                                >
                                    <RefreshCw className={cn(!channelsLoaded && 'animate-spin')} />
                                    {channelsLoaded ? __('Rematch channels') : __('Finding channels')}
                                </Button>
                            )}
                        </div>
                        <Select
                            value={playlist_id === null ? undefined : String(playlist_id)}
                            onValueChange={(picked) => visit({ playlist: Number(picked) })}
                        >
                            <SelectTrigger className="w-full">
                                <SelectValue placeholder={__('Playlist')} />
                            </SelectTrigger>
                            <SelectContent>
                                {playlists.map((playlist) => (
                                    <SelectItem key={playlist.value} value={playlist.value}>
                                        {playlist.label}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                    </div>
                    <div className="grid content-start gap-1.5">
                        <div className="flex h-6 items-center justify-between gap-2">
                            <Label htmlFor="day">{__('Date')}</Label>
                            {day !== today && (
                                <Button variant="ghost" size="xs" onClick={() => visit({ day: today })}>
                                    <Calendar />
                                    {__('Today')}
                                </Button>
                            )}
                        </div>
                        <div className="flex">
                            <Button
                                variant="outline"
                                size="icon"
                                className="rounded-r-none"
                                aria-label={__('Previous day')}
                                disabled={day <= min_day}
                                onClick={() => visit({ day: shiftDay(day, -1) })}
                            >
                                <ChevronLeft />
                            </Button>
                            <DatePicker
                                id="day"
                                className="min-w-0 flex-1"
                                triggerClassName="justify-center rounded-none border-x-0"
                                value={day}
                                min={min_day}
                                max={max_day}
                                onChange={(picked) => picked !== '' && visit({ day: picked })}
                            />
                            <Button
                                variant="outline"
                                size="icon"
                                className="rounded-l-none"
                                aria-label={__('Next day')}
                                disabled={day >= max_day}
                                onClick={() => visit({ day: shiftDay(day, 1) })}
                            >
                                <ChevronRight />
                            </Button>
                        </div>
                    </div>
                    <div className="grid content-start gap-1.5">
                        <div className="flex h-6 items-center justify-between gap-2">
                            <Label htmlFor="leagues">{__('Leagues')}</Label>
                            {league_ids.length > 0 && (
                                <Button variant="ghost" size="xs" onClick={() => pickLeagues([])}>
                                    <X />
                                    {__('Clear all')}
                                </Button>
                            )}
                        </div>
                        <TableSelect
                            id="leagues"
                            url="/sports-games/leagues/table"
                            columns={columns}
                            labels={names}
                            button="Select leagues"
                            heading={__('Select leagues')}
                            value={league_ids}
                            onChange={pickLeagues}
                            summary={(count) => trans_choice('{1} :count league selected|[2,*] :count leagues selected', count, { count })}
                        />
                    </div>
                </div>

                {playlist_id === null ? (
                    <Card>
                        <CardContent className="text-sm text-muted-foreground">
                            {__('Create a playlist first, then come back here to see which of its channels show each game.')}
                        </CardContent>
                    </Card>
                ) : league_ids.length === 0 ? (
                    <Card>
                        <CardContent className="text-sm text-muted-foreground">{__('Choose some leagues to see their games.')}</CardContent>
                    </Card>
                ) : games === null ? (
                    <div className="flex justify-center py-12">
                        <Spinner className="size-5" />
                    </div>
                ) : games.length === 0 ? (
                    <Card>
                        <CardContent className="text-sm text-muted-foreground">{__('No games on this day')}</CardContent>
                    </Card>
                ) : (
                    <>
                        {live.length > 0 && (
                            <GameSection title={__('Live Now')} count={live.length}>
                                {live.map((game) => (
                                    <GameCard
                                        key={keyOf(game)}
                                        game={game}
                                        channels={channels[keyOf(game)]}
                                        channelsLoaded={channelsLoaded}
                                        league={abbreviations[game.league_id] ?? ''}
                                        onOpen={() => setOpened(keyOf(game))}
                                    />
                                ))}
                            </GameSection>
                        )}
                        {groups.map(({ league, games: leagueGames }) => (
                            <GameSection key={league.id} title={league.name} logo={leagueGames[0]?.league_logo} count={leagueGames.length}>
                                {leagueGames.map((game) => (
                                    <GameCard
                                        key={keyOf(game)}
                                        game={game}
                                        channels={channels[keyOf(game)]}
                                        channelsLoaded={channelsLoaded}
                                        league={null}
                                        onOpen={() => setOpened(keyOf(game))}
                                    />
                                ))}
                            </GameSection>
                        ))}
                    </>
                )}
            </div>
            <GameSheet
                listed={openedGame}
                leagueName={openedGame ? (names[openedGame.league_id] ?? '') : ''}
                channels={openedGame ? (channels[keyOf(openedGame)] ?? []) : []}
                channelsLoaded={channelsLoaded}
                onClose={() => setOpened(null)}
            />
        </>
    );
}
