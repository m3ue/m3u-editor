import { router, useForm, usePage } from '@inertiajs/react';
import { Check, ChevronDown, ChevronLeft, ChevronRight } from 'lucide-react';
import { type FormEvent, useRef, useState } from 'react';
import { toast } from 'sonner';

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
import { Spinner } from '@/components/ui/spinner';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { __ } from '@/lib/i18n';
import { uploadErrors } from '@/lib/upload-errors';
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

/** A create form (posted) of several tabs walks through them as steps (Filament's `Wizard`). */
function isWizard(form: Form): boolean {
    return form.method === 'post' && form.tabs.length > 1;
}

/**
 * The wizard's steps: each one reached can be opened again, a later one only through Next,
 * which checks the step first.
 */
function Steps({
    tabs,
    current,
    reached,
    hasErrors,
    disabled,
    onSelect,
}: {
    tabs: FormTab[];
    current: number;
    reached: number;
    hasErrors: (tab: FormTab) => boolean;
    /** While Next checks a step, which moves on when it passes */
    disabled: boolean;
    onSelect: (name: string) => void;
}) {
    return (
        <div className="grid gap-2">
            <ol className="flex items-center gap-2 overflow-x-auto pb-1">
                {tabs.map((candidate, index) => {
                    const done = index < current;
                    const active = index === current;
                    const errored = hasErrors(candidate);
                    return (
                        <li key={candidate.name} className={cn('flex min-w-0 items-center gap-2', index < tabs.length - 1 && 'flex-1')}>
                            <button
                                type="button"
                                disabled={disabled || index > reached}
                                aria-current={active ? 'step' : undefined}
                                onClick={() => onSelect(candidate.name)}
                                className="group/step flex shrink-0 items-center gap-2 rounded-md p-1 text-left text-sm font-medium focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none disabled:cursor-default"
                            >
                                <span
                                    className={cn(
                                        'flex size-7 shrink-0 items-center justify-center rounded-full border text-xs tabular-nums transition-colors',
                                        active && 'border-primary bg-primary text-primary-foreground',
                                        done && !active && 'border-primary text-primary group-hover/step:bg-primary/10',
                                        !done && !active && 'text-muted-foreground',
                                        errored && 'border-destructive text-destructive',
                                        errored && active && 'bg-destructive text-white',
                                    )}
                                >
                                    {done && !errored ? <Check className="size-4" /> : index + 1}
                                </span>
                                <span className={cn('whitespace-nowrap', active ? 'text-foreground' : 'text-muted-foreground max-md:sr-only')}>
                                    {__(candidate.label)}
                                </span>
                                {errored && <span className="sr-only">{__('Has errors')}</span>}
                            </button>
                            {index < tabs.length - 1 && (
                                <span className={cn('h-px min-w-4 flex-1 bg-border', index < current && 'bg-primary')} aria-hidden />
                            )}
                        </li>
                    );
                })}
            </ol>
            <p className="text-xs text-muted-foreground md:sr-only">{__('Step :current of :total', { current: current + 1, total: tabs.length })}</p>
        </div>
    );
}

/**
 * A record's form page (`resource::Form`): tabs of sections of fields, kept in the URL's
 * `?tab=` (Filament's `persistTabInQueryString()`). A tab with an error is marked, and a save
 * that fails opens the first one. A create form of several tabs is a wizard instead: its tabs
 * are steps, with Back and Next, and Create on the last.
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
    const wizard = isWizard(form);
    const [tab, setTab] = useState(() => (embedded || wizard ? (form.tabs[0]?.name ?? '') : tabFromUrl(url, form.tabs)));
    const step = Math.max(
        0,
        form.tabs.findIndex((candidate) => candidate.name === tab),
    );
    const lastStep = step === form.tabs.length - 1;
    // The furthest step Next has reached, which the steps above can go back to
    const [reached, setReached] = useState(0);
    const formRef = useRef<HTMLFormElement>(null);
    const fields = form.tabs.flatMap(tabFields);
    // Its method and URL let a create wizard check a step before moving on (Precognition)
    const state = useForm<Record<string, FieldValue>>(
        form.method,
        form.url,
        Object.fromEntries(fields.filter((field) => !showsOnly.has(field.input.type)).map((field) => [field.name, initialValue(field, form.values)])),
    );
    const errors = state.errors as Record<string, string | undefined>;
    const [running, setRunning] = useState<string | null>(null);
    // A wizard step being checked before Next moves on
    const [checking, setChecking] = useState(false);
    /** A field's error, or the first of its items' (`urls.2`). */
    const errorFor = (name: string) => errors[name] ?? Object.entries(errors).find(([key, message]) => key.startsWith(`${name}.`) && message)?.[1];
    const hasErrors = (candidate: FormTab) => tabFields(candidate).some((field) => errorFor(field.name));

    const selectTab = (name: string) => {
        setTab(name);
        if (wizard) {
            // A long step leaves the page scrolled down: the next one starts at its steps
            if (formRef.current && formRef.current.getBoundingClientRect().top < 0) {
                formRef.current.scrollIntoView({ block: 'start' });
            }
            return;
        }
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

    const cancel = () => (onCancel ? onCancel() : window.history.back());

    const submit = (event: FormEvent) => {
        event.preventDefault();
        // A step before the last moves on once its fields pass: the browser has checked what it
        // can (the other steps aren't mounted), and the server checks every rule their input types
        // declare (Precognition), as Create would, without saving anything
        if (wizard && !lastStep) {
            const checked = tabFields(form.tabs[step]).filter((field) => !showsOnly.has(field.input.type) && isVisible(field, state.data));
            state.transform((data) => payload(fields, data));
            setChecking(true);
            // A check that ends without an answer (the server failed, or it timed out) says so,
            // rather than leaving Next doing nothing
            let answered = false;
            // A file goes along only to the step that picks it, not to every step after it
            const isFile = (value: unknown) => value instanceof File || (Array.isArray(value) && value.some((item) => item instanceof File));
            const precognitive = state.setValidationTimeout(0);
            const sendsFiles = checked.some((field) => isFile(state.data[field.name]));
            // Next is a click, not typing: it checks at once, not after Precognition's 1.5 second
            // debounce, which held a step clicked soon after the last
            (sendsFiles ? precognitive.validateFiles() : precognitive.withoutFileValidation()).validate({
                // Precognition's 5 seconds is too short for a slow server or a large file
                timeout: 30000,
                // A list's or repeater's errors come by path (`profiles.0.username`)
                only: checked.flatMap((field) => [field.name, `${field.name}.*`, `${field.name}.*.*`, `${field.name}.*.*.*`]),
                onPrecognitionSuccess: () => {
                    answered = true;
                    setReached((furthest) => Math.max(furthest, step + 1));
                    selectTab(form.tabs[step + 1].name);
                },
                onValidationError: () => {
                    answered = true;
                },
                onFinish: () => {
                    setChecking(false);
                    if (!answered) {
                        toast.error(__("This step couldn't be checked. Please try again."));
                    }
                },
            });
            return;
        }
        // A file goes as multipart, which browsers only POST: the method rides along as `_method`,
        // first, as the framework reads only the fields before a multipart body's first file
        const uploading = Object.values(state.data).some((value) => value instanceof File);
        state.transform((data) => ({
            ...(uploading && form.method !== 'post' ? { _method: form.method } : {}),
            ...payload(fields, data),
        }));
        state.submit(uploading ? 'post' : form.method, form.url, {
            preserveScroll: true,
            ...(uploading ? uploadErrors : {}),
            ...(embedded ? { preserveState: true, headers: { 'X-Slide-Over': '1' }, onSuccess: () => onSaved?.() } : {}),
            onError: (failed) => {
                const errored = form.tabs.filter((candidate) =>
                    tabFields(candidate).some((field) => Object.keys(failed).some((key) => key === field.name || key.startsWith(`${field.name}.`))),
                );
                if (errored.length > 0 && !errored.some((candidate) => candidate.name === tab)) {
                    if (wizard) {
                        setReached(form.tabs.length - 1);
                    }
                    selectTab(errored[0].name);
                }
            },
        });
    };

    return (
        <form ref={formRef} onSubmit={submit} className="grid scroll-mt-4 gap-4" data-save-shortcut>
            <Tabs value={tab} onValueChange={selectTab}>
                {wizard && <Steps tabs={form.tabs} current={step} reached={reached} hasErrors={hasErrors} disabled={checking} onSelect={selectTab} />}
                <TabsList className={cn('h-auto max-w-full flex-wrap self-center', (form.tabs.length < 2 || wizard) && 'hidden')}>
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
            {wizard ? (
                // Back (Cancel on the first step) on the left, Next (the submit on the last) on the right
                <div className="flex justify-between gap-2">
                    {step > 0 ? (
                        <Button type="button" variant="outline" disabled={checking} onClick={() => selectTab(form.tabs[step - 1].name)}>
                            <ChevronLeft />
                            {__('Back')}
                        </Button>
                    ) : (
                        <Button type="button" variant="outline" onClick={cancel}>
                            {__('Cancel')}
                        </Button>
                    )}
                    <Button type="submit" disabled={state.processing || checking}>
                        {lastStep ? (
                            <>
                                {state.processing && <Spinner />}
                                {__(form.submit_label)}
                            </>
                        ) : (
                            <>
                                {__('Next')}
                                {checking ? <Spinner /> : <ChevronRight />}
                            </>
                        )}
                    </Button>
                </div>
            ) : (
                <div className="flex justify-start gap-2">
                    <Button type="submit" disabled={state.processing}>
                        {state.processing && <Spinner />}
                        {__(form.submit_label)}
                    </Button>
                    <Button type="button" variant="outline" onClick={cancel}>
                        {__('Cancel')}
                    </Button>
                </div>
            )}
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
