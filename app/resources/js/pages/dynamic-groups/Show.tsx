import { Head, Link } from '@inertiajs/react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable, tones } from '@/components/resource/data-table';
import { RecordTabs } from '@/components/resource/record-tabs';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { Entry } from '@/pages/epgs/Show';
import { type PageProps } from '@/wayfinder/pages';

type Item = { title: string; url: string | null };

/** What the last sync added or removed, collapsed until opened. */
function Changes({ title, items }: { title: string; items: Item[] }) {
    if (items.length === 0) {
        return null;
    }
    return (
        <Card>
            <Collapsible>
                <CardHeader>
                    <CollapsibleTrigger className="text-left">
                        <CardTitle>{__(title)}</CardTitle>
                    </CollapsibleTrigger>
                </CardHeader>
                <CollapsibleContent>
                    <CardContent>
                        <ul className="list-disc space-y-1 pl-5 text-sm">
                            {items.map((item, index) => (
                                <li key={index}>
                                    {item.url ? (
                                        <Link href={item.url} className="underline-offset-4 hover:underline">
                                            {item.title}
                                        </Link>
                                    ) : (
                                        item.title
                                    )}
                                </li>
                            ))}
                        </ul>
                    </CardContent>
                </CollapsibleContent>
            </Collapsible>
        </Card>
    );
}

/** A Dynamic Group's page (`ViewDynamicGroup`): its details, the last sync's changes and its members. */
export default function Show({ group, actions, added, removed, members_label, table }: PageProps<'dynamic-groups/Show'>) {
    return (
        <>
            <Head title={__('View Dynamic Group')} />
            <PageHeader title={group.name} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    { value: 'members', label: members_label, count: table.pagination.total, content: <DataTable table={table} headerActions /> },
                    {
                        value: 'details',
                        label: 'Details',
                        content: (
                            <>
                                <Card>
                                    <CardHeader>
                                        <CardTitle>{__('Details')}</CardTitle>
                                    </CardHeader>
                                    <CardContent className="grid gap-4">
                                        <dl className="grid gap-4 sm:grid-cols-2">
                                            <Entry label="Name">{group.name}</Entry>
                                            <Entry label="Type">
                                                <Badge variant="secondary">{group.kind}</Badge>
                                            </Entry>
                                            <Entry label="Playlist">
                                                {group.playlist ? <Badge variant="secondary">{group.playlist}</Badge> : '-'}
                                            </Entry>
                                            <Entry label="Source">
                                                <Badge variant="secondary">{group.source}</Badge>
                                            </Entry>
                                            <Entry label="Last synced">{group.last_synced ?? __('Never')}</Entry>
                                            <Entry label="Since previous sync">
                                                {group.diff.length === 0
                                                    ? '-'
                                                    : group.diff.map((badge) => (
                                                          <Badge key={badge.label} variant="secondary" className={`mr-1 ${tones[badge.tone]}`}>
                                                              {badge.label}
                                                          </Badge>
                                                      ))}
                                            </Entry>
                                        </dl>
                                        <Entry label="TMDB Params">
                                            {group.tmdb_params.length === 0 ? (
                                                '-'
                                            ) : (
                                                <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 font-normal">
                                                    {group.tmdb_params.map(([key, value]) => (
                                                        <div key={key} className="contents">
                                                            <dt className="font-mono text-muted-foreground">{key}</dt>
                                                            <dd>{value}</dd>
                                                        </div>
                                                    ))}
                                                </dl>
                                            )}
                                        </Entry>
                                    </CardContent>
                                </Card>
                                <Changes title="Added since previous sync" items={added} />
                                <Changes title="Removed since previous sync" items={removed} />
                            </>
                        ),
                    },
                ]}
            />
        </>
    );
}
