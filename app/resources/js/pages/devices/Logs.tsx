import { Head, router } from '@inertiajs/react';
import { ArrowLeft, Download } from 'lucide-react';

import { HeaderIconButton } from '@/components/resource/action-button';
import { Card, CardContent } from '@/components/ui/card';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Textarea } from '@/components/ui/textarea';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A device's uploaded diagnostic logs (the panel's Logs slide-over). */
export default function Logs({ title, uploads, selected, content, download_url }: PageProps<'devices/Logs'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader
                title={title}
                actions={
                    <div className="flex items-center gap-1">
                        <HeaderIconButton label={__('Back to Registered Devices')} href="/devices/registered">
                            <ArrowLeft />
                        </HeaderIconButton>
                        {download_url && (
                            <HeaderIconButton label={__('Download')} href={download_url} download variant="default">
                                <Download />
                            </HeaderIconButton>
                        )}
                    </div>
                }
            />
            <div className="grid gap-4 p-4">
                <Card>
                    <CardContent className="grid gap-4">
                        <div className="grid gap-2">
                            <Label htmlFor="log_id">{__('Upload')}</Label>
                            <Select
                                value={selected ? String(selected) : undefined}
                                onValueChange={(value) =>
                                    router.get(window.location.pathname, { log: value }, { preserveScroll: true, replace: true })
                                }
                            >
                                <SelectTrigger id="log_id" className="w-full sm:w-96">
                                    <SelectValue />
                                </SelectTrigger>
                                <SelectContent>
                                    {uploads.map((upload) => (
                                        <SelectItem key={upload.id} value={String(upload.id)}>
                                            {upload.label}
                                        </SelectItem>
                                    ))}
                                </SelectContent>
                            </Select>
                        </div>
                        <Textarea readOnly rows={30} value={content ?? ''} className="font-mono text-xs" />
                    </CardContent>
                </Card>
            </div>
        </>
    );
}
