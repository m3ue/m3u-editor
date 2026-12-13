import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { type PageProps } from '@/wayfinder/pages';

/** A playlist viewer list (VOD, Series, Recording Rules), with its header actions above. */
export default function List({ title, table }: PageProps<'guest/List'>) {
    return (
        <>
            <Head title={title} />
            {table.header_actions.length > 0 && (
                <div className="mb-4 flex justify-end">
                    <HeaderActions actions={table.header_actions} />
                </div>
            )}
            <DataTable table={table} />
        </>
    );
}
