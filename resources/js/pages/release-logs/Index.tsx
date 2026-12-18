import { Head, router } from '@inertiajs/react';
import { CircleCheck, ChevronRight, ExternalLink } from 'lucide-react';
import { useState } from 'react';

import { tones } from '@/components/resource/data-table';
import { HeaderActions } from '@/components/resource/action-button';
import { Markdown } from '@/components/markdown';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps, type Release } from '@/wayfinder/pages';

const kinds: Record<string, { label: string; tone: keyof typeof tones }> = {
    all: { label: 'All Releases', tone: 'gray' },
    // By the branch a release came from: master is stable, dev the beta channel, experimental the alpha
    master: { label: 'Stable', tone: 'primary' },
    dev: { label: 'Beta', tone: 'warning' },
    experimental: { label: 'Alpha', tone: 'danger' },
};

/** A release's row: its name, badges and date, opening to its notes (the installed one starts open). */
function ReleaseRow({ release }: { release: Release }) {
    const [open, setOpen] = useState(release.is_current);
    const kind = kinds[release.kind] ?? kinds.master;
    return (
        <Collapsible open={open} onOpenChange={setOpen}>
            <div className="flex items-center gap-3 px-4 py-3 hover:bg-muted/50">
                <CollapsibleTrigger className="flex min-w-0 flex-1 items-center gap-3 text-left">
                    <ChevronRight className={`size-4 shrink-0 text-muted-foreground transition-transform ${open ? 'rotate-90' : ''}`} />
                    <span className="truncate text-sm font-semibold">{release.name || release.tag}</span>
                    {release.is_current && (
                        <Badge variant="secondary" className={tones.success}>
                            <CircleCheck className="size-3" />
                            {__('Current')}
                        </Badge>
                    )}
                    <Badge variant="secondary" className={tones[kind.tone]}>
                        {__(kind.label)}
                    </Badge>
                    <span className="flex-1" />
                    {release.published && (
                        <span className="shrink-0 text-xs text-muted-foreground">
                            {release.published}
                            <span className="hidden sm:inline"> &middot; {release.published_ago}</span>
                        </span>
                    )}
                </CollapsibleTrigger>
                {release.url && (
                    <a
                        href={release.url}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="shrink-0 text-muted-foreground hover:text-primary"
                        title={__('View on GitHub')}
                    >
                        <ExternalLink className="size-4" />
                    </a>
                )}
            </div>
            <CollapsibleContent>
                {release.body ? (
                    <Markdown source={release.body} className="px-11 pt-1 pb-4 font-mono text-sm" />
                ) : (
                    <div className="px-11 pt-1 pb-4 text-sm text-muted-foreground italic">{__('No release notes available.')}</div>
                )}
            </CollapsibleContent>
        </Collapsible>
    );
}

/** Release Logs (`ReleaseLogs`): the saved GitHub releases, filtered by kind. */
export default function Index({ actions, releases, filter, counts }: PageProps<'release-logs/Index'>) {
    return (
        <>
            <Head title={__('Release Logs')} />
            <PageHeader title={__('Release Logs')} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <div className="flex flex-wrap gap-2">
                    {counts.map(([key, count]) => (
                        <Button
                            key={key}
                            size="sm"
                            variant={filter === key ? 'default' : 'outline'}
                            onClick={() => router.get('/release-logs', { filter: key }, { preserveScroll: true, preserveState: true })}
                        >
                            {filter === key && <CircleCheck />}
                            {__(kinds[key]?.label ?? key)}
                            <Badge variant="secondary" className={tones[kinds[key]?.tone ?? 'gray']}>
                                {count}
                            </Badge>
                        </Button>
                    ))}
                </div>
                <Card className="gap-0 divide-y overflow-hidden py-0">
                    {releases.length > 0 ? (
                        releases.map((release) => <ReleaseRow key={`${filter}-${release.tag}`} release={release} />)
                    ) : (
                        <div className="p-8 text-center text-sm text-muted-foreground">{__('No releases found.')}</div>
                    )}
                </Card>
            </div>
        </>
    );
}
