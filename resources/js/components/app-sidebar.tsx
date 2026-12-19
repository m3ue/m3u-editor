import { usePage } from '@inertiajs/react';
import { ChevronRight, type LucideIcon, Search } from 'lucide-react';
import { useEffect, useState } from 'react';

import { CommandMenu } from '@/components/command-menu';
import { useNavBadge } from '@/components/live-status';
import { NavLink } from '@/components/nav-link';
import { isActive, isCurrent, type NavItem, type NavPage, type NavSection, visibleNavigation } from '@/components/navigation';
import { UserMenu } from '@/components/user-menu';
import { WanAddress } from '@/components/wan-address';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuSeparator,
    DropdownMenuSub,
    DropdownMenuSubContent,
    DropdownMenuSubTrigger,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Kbd } from '@/components/ui/kbd';
import {
    Sidebar,
    SidebarContent,
    SidebarFooter,
    SidebarGroup,
    SidebarGroupLabel,
    SidebarHeader,
    SidebarMenu,
    SidebarMenuBadge,
    SidebarMenuButton,
    SidebarMenuItem,
    SidebarRail,
    useSidebar,
} from '@/components/ui/sidebar';
import { __ } from '@/lib/i18n';

const isMac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);

export function AppSidebar() {
    const { url, props } = usePage();
    const [searching, setSearching] = useState(false);
    const { setOpenMobile } = useSidebar();

    // The layout persists across visits, so a phone's sidebar sheet closes once a link is followed
    const path = url.split('?')[0];
    useEffect(() => setOpenMobile(false), [path, setOpenMobile]);

    return (
        <Sidebar collapsible="icon" variant="inset">
            <SidebarHeader>
                <SidebarMenu>
                    <SidebarMenuItem>
                        <SidebarMenuButton size="lg" asChild>
                            <NavLink href="/">
                                <img src="/logo.svg" alt="" className="size-8 shrink-0" />
                                <span className="truncate font-semibold">{props.name}</span>
                            </NavLink>
                        </SidebarMenuButton>
                    </SidebarMenuItem>
                </SidebarMenu>
                <SidebarMenu>
                    <SidebarMenuItem>
                        <SidebarMenuButton
                            tooltip={__('Search')}
                            onClick={() => setSearching(true)}
                            className="border bg-background text-muted-foreground shadow-xs group-data-[collapsible=icon]:border-0 group-data-[collapsible=icon]:bg-transparent group-data-[collapsible=icon]:shadow-none"
                        >
                            <Search />
                            <span>{__('Search')}</span>
                            <Kbd className="ml-auto group-data-[collapsible=icon]:hidden">{isMac ? '⌘K' : 'Ctrl K'}</Kbd>
                        </SidebarMenuButton>
                    </SidebarMenuItem>
                </SidebarMenu>
            </SidebarHeader>
            <SidebarContent>
                {visibleNavigation(props.user?.is_admin ?? false, props.auto_login, props.unavailable_pages, props.nav_layout).map((section) => (
                    <NavSectionGroup key={section.title ?? ''} section={section} url={url} />
                ))}
            </SidebarContent>
            <SidebarFooter>
                <WanAddress />
                <UserMenu />
            </SidebarFooter>
            <SidebarRail />
            <CommandMenu open={searching} onOpenChange={setSearching} />
        </Sidebar>
    );
}

const COLLAPSED_SECTIONS_KEY = 'sidebar_collapsed_sections';

function storedCollapsedSections(): string[] {
    try {
        return JSON.parse(localStorage.getItem(COLLAPSED_SECTIONS_KEY) ?? '[]') as string[];
    } catch {
        return [];
    }
}

/** Whether the user has left a section open, remembered across visits. */
function useSectionOpen(title: string) {
    const [open, setOpen] = useState(() => !storedCollapsedSections().includes(title));

    const change = (next: boolean) => {
        // Read the stored list again: each section changes its own entry in it
        const others = storedCollapsedSections().filter((entry) => entry !== title);
        localStorage.setItem(COLLAPSED_SECTIONS_KEY, JSON.stringify(next ? others : [...others, title]));
        setOpen(next);
    };

    return [open, change] as const;
}

/**
 * A sidebar section. Expanded, its title folds its entries away. Collapsed to icons, the section is one
 * icon whose flyout lists its entries, with an entry's tabs in a submenu (as the panel's sidebar did).
 */
function NavSectionGroup({ section, url }: { section: NavSection; url: string }) {
    const { state, isMobile } = useSidebar();
    const [open, setOpen] = useSectionOpen(section.title ?? '');

    if (!section.title) {
        return (
            <SidebarGroup className="py-1">
                <SidebarMenu>
                    {section.items.map((item) => (
                        <NavEntry key={item.href} item={item} url={url} />
                    ))}
                </SidebarMenu>
            </SidebarGroup>
        );
    }

    if (state === 'collapsed' && !isMobile && section.icon) {
        return <NavSectionFlyout section={section} icon={section.icon} url={url} />;
    }

    return (
        <Collapsible open={open} onOpenChange={setOpen} className="group/collapsible">
            <SidebarGroup className="py-1">
                <SidebarGroupLabel asChild>
                    <CollapsibleTrigger className="w-full hover:bg-sidebar-accent hover:text-sidebar-accent-foreground">
                        {__(section.title)}
                        <ChevronRight className="ml-auto transition-transform group-data-[state=open]/collapsible:rotate-90" />
                    </CollapsibleTrigger>
                </SidebarGroupLabel>
                <CollapsibleContent>
                    <SidebarMenu>
                        {section.items.map((item) => (
                            <NavEntry key={item.href} item={item} url={url} />
                        ))}
                    </SidebarMenu>
                </CollapsibleContent>
            </SidebarGroup>
        </Collapsible>
    );
}

function NavSectionFlyout({ section, icon: Icon, url }: { section: NavSection; icon: LucideIcon; url: string }) {
    const title = __(section.title ?? '');

    return (
        <SidebarGroup className="py-0">
            <SidebarMenu>
                <SidebarMenuItem>
                    <DropdownMenu>
                        <DropdownMenuTrigger asChild>
                            <SidebarMenuButton isActive={section.items.some((item) => isActive(url, item))} tooltip={title}>
                                <Icon />
                                <span>{title}</span>
                            </SidebarMenuButton>
                        </DropdownMenuTrigger>
                        <DropdownMenuContent side="right" align="start" className="min-w-52">
                            <DropdownMenuLabel>{title}</DropdownMenuLabel>
                            <DropdownMenuSeparator />
                            {section.items.map((item) =>
                                item.tabs ? (
                                    <DropdownMenuSub key={item.href}>
                                        <DropdownMenuSubTrigger className={isActive(url, item) ? 'bg-accent' : undefined}>
                                            <item.icon />
                                            {__(item.title)}
                                        </DropdownMenuSubTrigger>
                                        <DropdownMenuSubContent className="min-w-44">
                                            {item.tabs.map((tab) => (
                                                <FlyoutLink key={tab.href} page={tab} url={url} />
                                            ))}
                                        </DropdownMenuSubContent>
                                    </DropdownMenuSub>
                                ) : (
                                    <FlyoutLink key={item.href} page={item} icon={item.icon} url={url} />
                                ),
                            )}
                        </DropdownMenuContent>
                    </DropdownMenu>
                </SidebarMenuItem>
            </SidebarMenu>
        </SidebarGroup>
    );
}

function FlyoutLink({ page, icon: Icon, url }: { page: NavPage; icon?: LucideIcon; url: string }) {
    return (
        <DropdownMenuItem asChild className={isCurrent(url, page.href) ? 'bg-accent' : undefined}>
            <NavLink href={page.href}>
                {Icon && <Icon />}
                {__(page.title)}
            </NavLink>
        </DropdownMenuItem>
    );
}

function NavEntry({ item, url }: { item: NavItem; url: string }) {
    const count = useNavBadge(item.href);
    return (
        <SidebarMenuItem>
            <SidebarMenuButton asChild isActive={isActive(url, item)} tooltip={__(item.title)}>
                <NavLink href={item.href}>
                    <item.icon />
                    <span>{__(item.title)}</span>
                </NavLink>
            </SidebarMenuButton>
            {count ? <SidebarMenuBadge className="rounded-full bg-primary/15 text-primary">{count.toLocaleString()}</SidebarMenuBadge> : null}
        </SidebarMenuItem>
    );
}
