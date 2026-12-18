import { Head, Link, usePage } from '@inertiajs/react';
import { Construction } from 'lucide-react';

import { isCurrent, navigation } from '@/components/navigation';
import { Button } from '@/components/ui/button';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';

/** A page of the editor that the new UI doesn't have yet. */
export default function NotPorted() {
    const { url } = usePage();
    const page = navigation
        .flatMap((section) => section.items)
        .flatMap((item) => [...(item.tabs ?? []), item])
        .find((entry) => isCurrent(url, entry.href));
    const title = page ? __(page.title) : __('Not available yet');

    return (
        <>
            <Head title={title} />
            <PageHeader title={title} />
            <div className="flex flex-1 flex-col items-center justify-center gap-4 p-6 text-center">
                <Construction className="size-10 text-muted-foreground" />
                <h2 className="text-lg font-medium">{__('Not available yet')}</h2>
                <p className="max-w-md text-sm text-muted-foreground">
                    {__("This page hasn't moved to the new interface yet. It will be back in a future update.")}
                </p>
                <Button asChild variant="outline">
                    <Link href="/">{__('Go to the dashboard')}</Link>
                </Button>
            </div>
        </>
    );
}
