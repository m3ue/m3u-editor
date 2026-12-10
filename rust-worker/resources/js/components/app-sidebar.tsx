import { usePage } from '@inertiajs/react';
import { Search } from 'lucide-react';
import { useState } from 'react';

import { CommandMenu } from '@/components/command-menu';
import { NavLink } from '@/components/nav-link';
import { isActive, visibleNavigation } from '@/components/navigation';
import { UserMenu } from '@/components/user-menu';
import { Kbd } from '@/components/ui/kbd';
import {
    Sidebar,
    SidebarContent,
    SidebarFooter,
    SidebarGroup,
    SidebarGroupLabel,
    SidebarHeader,
    SidebarMenu,
    SidebarMenuButton,
    SidebarMenuItem,
    SidebarRail,
} from '@/components/ui/sidebar';
import { __ } from '@/lib/i18n';

const isMac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);

export function AppSidebar() {
    const { url, props } = usePage();
    const [searching, setSearching] = useState(false);

    return (
        <Sidebar collapsible="icon" variant="inset">
            <SidebarHeader>
                <SidebarMenu>
                    <SidebarMenuItem>
                        <SidebarMenuButton size="lg" asChild>
                            <NavLink href="/" ported>
                                <img src="/logo.svg" alt="" className="size-8 shrink-0" />
                                <span className="truncate font-semibold">{props.name}</span>
                            </NavLink>
                        </SidebarMenuButton>
                    </SidebarMenuItem>
                    <SidebarMenuItem>
                        <SidebarMenuButton
                            tooltip={__('Search')}
                            onClick={() => setSearching(true)}
                            className="border bg-background text-muted-foreground shadow-xs group-data-[collapsible=icon]:border-0"
                        >
                            <Search />
                            <span>{__('Search')}</span>
                            <Kbd className="ml-auto group-data-[collapsible=icon]:hidden">{isMac ? '⌘K' : 'Ctrl K'}</Kbd>
                        </SidebarMenuButton>
                    </SidebarMenuItem>
                </SidebarMenu>
            </SidebarHeader>
            <SidebarContent>
                {visibleNavigation(props.user?.is_admin ?? false).map((section) => (
                    <SidebarGroup key={section.title ?? ''} className="py-1">
                        {section.title && <SidebarGroupLabel>{__(section.title)}</SidebarGroupLabel>}
                        <SidebarMenu>
                            {section.items.map((item) => (
                                <SidebarMenuItem key={item.href}>
                                    <SidebarMenuButton asChild isActive={isActive(url, item)} tooltip={__(item.title)}>
                                        <NavLink href={item.href} ported={item.ported}>
                                            <item.icon />
                                            <span>{__(item.title)}</span>
                                        </NavLink>
                                    </SidebarMenuButton>
                                </SidebarMenuItem>
                            ))}
                        </SidebarMenu>
                    </SidebarGroup>
                ))}
            </SidebarContent>
            <SidebarFooter>
                <UserMenu />
            </SidebarFooter>
            <SidebarRail />
            <CommandMenu open={searching} onOpenChange={setSearching} />
        </Sidebar>
    );
}
