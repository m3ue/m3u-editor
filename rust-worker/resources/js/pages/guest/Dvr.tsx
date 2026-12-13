import { Head } from '@inertiajs/react';

import { DataTable } from '@/components/resource/data-table';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** DVR (`ListGuestDvrRecordings`): the scheduled series, then the session's recordings. */
export default function Dvr({ table, series_rules }: PageProps<'guest/Dvr'>) {
    return (
        <div className="grid gap-4">
            <Head title={__('DVR')} />
            {series_rules.length > 0 && (
                <Card>
                    <CardHeader>
                        <CardTitle>{__('Scheduled Series')}</CardTitle>
                        <CardDescription>
                            {__(
                                'These series rules will record matching episodes as they air. Individual recordings appear here once scheduled (within 30 minutes of the episode start time).',
                            )}
                        </CardDescription>
                    </CardHeader>
                    <CardContent className="divide-y">
                        {series_rules.map((rule, index) => (
                            <div key={index} className="flex items-center justify-between gap-4 py-3 first:pt-0 last:pb-0">
                                <div className="min-w-0">
                                    <p className="truncate text-sm font-medium">{rule.title}</p>
                                    <p className="truncate text-xs text-muted-foreground">
                                        {rule.channel} &middot; {__('P:')}
                                        {rule.priority}
                                    </p>
                                </div>
                                <Badge variant="secondary">{__('Series')}</Badge>
                            </div>
                        ))}
                    </CardContent>
                </Card>
            )}
            <DataTable table={table} />
        </div>
    );
}
