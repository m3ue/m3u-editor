import { router, usePage } from '@inertiajs/react';
import { UserRound } from 'lucide-react';
import { useEffect } from 'react';

import { accountPages, type NavPage, visibleNavigation } from '@/components/navigation';
import { Command, CommandDialog, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command';
import { __ } from '@/lib/i18n';

function visit(page: NavPage) {
    router.visit(page.href);
}

/** Jump to any page by name (Cmd+K or Ctrl+K), tabs included. */
export function CommandMenu({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
    const { user, auto_login, nav_layout, unavailable_pages } = usePage().props;
    const isAdmin = user?.is_admin ?? false;

    useEffect(() => {
        const onKeyDown = (event: KeyboardEvent) => {
            if (event.key.toLowerCase() === 'k' && (event.metaKey || event.ctrlKey)) {
                event.preventDefault();
                onOpenChange(!open);
            }
        };
        document.addEventListener('keydown', onKeyDown);
        return () => document.removeEventListener('keydown', onKeyDown);
    }, [open, onOpenChange]);

    const go = (page: NavPage) => {
        onOpenChange(false);
        visit(page);
    };

    return (
        <CommandDialog open={open} onOpenChange={onOpenChange} title={__('Search')} description={__('Go to a page')}>
            <Command>
                <CommandInput placeholder={__('Go to a page')} />
                <CommandList>
                    <CommandEmpty>{__('No pages found.')}</CommandEmpty>
                    {visibleNavigation(isAdmin, auto_login, unavailable_pages, nav_layout, true).map((section) => (
                        <CommandGroup key={section.title ?? ''} heading={section.title && __(section.title)}>
                            {section.items.flatMap((item) =>
                                (item.tabs ?? [item]).map((page) => {
                                    const label = item.tabs && page.title !== item.title ? `${__(item.title)} / ${__(page.title)}` : __(page.title);
                                    return (
                                        <CommandItem key={page.href} value={label} onSelect={() => go(page)}>
                                            <item.icon />
                                            {label}
                                        </CommandItem>
                                    );
                                }),
                            )}
                        </CommandGroup>
                    ))}
                    <CommandGroup heading={__('Account')}>
                        {accountPages
                            .filter((page) => !unavailable_pages.includes(page.href))
                            .map((page) => (
                                <CommandItem key={page.href} value={__(page.title)} onSelect={() => go(page)}>
                                    <UserRound />
                                    {__(page.title)}
                                </CommandItem>
                            ))}
                    </CommandGroup>
                </CommandList>
            </Command>
        </CommandDialog>
    );
}
