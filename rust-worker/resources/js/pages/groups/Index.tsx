import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** The live groups, and the VOD groups (`vod-groups/Index`), one tab per playlist. */
export default function Index({ subheading, table, title = 'Groups' }: PageProps<'groups/Index'> & { title?: string }) {
    return (
        <>
            <Head title={__(title)} />
            <PageHeader title={__(title)} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">{subheading}</p>
                <DataTable table={table} />
            </div>
        </>
    );
}
