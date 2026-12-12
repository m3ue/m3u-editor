import { Head } from '@inertiajs/react';

import { NavLink } from '@/components/nav-link';
import { settingsPages } from '@/components/navigation';
import { HeaderActions } from '@/components/resource/action-button';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

/** The Settings pages' navigation: a column beside the form, a scrolling row on narrow screens. */
function SettingsNav({ current, hidden }: { current: string; hidden: string[] }) {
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

/** A Settings page: the cluster's navigation, then the page's form. */
export default function Edit({ title, page, form, header_actions, hidden_pages }: PageProps<'settings/Edit'>) {
    return (
        <>
            <Head title={__(title)} />
            <PageHeader title={__(title)} actions={<HeaderActions actions={header_actions} />} />
            <div className="grid gap-4 p-4 lg:grid-cols-[12rem_minmax(0,1fr)] lg:gap-6">
                <SettingsNav current={page} hidden={hidden_pages} />
                <ResourceForm form={form} />
            </div>
        </>
    );
}
