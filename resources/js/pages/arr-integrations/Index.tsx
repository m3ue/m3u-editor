import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'arr-integrations/Index'>) {
    return (
        <>
            <Head title={__('Sonarr & Radarr')} />
            <PageHeader
                title={__('Sonarr & Radarr')}
                actions={<HeaderActions actions={table.header_actions} />}
                description={__('Add a Sonarr or Radarr server to enable content requesting.')}
            />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
