import { router, usePage } from '@inertiajs/react';
import { Info, VenetianMask } from 'lucide-react';
import { type CSSProperties, Fragment, type ReactNode, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';

import { AppFooter } from '@/components/app-footer';
import { AppSidebar } from '@/components/app-sidebar';
import { ForcePasswordChange } from '@/components/force-password-change';
import { LiveStatusProvider } from '@/components/live-status';
import { MobileNav } from '@/components/mobile-nav';
import { NavLink } from '@/components/nav-link';
import { NotificationsBell, NotificationsProvider } from '@/components/notifications';
import { FloatingPlayers } from '@/components/player/floating-players';
import { RecordSheet } from '@/components/resource/record-sheet';
import { QueueIndicator } from '@/components/queue-indicator';
import { isActive, isCurrent, navigation, type NavPage } from '@/components/navigation';
import { Breadcrumb, BreadcrumbItem, BreadcrumbLink, BreadcrumbList, BreadcrumbPage, BreadcrumbSeparator } from '@/components/ui/breadcrumb';
import { CopilotButton, CopilotProvider } from '@/components/copilot';
import { Button } from '@/components/ui/button';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Separator } from '@/components/ui/separator';
import { SidebarInset, SidebarProvider, SidebarTrigger } from '@/components/ui/sidebar';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { SIDEBAR_EXPANDS_AT, useMinWidth } from '@/hooks/use-mobile';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Crumb } from '@/wayfinder/pages';

/** Settings > General's content width, as a CSS length (`none` for Full). */
const CONTENT_WIDTHS: Record<string, string> = {
    'screen-md': '48rem',
    'screen-lg': '64rem',
    'screen-xl': '80rem',
    'screen-2xl': '96rem',
    wide: '120rem',
    full: 'none',
};

const SIDEBAR_COLLAPSED_KEY = 'sidebar_collapsed';

/**
 * Whether the sidebar is open: as the user left it, remembered across visits. Below the `nav`
 * breakpoint it stays its icon rail, so the page keeps the room, and the choice made on a wider
 * window comes back when it's wide again (a phone's sheet is its own).
 */
function useSidebarOpen() {
    const fits = useMinWidth(SIDEBAR_EXPANDS_AT);
    const [open, setOpen] = useState(() => localStorage.getItem(SIDEBAR_COLLAPSED_KEY) !== '1');

    const change = (next: boolean) => {
        // Only a choice made where there is one
        if (!fits) {
            return;
        }
        localStorage.setItem(SIDEBAR_COLLAPSED_KEY, next ? '0' : '1');
        setOpen(next);
    };

    return [fits && open, change] as const;
}

/** The app shell: the sidebar, a header with the page's title and actions, and its content. */
export default function AppLayout({ children }: { children: ReactNode }) {
    const { flash, props } = usePage();
    const [sidebarOpen, setSidebarOpen] = useSidebarOpen();
    const contentWidth = CONTENT_WIDTHS[props.content_width] ?? CONTENT_WIDTHS['screen-2xl'];

    useSaveShortcut();

    useEffect(() => {
        if (flash.toast) {
            toast[flash.toast.type](__(flash.toast.message), {
                description: flash.toast.description ? __(flash.toast.description) : undefined,
                // A persistent toast (a connection test's details) stays until it's closed, its lines kept
                ...(flash.toast.persistent ? { duration: Infinity, closeButton: true, classNames: { description: 'whitespace-pre-line' } } : {}),
            });
        }
    }, [flash]);

    return (
        <NotificationsProvider>
            <CopilotProvider>
                <LiveStatusProvider>
                    <SidebarProvider open={sidebarOpen} onOpenChange={setSidebarOpen}>
                        <AppSidebar />
                        {/*
                         * On desktop the inset is a fixed rounded card that scrolls inside, so the sticky header keeps its corners.
                         * It never scrolls sideways, on a phone either (clipped there, so the sticky header still works: wide
                         * tables and tab lists scroll in their own wrappers), so an icon a browser extension pins beside an
                         * input near its edge, or a page's content, can't widen the page.
                         */}
                        {/* Every page's content stays within the content width, centered; its header (and a record's tab bar) spans the inset */}
                        <SidebarInset
                            style={{ '--content-width': contentWidth } as CSSProperties}
                            className="max-md:overflow-x-clip max-md:pb-[calc(4rem+env(safe-area-inset-bottom))] md:h-[calc(100svh-1rem)] md:overflow-x-hidden md:overflow-y-auto [&>:not(header,[data-full-width])]:mx-auto [&>:not(header,[data-full-width])]:w-full [&>:not(header,[data-full-width])]:max-w-(--content-width)"
                        >
                            <ImpersonationBanner />
                            {children}
                            <AppFooter />
                        </SidebarInset>
                        <MobileNav />
                        <ForcePasswordChange />
                        <QueueIndicator />
                        <FloatingPlayers />
                        <RecordSheet />
                    </SidebarProvider>
                </LiveStatusProvider>
            </CopilotProvider>
        </NotificationsProvider>
    );
}

/**
 * Cmd/Ctrl+S saves: the form being typed in, else an open dialog's form, else the page's form
 * (`data-save-shortcut`, as `ResourceForm` marks its own), the way its submit button would.
 */
function useSaveShortcut() {
    useEffect(() => {
        const save = (event: KeyboardEvent) => {
            if (!(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey || event.key.toLowerCase() !== 's') {
                return;
            }
            event.preventDefault();
            const focused = document.activeElement instanceof HTMLElement ? document.activeElement.closest('form') : null;
            const dialogs = [...document.querySelectorAll<HTMLElement>('[role="dialog"], [role="alertdialog"]')];
            const target =
                focused ??
                dialogs
                    .reverse()
                    .map((dialog) => dialog.querySelector('form'))
                    .find((form) => form !== null) ??
                (dialogs.length === 0 ? document.querySelector<HTMLFormElement>('form[data-save-shortcut]') : null);
            if (!target) {
                return;
            }
            const submitter = target.querySelector<HTMLButtonElement>('button[type="submit"]:not([disabled])');
            // A form whose submit button is off (saving, or nothing changed) isn't saved again
            if (target.querySelector('button[type="submit"]') && !submitter) {
                return;
            }
            target.requestSubmit(submitter ?? undefined);
        };
        window.addEventListener('keydown', save);
        return () => window.removeEventListener('keydown', save);
    }, []);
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
/** What a page is for (Filament's subheading), behind an info button beside its title: shown on hover, focus or a tap. */
function PageInfo({ children }: { children: ReactNode }) {
    const [open, setOpen] = useState(false);
    const closing = useRef<number | undefined>(undefined);
    const show = () => {
        window.clearTimeout(closing.current);
        setOpen(true);
    };
    const hide = () => {
        window.clearTimeout(closing.current);
        closing.current = window.setTimeout(() => setOpen(false), 150);
    };
    useEffect(() => () => window.clearTimeout(closing.current), []);
    return (
        <Popover open={open} onOpenChange={setOpen}>
            <PopoverTrigger asChild>
                <Button
                    variant="ghost"
                    size="icon-sm"
                    className="-ml-1 shrink-0 text-muted-foreground hover:text-foreground"
                    aria-label={__('About this page')}
                    onPointerEnter={(event) => event.pointerType === 'mouse' && show()}
                    onPointerLeave={(event) => event.pointerType === 'mouse' && hide()}
                >
                    <Info />
                </Button>
            </PopoverTrigger>
            <PopoverContent
                align="start"
                className="w-80 text-sm leading-relaxed text-muted-foreground"
                onPointerEnter={show}
                onPointerLeave={hide}
                onOpenAutoFocus={(event) => event.preventDefault()}
            >
                {children}
            </PopoverContent>
        </Popover>
    );
}

export function PageHeader({
    title,
    description,
    actions,
    breadcrumbs: crumbs,
}: {
    title: string;
    description?: ReactNode;
    actions?: ReactNode;
    breadcrumbs?: Crumb[];
}) {
    return (
        // On a phone the logo stands in for the sidebar toggle (the bottom bar's Menu opens it). Up to
        // a wide screen the page's tabs drop to a row of their own below the title, so the title, tabs
        // and actions never run into each other on one row
        <header className="sticky top-0 z-10 flex shrink-0 flex-wrap items-center gap-x-2 border-b bg-background/80 px-4 backdrop-blur lg:h-14 lg:flex-nowrap max-lg:min-h-14 max-lg:py-2.5">
            <NavLink href="/" className="-ml-1 shrink-0 md:hidden" aria-label={__('Dashboard')}>
                <img src="/logo.svg" alt="" className="size-7" />
            </NavLink>
            <SidebarTrigger className="-ml-1 max-nav:hidden" />
            <Separator orientation="vertical" className="mr-2 data-vertical:h-4 data-vertical:self-center max-nav:hidden" />
            <PageTabs />
            {/* With the tabs below it, the title takes what's left of its row, so the actions never wrap below it */}
            <div className="flex min-w-0 flex-1 basis-0 items-center gap-2 lg:flex-initial lg:basis-auto">
                <PageTitle title={title} crumbs={crumbs} />
                {description ? <PageInfo>{description}</PageInfo> : null}
            </div>
            <div className="ml-auto flex shrink-0 items-center gap-2">
                {actions}
                {actions && <Separator orientation="vertical" className="data-vertical:h-4 data-vertical:self-center" />}
                <CopilotButton />
                <NotificationsBell />
            </div>
        </header>
    );
}

/**
 * The resource a page under a sidebar entry belongs to (Filament's breadcrumbs): the entry, and
 * the tab when it's another page, for a page below them (a record's view, edit or create page).
 * None on the entry's own pages.
 */
function breadcrumbs(url: string): { trail: NavPage[]; editing: boolean } {
    const path = url.split('?')[0];
    const pages = navigation
        .flatMap((section) => section.items)
        .flatMap((item) => [
            { page: item as NavPage, parent: undefined as NavPage | undefined },
            ...(item.tabs ?? []).map((tab) => ({ page: tab, parent: item as NavPage })),
        ])
        .filter(({ page }) => page.href !== '/' && isCurrent(path, page.href))
        .sort((left, right) => right.page.href.length - left.page.href.length);
    const match = pages[0];
    if (!match || path === match.page.href || pages.some(({ page }) => page.href === path)) {
        return { trail: [], editing: false };
    }
    const trail = match.parent && match.parent.title !== match.page.title ? [match.parent, match.page] : [match.page];
    return { trail, editing: path.endsWith('/edit') };
}

/** The page's title, after the resource's breadcrumbs on a page below a sidebar entry. */
function PageTitle({ title, crumbs = [] }: { title: string; crumbs?: Crumb[] }) {
    const { url } = usePage();
    const found = breadcrumbs(url);
    // A nested page's own records follow the sidebar entry (a sync log's source, its Sync Logs)
    const fallback = crumbs.length > 0 && found.trail.length === 0 ? breadcrumbs(crumbs[0].href).trail : [];
    const trail = [...(found.trail.length > 0 ? found.trail : fallback).map((page) => ({ title: __(page.title), href: page.href })), ...crumbs];
    const editing = found.editing;

    if (trail.length === 0) {
        return <h1 className="min-w-0 truncate text-base font-semibold">{title}</h1>;
    }

    return (
        <Breadcrumb className="min-w-0">
            <BreadcrumbList className="flex-nowrap">
                {trail.map((page) => (
                    <Fragment key={page.href}>
                        <BreadcrumbItem className="hidden max-w-48 shrink-0 sm:inline-flex">
                            <BreadcrumbLink asChild>
                                <NavLink href={page.href} className="truncate">
                                    {page.title}
                                </NavLink>
                            </BreadcrumbLink>
                        </BreadcrumbItem>
                        <BreadcrumbSeparator className="hidden sm:inline-flex" />
                    </Fragment>
                ))}
                <BreadcrumbItem className="min-w-0">
                    <h1 className="min-w-0 truncate">
                        <BreadcrumbPage className="text-base font-semibold">{title}</BreadcrumbPage>
                    </h1>
                </BreadcrumbItem>
                {editing && (
                    <>
                        <BreadcrumbSeparator className="hidden sm:inline-flex" />
                        <BreadcrumbItem className="hidden shrink-0 sm:inline-flex">
                            <BreadcrumbPage className="text-muted-foreground">{__('Edit')}</BreadcrumbPage>
                        </BreadcrumbItem>
                    </>
                )}
            </BreadcrumbList>
        </Breadcrumb>
    );
}

/** The current sidebar entry's tabs (Live TV: Channels and Groups), when it has them. */
/**
 * The tab the last page's header showed. Each page draws its own header, so the tabs mount
 * fresh on every visit: they start from the last page's tab and open out the new one.
 */
let previousTab: string | undefined;

function PageTabs() {
    const { url } = usePage();
    const item = navigation.flatMap((section) => section.items).find((entry) => entry.tabs && isActive(url, entry));
    // The deepest tab the page is under (Media Servers' tabs sit below its own path)
    const current = item?.tabs?.filter((tab) => isCurrent(url, tab.href)).sort((left, right) => right.href.length - left.href.length)[0];
    const [shown, setShown] = useState(() => (item?.tabs?.some((tab) => tab.href === previousTab) ? previousTab : current?.href));

    useEffect(() => {
        previousTab = current?.href;
        // A frame later, so the starting widths are drawn before the transition
        const frame = requestAnimationFrame(() => setShown(current?.href));
        return () => cancelAnimationFrame(frame);
    }, [current?.href]);

    if (!item?.tabs || !current) {
        return null;
    }

    return (
        <Tabs
            value={shown ?? current.href}
            className="shrink-0 lg:mr-3 max-lg:order-last max-lg:-mx-4 max-lg:w-[calc(100%+2rem)] max-lg:overflow-x-auto max-lg:overflow-y-hidden max-lg:scrollbar-none max-lg:px-4 max-lg:pt-2"
        >
            {/* Its full width on a row of its own, so the row scrolls rather than squeezing the tabs */}
            <TabsList className="gap-1 max-lg:w-max">
                {item.tabs.map((tab) => {
                    const open = tab.href === shown;
                    const Icon = tab.icon;
                    const title = __(tab.title);
                    return (
                        // The tooltip sits on a wrapper, as its trigger's `data-state` would replace the tab's
                        <Tooltip key={tab.href}>
                            <TooltipTrigger asChild>
                                <span className="inline-flex h-full shrink-0">
                                    <TabsTrigger value={tab.href} asChild className="flex-none gap-0 px-2 sm:px-2">
                                        <NavLink href={tab.href} aria-label={title}>
                                            {Icon ? <Icon /> : title}
                                            {Icon && (
                                                // The picked tab's label opens out beside its icon
                                                <span
                                                    className={cn(
                                                        'grid transition-[grid-template-columns,opacity] duration-300 ease-out',
                                                        // Every tab's label where the tabs have a row of their own
                                                        open
                                                            ? 'grid-cols-[1fr] opacity-100'
                                                            : 'grid-cols-[0fr] opacity-0 max-lg:grid-cols-[1fr] max-lg:opacity-100',
                                                    )}
                                                >
                                                    <span className="overflow-hidden pl-1.5">{title}</span>
                                                </span>
                                            )}
                                        </NavLink>
                                    </TabsTrigger>
                                </span>
                            </TooltipTrigger>
                            <TooltipContent className={cn('max-lg:hidden', open && 'lg:hidden')}>{title}</TooltipContent>
                        </Tooltip>
                    );
                })}
            </TabsList>
        </Tabs>
    );
}
