import { usePage } from '@inertiajs/react';
import { type LucideIcon, Menu } from 'lucide-react';

import { useLiveStatus } from '@/components/live-status';
import { NavLink } from '@/components/nav-link';
import { isActive, type NavItem, visibleNavigation } from '@/components/navigation';
import { useSidebar } from '@/components/ui/sidebar';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

/** The sidebar entries the bar links to, by their path, with the bar's shorter labels. */
const LINKS: { href: string; label: string }[] = [
    { href: '/', label: 'Dashboard' },
    { href: '/playlists', label: 'Sources' },
    { href: '/channels', label: 'Live TV' },
    { href: '/epgs', label: 'Guide' },
];

/**
 * A phone's bottom navigation: Menu first, on the side its sidebar opens from, with the rest, then
 * the pages used most. Only the entries the user can open are shown; Menu carries the sidebar's counts.
 */
export function MobileNav() {
    const { url, props } = usePage();
    const { setOpenMobile, openMobile } = useSidebar();
    const { navBadges } = useLiveStatus();
    const entries = visibleNavigation(props.user?.is_admin ?? false, props.auto_login, props.unavailable_pages, props.nav_layout).flatMap(
        (section) => section.items,
    );
    const links = LINKS.flatMap(({ href, label }) => {
        const item = entries.find((entry) => entry.href === href);
        return item ? [{ item, label }] : [];
    });
    const active =
        links.find(({ item }) => item.href !== '/' && isActive(url, item)) ??
        links.find(({ item }) => item.href === '/' && url.split('?')[0] === '/');
    const count = Object.values(navBadges).reduce((total, value) => total + value, 0);

    return (
        <nav
            aria-label={__('Menu')}
            className="fixed inset-x-0 bottom-0 z-30 border-t bg-background/85 pb-[env(safe-area-inset-bottom)] backdrop-blur md:hidden"
        >
            <div className="grid h-16 grid-cols-5">
                <button
                    type="button"
                    onClick={() => setOpenMobile(!openMobile)}
                    aria-expanded={openMobile}
                    className={cn(
                        'group flex min-w-0 flex-col items-center justify-center gap-1 text-muted-foreground transition-colors',
                        openMobile && 'text-primary',
                    )}
                >
                    <span className="relative">
                        <BarIcon icon={Menu} />
                        {count > 0 && (
                            <span className="absolute -top-1.5 -right-2.5 min-w-4 rounded-full bg-primary px-1 text-center text-[0.625rem] leading-4 font-semibold text-primary-foreground tabular-nums">
                                {count > 99 ? '99+' : count}
                            </span>
                        )}
                    </span>
                    <span className="text-[0.6875rem] font-medium">{__('Menu')}</span>
                </button>
                {links.map(({ item, label }) => (
                    <NavLink
                        key={item.href}
                        href={item.href}
                        aria-current={active?.item === item ? 'page' : undefined}
                        className="group flex min-w-0 flex-col items-center justify-center gap-1 text-muted-foreground transition-colors aria-[current=page]:text-primary"
                    >
                        <BarIcon icon={item.icon} />
                        <span className="max-w-full truncate px-1 text-[0.6875rem] font-medium">{__(label)}</span>
                    </NavLink>
                ))}
            </div>
        </nav>
    );
}

/** An entry's icon, in a pill that fills in while its page is open. */
function BarIcon({ icon: Icon }: { icon: LucideIcon | NavItem['icon'] }) {
    return (
        <span className="flex h-7 w-12 items-center justify-center rounded-full transition-colors group-aria-[current=page]:bg-primary/15 group-aria-expanded:bg-primary/15">
            <Icon className="size-5" />
        </span>
    );
}
