import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** The plugins uploaded or downloaded from GitHub, waiting for review or already installed. */
export default function Installs({ actions, table }: PageProps<'plugins/Installs'>) {
    return (
        <>
            <Head title={__('Installs')} />
            <PageHeader
                title={__('Installs')}
                actions={<HeaderActions actions={actions} />}
                description={__('Add a plugin from a zip or a GitHub repository, and review what it may do before it runs.')}
            />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
