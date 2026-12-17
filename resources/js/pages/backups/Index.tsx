import { Head } from '@inertiajs/react';
import { TriangleAlert } from 'lucide-react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ table }: PageProps<'backups/Index'>) {
    return (
        <>
            <Head title={__('Backup & Restore')} />
            <PageHeader title={__('Backup & Restore')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <Alert variant="warning">
                    <TriangleAlert />
                    <AlertDescription>
                        {__(
                            'NOTE: Restoring a backup will overwrite any existing data. Your manually uploaded EPG and Playlist files will NOT be restored. You will need to download the backup and manually re-upload where needed.',
                        )}
                    </AlertDescription>
                </Alert>
                <DataTable table={table} />
            </div>
        </>
    );
}
