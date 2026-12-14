import { NavLink } from '@/components/nav-link';
import { settingsPages } from '@/components/navigation';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

/** The Settings pages' navigation: a column beside the form, a scrolling row on narrow screens. */
export function SettingsNav({ current, hidden }: { current: string; hidden: string[] }) {
    return (
        <nav className="-mx-4 overflow-x-auto px-4 lg:mx-0 lg:overflow-visible lg:px-0">
            <ul className="flex gap-1 lg:sticky lg:top-18 lg:flex-col">
                {settingsPages
                    .filter((page) => !hidden.includes(page.slug))
                    .map((page) => (
                        <li key={page.slug}>
                            <NavLink
                                href={page.href}
                                className={cn(
                                    'block rounded-md px-3 py-2 text-sm whitespace-nowrap text-muted-foreground hover:bg-accent hover:text-foreground',
                                    page.slug === current && 'bg-accent font-medium text-foreground',
                                )}
                            >
                                {__(page.title)}
                            </NavLink>
                        </li>
                    ))}
            </ul>
        </nav>
    );
}
