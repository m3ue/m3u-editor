import { Link, router, usePage } from '@inertiajs/react';
import { ChevronsUpDown, KeyRound, Languages, LogOut, Monitor, Moon, Sun, UserRound } from 'lucide-react';
import { useState } from 'react';

import { Avatar, AvatarFallback, AvatarImage } from '@/components/ui/avatar';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuRadioGroup,
    DropdownMenuRadioItem,
    DropdownMenuSeparator,
    DropdownMenuSub,
    DropdownMenuSubContent,
    DropdownMenuSubTrigger,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { SidebarMenu, SidebarMenuButton, SidebarMenuItem, useSidebar } from '@/components/ui/sidebar';
import { __ } from '@/lib/i18n';
import { applyTheme, currentTheme, type Theme } from '@/lib/theme';

/** The languages the editor is translated into, each named in itself. */
const languages = [
    { code: 'en', name: 'English' },
    { code: 'fr', name: 'Français' },
    { code: 'de', name: 'Deutsch' },
    { code: 'es', name: 'Español' },
    { code: 'zh_CN', name: '简体中文' },
];

function initials(name: string): string {
    return name
        .split(/\s+/)
        .filter(Boolean)
        .slice(0, 2)
        .map((part) => part[0]?.toUpperCase())
        .join('');
}

export function UserMenu() {
    const { user, locale, auto_login, unavailable_pages } = usePage().props;
    const { isMobile } = useSidebar();
    const [theme, setTheme] = useState<Theme>(currentTheme);

    if (!user) {
        return null;
    }

    const avatar = (
        <Avatar className="size-8 rounded-lg">
            {user.avatar_url && <AvatarImage src={user.avatar_url} alt="" />}
            <AvatarFallback className="rounded-lg">{initials(user.name)}</AvatarFallback>
        </Avatar>
    );

    return (
        <SidebarMenu>
            <SidebarMenuItem>
                <DropdownMenu>
                    <DropdownMenuTrigger asChild>
                        <SidebarMenuButton size="lg" className="data-[state=open]:bg-sidebar-accent">
                            {avatar}
                            <div className="grid flex-1 text-left text-sm leading-tight">
                                <span className="truncate font-medium">{user.name}</span>
                                <span className="truncate text-xs text-muted-foreground">{user.email}</span>
                            </div>
                            <ChevronsUpDown className="ml-auto size-4" />
                        </SidebarMenuButton>
                    </DropdownMenuTrigger>
                    <DropdownMenuContent className="min-w-56" side={isMobile ? 'bottom' : 'right'} align="end">
                        <DropdownMenuLabel className="flex items-center gap-2 font-normal">
                            {avatar}
                            <div className="grid text-sm leading-tight">
                                <span className="truncate font-medium">{user.name}</span>
                                <span className="truncate text-xs text-muted-foreground">{user.email}</span>
                            </div>
                        </DropdownMenuLabel>
                        <DropdownMenuSeparator />
                        <DropdownMenuItem asChild>
                            <Link href="/profile">
                                <UserRound />
                                {__('Profile')}
                            </Link>
                        </DropdownMenuItem>
                        {!unavailable_pages.includes('/personal-access-tokens') && (
                            <DropdownMenuItem asChild>
                                <a href="/personal-access-tokens">
                                    <KeyRound />
                                    {__('API Tokens')}
                                </a>
                            </DropdownMenuItem>
                        )}
                        <DropdownMenuSeparator />
                        <DropdownMenuRadioGroup
                            value={theme}
                            onValueChange={(value) => {
                                setTheme(value as Theme);
                                applyTheme(value as Theme);
                            }}
                        >
                            <DropdownMenuRadioItem value="light">
                                <Sun />
                                {__('Light')}
                            </DropdownMenuRadioItem>
                            <DropdownMenuRadioItem value="dark">
                                <Moon />
                                {__('Dark')}
                            </DropdownMenuRadioItem>
                            <DropdownMenuRadioItem value="system">
                                <Monitor />
                                {__('System')}
                            </DropdownMenuRadioItem>
                        </DropdownMenuRadioGroup>
                        <DropdownMenuSeparator />
                        <DropdownMenuSub>
                            <DropdownMenuSubTrigger>
                                <Languages />
                                {__('Language')}
                            </DropdownMenuSubTrigger>
                            <DropdownMenuSubContent>
                                <DropdownMenuRadioGroup
                                    value={locale}
                                    onValueChange={(code) =>
                                        // The strings load once, at boot
                                        router.post('/profile/locale', { locale: code }, { onSuccess: () => window.location.reload() })
                                    }
                                >
                                    {languages.map((language) => (
                                        <DropdownMenuRadioItem key={language.code} value={language.code}>
                                            {language.name}
                                        </DropdownMenuRadioItem>
                                    ))}
                                </DropdownMenuRadioGroup>
                            </DropdownMenuSubContent>
                        </DropdownMenuSub>
                        {!auto_login && (
                            <>
                                <DropdownMenuSeparator />
                                <DropdownMenuItem asChild>
                                    <Link href="/logout" method="post" as="button" className="w-full">
                                        <LogOut />
                                        {__('Sign out')}
                                    </Link>
                                </DropdownMenuItem>
                            </>
                        )}
                    </DropdownMenuContent>
                </DropdownMenu>
            </SidebarMenuItem>
        </SidebarMenu>
    );
}
