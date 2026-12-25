import { Head } from '@inertiajs/react';
import { Download, FileText } from 'lucide-react';
import { useState } from 'react';

import { CopyButton } from '@/components/resource/form-field';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

/** A new plugin's starter files, to read and download. */
export default function Created({ title, download_url, filename, files }: PageProps<'plugins/Created'>) {
    const [path, setPath] = useState(files[0]?.path);
    const file = files.find((file) => file.path === path) ?? files[0];
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} />
            <div className="space-y-4 p-4">
                <Card>
                    <CardHeader>
                        <CardTitle>{__('Your plugin is ready')}</CardTitle>
                    </CardHeader>
                    <CardContent className="space-y-4">
                        <ol className="list-decimal space-y-1 pl-5 text-sm text-muted-foreground">
                            <li>{__('Download :filename and unzip it to work on it.', { filename })}</li>
                            <li>{__('Upload the zip in Installs, then review and install it.')}</li>
                            <li>{__('Enable the plugin and run its Health Check.')}</li>
                        </ol>
                        <Button asChild>
                            <a href={download_url} download>
                                <Download />
                                {__('Download ZIP')}
                            </a>
                        </Button>
                    </CardContent>
                </Card>
                <Card>
                    <CardHeader>
                        <CardTitle>{__('Files')}</CardTitle>
                    </CardHeader>
                    <CardContent className="grid gap-4 md:grid-cols-[16rem_1fr]">
                        <ul className="space-y-1">
                            {files.map((entry) => (
                                <li key={entry.path}>
                                    <button
                                        type="button"
                                        onClick={() => setPath(entry.path)}
                                        className={cn(
                                            'flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left font-mono text-xs hover:bg-muted',
                                            entry.path === file?.path && 'bg-muted font-medium',
                                        )}
                                    >
                                        <FileText className="size-3.5 shrink-0 text-muted-foreground" />
                                        <span className="break-all">{entry.path}</span>
                                    </button>
                                </li>
                            ))}
                        </ul>
                        {file && (
                            <div className="relative min-w-0">
                                <div className="absolute top-2 right-2">
                                    <CopyButton text={file.contents} />
                                </div>
                                <pre className="max-h-[36rem] overflow-auto rounded-md bg-muted p-3 font-mono text-xs">{file.contents}</pre>
                            </div>
                        )}
                    </CardContent>
                </Card>
            </div>
        </>
    );
}
