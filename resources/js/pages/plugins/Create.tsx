import { Head } from '@inertiajs/react';

import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** The wizard that makes a new plugin's starter files. */
export default function Create({ form }: PageProps<'plugins/Create'>) {
    return (
        <>
            <Head title={__('Create Plugin')} />
            <PageHeader title={__('Create Plugin')} description={__('Answer a few questions to get a working plugin to build on.')} />
            <div className="grid gap-4 p-4">
                <ResourceForm form={form} />
            </div>
        </>
    );
}
