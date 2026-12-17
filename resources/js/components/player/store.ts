import { useSyncExternalStore } from 'react';
import { toast } from 'sonner';

import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { type PlayerItem } from '@/wayfinder/pages';

/** An open floating player: its stream, where it sits, and how it shows. */
export type FloatingPlayer = {
    /** The player's own id, which the proxy also knows it by (`client_id`). */
    key: string;
    item: PlayerItem;
    position: { x: number; y: number };
    size: { width: number; height: number };
    z: number;
    minimized: boolean;
};

let players: FloatingPlayer[] = [];
let limit = 0;
let zCounter = 50;
const listeners = new Set<() => void>();

function emit(next: FloatingPlayer[]) {
    players = next;
    listeners.forEach((listener) => listener());
}

function subscribe(listener: () => void) {
    listeners.add(listener);
    return () => listeners.delete(listener);
}

/** The open floating players. */
export function useFloatingPlayers(): FloatingPlayer[] {
    return useSyncExternalStore(subscribe, () => players);
}

/** Settings > Proxy's "Max Concurrent Players" (0: no limit). */
export function setPlayerLimit(value: number) {
    limit = value;
}

/** A fresh client id for a player (the proxy's `client_id` rule: letters, digits, - and _). */
export function newClientId(): string {
    return `player-${Date.now()}-${Math.random().toString(36).slice(2, 9)}`;
}

/** Somewhere on screen for a new player, clear of the edges. */
function startPosition(width: number, height: number) {
    const padding = 24;
    const maxX = Math.max(padding, window.innerWidth - width - padding);
    const maxY = Math.max(padding, window.innerHeight - height - padding);
    return { x: Math.max(padding, maxX - (players.length % 4) * 32), y: Math.max(padding, maxY - (players.length % 4) * 32) };
}

/** Opens a stream in a floating player, or brings its open one to the front. */
export function openPlayer(item: PlayerItem) {
    const open = players.find((player) => player.item.url === item.url);
    if (open) {
        bringToFront(open.key);
        return;
    }
    if (limit > 0 && players.length >= limit) {
        toast.warning(__('Player limit reached (:count). Close one to open another.', { count: String(limit) }));
        return;
    }
    const width = Math.min(480, window.innerWidth - 32);
    const size = { width, height: Math.round((width * 9) / 16) };
    emit([...players, { key: newClientId(), item, position: startPosition(size.width, size.height + 40), size, z: ++zCounter, minimized: false }]);
}

/** Runs a Play action: its URL answers the stream to open. */
export async function playFrom(url: string) {
    try {
        const response = await fetchJson(url);
        if (!response.ok) {
            toast.error(__('This stream is not available.'));
            return;
        }
        openPlayer((await response.json()) as PlayerItem);
    } catch {
        toast.error(__('This stream is not available.'));
    }
}

export function closePlayer(key: string) {
    emit(players.filter((player) => player.key !== key));
}

export function bringToFront(key: string) {
    emit(players.map((player) => (player.key === key ? { ...player, z: ++zCounter } : player)));
}

export function updatePlayer(key: string, change: Partial<Pick<FloatingPlayer, 'position' | 'size' | 'minimized'>>) {
    emit(players.map((player) => (player.key === key ? { ...player, ...change } : player)));
}

/**
 * Tells the proxy a player closed, so it can stop the stream once no other client watches
 * (`notifyProxyStreamStop`). Best effort, and fine to send as the page unloads. Recordings are
 * served by the editor, not the proxy, so they have nothing to stop.
 */
export function notifyStreamStop(item: { stream_id: number | null; type: string; content_type: string }, clientId: string) {
    if (!item.stream_id || item.content_type === 'dvr_recording') {
        return;
    }
    const body = new Blob([JSON.stringify({ id: item.stream_id, type: item.type, client_id: clientId })], { type: 'application/json' });
    const xsrf = document.cookie.split('; ').find((entry) => entry.startsWith('XSRF-TOKEN='));
    // sendBeacon can't send the CSRF header, so the stop goes as a keepalive fetch
    fetch('/player/stop', {
        method: 'POST',
        body,
        keepalive: true,
        credentials: 'same-origin',
        headers: {
            'Content-Type': 'application/json',
            'X-Requested-With': 'XMLHttpRequest',
            'X-XSRF-TOKEN': xsrf ? decodeURIComponent(xsrf.slice('XSRF-TOKEN='.length)) : '',
        },
    }).catch(() => {});
}
