import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { type PageProps } from '@/wayfinder/pages';

/** A playlist alias's create and edit page. */
export default function Edit({ title, actions, form }: PageProps<'aliases/Edit'>) {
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
