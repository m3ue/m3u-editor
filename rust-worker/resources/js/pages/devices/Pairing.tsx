import { Head } from '@inertiajs/react';

import { ResourceForm } from '@/components/resource/resource-form';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Device Pairing (`PairDevice`). */
export default function Pairing({ form }: PageProps<'devices/Pairing'>) {
    return (
        <>
            <Head title={__('Device Pairing')} />
            <PageHeader title={__('Device Pairing')} />
            <div className="grid max-w-3xl gap-4 p-4">
                <ResourceForm form={form} />
            </div>
        </>
    );
}
