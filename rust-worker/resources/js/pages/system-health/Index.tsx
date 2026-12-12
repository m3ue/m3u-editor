import { Head } from '@inertiajs/react';
import { ChevronDown } from 'lucide-react';

import { HeaderActions } from '@/components/resource/action-button';
import { DetailList } from '@/components/resource/details';
import { icons } from '@/components/resource/icons';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** System Health (`SystemHealth`): the report, a section of details each. */
export default function SystemHealth({ subheading, actions, sections }: PageProps<'system-health/Index'>) {
    return (
        <>
            <Head title={__('System Health')} />
            <PageHeader title={__('System Health')} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <p className="text-sm text-muted-foreground">{subheading}</p>
                {sections.map((section) => {
                    const Icon = icons[section.icon];
                    return (
                        <Card key={section.title}>
                            <Collapsible defaultOpen={!section.collapsed}>
                                <CardHeader>
                                    <CollapsibleTrigger className="group flex items-center gap-2 text-left">
                                        <Icon className="size-4 text-muted-foreground" />
                                        <CardTitle>{section.title}</CardTitle>
                                        <ChevronDown className="size-4 text-muted-foreground transition-transform group-data-[state=closed]:-rotate-90" />
                                    </CollapsibleTrigger>
                                    {section.description && <CardDescription>{section.description}</CardDescription>}
                                </CardHeader>
                                <CollapsibleContent>
                                    <CardContent>
                                        <DetailList details={section.details} />
                                    </CardContent>
                                </CollapsibleContent>
                            </Collapsible>
                        </Card>
                    );
                })}
            </div>
        </>
    );
}
