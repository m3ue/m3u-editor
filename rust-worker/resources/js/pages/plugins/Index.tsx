import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Plugins (`PluginResource`): the plugins found in the plugin directories. */
export default function Index({ actions, table }: PageProps<'plugins/Index'>) {
    return (
        <>
            <Head title={__('Plugins')} />
            <PageHeader title={__('Plugins')} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">
                    {__(
                        'JavaScript plugins from the plugins directory. Review a plugin and its permissions, trust it, then enable it to run its actions and hooks.',
                    )}
                </p>
                <DataTable table={table} />
            </div>
        </>
    );
}
