import { Head, Link } from '@inertiajs/react';
import { ArrowLeft } from 'lucide-react';

import { HeaderActions } from '@/components/resource/action-button';
import { DetailList } from '@/components/resource/details';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A recording's page (`ViewGuestDvrRecording`): its details, with Back and its actions. */
export default function Details({ title, back, actions, details }: PageProps<'guest/Details'>) {
    return (
        <div className="grid gap-4">
            <Head title={title} />
            <div className="flex flex-wrap items-center justify-between gap-2">
                <Button asChild size="sm" variant="outline">
                    <Link href={back.href}>
                        <ArrowLeft />
                        {back.label}
                    </Link>
                </Button>
                <HeaderActions actions={actions} />
            </div>
            <Card>
                <CardHeader>
                    <CardTitle>{__('Recording Details')}</CardTitle>
                </CardHeader>
                <CardContent>
                    <DetailList details={details} columns={2} />
                </CardContent>
            </Card>
        </div>
    );
}
