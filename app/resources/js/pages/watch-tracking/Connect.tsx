import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/** A Watch Tracking account's device sign-in (the panel's Connect modal). */
export default function Connect({ title, actions, form }: PageProps<'watch-tracking/Connect'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid max-w-2xl gap-4 p-4">
                <ResourceForm form={form} />
            </div>
        </>
    );
}
