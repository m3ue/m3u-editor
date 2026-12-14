import { Head, router } from '@inertiajs/react';
import { ArrowLeft } from 'lucide-react';
import { useEffect } from 'react';

import { HeaderActions, HeaderIconButton } from '@/components/resource/action-button';
import { RecordTabs } from '@/components/resource/record-tabs';
import { DataTable } from '@/components/resource/data-table';
import { DetailList } from '@/components/resource/details';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A plugin run's page: its details, payload and result, and its log, reloading while it runs. */
export default function Run({ title, breadcrumbs, back, actions, details, payload, result, active, table }: PageProps<'plugins/Run'>) {
    useEffect(() => {
        if (!active) {
            return;
        }
        const timer = setInterval(() => {
            if (document.visibilityState === 'visible') {
                router.reload({ only: ['actions', 'details', 'payload', 'result', 'active'] });
            }
        }, 3000);
        return () => clearInterval(timer);
    }, [active]);

    return (
        <>
            <Head title={title} />
            <PageHeader
                breadcrumbs={breadcrumbs}
                title={title}
                actions={
                    <>
                        <HeaderIconButton label={__('Back to plugin')} href={back}>
                            <ArrowLeft />
                        </HeaderIconButton>
                        <HeaderActions actions={actions} />
                    </>
                }
            />
            <RecordTabs
                tabs={[
                    {
                        value: 'details',
                        label: 'Details',
                        content: (
                            <>
                                <Card>
                                    <CardHeader>
                                        <CardTitle>{__('Run Details')}</CardTitle>
                                    </CardHeader>
                                    <CardContent>
                                        <DetailList details={details} />
                                    </CardContent>
                                </Card>
                                {(payload || result) && (
                                    <div className="grid gap-4 lg:grid-cols-2">
                                        {payload && (
                                            <Card className="min-w-0">
                                                <CardHeader>
                                                    <CardTitle>{__('Payload')}</CardTitle>
                                                </CardHeader>
                                                <CardContent>
                                                    <pre className="max-h-96 overflow-auto rounded-md bg-muted p-3 font-mono text-xs">{payload}</pre>
                                                </CardContent>
                                            </Card>
                                        )}
                                        {result && (
                                            <Card className="min-w-0">
                                                <CardHeader>
                                                    <CardTitle>{__('Result')}</CardTitle>
                                                </CardHeader>
                                                <CardContent>
                                                    <pre className="max-h-96 overflow-auto rounded-md bg-muted p-3 font-mono text-xs">{result}</pre>
                                                </CardContent>
                                            </Card>
                                        )}
                                    </div>
                                )}
                            </>
                        ),
                    },
                    { value: 'log', label: 'Log', count: table.pagination.total, content: <DataTable table={table} headerActions /> },
                ]}
            />
        </>
    );
}
