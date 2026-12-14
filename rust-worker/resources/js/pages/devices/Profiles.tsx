import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Settings Profiles (`TvClientProfileResource`). */
export default function Profiles({ table }: PageProps<'devices/Profiles'>) {
    return (
        <>
            <Head title={__('Settings Profiles')} />
            <PageHeader title={__('Settings Profiles')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__(
                        'Manage M3U TV app settings from here. Assign a profile to a Playlist Auth, or mark one as the default for every other login. Defaults can be changed by the user; enforced settings are locked in the app.',
                    )}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
