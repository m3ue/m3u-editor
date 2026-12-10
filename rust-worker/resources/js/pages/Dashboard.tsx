import { Head } from '@inertiajs/react';
import { Film, ListVideo, Radio } from 'lucide-react';

import { Card, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

export default function Dashboard({ playlists, channels, epgs }: PageProps<'Dashboard'>) {
    const stats = [
        { label: __('Playlists'), value: playlists, icon: ListVideo },
        { label: __('Channels'), value: channels, icon: Film },
        { label: __('EPGs'), value: epgs, icon: Radio },
    ];

    return (
        <>
            <Head title={__('Dashboard')} />
            <PageHeader title={__('Dashboard')} />
            <div className="grid gap-4 p-4 sm:grid-cols-3">
                {stats.map((stat) => (
                    <Card key={stat.label}>
                        <CardHeader>
                            <CardDescription className="flex items-center gap-2">
                                <stat.icon className="size-4" />
                                {stat.label}
                            </CardDescription>
                            <CardTitle className="text-3xl tabular-nums">{stat.value.toLocaleString()}</CardTitle>
                        </CardHeader>
                    </Card>
                ))}
            </div>
        </>
    );
}
