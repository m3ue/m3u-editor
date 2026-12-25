import { Head, Link } from '@inertiajs/react';
import { ChevronRight } from 'lucide-react';

import { HeaderActions } from '@/components/resource/action-button';
import { tones } from '@/components/resource/data-table';
import { StatCards } from '@/components/resource/stats';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps, type PluginItem } from '@/wayfinder/pages';

function ItemList({ title, items, empty }: { title: string; items: PluginItem[]; empty: string }) {
    return (
        <Card>
            <CardHeader>
                <CardTitle>{title}</CardTitle>
            </CardHeader>
            <CardContent>
                {items.length === 0 ? (
                    <p className="text-sm text-muted-foreground">{empty}</p>
                ) : (
                    <ul className="divide-y overflow-hidden rounded-xl border">
                        {items.map((item) => (
                            <li key={`${item.url} ${item.detail ?? ''}`}>
                                <Link href={item.url} className="flex items-center gap-3 p-3 hover:bg-muted/50">
                                    <div className="min-w-0 flex-1">
                                        <p className="truncate text-sm font-medium">{item.title}</p>
                                        {item.detail && <p className="truncate text-xs text-muted-foreground">{item.detail}</p>}
                                    </div>
                                    {item.at && <span className="hidden shrink-0 text-xs text-muted-foreground sm:block">{item.at}</span>}
                                    {item.badge && (
                                        <span
                                            className={cn(
                                                'shrink-0 rounded-full px-2 py-0.5 text-xs font-medium',
                                                tones[item.tone] || 'bg-muted text-muted-foreground',
                                            )}
                                        >
                                            {item.badge}
                                        </span>
                                    )}
                                    <ChevronRight className="size-4 shrink-0 text-muted-foreground" />
                                </Link>
                            </li>
                        ))}
                    </ul>
                )}
            </CardContent>
        </Card>
    );
}

/** The plugins at a glance (`PluginsDashboard`). */
export default function Overview({ actions, stats, installed, updates, attention, runs }: PageProps<'plugins/Overview'>) {
    return (
        <>
            <Head title={__('Plugins Overview')} />
            <PageHeader title={__('Plugins Overview')} actions={<HeaderActions actions={actions} />} />
            <div className="space-y-4 p-4">
                <StatCards stats={stats} />
                <div className="grid items-start gap-4 lg:grid-cols-2">
                    <div className="space-y-4">
                        {attention.length > 0 && <ItemList title={__('Needing Attention')} items={attention} empty="" />}
                        <ItemList title={__('Updates Available')} items={updates} empty={__('Every plugin is up to date.')} />
                        <ItemList title={__('Installed')} items={installed} empty={__('No plugins installed yet.')} />
                    </div>
                    <ItemList title={__('Recent Runs')} items={runs} empty={__('No runs yet')} />
                </div>
            </div>
        </>
    );
}
