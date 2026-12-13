import { Head, Link } from '@inertiajs/react';
import { ArrowLeft } from 'lucide-react';

import { MediaDetailBody } from '@/components/media/media-detail';
import { Button } from '@/components/ui/button';
import { type PageProps } from '@/wayfinder/pages';

/** A movie's or series' page (`ViewVod`, `ViewSeries`): the main UI's details, with Back. */
export default function Show({ title, back, media, seasons }: PageProps<'guest/Show'>) {
    return (
        <>
            <Head title={title} />
            <div className="flex items-center justify-between gap-4">
                <h1 className="truncate text-xl font-semibold">{title}</h1>
                <Button asChild size="sm" variant="outline">
                    <Link href={back.href}>
                        <ArrowLeft />
                        {back.label}
                    </Link>
                </Button>
            </div>
            <div className="-mx-4">
                <MediaDetailBody media={media} seasons={seasons} />
            </div>
        </>
    );
}
