import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { icons } from '@/components/resource/icons';
import { Card, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Index({ stats, table }: PageProps<'queue-monitor/Index'>) {
    return (
        <>
            <Head title={__('Job Monitor')} />
            <PageHeader title={__('Job Monitor')} actions={<HeaderActions actions={table.header_actions} />} />
            <div className="grid gap-4 p-4">
                <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
                    {stats.map((stat) => {
                        const Icon = icons[stat.icon];
                        return (
                            <Card key={stat.label}>
                                <CardHeader>
                                    <CardDescription>{stat.label}</CardDescription>
                                    <CardTitle className="text-3xl tabular-nums">{stat.value}</CardTitle>
                                    <CardDescription className="flex items-center gap-2">
                                        <Icon className="size-4" />
                                        {stat.description}
                                    </CardDescription>
                                </CardHeader>
                            </Card>
                        );
                    })}
                </div>
                <DataTable table={table} />
            </div>
        </>
    );
}
