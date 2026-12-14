import { Head } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DetailList } from '@/components/resource/details';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A watch session's page (the panel's slide-over): what, who, when and the stream. */
export default function Show({ title, actions, sections }: PageProps<'watch-history/Show'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                {sections.map((section) => (
                    <Card key={section.label}>
                        <CardHeader>
                            <CardTitle>{__(section.label)}</CardTitle>
                        </CardHeader>
                        <CardContent>
                            <DetailList details={section.details} columns={2} />
                        </CardContent>
                    </Card>
                ))}
            </div>
        </>
    );
}
