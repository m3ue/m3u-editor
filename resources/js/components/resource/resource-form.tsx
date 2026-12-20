import { router, useForm, usePage } from '@inertiajs/react';
import { ChevronDown } from 'lucide-react';
import { type FormEvent, useState } from 'react';

import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { FieldGroup } from '@/components/ui/field';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type ColumnSpan, type FieldAction, type Form, type FormTab } from '@/wayfinder/pages';

import { effectsOf, type FieldValue, FormField, initialValue, isVisible, payload, showsOnly } from './form-field';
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

/** `value` with `written` at `path` inside it (`['2', 'max_streams']`), copied, not changed. */
function writeAt(value: unknown, path: string[], written: unknown): FieldValue {
    if (path.length === 0) {
        return written as FieldValue;
    }
    const [key, ...rest] = path;
    if (Array.isArray(value)) {
        const copy = [...value];
        copy[Number(key)] = writeAt(copy[Number(key)], rest, written);
        return copy as FieldValue;
    }
    const record = (value ?? {}) as Record<string, unknown>;
    return { ...record, [key]: writeAt(record[key], rest, written) } as unknown as FieldValue;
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
 *
 * `embedded` draws it in a record sheet (`RecordSheet`) over another page: its tabs stay out of
 * that page's URL, its save says so (`X-Slide-Over`), keeps the page's state and calls
 * `onSaved`, and Cancel calls `onCancel` rather than going back a page.
 */
export function ResourceForm({
    form,
    embedded = false,
    onSaved,
    onCancel,
}: {
    form: Form;
    embedded?: boolean;
    onSaved?: () => void;
    onCancel?: () => void;
}) {
    const { url } = usePage();
    const [tab, setTab] = useState(() => (embedded ? (form.tabs[0]?.name ?? '') : tabFromUrl(url, form.tabs)));
    const fields = form.tabs.flatMap(tabFields);
    const state = useForm<Record<string, FieldValue>>(
        Object.fromEntries(fields.filter((field) => !showsOnly.has(field.input.type)).map((field) => [field.name, initialValue(field, form.values)])),
    );
    const errors = state.errors as Record<string, string | undefined>;
    const [running, setRunning] = useState<string | null>(null);
    /** A field's error, or the first of its items' (`urls.2`). */
    const errorFor = (name: string) => errors[name] ?? Object.entries(errors).find(([key, message]) => key.startsWith(`${name}.`) && message)?.[1];
    const hasErrors = (candidate: FormTab) => tabFields(candidate).some((field) => errorFor(field.name));

    const selectTab = (name: string) => {
        setTab(name);
        if (embedded) {
            return;
        }
        const next = new URL(window.location.href);
        next.searchParams.set('tab', name);
        window.history.replaceState(window.history.state, '', next);
    };

    /**
     * Posts the fields an action sends (and a list item's value) to its route, which answers
     * with a toast, leaving the form as it is.
     */
    const runAction = (action: FieldAction, value?: unknown, index?: number) => {
        const sent = payload(fields, state.data);
        const data: Record<string, unknown> = Object.fromEntries(action.sends.map((name) => [name, sent[name] ?? null]));
        if (value !== undefined) {
            data.value = value;
        }
        if (index !== undefined) {
            data.index = index;
        }
        setRunning(index === undefined ? action.name : `${action.name}:${index}`);
        router.post(action.url, data as never, {
            preserveState: true,
            preserveScroll: true,
            onSuccess: (page) => {
                // Values the action wrote back (`resource::fill_form`), by path
                const filled = (page.flash as { form_state?: Record<string, unknown> }).form_state;
                for (const [path, written] of Object.entries(filled ?? {})) {
                    const [name, ...rest] = path.split('.');
                    state.setData((current) => ({ ...current, [name]: writeAt(current[name], rest, written) }));
                }
            },
            onFinish: () => setRunning(null),
        });
    };

    /** An action that asks first (`FieldAction::confirm`), while its dialog is open. */
    const [confirming, setConfirming] = useState<{ action: FieldAction; value?: unknown; index?: number } | null>(null);
    const requestAction = (action: FieldAction, value?: unknown, index?: number) => {
        if (action.confirm) {
            setConfirming({ action, value, index });
        } else {
            runAction(action, value, index);
        }
    };

    const submit = (event: FormEvent) => {
        event.preventDefault();
        // A file goes as multipart, which browsers only POST: the method rides along as `_method`,
        // first, as the framework reads only the fields before a multipart body's first file
        const uploading = Object.values(state.data).some((value) => value instanceof File);
        state.transform((data) => ({
            ...(uploading && form.method !== 'post' ? { _method: form.method } : {}),
            ...payload(fields, data),
        }));
        state.submit(uploading ? 'post' : form.method, form.url, {
            preserveScroll: true,
            ...(embedded ? { preserveState: true, headers: { 'X-Slide-Over': '1' }, onSuccess: () => onSaved?.() } : {}),
            onError: (failed) => {
                const errored = form.tabs.filter((candidate) =>
                    tabFields(candidate).some((field) => Object.keys(failed).some((key) => key === field.name || key.startsWith(`${field.name}.`))),
                );
                if (errored.length > 0 && !errored.some((candidate) => candidate.name === tab)) {
                    selectTab(errored[0].name);
                }
            },
        });
    };

    return (
        <form onSubmit={submit} className="grid gap-4" data-save-shortcut>
            <Tabs value={tab} onValueChange={selectTab}>
                <TabsList className={cn('h-auto max-w-full flex-wrap self-center', form.tabs.length < 2 && 'hidden')}>
                    {form.tabs.map((candidate) => {
                        const Icon = candidate.icon ? icons[candidate.icon] : null;
                        return (
                            <TabsTrigger key={candidate.name} value={candidate.name}>
                                {Icon && <Icon />}
                                {__(candidate.label)}
                                {hasErrors(candidate) && <span className="size-1.5 rounded-full bg-destructive" aria-label={__('Has errors')} />}
                            </TabsTrigger>
                        );
                    })}
                </TabsList>
                {form.tabs.map((candidate) => (
                    <TabsContent key={candidate.name} value={candidate.name} className="grid gap-4">
                        {candidate.sections.map((section, index) => {
                            if (!isVisible(section, state.data)) {
                                return null;
                            }
                            const visible = section.fields.filter((field) => isVisible(field, state.data) && field.input.type !== 'hidden');
                            // Managed settings' rows sit one under another, divided, with a count of those managed
                            const settings = visible.filter((field) => field.input.type === 'setting');
                            const rows = settings.length > 0 && settings.length === visible.length;
                            const managed = settings.filter((field) => state.data[field.name]).length;
                            const header = (section.label || section.description) && (
                                <CardHeader>
                                    {section.collapsible ? (
                                        // The whole header folds the section, not just its arrow
                                        <CollapsibleTrigger className="-m-2 flex items-center gap-2 rounded-md p-2 text-left focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none">
                                            {section.label && <span className="font-heading text-base font-medium">{__(section.label)}</span>}
                                            {managed > 0 && <Badge variant="secondary">{__(':count managed', { count: managed })}</Badge>}
                                            <span className="ml-auto flex size-8 items-center justify-center rounded-md text-muted-foreground">
                                                <ChevronDown className="size-4 transition-transform group-data-[state=closed]/section:-rotate-90" />
                                            </span>
                                        </CollapsibleTrigger>
                                    ) : (
                                        <div className="flex items-center gap-2">
                                            {section.label && <CardTitle>{__(section.label)}</CardTitle>}
                                            {managed > 0 && <Badge variant="secondary">{__(':count managed', { count: managed })}</Badge>}
                                        </div>
                                    )}
                                    {section.description && <CardDescription>{__(section.description)}</CardDescription>}
                                </CardHeader>
                            );
                            const body = (
                                <CardContent>
                                    <FieldGroup
                                        className={cn(
                                            'grid items-start',
                                            gridColumns[section.columns],
                                            rows && 'gap-0 divide-y [&>div:first-child>div]:pt-0 [&>div:last-child>div]:pb-0',
                                        )}
                                    >
                                        {visible.map((field) => (
                                            <div key={field.name} className={columnSpan(field.column_span)}>
                                                <FormField
                                                    field={field}
                                                    value={state.data[field.name] ?? null}
                                                    error={errorFor(field.name)}
                                                    running={running}
                                                    context={state.data}
                                                    errors={errors}
                                                    onAction={requestAction}
                                                    onChange={(value, others) =>
                                                        state.setData((current) => ({
                                                            ...current,
                                                            [field.name]: value,
                                                            ...(effectsOf(field, value, current) as typeof current),
                                                            ...(others as typeof current),
                                                        }))
                                                    }
                                                />
                                            </div>
                                        ))}
                                    </FieldGroup>
                                </CardContent>
                            );
                            return section.collapsible ? (
                                <Collapsible key={section.label ?? index} defaultOpen className="group/section" asChild>
                                    <Card>
                                        {header}
                                        <CollapsibleContent>{body}</CollapsibleContent>
                                    </Card>
                                </Collapsible>
                            ) : (
                                <Card key={section.label ?? index}>
                                    {header}
                                    {body}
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
                <Button type="button" variant="outline" onClick={() => (onCancel ? onCancel() : window.history.back())}>
                    {__('Cancel')}
                </Button>
            </div>
            <AlertDialog open={confirming !== null} onOpenChange={(open) => !open && setConfirming(null)}>
                <AlertDialogContent>
                    <AlertDialogHeader>
                        <AlertDialogTitle>{__(confirming?.action.confirm?.title ?? '')}</AlertDialogTitle>
                        {confirming?.action.confirm?.description && (
                            <AlertDialogDescription>{__(confirming.action.confirm.description)}</AlertDialogDescription>
                        )}
                    </AlertDialogHeader>
                    <AlertDialogFooter>
                        <AlertDialogCancel>{__('Cancel')}</AlertDialogCancel>
                        <AlertDialogAction
                            onClick={() => {
                                if (confirming) {
                                    runAction(confirming.action, confirming.value, confirming.index);
                                }
                                setConfirming(null);
                            }}
                        >
                            {__(confirming?.action.confirm?.submit_label ?? 'Confirm')}
                        </AlertDialogAction>
                    </AlertDialogFooter>
                </AlertDialogContent>
            </AlertDialog>
        </form>
    );
}
