import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { ResourceForm } from '@/components/resource/resource-form';
import { SettingsNav } from '@/components/settings-nav';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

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
