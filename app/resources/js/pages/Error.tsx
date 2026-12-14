import { Head, Link } from '@inertiajs/react';

import { Button } from '@/components/ui/button';
import { __ } from '@/lib/i18n';

const messages: Record<number, string> = {
    403: 'Forbidden',
    404: 'Not Found',
    419: 'Page Expired',
    429: 'Too Many Requests',
    500: 'Server Error',
    503: 'Service Unavailable',
};

export default function Error({ status }: { status: number }) {
    const message = __(messages[status] ?? 'Server Error');

    return (
        <div className="flex min-h-svh flex-col items-center justify-center gap-4 p-6 text-center">
            <Head title={message} />
            <p className="text-6xl font-semibold tabular-nums text-muted-foreground">{status}</p>
            <h1 className="text-xl font-medium">{message}</h1>
            <Button asChild variant="outline">
                <Link href="/">{__('Go to the dashboard')}</Link>
            </Button>
        </div>
    );
}
