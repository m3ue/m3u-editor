import { Head } from '@inertiajs/react';
import {
    BadgeCheck,
    CalendarClock,
    CircleAlert,
    Database,
    DatabaseZap,
    ExternalLink,
    Fingerprint,
    FolderOpen,
    FolderPen,
    Globe,
    KeyRound,
    ListChecks,
    type LucideIcon,
    PackageCheck,
    Plug,
    Puzzle,
    ShieldCheck,
    TableProperties,
    Webhook,
    Zap,
} from 'lucide-react';
import { type ReactNode } from 'react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable, tones } from '@/components/resource/data-table';
import { CopyButton } from '@/components/resource/form-field';
import { RecordTabs } from '@/components/resource/record-tabs';
import { ResourceForm } from '@/components/resource/resource-form';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

type Overview = PageProps<'plugins/Show'>['overview'];
type Entry = Overview['permissions'][number];

const CHECK_ICONS: Record<string, LucideIcon> = {
    validation: BadgeCheck,
    trust: ShieldCheck,
    integrity: Fingerprint,
    installation: PackageCheck,
};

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
};

/** Permissions that let a plugin change data or reach beyond the server. */
const SENSITIVE = new Set(['db_write', 'schema_manage', 'filesystem_write', 'network_egress', 'api_endpoints']);

/** The plugin's name, version and status, with its four checks below. */
function Hero({ title, description, overview }: { title: string; description: string | null; overview: Overview }) {
    const status = !overview.available ? 'unavailable' : overview.enabled ? 'enabled' : 'disabled';
    return (
        <Card className="overflow-hidden">
            <CardContent className="space-y-6">
                <div className="flex flex-col gap-4 sm:flex-row sm:items-start">
                    <div className="flex size-14 shrink-0 items-center justify-center rounded-2xl bg-gradient-to-br from-primary/25 to-primary/5 text-primary ring-1 ring-primary/20">
                        <Puzzle className="size-7" />
                    </div>
                    <div className="min-w-0 flex-1 space-y-1.5">
                        <div className="flex flex-wrap items-center gap-2">
                            <h2 className="text-xl font-semibold tracking-tight">{title}</h2>
                            {overview.version && <Badge variant="secondary">v{overview.version}</Badge>}
                            {overview.api_version && <Badge variant="outline">{__('API :version', { version: overview.api_version })}</Badge>}
                        </div>
                        <p className="font-mono text-xs text-muted-foreground">{overview.plugin_id}</p>
                        {description && <p className="max-w-3xl pt-1 text-sm text-muted-foreground">{description}</p>}
                    </div>
                    <StatusPill status={status} />
                </div>
                <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
                    {overview.checks.map((check) => {
                        const Icon = CHECK_ICONS[check.key] ?? BadgeCheck;
                        return (
                            <div key={check.key} className="flex items-center gap-3 rounded-xl border bg-muted/30 p-3">
                                <div
                                    className={cn(
                                        'flex size-9 shrink-0 items-center justify-center rounded-lg',
                                        tones[check.tone] || 'bg-muted text-muted-foreground',
                                    )}
                                >
                                    <Icon className="size-4" />
                                </div>
                                <div className="min-w-0">
                                    <p className="text-xs text-muted-foreground">{check.label}</p>
                                    <p className="truncate text-sm font-medium">{check.value}</p>
                                </div>
                            </div>
                        );
                    })}
                </div>
            </CardContent>
        </Card>
    );
}

function StatusPill({ status }: { status: 'enabled' | 'disabled' | 'unavailable' }) {
    const styles = {
        enabled: { label: __('Enabled'), dot: 'bg-emerald-500', className: tones.success },
        disabled: { label: __('Disabled'), dot: 'bg-muted-foreground', className: 'bg-muted text-muted-foreground' },
        unavailable: { label: __('Unavailable'), dot: 'bg-destructive', className: tones.danger },
    }[status];
    return (
        <span className={cn('inline-flex shrink-0 items-center gap-2 self-start rounded-full px-3 py-1 text-xs font-medium', styles.className)}>
            <span className="relative flex size-2">
                {status === 'enabled' && <span className={cn('absolute inline-flex size-full animate-ping rounded-full opacity-60', styles.dot)} />}
                <span className={cn('relative inline-flex size-2 rounded-full', styles.dot)} />
            </span>
            {styles.label}
        </span>
    );
}

function Permissions({ permissions }: { permissions: Entry[] }) {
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
                    <ul className="divide-y rounded-xl border">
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

function EntryList({ entries }: { entries: Entry[] }) {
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

function Provides({ overview }: { overview: Overview }) {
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

function Fact({ label, children }: { label: string; children: ReactNode }) {
    return (
        <div className="space-y-1">
            <dt className="text-xs text-muted-foreground">{label}</dt>
            <dd className="text-sm break-words">{children}</dd>
        </div>
    );
}

function About({ overview }: { overview: Overview }) {
    return (
        <Card>
            <CardHeader>
                <CardTitle>{__('About')}</CardTitle>
            </CardHeader>
            <CardContent>
                <dl className="space-y-4">
                    <Fact label={__('Source')}>{overview.source}</Fact>
                    {overview.path && (
                        <Fact label={__('Path')}>
                            <span className="flex items-start gap-1">
                                <code className="min-w-0 flex-1 rounded-md bg-muted px-2 py-1 font-mono text-xs break-all">{overview.path}</code>
                                <CopyButton text={overview.path} />
                            </span>
                        </Fact>
                    )}
                    {overview.repository && (
                        <Fact label={__('Repository')}>
                            <a
                                href={overview.repository}
                                target="_blank"
                                rel="noreferrer"
                                className="inline-flex items-center gap-1 text-primary hover:underline"
                            >
                                <span className="break-all">{overview.repository.replace(/^https?:\/\//, '')}</span>
                                <ExternalLink className="size-3 shrink-0" />
                            </a>
                        </Fact>
                    )}
                    {overview.trust_reason && <Fact label={__('Trust Reason')}>{overview.trust_reason}</Fact>}
                    {overview.trusted_at && <Fact label={__('Trusted')}>{overview.trusted_at}</Fact>}
                    {overview.validated_at && <Fact label={__('Last validated')}>{overview.validated_at}</Fact>}
                    {overview.verified_at && <Fact label={__('Integrity checked')}>{overview.verified_at}</Fact>}
                </dl>
            </CardContent>
        </Card>
    );
}

/** A plugin's page (`EditPlugin`): its overview, settings and runs. */
export default function Show({ title, description, actions, overview, settings, table }: PageProps<'plugins/Show'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <RecordTabs
                tabs={[
                    {
                        value: 'details',
                        label: 'Details',
                        content: (
                            <div className="space-y-4">
                                {overview.validation_errors.length > 0 && (
                                    <Alert variant="destructive">
                                        <CircleAlert />
                                        <AlertTitle>{__('Validation Errors')}</AlertTitle>
                                        <AlertDescription>
                                            <ul className="list-disc pl-4">
                                                {overview.validation_errors.map((error) => (
                                                    <li key={error}>{error}</li>
                                                ))}
                                            </ul>
                                        </AlertDescription>
                                    </Alert>
                                )}
                                <Hero title={title} description={description} overview={overview} />
                                <div className="grid gap-4 lg:grid-cols-3">
                                    <div className="space-y-4 lg:col-span-2">
                                        <Permissions permissions={overview.permissions} />
                                        <Provides overview={overview} />
                                        {settings && (
                                            <Card>
                                                <CardHeader>
                                                    <CardTitle>{__('Settings')}</CardTitle>
                                                </CardHeader>
                                                <CardContent>
                                                    <ResourceForm form={settings} />
                                                </CardContent>
                                            </Card>
                                        )}
                                    </div>
                                    <div className="space-y-4 lg:sticky lg:top-28 lg:self-start">
                                        <About overview={overview} />
                                    </div>
                                </div>
                            </div>
                        ),
                    },
                    { value: 'runs', label: 'Runs', count: table.pagination.total, content: <DataTable table={table} headerActions /> },
                ]}
            />
        </>
    );
}
