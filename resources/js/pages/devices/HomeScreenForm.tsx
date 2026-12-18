import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/** A Home Screen's create and edit page (the panel's slide-over). */
export default function HomeScreenForm({ title, actions, form }: PageProps<'devices/HomeScreenForm'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <ResourceForm form={form} />
            </div>
        </>
    );
}
