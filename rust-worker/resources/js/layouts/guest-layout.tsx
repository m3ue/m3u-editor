import { Link, router, usePage } from '@inertiajs/react';
import { CalendarDays, LogOut, MonitorPlay, PlayCircle, Search, SearchCheck, Tv, Video, Clapperboard, type LucideIcon } from 'lucide-react';
import { type ReactNode, useEffect } from 'react';
import { toast } from 'sonner';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type GuestShell } from '@/wayfinder/pages';

/** Each page's icon, by its slug (the panel's navigation icons). */
const icons: Record<string, LucideIcon> = {
    live: Tv,
    vod: Clapperboard,
    series: MonitorPlay,
    dvr: Video,
    'dvr-rules': CalendarDays,
    'browse-shows': Search,
    'request-content': SearchCheck,
    aiostreams: PlayCircle,
};

/**
 * The playlist viewer's shell (the old guest panel): the playlist and its pages across the
 * top, and Sign out once signed in. Its pages pass the header as their `shell` prop.
 */
export default function GuestLayout({ children }: { children: ReactNode }) {
    const { flash, url } = usePage();
    const { shell } = usePage<{ shell: GuestShell }>().props;
    const path = url.split('?')[0];

    useEffect(() => {
        if (flash.toast) {
            toast[flash.toast.type](__(flash.toast.message), {
                description: flash.toast.description ? __(flash.toast.description) : undefined,
            });
        }
    }, [flash]);

    return (
        <div className="min-h-svh bg-muted/40">
            <header className="sticky top-0 z-20 border-b bg-background/80 backdrop-blur">
                <div className="flex h-14 items-center gap-4 px-4">
                    <Link href={shell.nav[0]?.href ?? '/'} className="flex shrink-0 items-center gap-2">
                        <img src="/logo.svg" alt="" className="size-8" />
                        <div className="hidden leading-tight sm:block">
                            <div className="text-sm font-semibold">{__('Playlist viewer')}</div>
                            <div className="max-w-48 truncate text-xs text-muted-foreground">{shell.name}</div>
                        </div>
                    </Link>
                    <nav className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto">
                        {shell.nav.map((item) => {
                            const Icon = icons[item.key] ?? Tv;
                            const active = path === item.href || path.startsWith(`${item.href}/`);
                            return (
                                <Link
                                    key={item.key}
                                    href={item.href}
                                    className={cn(
                                        'flex shrink-0 items-center gap-1.5 rounded-md px-2.5 py-1.5 text-sm font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground',
                                        active && 'bg-accent text-foreground',
                                    )}
                                >
                                    <Icon className="size-4" />
                                    {item.label}
                                    {item.badge !== null && (
                                        <Badge variant="secondary" className="ml-0.5 px-1.5">
                                            {item.badge}
                                        </Badge>
                                    )}
                                </Link>
                            );
                        })}
                    </nav>
                    {shell.signed_in && (
                        <Button size="sm" variant="outline" onClick={() => router.post(`/playlist/v/${shell.uuid}/logout`)}>
                            <LogOut />
                            <span className="hidden sm:inline">{__('Sign out')}</span>
                        </Button>
                    )}
                </div>
            </header>
            <main className="p-4">{children}</main>
        </div>
    );
}
