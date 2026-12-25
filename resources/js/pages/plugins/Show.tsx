import { Head } from '@inertiajs/react';
import { BadgeCheck, CircleAlert, ExternalLink, Fingerprint, type LucideIcon, PackageCheck, Puzzle, ShieldCheck } from 'lucide-react';

import { HeaderActions } from '@/components/resource/action-button';
import { DataTable, tones } from '@/components/resource/data-table';
import { CopyButton } from '@/components/resource/form-field';
import { Fact, Permissions, Provides } from '@/components/plugins/cards';
import { RecordTabs } from '@/components/resource/record-tabs';
import { ResourceForm } from '@/components/resource/resource-form';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

type Overview = PageProps<'plugins/Show'>['overview'];

const CHECK_ICONS: Record<string, LucideIcon> = {
    validation: BadgeCheck,
    trust: ShieldCheck,
    integrity: Fingerprint,
    installation: PackageCheck,
};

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
                                href={`https://github.com/${overview.repository}`}
                                target="_blank"
                                rel="noreferrer"
                                className="inline-flex items-center gap-1 text-primary hover:underline"
                            >
                                <span className="break-all">{overview.repository}</span>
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
