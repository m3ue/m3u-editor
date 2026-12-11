import { useForm, usePage } from '@inertiajs/react';
import { type FormEvent, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { FieldGroup } from '@/components/ui/field';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type ColumnSpan, type Form, type FormTab } from '@/wayfinder/pages';

import { type FieldValue, FormField, initialValue, isVisible, payload } from './form-field';
import { icons } from './icons';

/** A section's grid on wider screens (`FormSection::columns`); one column on narrow ones. */
const gridColumns: Record<number, string> = {
    1: 'grid-cols-1',
    2: 'grid-cols-1 md:grid-cols-2',
    3: 'grid-cols-1 md:grid-cols-3',
    4: 'grid-cols-1 md:grid-cols-4',
};

/** A field's width in its section's grid (`Field::column_span`). */
function columnSpan(span: ColumnSpan): string | undefined {
    if (span === 'full') {
        return 'col-span-full';
    }
    if (span === 'one') {
        return undefined;
    }
    return { 2: 'md:col-span-2', 3: 'md:col-span-3', 4: 'md:col-span-4' }[span.columns];
}

/** A tab's fields. */
function tabFields(tab: FormTab) {
    return tab.sections.flatMap((section) => section.fields);
}

/** The tab the URL's `?tab=` names, else the first. */
function tabFromUrl(url: string, tabs: FormTab[]): string {
    const named = new URL(url, 'http://localhost').searchParams.get('tab');
    return tabs.some((tab) => tab.name === named) ? named! : (tabs[0]?.name ?? '');
}

/**
 * A record's form page (`resource::Form`): tabs of sections of fields, kept in the URL's
 * `?tab=` (Filament's `persistTabInQueryString()`). A tab with an error is marked, and a save
 * that fails opens the first one.
 */
export function ResourceForm({ form }: { form: Form }) {
    const { url } = usePage();
    const [tab, setTab] = useState(() => tabFromUrl(url, form.tabs));
    const fields = form.tabs.flatMap(tabFields);
    const state = useForm<Record<string, FieldValue>>(
        Object.fromEntries(
            fields
                .filter((field) => field.input.type !== 'display')
                .map((field) => [field.name, initialValue(field, form.values)]),
        ),
    );
    const errors = state.errors as Record<string, string | undefined>;
    const hasErrors = (candidate: FormTab) => tabFields(candidate).some((field) => errors[field.name]);

    const selectTab = (name: string) => {
        setTab(name);
        const next = new URL(window.location.href);
        next.searchParams.set('tab', name);
        window.history.replaceState(window.history.state, '', next);
    };

    const submit = (event: FormEvent) => {
        event.preventDefault();
        state.transform((data) => payload(fields, data));
        state.submit(form.method, form.url, {
            preserveScroll: true,
            onError: (failed) => {
                const errored = form.tabs.filter((candidate) =>
                    tabFields(candidate).some((field) => field.name in failed),
                );
                if (errored.length > 0 && !errored.some((candidate) => candidate.name === tab)) {
                    selectTab(errored[0].name);
                }
            },
        });
    };

    return (
        <form onSubmit={submit} className="grid gap-4">
            <Tabs value={tab} onValueChange={selectTab}>
                <TabsList className="h-auto max-w-full flex-wrap justify-start">
                    {form.tabs.map((candidate) => {
                        const Icon = candidate.icon ? icons[candidate.icon] : null;
                        return (
                            <TabsTrigger key={candidate.name} value={candidate.name}>
                                {Icon && <Icon />}
                                {__(candidate.label)}
                                {hasErrors(candidate) && (
                                    <span
                                        className="size-1.5 rounded-full bg-destructive"
                                        aria-label={__('Has errors')}
                                    />
                                )}
                            </TabsTrigger>
                        );
                    })}
                </TabsList>
                {form.tabs.map((candidate) => (
                    <TabsContent key={candidate.name} value={candidate.name} className="grid gap-4">
                        {candidate.sections.map((section, index) => {
                            const visible = section.fields.filter((field) => isVisible(field, state.data));
                            return (
                                <Card key={section.label ?? index}>
                                    {(section.label || section.description) && (
                                        <CardHeader>
                                            {section.label && <CardTitle>{__(section.label)}</CardTitle>}
                                            {section.description && (
                                                <CardDescription>{__(section.description)}</CardDescription>
                                            )}
                                        </CardHeader>
                                    )}
                                    <CardContent>
                                        <FieldGroup className={cn('grid items-start', gridColumns[section.columns])}>
                                            {visible.map((field) => (
                                                <div key={field.name} className={columnSpan(field.column_span)}>
                                                    <FormField
                                                        field={field}
                                                        value={state.data[field.name] ?? null}
                                                        error={errors[field.name]}
                                                        onChange={(value) => state.setData(field.name, value)}
                                                    />
                                                </div>
                                            ))}
                                        </FieldGroup>
                                    </CardContent>
                                </Card>
                            );
                        })}
                    </TabsContent>
                ))}
            </Tabs>
            <div className="flex justify-start gap-2">
                <Button type="submit" disabled={state.processing}>
                    {__(form.submit_label)}
                </Button>
                <Button type="button" variant="outline" onClick={() => window.history.back()}>
                    {__('Cancel')}
                </Button>
            </div>
        </form>
    );
}
