import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable } from '@/components/resource/data-table';
import { DetailList } from '@/components/resource/details';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A channel scrubber's page (`ViewChannelScrubber`): its details, collapsed, then its run logs. */
export default function Show({ title, actions, details, table }: PageProps<'channel-scrubbers/Show'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <Card>
                    <Collapsible>
                        <CardHeader>
                            <CollapsibleTrigger className="text-left">
                                <CardTitle>{__('Scrubber Details')}</CardTitle>
                            </CollapsibleTrigger>
                        </CardHeader>
                        <CollapsibleContent>
                            <CardContent>
                                <DetailList details={details} />
                            </CardContent>
                        </CollapsibleContent>
                    </Collapsible>
                </Card>
                <Card className="min-w-0">
                    <CardHeader>
                        <CardTitle>{__('Run Logs')}</CardTitle>
                    </CardHeader>
                    <CardContent className="min-w-0">
                        <DataTable table={table} />
                    </CardContent>
                </Card>
            </div>
        </>
    );
}
