import { router, usePage } from '@inertiajs/react';
import { VenetianMask } from 'lucide-react';
import { type ReactNode, useEffect } from 'react';
import { toast } from 'sonner';

import { AppSidebar } from '@/components/app-sidebar';
import { ForcePasswordChange } from '@/components/force-password-change';
import { NavLink } from '@/components/nav-link';
import { isActive, isCurrent, navigation } from '@/components/navigation';
import { Button } from '@/components/ui/button';
import { Separator } from '@/components/ui/separator';
import { SidebarInset, SidebarProvider, SidebarTrigger } from '@/components/ui/sidebar';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { __ } from '@/lib/i18n';

/** The app shell: the sidebar, a header with the page's title and actions, and its content. */
export default function AppLayout({ children }: { children: ReactNode }) {
    const { flash } = usePage();

    useEffect(() => {
        if (flash.toast) {
            toast[flash.toast.type](__(flash.toast.message), {
                description: flash.toast.description ? __(flash.toast.description) : undefined,
                // A persistent toast (a connection test's details) stays until it's closed, its lines kept
                ...(flash.toast.persistent
                    ? { duration: Infinity, closeButton: true, classNames: { description: 'whitespace-pre-line' } }
                    : {}),
            });
        }
    }, [flash]);

    return (
        <SidebarProvider>
            <AppSidebar />
            {/* On desktop the inset is a fixed rounded card that scrolls inside, so the sticky header keeps its corners */}
            <SidebarInset className="md:h-[calc(100svh-1rem)] md:overflow-y-auto">
                <ImpersonationBanner />
                {children}
            </SidebarInset>
            <ForcePasswordChange />
        </SidebarProvider>
    );
}

/** While an admin is signed in as another user: who, and the way back. */
function ImpersonationBanner() {
    const { impersonating, user } = usePage().props;

    if (!impersonating || !user) {
        return null;
    }

    return (
        <div className="flex items-center gap-2 bg-amber-500/15 px-4 py-2 text-sm text-amber-900 dark:text-amber-200">
            <VenetianMask className="size-4 shrink-0" />
            <span className="min-w-0 flex-1 truncate">{__('Impersonating :name', { name: user.name })}</span>
            <Button size="xs" variant="outline" onClick={() => router.post('/impersonate/leave')}>
                {__('Leave')}
            </Button>
        </div>
    );
}

/** A page's header: its title, its sibling pages as tabs, and actions on the right. */
export function PageHeader({ title, actions }: { title: string; actions?: ReactNode }) {
    return (
        <header className="sticky top-0 z-10 flex h-14 shrink-0 items-center gap-2 border-b bg-background/80 px-4 backdrop-blur">
            <SidebarTrigger className="-ml-1" />
            <Separator orientation="vertical" className="mr-2 data-vertical:h-4 data-vertical:self-center" />
            <h1 className="min-w-0 truncate text-base font-semibold">{title}</h1>
            <PageTabs />
            <div className="ml-auto flex shrink-0 items-center gap-2">{actions}</div>
        </header>
    );
}

/** The current sidebar entry's tabs (Live TV: Channels and Groups), when it has them. */
function PageTabs() {
    const { url } = usePage();
    const item = navigation.flatMap((section) => section.items).find((entry) => entry.tabs && isActive(url, entry));
    const current = item?.tabs?.find((tab) => isCurrent(url, tab.href));

    if (!item?.tabs || !current) {
        return null;
    }

    return (
        <Tabs value={current.href} className="ml-4 hidden md:flex">
            <TabsList>
                {item.tabs.map((tab) => (
                    <TabsTrigger key={tab.href} value={tab.href} asChild>
                        <NavLink href={tab.href}>{__(tab.title)}</NavLink>
                    </TabsTrigger>
                ))}
            </TabsList>
        </Tabs>
    );
}
