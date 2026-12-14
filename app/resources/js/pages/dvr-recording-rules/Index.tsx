import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Recording Rules (`DvrRecordingRuleResource`). */
export default function Index({ table }: PageProps<'dvr-recording-rules/Index'>) {
    return (
        <>
            <Head title={__('Recording Rules')} />
            <PageHeader title={__('Recording Rules')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <DataTable table={table} />
            </div>
        </>
    );
}
