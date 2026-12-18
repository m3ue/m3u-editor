import { Head, router } from '@inertiajs/react';
import { CircleCheck, CircleX, Info, ListChecks, Link2 } from 'lucide-react';
import { useEffect } from 'react';

import { HeaderActions } from '@/components/resource/action-button';
import { RecordTabs } from '@/components/resource/record-tabs';
import { DataTable } from '@/components/resource/data-table';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { Entry, ProgressBar } from '@/pages/epgs/Show';
import { type PageProps } from '@/wayfinder/pages';

/** A count of the last run, with the list page's column tooltip. */
function Count({ label, tooltip, value }: { label: string; tooltip: string; value: number | null }) {
    return (
        <Entry
            label={
                <Tooltip>
                    <TooltipTrigger asChild>
                        <span className="inline-flex items-center gap-1">
                            {__(label)}
                            <Info className="size-3.5" />
                        </span>
                    </TooltipTrigger>
                    <TooltipContent className="max-w-xs">{__(tooltip)}</TooltipContent>
                </Tooltip>
            }
        >
            {(value ?? 0).toLocaleString()}
        </Entry>
    );
}

function Flag({ on }: { on: boolean }) {
    return on ? (
        <CircleCheck className="size-5 text-primary" aria-label={__('Yes')} />
    ) : (
        <CircleX className="size-5 text-destructive" aria-label={__('No')} />
    );
}

/** An EPG map's page (`ViewEpgMap`): its last run, and its candidate review or mapped channels. */
export default function Show({ map, actions, relation, candidate_count, mapped_count, table }: PageProps<'epg-maps/Show'>) {
    // While a run or a candidate build goes, the page follows along every 3 seconds, else every 10
    useEffect(() => {
        const timer = setInterval(
            () => {
                if (document.visibilityState === 'visible') {
                    router.reload({ only: ['map', 'actions', 'candidate_count', 'mapped_count', 'table'] });
                }
            },
            map.active ? 3000 : 10000,
        );
        return () => clearInterval(timer);
    }, [map.active]);

    const relations = [
        { name: 'candidates', label: 'Review Candidates', icon: ListChecks, count: candidate_count, path: `/epg-maps/${map.id}` },
        { name: 'mapped', label: 'Mapped', icon: Link2, count: mapped_count, path: `/epg-maps/${map.id}/mapped` },
    ];
    const heading =
        relation === 'candidates'
            ? {
                  title: 'Candidate review',
                  description:
                      'Built from EPG candidates for unresolved channels in this map. Use bulk actions to confirm the top match for many rows at once, or change the candidate for a single channel.',
              }
            : {
                  title: 'Mapped channels',
                  description:
                      "Channels in this map's scope that already have an EPG mapping, whether applied automatically, via candidate review, or set before this map existed.",
              };

    return (
        <>
            <Head title={map.name} />
            <PageHeader title={map.name} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                defaultValue={relation}
                tabs={[
                    ...relations.map(({ name, label, icon: Icon, count, path }) => ({
                        value: name,
                        label,
                        count,
                        href: path,
                        icon: <Icon className="size-4" />,
                        content:
                            name === relation ? (
                                <>
                                    {map.subheading && <p className="text-sm text-muted-foreground">{map.subheading}</p>}
                                    {map.building !== null && map.building !== undefined && (
                                        <Card>
                                            <CardHeader>
                                                <CardTitle>{__('Building Candidates')}</CardTitle>
                                            </CardHeader>
                                            <CardContent>
                                                <ProgressBar label="Progress" value={map.building} />
                                            </CardContent>
                                        </Card>
                                    )}
                                    <div className="grid gap-1">
                                        <h2 className="font-semibold">{__(heading.title)}</h2>
                                        <p className="text-sm text-muted-foreground">{__(heading.description)}</p>
                                    </div>
                                    <DataTable table={table} headerActions />
                                </>
                            ) : null,
                    })),
                    {
                        value: 'run',
                        label: 'Last Mapping Run',
                        content: (
                            <>
                                <Card>
                                    <CardHeader>
                                        <CardTitle>{__('Last Mapping Run')}</CardTitle>
                                    </CardHeader>
                                    <CardContent className="grid gap-4">
                                        <dl className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
                                            <Entry label="Name">{map.name}</Entry>
                                            <Entry label="Status">
                                                <Badge variant="secondary">{__(map.status)}</Badge>
                                            </Entry>
                                            <Entry label="Progress">{map.progress}</Entry>
                                            <Entry label="Last ran">{map.mapped_at ?? __('Never')}</Entry>
                                            <Count
                                                label="Total Channels"
                                                value={map.total_channel_count}
                                                tooltip="Live channels in scope for this mapping (selected groups, or the whole playlist) that have EPG mapping enabled. VOD channels and channels with EPG mapping turned off are not counted. Counted when the latest run started."
                                            />
                                            <Count
                                                label="Currently Mapped"
                                                value={map.current_mapped_count}
                                                tooltip="Channels in scope that already had an EPG entry (manual or from earlier runs) when the latest run started."
                                            />
                                            <Count
                                                label="Search & Map"
                                                value={map.channel_count}
                                                tooltip={
                                                    'Channels the latest run searched for a matching EPG entry. With "Override" on, this includes channels that were already mapped. With "Override" off, only unmapped channels are searched.'
                                                }
                                            />
                                            <Count
                                                label="Newly Mapped"
                                                value={map.mapped_count}
                                                tooltip={
                                                    'Channels the latest run successfully matched to an EPG entry. This is not the total mapped count. With "Override" off, 0 is normal on later runs once everything is mapped.'
                                                }
                                            />
                                            <Entry label="Override existing mappings">
                                                <Flag on={map.override} />
                                            </Entry>
                                            <Entry label="Recurring on EPG sync">
                                                <Flag on={map.recurring} />
                                            </Entry>
                                        </dl>
                                        {map.errors && (
                                            <Alert variant="destructive">
                                                <AlertTitle>{__('Errors')}</AlertTitle>
                                                <AlertDescription className="whitespace-pre-line">{map.errors}</AlertDescription>
                                            </Alert>
                                        )}
                                    </CardContent>
                                </Card>
                            </>
                        ),
                    },
                ]}
            />
        </>
    );
}
