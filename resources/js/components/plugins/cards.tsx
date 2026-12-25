import {
    CalendarClock,
    Clapperboard,
    Database,
    DatabaseZap,
    FolderOpen,
    FolderPen,
    Globe,
    KeyRound,
    ListChecks,
    Plug,
    Puzzle,
    Save,
    TableProperties,
    Webhook,
    Workflow,
    Zap,
    type LucideIcon,
} from 'lucide-react';
import { type ReactNode } from 'react';

import { tones } from '@/components/resource/data-table';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps, type PluginEntry } from '@/wayfinder/pages';

const PERMISSION_ICONS: Record<string, LucideIcon> = {
    db_read: Database,
    db_write: DatabaseZap,
    schema_manage: TableProperties,
    filesystem_read: FolderOpen,
    filesystem_write: FolderPen,
    network_egress: Globe,
    queue_jobs: ListChecks,
    hook_subscriptions: Webhook,
    scheduled_runs: CalendarClock,
    api_endpoints: Plug,
    plugin_state: Save,
    playlist_jobs: Workflow,
    tmdb: Clapperboard,
};

/** Permissions that let a plugin change data or reach beyond the server. */
const SENSITIVE = new Set(['db_write', 'schema_manage', 'filesystem_write', 'network_egress', 'api_endpoints']);

/** What the plugin asks to do. `added` marks those the installed version doesn't have. */
export function Permissions({ permissions, added = [] }: { permissions: PluginEntry[]; added?: string[] }) {
    return (
        <Card>
            <CardHeader>
                <CardTitle className="flex items-center gap-2">
                    <KeyRound className="size-4 text-muted-foreground" />
                    {__('Permissions')}
                </CardTitle>
                <CardDescription>{__("What the plugin's code may do once it's trusted.")}</CardDescription>
            </CardHeader>
            <CardContent>
                {permissions.length === 0 ? (
                    <p className="text-sm text-muted-foreground">{__('This plugin asks for no permissions.')}</p>
                ) : (
                    <ul className="divide-y overflow-hidden rounded-xl border">
                        {permissions.map((permission) => {
                            const Icon = PERMISSION_ICONS[permission.name] ?? KeyRound;
                            const sensitive = SENSITIVE.has(permission.name);
                            return (
                                <li key={permission.name} className="flex items-start gap-3 p-3">
                                    <div
                                        className={cn(
                                            'flex size-8 shrink-0 items-center justify-center rounded-lg',
                                            sensitive ? tones.warning : 'bg-muted text-muted-foreground',
                                        )}
                                    >
                                        <Icon className="size-4" />
                                    </div>
                                    <div className="min-w-0 flex-1">
                                        <div className="flex flex-wrap items-center gap-2">
                                            <code className="text-sm font-medium">{permission.name}</code>
                                            {sensitive && (
                                                <Badge variant="outline" className="h-5 px-1.5 text-[10px] text-amber-700 dark:text-amber-400">
                                                    {__('Sensitive')}
                                                </Badge>
                                            )}
                                            {added.includes(permission.name) && <Badge className="h-5 px-1.5 text-[10px]">{__('New')}</Badge>}
                                        </div>
                                        {permission.description && <p className="text-sm text-muted-foreground">{permission.description}</p>}
                                    </div>
                                </li>
                            );
                        })}
                    </ul>
                )}
            </CardContent>
        </Card>
    );
}

/** One group of what the plugin adds, skipped while it's empty. */
function Group({ icon: Icon, title, children }: { icon: LucideIcon; title: string; children: ReactNode }) {
    return (
        <div className="space-y-2">
            <p className="flex items-center gap-1.5 text-xs font-medium tracking-wide text-muted-foreground uppercase">
                <Icon className="size-3.5" />
                {title}
            </p>
            {children}
        </div>
    );
}

function EntryList({ entries }: { entries: PluginEntry[] }) {
    return (
        <ul className="grid gap-2 sm:grid-cols-2">
            {entries.map((entry) => (
                <li key={entry.name} className="rounded-lg border bg-muted/30 p-3">
                    <p className={cn('text-sm font-medium', !entry.label && 'font-mono')}>{entry.label ?? entry.name}</p>
                    {entry.label && <p className="font-mono text-xs text-muted-foreground">{entry.name}</p>}
                    {entry.description && <p className="mt-1 text-sm text-muted-foreground">{entry.description}</p>}
                </li>
            ))}
        </ul>
    );
}

/** What a manifest adds to the editor. */
type Provided = Pick<PageProps<'plugins/Show'>['overview'], 'capabilities' | 'hooks' | 'actions' | 'endpoints'>;

export function Provides({ overview }: { overview: Provided }) {
    const empty = !overview.capabilities.length && !overview.hooks.length && !overview.actions.length && !overview.endpoints.length;
    return (
        <Card>
            <CardHeader>
                <CardTitle className="flex items-center gap-2">
                    <Zap className="size-4 text-muted-foreground" />
                    {__('What it adds')}
                </CardTitle>
            </CardHeader>
            <CardContent className="space-y-5">
                {empty && <p className="text-sm text-muted-foreground">{__('This plugin adds no capabilities, hooks, actions or endpoints.')}</p>}
                {overview.capabilities.length > 0 && (
                    <Group icon={Puzzle} title={__('Capabilities')}>
                        <div className="flex flex-wrap gap-1.5">
                            {overview.capabilities.map((capability) => (
                                <Badge key={capability} variant="secondary" className="font-mono">
                                    {capability}
                                </Badge>
                            ))}
                        </div>
                    </Group>
                )}
                {overview.hooks.length > 0 && (
                    <Group icon={Webhook} title={__('Hooks')}>
                        <EntryList entries={overview.hooks} />
                    </Group>
                )}
                {overview.actions.length > 0 && (
                    <Group icon={Zap} title={__('Actions')}>
                        <EntryList entries={overview.actions} />
                    </Group>
                )}
                {overview.endpoints.length > 0 && (
                    <Group icon={Plug} title={__('API Endpoints')}>
                        <EntryList entries={overview.endpoints} />
                    </Group>
                )}
            </CardContent>
        </Card>
    );
}

export function Fact({ label, children }: { label: string; children: ReactNode }) {
    return (
        <div className="space-y-1">
            <dt className="text-xs text-muted-foreground">{label}</dt>
            <dd className="text-sm break-words">{children}</dd>
        </div>
    );
}
