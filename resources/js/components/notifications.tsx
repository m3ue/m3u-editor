import { Link, router, usePage } from '@inertiajs/react';
import { useConnectionStatus, useEchoNotification } from '@laravel/echo-react';
import { Bell, BellOff, CheckCheck, CircleAlert, CircleCheck, CircleX, Info, Trash2, X } from 'lucide-react';
import { createContext, type ReactNode, useCallback, useContext, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';

import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
    AlertDialogTrigger,
} from '@/components/ui/alert-dialog';
import { Button } from '@/components/ui/button';
import { Sheet, SheetClose, SheetContent, SheetDescription, SheetHeader, SheetTitle, SheetTrigger } from '@/components/ui/sheet';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

interface Item {
    id: string;
    title: string;
    body: string | null;
    status: 'success' | 'danger' | 'warning' | 'info' | null;
    link: { label: string; url: string } | null;
    read: boolean;
    ago: string;
}

interface Feed {
    unread: number;
    items: Item[];
}

interface Notifications extends Feed {
    send: (url: string, method: 'POST' | 'DELETE') => void;
}

const Context = createContext<Notifications>({ unread: 0, items: [], send: () => {} });

const statuses = {
    success: { icon: CircleCheck, tone: 'bg-emerald-500/10 text-emerald-600 dark:text-emerald-400' },
    danger: { icon: CircleX, tone: 'bg-destructive/10 text-destructive' },
    warning: { icon: CircleAlert, tone: 'bg-amber-500/10 text-amber-600 dark:text-amber-400' },
    info: { icon: Info, tone: 'bg-sky-500/10 text-sky-600 dark:text-sky-400' },
};

/** A notification as `crate::notifications` broadcasts it (Filament's `toArray()`). */
interface Broadcast {
    title: string | null;
    body: string | null;
    status: Item['status'];
    actions?: { label: string; url: string }[];
}

/** The toast a notification shows as it arrives (the panel's broadcast toast). */
function show({ title, body, status, actions }: Broadcast) {
    const description = body ? body.replace(/<[^>]*>/g, '') : undefined;
    const send = status === 'danger' ? toast.error : status ? toast[status] : toast;
    const link = actions?.[0];
    send(title ?? '', { description, action: link && { label: link.label, onClick: () => router.visit(link.url) } });
}

/**
 * The user's notifications for the whole app. Each one arrives over Reverb on the user's private
 * channel (`App.Models.User.{id}`): it's shown as a toast and the bell's list reloads. The list
 * also reloads when the socket reconnects and when the tab is shown again, for any sent while
 * it was away.
 */
export function NotificationsProvider({ children }: { children: ReactNode }) {
    const { user } = usePage().props;
    const [feed, setFeed] = useState<Feed>({ unread: 0, items: [] });

    const refresh = useCallback(async () => {
        try {
            const response = await fetchJson('/notifications');
            if (response.ok) {
                setFeed(await response.json());
            }
        } catch {
            // Offline or signed out: the next event or reconnect tries again
        }
    }, []);

    const send = useCallback((url: string, method: 'POST' | 'DELETE') => {
        void fetchJson(url, { method }).then(async (response) => response.ok && setFeed(await response.json()));
    }, []);

    useEffect(() => {
        void refresh();
        const onVisibilityChange = () => document.hidden || void refresh();
        document.addEventListener('visibilitychange', onVisibilityChange);
        return () => document.removeEventListener('visibilitychange', onVisibilityChange);
    }, [refresh]);

    return (
        <Context.Provider value={{ ...feed, send }}>
            {user && <Listener userId={user.id} onChange={refresh} />}
            {children}
        </Context.Provider>
    );
}

/** The user's private channel: a toast and a reload per notification, and a reload on reconnect. */
function Listener({ userId, onChange }: { userId: number; onChange: () => void }) {
    useEchoNotification<Broadcast>(
        `App.Models.User.${userId}`,
        (notification) => {
            show(notification);
            onChange();
        },
        undefined,
        [onChange],
    );
    const status = useConnectionStatus();
    const wasConnected = useRef(false);
    useEffect(() => {
        if (status === 'connected') {
            if (wasConnected.current) {
                onChange();
            }
            wasConnected.current = true;
        }
    }, [status, onChange]);
    return null;
}

/** The header's bell: its unread count, and the notifications in a panel from the right. */
export function NotificationsBell() {
    const { unread, items, send } = useContext(Context);
    return (
        <Sheet>
            <Tooltip>
                <TooltipTrigger asChild>
                    <SheetTrigger asChild>
                        <Button variant="ghost" size="icon" className="relative" aria-label={__('Notifications')}>
                            <Bell />
                            {unread > 0 && (
                                <span className="pointer-events-none absolute top-0.5 left-[55%] flex h-4 min-w-4 items-center justify-center rounded-full bg-primary px-1 text-[10px] leading-none font-semibold text-primary-foreground tabular-nums ring-2 ring-background">
                                    {unread > 99 ? '99+' : unread}
                                </span>
                            )}
                        </Button>
                    </SheetTrigger>
                </TooltipTrigger>
                <TooltipContent>{__('Notifications')}</TooltipContent>
            </Tooltip>
            <SheetContent className="flex w-full flex-col gap-0 p-0 sm:max-w-lg">
                <SheetHeader className="border-b p-4">
                    <SheetTitle>{__('Notifications')}</SheetTitle>
                    <SheetDescription>{unread > 0 ? __(':count unread', { count: unread }) : __("You're all caught up.")}</SheetDescription>
                    {items.length > 0 && (
                        <div className="flex gap-2 pt-2">
                            <Button size="sm" variant="outline" disabled={unread === 0} onClick={() => send('/notifications/read', 'POST')}>
                                <CheckCheck />
                                {__('Mark all as read')}
                            </Button>
                            <ClearAll onConfirm={() => send('/notifications', 'DELETE')} />
                        </div>
                    )}
                </SheetHeader>
                <div className="min-h-0 flex-1 overflow-y-auto">
                    {items.length === 0 ? (
                        <div className="flex h-full flex-col items-center justify-center gap-3 p-8 text-center">
                            <div className="flex size-12 items-center justify-center rounded-full bg-muted">
                                <BellOff className="size-5 text-muted-foreground" />
                            </div>
                            <div className="grid gap-1">
                                <p className="text-sm font-medium">{__('No notifications')}</p>
                                <p className="text-sm text-muted-foreground">
                                    {__('Updates from imports, syncs and other background work show up here.')}
                                </p>
                            </div>
                        </div>
                    ) : (
                        <ul className="divide-y">
                            {items.map((item) => (
                                <Entry key={item.id} item={item} send={send} />
                            ))}
                        </ul>
                    )}
                </div>
            </SheetContent>
        </Sheet>
    );
}

function Entry({ item, send }: { item: Item; send: Notifications['send'] }) {
    const status = statuses[item.status ?? 'info'];
    const Icon = status.icon;
    return (
        <li
            className={cn(
                'group relative flex gap-3 px-4 py-3 transition-colors hover:bg-muted/50',
                !item.read && 'cursor-pointer',
                !item.read && 'bg-primary/[0.03]',
            )}
            onClick={() => item.read || send(`/notifications/${item.id}/read`, 'POST')}
        >
            <div className={cn('mt-0.5 flex size-8 shrink-0 items-center justify-center rounded-full', status.tone)}>
                <Icon className="size-4" />
            </div>
            <div className="grid min-w-0 flex-1 gap-1 pr-6">
                <p className="text-sm leading-snug font-medium">{item.title}</p>
                {item.body && <p className="line-clamp-4 text-sm whitespace-pre-line text-muted-foreground">{item.body}</p>}
                {item.link && (
                    <SheetClose asChild>
                        <Button size="sm" variant="outline" className="mt-1 w-fit" asChild>
                            <Link href={item.link.url}>{item.link.label}</Link>
                        </Button>
                    </SheetClose>
                )}
                <p className="text-xs text-muted-foreground">{item.ago}</p>
            </div>
            {!item.read && <span className="absolute top-4 right-4 size-2 rounded-full bg-primary group-hover:hidden" />}
            <Button
                variant="ghost"
                size="icon-xs"
                className="absolute top-2.5 right-2.5 hidden group-hover:inline-flex"
                aria-label={__('Dismiss')}
                onClick={(event) => {
                    event.stopPropagation();
                    send(`/notifications/${item.id}`, 'DELETE');
                }}
            >
                <X />
            </Button>
        </li>
    );
}

function ClearAll({ onConfirm }: { onConfirm: () => void }) {
    return (
        <AlertDialog>
            <AlertDialogTrigger asChild>
                <Button size="sm" variant="ghost">
                    <Trash2 />
                    {__('Clear all')}
                </Button>
            </AlertDialogTrigger>
            <AlertDialogContent>
                <AlertDialogHeader>
                    <AlertDialogTitle>{__('Clear all notifications?')}</AlertDialogTitle>
                    <AlertDialogDescription>{__('Every notification is removed. This cannot be undone.')}</AlertDialogDescription>
                </AlertDialogHeader>
                <AlertDialogFooter>
                    <AlertDialogCancel>{__('Cancel')}</AlertDialogCancel>
                    <AlertDialogAction onClick={onConfirm}>{__('Clear all')}</AlertDialogAction>
                </AlertDialogFooter>
            </AlertDialogContent>
        </AlertDialog>
    );
}
