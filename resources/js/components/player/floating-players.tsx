import { usePage } from '@inertiajs/react';
import { ChevronDown, ChevronUp, ExternalLink, X } from 'lucide-react';
import { type PointerEvent as ReactPointerEvent, useEffect, useRef } from 'react';

import {
    bringToFront,
    closePlayer,
    type FloatingPlayer,
    notifyStreamStop,
    setPlayerLimit,
    updatePlayer,
    useFloatingPlayers,
} from '@/components/player/store';
import { VideoPlayer } from '@/components/player/video-player';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

const HEADER = 40;
const MIN_WIDTH = 280;

/** Keeps a window on screen. */
function clamp(player: FloatingPlayer, x: number, y: number) {
    return {
        x: Math.min(Math.max(8, x), Math.max(8, window.innerWidth - player.size.width - 8)),
        y: Math.min(Math.max(8, y), Math.max(8, window.innerHeight - HEADER - 8)),
    };
}

/** Follows the pointer from a press on `target` until it's let go. */
function trackPointer(event: ReactPointerEvent, move: (dx: number, dy: number) => void) {
    event.preventDefault();
    const start = { x: event.clientX, y: event.clientY };
    const onMove = (moved: PointerEvent) => move(moved.clientX - start.x, moved.clientY - start.y);
    const onUp = () => {
        window.removeEventListener('pointermove', onMove);
        window.removeEventListener('pointerup', onUp);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
}

/**
 * The floating players (the panel's `floating-stream-players`): each stream a Play action opens
 * in a window of its own that can be dragged by its title bar, resized from its corner,
 * collapsed to the bar, moved to a tab of its own, or closed. They live in the app's layout, so
 * they keep playing from page to page; closing one (or the tab) tells the proxy the client left.
 */
export function FloatingPlayers() {
    const players = useFloatingPlayers();
    const { player_limit } = usePage().props;
    const open = useRef(players);
    open.current = players;

    useEffect(() => setPlayerLimit(player_limit), [player_limit]);

    useEffect(() => {
        const leave = () => open.current.forEach((player) => notifyStreamStop(player.item, player.key));
        // A hidden tab pauses what isn't live, to spare the bandwidth, and resumes it on return
        const paused = new Set<HTMLVideoElement>();
        const visibility = () => {
            document.querySelectorAll<HTMLVideoElement>('[data-floating-player] video').forEach((video) => {
                const live = video.closest('[data-live="true"]');
                if (document.visibilityState === 'hidden' && !live && !video.paused) {
                    video.pause();
                    paused.add(video);
                } else if (document.visibilityState === 'visible' && paused.has(video)) {
                    video.play().catch(() => {});
                    paused.delete(video);
                }
            });
        };
        const keepOnScreen = () =>
            open.current.forEach((player) => updatePlayer(player.key, { position: clamp(player, player.position.x, player.position.y) }));
        window.addEventListener('pagehide', leave);
        document.addEventListener('visibilitychange', visibility);
        window.addEventListener('resize', keepOnScreen);
        return () => {
            window.removeEventListener('pagehide', leave);
            document.removeEventListener('visibilitychange', visibility);
            window.removeEventListener('resize', keepOnScreen);
        };
    }, []);

    if (players.length === 0) return null;

    return (
        <div className="pointer-events-none fixed inset-0 z-50">
            {players.map((player) => (
                <PlayerWindow key={player.key} player={player} />
            ))}
        </div>
    );
}

function PlayerWindow({ player }: { player: FloatingPlayer }) {
    const { item } = player;

    const close = () => {
        notifyStreamStop(item, player.key);
        closePlayer(player.key);
    };

    // The tab carries on the stream under the same client id, so the proxy never sees it stop
    const popOut = () => {
        const query = new URLSearchParams({
            title: item.title,
            display_title: item.display_title,
            logo: item.logo ?? '',
            url: item.url,
            format: item.format,
            content_type: item.content_type,
            stream_id: item.stream_id ? String(item.stream_id) : '',
            playlist_id: item.playlist_id ? String(item.playlist_id) : '',
            series_id: item.series_id ? String(item.series_id) : '',
            season_number: item.season_number ? String(item.season_number) : '',
            edl_url: item.edl_url ?? '',
            aiostreams: item.aiostreams ? JSON.stringify(item.aiostreams) : '',
            client_id: player.key,
        });
        closePlayer(player.key);
        window.open(`/player/popout?${query}`, '_blank', 'noopener');
    };

    const drag = (event: ReactPointerEvent) => {
        if ((event.target as HTMLElement).closest('button')) return;
        bringToFront(player.key);
        const origin = player.position;
        trackPointer(event, (dx, dy) => updatePlayer(player.key, { position: clamp(player, origin.x + dx, origin.y + dy) }));
    };

    const resize = (event: ReactPointerEvent) => {
        event.stopPropagation();
        const origin = player.size.width;
        trackPointer(event, (dx) => {
            const width = Math.min(Math.max(MIN_WIDTH, origin + dx), window.innerWidth - player.position.x - 8);
            updatePlayer(player.key, { size: { width, height: Math.round((width * 9) / 16) } });
        });
    };

    const iconButton = (label: string, onClick: () => void, icon: React.ReactNode) => (
        <Tooltip>
            <TooltipTrigger asChild>
                <Button size="icon-xs" variant="ghost" aria-label={label} onClick={onClick}>
                    {icon}
                </Button>
            </TooltipTrigger>
            <TooltipContent>{label}</TooltipContent>
        </Tooltip>
    );

    return (
        <div
            data-floating-player
            data-live={item.content_type === 'live'}
            onPointerDown={() => bringToFront(player.key)}
            style={{ left: player.position.x, top: player.position.y, width: player.size.width, zIndex: player.z }}
            className="pointer-events-auto absolute overflow-hidden rounded-xl border bg-card shadow-2xl"
        >
            <div onPointerDown={drag} className="flex h-10 cursor-move touch-none items-center gap-2 border-b bg-muted/50 px-2 select-none">
                {item.logo && (
                    <img
                        src={item.logo}
                        alt=""
                        className="size-5 shrink-0 rounded object-contain"
                        onError={(event) => (event.currentTarget.style.display = 'none')}
                    />
                )}
                <span className="min-w-0 flex-1 truncate text-sm font-medium">{item.display_title || item.title}</span>
                {iconButton(__('Open in new tab'), popOut, <ExternalLink />)}
                {iconButton(
                    player.minimized ? __('Expand') : __('Minimize'),
                    () => updatePlayer(player.key, { minimized: !player.minimized }),
                    player.minimized ? <ChevronUp /> : <ChevronDown />,
                )}
                {iconButton(__('Close'), close, <X />)}
            </div>
            {/* Collapsed, the video keeps playing (its audio too), just out of sight */}
            <div className={cn('relative', player.minimized && 'h-0')} style={player.minimized ? undefined : { height: player.size.height }}>
                <VideoPlayer item={item} clientId={player.key} className="size-full" />
                {!player.minimized && (
                    <div
                        onPointerDown={resize}
                        aria-hidden
                        className="absolute right-0 bottom-0 z-10 size-4 cursor-se-resize touch-none bg-[linear-gradient(135deg,transparent_50%,var(--muted-foreground)_50%,var(--muted-foreground)_60%,transparent_60%,transparent_75%,var(--muted-foreground)_75%,var(--muted-foreground)_85%,transparent_85%)] opacity-40 hover:opacity-80"
                    />
                )}
            </div>
        </div>
    );
}
