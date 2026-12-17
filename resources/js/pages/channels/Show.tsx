import { Head } from '@inertiajs/react';
import { Activity, ChevronDown, Clock } from 'lucide-react';

import { HeaderActions } from '@/components/resource/action-button';
import { tones } from '@/components/resource/data-table';
import { CopyButton } from '@/components/resource/form-field';
import { icons } from '@/components/resource/icons';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { InputGroup, InputGroupAddon, InputGroupInput } from '@/components/ui/input-group';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type PageProps } from '@/wayfinder/pages';

/** A live channel's page: who it is, where it streams from, and what its last probe found. */
export default function Show({ title, actions, logo, chips, facts, links, technical, advanced, probed, notice }: PageProps<'channels/Show'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4 lg:grid-cols-5">
                <Card className="lg:col-span-3">
                    <CardContent className="flex flex-col gap-6 sm:flex-row">
                        <div className="flex size-24 shrink-0 items-center justify-center rounded-xl border bg-muted/50 p-3">
                            <img src={logo} alt="" className="max-h-full max-w-full object-contain" />
                        </div>
                        <div className="grid min-w-0 flex-1 content-start gap-4">
                            {chips.length > 0 && (
                                <div className="flex flex-wrap gap-2">
                                    {chips.map((chip) => {
                                        const Icon = chip.icon ? icons[chip.icon] : null;
                                        return (
                                            <Badge
                                                key={chip.label}
                                                variant="secondary"
                                                className={cn('gap-1.5 rounded-full px-2.5 py-1 font-normal', chip.tone && tones[chip.tone])}
                                            >
                                                {Icon && <Icon className="size-3.5" />}
                                                {__(chip.label)}
                                            </Badge>
                                        );
                                    })}
                                </div>
                            )}
                            <dl className="grid grid-cols-1 gap-x-6 gap-y-3 sm:grid-cols-2">
                                {facts.map((fact) => (
                                    <div key={fact.label} className="grid min-w-0 gap-0.5">
                                        <dt className="text-xs text-muted-foreground">{__(fact.label)}</dt>
                                        <dd className="truncate text-sm font-medium" title={fact.value}>
                                            {fact.value}
                                        </dd>
                                    </div>
                                ))}
                            </dl>
                        </div>
                    </CardContent>
                </Card>

                <Card className="lg:col-span-2">
                    <CardHeader>
                        <CardTitle>{__('Stream')}</CardTitle>
                        <CardDescription>{__('Where players pull this channel from.')}</CardDescription>
                    </CardHeader>
                    <CardContent className="grid gap-4">
                        {links.map((link) => (
                            <div key={link.label} className="grid gap-1.5">
                                <span className="text-xs text-muted-foreground">{__(link.label)}</span>
                                <InputGroup>
                                    <InputGroupInput readOnly value={link.value || '-'} className="privacy-sensitive font-mono text-xs" />
                                    {link.value && (
                                        <InputGroupAddon align="inline-end">
                                            <CopyButton text={link.value} />
                                        </InputGroupAddon>
                                    )}
                                </InputGroup>
                            </div>
                        ))}
                    </CardContent>
                </Card>

                <Card className="lg:col-span-5">
                    <CardHeader className="flex flex-row items-center justify-between gap-4">
                        <div className="grid gap-1.5">
                            <CardTitle>{__('Stream Info')}</CardTitle>
                            <CardDescription>{__('What the last probe found.')}</CardDescription>
                        </div>
                        {probed && !notice && (
                            <Badge variant="outline" className="gap-1.5 rounded-full font-normal">
                                <Clock className="size-3.5" />
                                {probed}
                            </Badge>
                        )}
                    </CardHeader>
                    <CardContent className="grid gap-4">
                        {notice ? (
                            <div className="flex flex-col items-center gap-3 rounded-xl border border-dashed px-6 py-10 text-center">
                                <div className="flex size-10 items-center justify-center rounded-full bg-muted">
                                    <Activity className="size-5 text-muted-foreground" />
                                </div>
                                <p className="max-w-md text-sm text-muted-foreground">{notice}</p>
                            </div>
                        ) : (
                            <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
                                {technical.map((stat) => (
                                    <div key={stat.label} className="grid gap-1 rounded-xl border bg-muted/30 p-4">
                                        <span className="text-xs text-muted-foreground">{__(stat.label)}</span>
                                        <span className="truncate text-lg font-semibold tracking-tight">{stat.value}</span>
                                    </div>
                                ))}
                            </div>
                        )}
                        {advanced.length > 0 && (
                            <Collapsible className="group/advanced rounded-xl border">
                                <CollapsibleTrigger className="flex w-full items-center justify-between px-4 py-3 text-sm font-medium">
                                    {__('Advanced')}
                                    <ChevronDown className="size-4 text-muted-foreground transition-transform group-data-[state=open]/advanced:rotate-180" />
                                </CollapsibleTrigger>
                                <CollapsibleContent>
                                    <dl className="grid gap-x-6 gap-y-3 border-t px-4 py-4 sm:grid-cols-2">
                                        {advanced.map((fact) => (
                                            <div key={fact.label} className="grid gap-0.5">
                                                <dt className="text-xs text-muted-foreground">{__(fact.label)}</dt>
                                                <dd className="font-mono text-xs whitespace-pre-line">{fact.value}</dd>
                                            </div>
                                        ))}
                                    </dl>
                                </CollapsibleContent>
                            </Collapsible>
                        )}
                    </CardContent>
                </Card>
            </div>
        </>
    );
}
