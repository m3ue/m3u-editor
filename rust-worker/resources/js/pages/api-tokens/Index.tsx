import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'api-tokens/Index'>) {
    return (
        <>
            <Head title={__('API Tokens')} />
            <PageHeader title={__('API Tokens')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__('Manage your API tokens. Tokens allow you to authenticate API requests for certain API actions.')}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
