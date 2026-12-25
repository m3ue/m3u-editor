import { Head } from '@inertiajs/react';
import { ArrowRight, CircleAlert, ExternalLink, Puzzle } from 'lucide-react';

import { Fact, Permissions, Provides } from '@/components/plugins/cards';
import { HeaderActions } from '@/components/resource/action-button';
import { tones } from '@/components/resource/data-table';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

/** A plugin to review before it's installed: what it may do, what it adds and where it came from. */
export default function Review({ title, description, actions, review }: PageProps<'plugins/Review'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="space-y-4 p-4">
                {review.problems.length > 0 && (
                    <Alert variant="destructive">
                        <CircleAlert />
                        <AlertTitle>{__("This plugin can't be installed")}</AlertTitle>
                        <AlertDescription>
                            <ul className="list-disc pl-4">
                                {review.problems.map((problem) => (
                                    <li key={problem}>{problem}</li>
                                ))}
                            </ul>
                        </AlertDescription>
                    </Alert>
                )}
                <Card>
                    <CardContent className="flex flex-col gap-4 sm:flex-row sm:items-start">
                        <div className="flex size-14 shrink-0 items-center justify-center rounded-2xl bg-gradient-to-br from-primary/25 to-primary/5 text-primary ring-1 ring-primary/20">
                            <Puzzle className="size-7" />
                        </div>
                        <div className="min-w-0 flex-1 space-y-1.5">
                            <div className="flex flex-wrap items-center gap-2">
                                <h2 className="text-xl font-semibold tracking-tight">{title}</h2>
                                {review.installed_version && review.waiting && (
                                    <>
                                        <Badge variant="outline">v{review.installed_version}</Badge>
                                        <ArrowRight className="size-3.5 text-muted-foreground" />
                                    </>
                                )}
                                {review.version && <Badge variant="secondary">v{review.version}</Badge>}
                                {review.api_version && <Badge variant="outline">{__('API :version', { version: review.api_version })}</Badge>}
                            </div>
                            {review.plugin_id && <p className="font-mono text-xs text-muted-foreground">{review.plugin_id}</p>}
                            {description && <p className="max-w-3xl pt-1 text-sm text-muted-foreground">{description}</p>}
                        </div>
                        <span className={cn('inline-flex shrink-0 self-start rounded-full px-3 py-1 text-xs font-medium', tones[review.tone])}>
                            {review.status}
                        </span>
                    </CardContent>
                </Card>
                <div className="grid gap-4 lg:grid-cols-3">
                    <div className="space-y-4 lg:col-span-2">
                        <Permissions permissions={review.permissions} added={review.new_permissions} />
                        <Provides overview={review} />
                    </div>
                    <Card className="lg:self-start">
                        <CardHeader>
                            <CardTitle>{__('Where it came from')}</CardTitle>
                        </CardHeader>
                        <CardContent>
                            <dl className="space-y-4">
                                <Fact label={__('Source')}>{review.source}</Fact>
                                {review.repository && (
                                    <Fact label={__('Repository')}>
                                        <a
                                            href={review.release_url ?? `https://github.com/${review.repository}`}
                                            target="_blank"
                                            rel="noreferrer"
                                            className="inline-flex items-center gap-1 text-primary hover:underline"
                                        >
                                            <span className="break-all">
                                                {review.repository}
                                                {review.release && ` ${review.release}`}
                                            </span>
                                            <ExternalLink className="size-3 shrink-0" />
                                        </a>
                                    </Fact>
                                )}
                                {review.filename && <Fact label={__('File')}>{review.filename}</Fact>}
                                {review.sha256 && (
                                    <Fact label="SHA-256">
                                        <code className="font-mono text-xs break-all">{review.sha256}</code>
                                    </Fact>
                                )}
                                {review.added_at && <Fact label={__('Added')}>{review.added_at}</Fact>}
                            </dl>
                        </CardContent>
                    </Card>
                </div>
            </div>
        </>
    );
}
