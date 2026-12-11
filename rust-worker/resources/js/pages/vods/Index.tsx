import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** The VOD channels, one tab per playlist. */
export default function Index({ subheading, table }: PageProps<'vods/Index'>) {
    return (
        <>
            <Head title={__('VOD Channels')} />
            <PageHeader title={__('VOD Channels')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">{subheading}</p>
                <DataTable table={table} />
            </div>
        </>
    );
}
