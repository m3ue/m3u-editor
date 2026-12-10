import { usePage } from '@inertiajs/react';
import { ChevronRight } from 'lucide-react';

import { NavLink } from '@/components/nav-link';
import { dashboard, navigation } from '@/components/navigation';
import { UserMenu } from '@/components/user-menu';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import {
    Sidebar,
    SidebarContent,
    SidebarFooter,
    SidebarGroup,
    SidebarHeader,
    SidebarMenu,
    SidebarMenuButton,
    SidebarMenuItem,
    SidebarMenuSub,
    SidebarMenuSubButton,
    SidebarMenuSubItem,
    SidebarRail,
} from '@/components/ui/sidebar';
import { __ } from '@/lib/i18n';

function isCurrent(url: string, href: string): boolean {
    const path = url.split('?')[0];
    return href === '/' ? path === '/' : path === href || path.startsWith(`${href}/`);
}

export function AppSidebar() {
    const { url, props } = usePage();
    const isAdmin = props.user?.is_admin ?? false;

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
                </SidebarMenu>
            </SidebarHeader>
            <SidebarContent>
                <SidebarGroup>
                    <SidebarMenu>
                        <SidebarMenuItem>
                            <SidebarMenuButton asChild isActive={isCurrent(url, dashboard.href)} tooltip={__(dashboard.title)}>
                                <NavLink href={dashboard.href} ported>
                                    <dashboard.icon />
                                    <span>{__(dashboard.title)}</span>
                                </NavLink>
                            </SidebarMenuButton>
                        </SidebarMenuItem>
                        {navigation
                            .filter((group) => isAdmin || !group.adminOnly)
                            .map((group) => {
                                const open = group.items.some((item) => isCurrent(url, item.href));
                                return (
                                    <Collapsible key={group.title} asChild defaultOpen={open} className="group/collapsible">
                                        <SidebarMenuItem>
                                            <CollapsibleTrigger asChild>
                                                <SidebarMenuButton tooltip={__(group.title)} isActive={open}>
                                                    <group.icon />
                                                    <span>{__(group.title)}</span>
                                                    <ChevronRight className="ml-auto transition-transform duration-200 group-data-[state=open]/collapsible:rotate-90" />
                                                </SidebarMenuButton>
                                            </CollapsibleTrigger>
                                            <CollapsibleContent>
                                                <SidebarMenuSub>
                                                    {group.items.map((item) => (
                                                        <SidebarMenuSubItem key={item.href}>
                                                            <SidebarMenuSubButton asChild isActive={isCurrent(url, item.href)}>
                                                                <NavLink href={item.href} ported={item.ported}>
                                                                    <span>{__(item.title)}</span>
                                                                </NavLink>
                                                            </SidebarMenuSubButton>
                                                        </SidebarMenuSubItem>
                                                    ))}
                                                </SidebarMenuSub>
                                            </CollapsibleContent>
                                        </SidebarMenuItem>
                                    </Collapsible>
                                );
                            })}
                    </SidebarMenu>
                </SidebarGroup>
            </SidebarContent>
            <SidebarFooter>
                <UserMenu />
            </SidebarFooter>
            <SidebarRail />
        </Sidebar>
    );
}
