import { SummaryCard } from '@/components/resource/summary-card';
import { Check, CircleCheck, CircleHelp, Copy, ExternalLink, Eye, EyeOff, Info, TriangleAlert, WandSparkles, X } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
    AlertDialogTrigger,
} from '@/components/ui/alert-dialog';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Field, FieldContent, FieldDescription, FieldError, FieldLabel, FieldLegend, FieldSet } from '@/components/ui/field';
import { DatePicker } from '@/components/date-picker';
import { Input } from '@/components/ui/input';
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput, InputGroupText } from '@/components/ui/input-group';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Spinner } from '@/components/ui/spinner';
import { Switch } from '@/components/ui/switch';
import { Textarea } from '@/components/ui/textarea';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { copyText } from '@/lib/clipboard';
import { FileUpload } from '@/components/file-upload';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Choice, type FieldAction, type Field as FieldDefinition, type Presence } from '@/wayfinder/pages';

import { CreateOptionButton } from './create-option';
import { CronHelper } from './cron-helper';
import { AssetPicker } from './asset-picker';
import { FieldActionButton } from './field-action-button';
import { icons } from './icons';
import { InfoPanel } from './info-panel';
import { ListInput } from './list-input';
import { MultiSelect } from './multi-select';
import { PreviewButton } from './preview-button';
import { RegexTesterPanel } from './regex-tester';
import { RepeaterInput, type RepeaterItem } from './repeater-input';
import { SearchSelect } from './search-select';
import { type Segment, SegmentedControl } from './segmented-control';
import { StreamPicker } from './stream-picker';
import { TableSelect } from './table-select';
import { TagsInput } from './tags-input';
import { TmdbSearch } from './tmdb-search';
import { useRemoteOptions } from './use-remote-options';

/** What a form holds for a field. */
export type FieldValue = string | boolean | string[] | RepeaterItem[] | File | null;

/** Inputs that only show something, and send nothing. */
export const showsOnly = new Set(['display', 'summary', 'image', 'callout', 'panel', 'actions', 'preview']);

/** A field's starting value: the row's, else the field's default. */
export function initialValue(field: FieldDefinition, values?: Record<string, unknown>): FieldValue {
    const value = values?.[field.name];
    if (value !== undefined && value !== null) {
        // A number edits as text
        return typeof value === 'number' ? String(value) : (value as FieldValue);
    }
    switch (field.input.type) {
        case 'cron':
        case 'buttons':
            return field.input.default ?? '';
        case 'setting':
            return '';
        case 'search_select':
        case 'table_select':
        case 'stream_picker':
            return [];
        case 'multi_select':
        case 'tags':
        case 'list':
            return field.input.default;
        case 'number':
            return field.input.default === null ? '' : String(field.input.default);
        case 'display':
        case 'summary':
        case 'image':
        case 'callout':
        case 'panel':
        case 'actions':
        case 'preview':
            return null;
        case 'repeater':
            return [];
        case 'toggle':
            return field.input.default;
        case 'checkboxes':
            return field.input.default;
        case 'hidden':
            return field.input.default as FieldValue;
        case 'file':
        case 'tmdb_search':
            return null;
        case 'password':
            return '';
        default:
            return field.input.default ?? '';
    }
}

/**
 * Whether a field (or section, or action) shows: while every field it follows holds its value,
 * unless every one of its `hidden_when` values is held.
 */
export function isVisible(
    field: Pick<FieldDefinition, 'visible_when'> & { hidden_when?: FieldDefinition['hidden_when'] },
    data: Record<string, unknown>,
): boolean {
    const holds = (condition: { field: string; value: unknown }) => conditionHolds(condition, data);
    const hidden = field.hidden_when !== undefined && field.hidden_when.length > 0 && field.hidden_when.every(holds);
    return field.visible_when.every(holds) && !hidden;
}

/**
 * Whether a field holds a condition's value. A list of values holds while the field holds any
 * of them, and a field holding a list (a multiple pick) holds a value it includes (Filament's
 * `in_array()` either way).
 */
function conditionHolds(condition: { field: string; value: unknown }, data: Record<string, unknown>): boolean {
    const current = data[condition.field];
    const wanted = Array.isArray(condition.value) ? condition.value : [condition.value];
    return Array.isArray(current) ? wanted.some((value) => current.includes(value)) : wanted.includes(current);
}

/** Empty as the server's presence rules see it: missing, null, blank text or an empty list. */
function isBlank(value: unknown): boolean {
    return (
        value === null || value === undefined || (typeof value === 'string' && value.trim() === '') || (Array.isArray(value) && value.length === 0)
    );
}

/** A submitted value against a rule's parameter, loosely, as Laravel compares them (`true` is `"1"`). */
function sameValue(submitted: unknown, wanted: unknown): boolean {
    const text = (value: unknown) => (value === true ? '1' : value === false ? '0' : String(value ?? ''));
    return text(submitted) === text(wanted);
}

const accepted = ['1', 'yes', 'on', 'true'];
const declined = ['0', 'no', 'off', 'false'];

/** Whether one of a field's presence rules (`required_if` and the rest) holds in `data`. */
function presenceHolds(presence: Presence, data: Record<string, unknown>): boolean {
    const [first, second] = presence.parameters;
    const fields = presence.parameters as string[];
    const matches = () => (second as unknown[]).some((value) => sameValue(data[first as string], value));
    const flag = () => String(data[first as string] === true ? '1' : (data[first as string] ?? '')).toLowerCase();
    switch (presence.rule) {
        case 'required_if':
            return matches();
        case 'required_unless':
            return !matches();
        case 'required_with':
            return fields.some((name) => !isBlank(data[name]));
        case 'required_with_all':
            return fields.every((name) => !isBlank(data[name]));
        case 'required_without':
            return fields.some((name) => isBlank(data[name]));
        case 'required_without_all':
            return fields.every((name) => isBlank(data[name]));
        case 'required_if_accepted':
            return accepted.includes(flag());
        case 'required_if_declined':
            return declined.includes(flag()) || data[first as string] === false;
        default:
            return false;
    }
}

/**
 * Whether a field is required now, as its input type declares it (`Form::rules_from`): always,
 * or while one of its presence rules holds in `data`.
 */
export function isRequired(field: FieldDefinition, data: Record<string, unknown>): boolean {
    return field.required || field.presence.some((presence) => presenceHolds(presence, data));
}

/** The first variant whose fields all hold their values. */
function variantFor<T extends { when: { field: string; value: unknown }[] }>(variants: T[], data: Record<string, unknown>): T | undefined {
    return variants.find((variant) => variant.when.every((condition) => conditionHolds(condition, data)));
}

/** A select's options: those of the first variant that holds, else its own. */
export function optionsFor(field: FieldDefinition, own: Choice[], data: Record<string, unknown>): Choice[] {
    return variantFor(field.option_variants, data)?.options ?? own;
}

/** What a field's change sets on the other fields (its `effects` that hold, in order). */
export function effectsOf(field: FieldDefinition, value: unknown, current: Record<string, unknown> = {}): Record<string, unknown> {
    const set: Record<string, unknown> = {};
    for (const effect of field.effects) {
        if (effect.when !== null && effect.when !== value) {
            continue;
        }
        for (const [name, next] of Object.entries(effect.set)) {
            // A default the user edited stays
            const now = current[name];
            const untouched =
                now === undefined ||
                now === null ||
                (typeof now === 'string' && now.trim() === '') ||
                field.effects.some((other) => other.set[name] === now);
            if (!effect.keeps_edits || untouched) {
                set[name] = next;
            }
        }
    }
    return set;
}

/** A number field's text as a number (or null when empty). */
/** The HTML input type of a text-like field. */
function inputType(type: string): string {
    return type === 'email' ? type : 'text';
}

function asNumber(value: unknown): unknown {
    if (typeof value === 'number') {
        return value;
    }
    return typeof value === 'string' && value.trim() !== '' ? Number(value) : null;
}

/**
 * What a form sends: its fields that show (Filament leaves hidden fields out of its data),
 * numbers as numbers, a file only when one is picked, and no display text.
 */
export function payload(fields: FieldDefinition[], data: Record<string, unknown>): Record<string, unknown> {
    const sent: Record<string, unknown> = {};
    const byName = new Map(fields.map((field) => [field.name, field]));
    for (const [name, value] of Object.entries(data)) {
        const field = byName.get(name);
        if (field && (!isVisible(field, data) || showsOnly.has(field.input.type))) {
            continue;
        }
        // No file picked: the stored one stays, unless it was removed
        if (field?.input.type === 'file' && !(value instanceof File)) {
            if (field.input.preview !== null && value === '') {
                sent[`remove_${name}`] = true;
            }
            continue;
        }
        if (field?.input.type === 'number') {
            sent[name] = asNumber(value);
        } else if (field?.input.type === 'repeater' && Array.isArray(value)) {
            // Each card's numbers as numbers
            const numbers = new Set(field.input.fields.filter((item) => item.input.type === 'number').map((item) => item.name));
            sent[name] = (value as RepeaterItem[]).map((item) =>
                Object.fromEntries(Object.entries(item).map(([key, entry]) => [key, numbers.has(key) ? asNumber(entry) : entry])),
            );
        } else {
            sent[name] = value;
        }
    }
    return sent;
}

/** `Str::password(16)`: letters, numbers and symbols, from the browser's secure random source. */
function generatePassword(length = 16): string {
    const letters = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ';
    const numbers = '0123456789';
    const symbols = '~!#$%^&*()-_.,<>?/\\{}[]|:;';
    const pick = (set: string, count: number) => Array.from(crypto.getRandomValues(new Uint32Array(count)), (n) => set[n % set.length]);
    // One of each kind, then any, shuffled
    const chars = [...pick(letters, 1), ...pick(numbers, 1), ...pick(symbols, 1), ...pick(letters + numbers + symbols, length - 3)];
    const order = crypto.getRandomValues(new Uint32Array(chars.length));
    return chars
        .map((char, index) => [order[index], char] as const)
        .sort(([a], [b]) => a - b)
        .map(([, char]) => char)
        .join('');
}

/**
 * `PasswordGeneratorService::generate()`: lowercase letters and numbers, so the password fits
 * in a stream URL. Ten characters, at least two of each kind and three of one.
 */
function generateUrlSafePassword(length = 10): string {
    const letters = 'abcdefghijklmnopqrstuvwxyz';
    const numbers = '0123456789';
    const random = (max: number) => crypto.getRandomValues(new Uint32Array(1))[0] % max;
    const pick = (set: string) => set[random(set.length)];
    const chars = [pick(letters), pick(letters), pick(numbers), pick(numbers)];
    chars.push(random(2) === 0 ? pick(letters) : pick(numbers));
    while (chars.length < length) {
        chars.push(pick(letters + numbers));
    }
    // Fisher-Yates, as `random_int()` shuffles it
    for (let index = chars.length - 1; index > 0; index--) {
        const swap = random(index + 1);
        [chars[index], chars[swap]] = [chars[swap], chars[index]];
    }
    return chars.join('');
}

/** The options, then those made since the page loaded that it doesn't have yet. */
function withCreated(options: Choice[], created: Choice[]): Choice[] {
    return created.length === 0 ? options : [...options, ...created.filter((option) => !options.some((known) => known.value === option.value))];
}

/** One field of an action's form, as `resource::Field` describes it. */
export function FormField({
    field,
    value,
    error,
    context,
    errors,
    running,
    onAction,
    onChange,
}: {
    field: FieldDefinition;
    value: FieldValue;
    error?: string;
    /** The whole form's values, which a repeater's cards may follow. */
    context?: Record<string, unknown>;
    /** The form's errors by path, for a repeater's cards. */
    errors?: Record<string, string | undefined>;
    /** The action running, `name` (or `name:index` for a list item's). */
    running?: string | null;
    /** Runs one of the field's actions, a list item's with the item. */
    onAction?: (action: FieldAction, value?: unknown, index?: number) => void;
    /** Its new value, and any other fields (of its own repeater card, in a repeater) set with it. */
    onChange: (value: FieldValue, others?: Record<string, unknown>) => void;
}) {
    const [revealed, setRevealed] = useState(false);
    const id = `field-${field.name}`;
    const remoteOptions = useRemoteOptions(field, context ?? {});
    /** Options made with its "Create" button, until the page reloads with them. */
    const [created, setCreated] = useState<Choice[]>([]);
    // The first label (and placeholder) whose field holds its value, else the field's own
    const label = __(variantFor(field.label_variants, context ?? {})?.label ?? field.label);
    const placeholderText = variantFor(field.placeholder_variants, context ?? {})?.label ?? field.placeholder;
    const info = field.info && (
        <Tooltip>
            <TooltipTrigger asChild>
                <CircleHelp className="size-4 text-muted-foreground" aria-label={__(field.info)} />
            </TooltipTrigger>
            <TooltipContent className="max-w-xs">{__(field.info)}</TooltipContent>
        </Tooltip>
    );
    const clear = (field.input.type === 'multi_select' || field.input.type === 'table_select') && field.input.clearable && (
        <AlertDialog>
            <AlertDialogTrigger asChild>
                <Button type="button" variant="link" size="xs" className="h-auto px-0 text-destructive">
                    <X />
                    {__('Clear all')}
                </Button>
            </AlertDialogTrigger>
            <AlertDialogContent>
                <AlertDialogHeader>
                    <AlertDialogTitle>{__('Clear selection')}</AlertDialogTitle>
                    <AlertDialogDescription>{__(field.input.clearable)}</AlertDialogDescription>
                </AlertDialogHeader>
                <AlertDialogFooter>
                    <AlertDialogCancel>{__('Cancel')}</AlertDialogCancel>
                    <AlertDialogAction variant="destructive" onClick={() => onChange([])}>
                        {__('Clear')}
                    </AlertDialogAction>
                </AlertDialogFooter>
            </AlertDialogContent>
        </AlertDialog>
    );
    const hint = field.hint && (
        <Tooltip>
            <TooltipTrigger asChild>
                <TriangleAlert className="size-4 text-amber-500" aria-label={__(field.hint)} />
            </TooltipTrigger>
            <TooltipContent className="max-w-xs">{__(field.hint)}</TooltipContent>
        </Tooltip>
    );
    const note = field.note && <span className="text-xs text-muted-foreground">{__(field.note)}</span>;
    const helper = field.input.type === 'cron' && (
        <CronHelper value={typeof value === 'string' ? value : ''} presets={field.input.presets} onApply={(expression) => onChange(expression)} />
    );
    const link = field.link && (
        <a
            href={field.link.url}
            target="_blank"
            rel="noreferrer"
            className="inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline"
        >
            {__(field.link.label)}
            <ExternalLink className="size-3" />
        </a>
    );
    const tester = field.regex_tester && isVisible(field.regex_tester, context ?? {}) ? field.regex_tester : null;
    const testerPanel = (inline: boolean) =>
        tester && (
            <RegexTesterPanel
                tester={tester}
                pattern={typeof value === 'string' ? value : ''}
                context={context ?? {}}
                inline={inline}
                onApply={(pattern, replacement) => onChange(pattern, tester.replacement_field ? { [tester.replacement_field]: replacement } : {})}
            />
        );
    const inlineTester = field.input.type === 'text' && testerPanel(true);
    const labelTester = field.input.type !== 'text' && testerPanel(false);
    const creator = field.create_option && (
        <CreateOptionButton
            create={field.create_option}
            context={context ?? {}}
            onCreated={(option) => {
                setCreated((current) => [...current, option]);
                // A multi-select adds it to its picks, a select picks it
                onChange(field.input.type === 'multi_select' ? [...(Array.isArray(value) ? (value as string[]) : []), option.value] : option.value);
            }}
        />
    );
    const labelRow =
        hint || info || note || helper || clear || link || labelTester || creator ? (
            <div className="flex items-center justify-between gap-2">
                <FieldLabel htmlFor={id}>{label}</FieldLabel>
                <div className="flex items-center gap-1">
                    {note}
                    {info}
                    {hint}
                    {link}
                    {creator}
                    {clear}
                    {helper}
                    {labelTester}
                </div>
            </div>
        ) : (
            <FieldLabel htmlFor={id}>{label}</FieldLabel>
        );
    const placeholder = placeholderText ? __(placeholderText) : undefined;
    const helpText = variantFor(field.help_variants, context ?? {})?.label ?? field.help;
    const help = helpText && <FieldDescription>{__(helpText)}</FieldDescription>;
    const locked =
        field.disabled ||
        (field.disabled_when.length > 0 && field.disabled_when.every((condition) => (context ?? {})[condition.field] === condition.value));
    const invalid = error && <FieldError>{error}</FieldError>;
    const text = typeof value === 'string' ? value : '';
    const required = isRequired(field, context ?? {});

    if (field.input.type === 'toggle') {
        return (
            <Field orientation="horizontal" data-invalid={!!error}>
                <Switch id={id} checked={value === true} disabled={locked} onCheckedChange={(checked) => onChange(checked)} />
                <FieldContent>
                    {info || hint || link ? (
                        <div className="flex items-center gap-1.5">
                            <FieldLabel htmlFor={id}>{label}</FieldLabel>
                            {info}
                            {hint}
                            {link}
                        </div>
                    ) : (
                        <FieldLabel htmlFor={id}>{label}</FieldLabel>
                    )}
                    {help}
                    {invalid}
                </FieldContent>
            </Field>
        );
    }

    if (field.input.type === 'setting') {
        const input = field.input;
        const mode = text;
        const managed = mode !== '';
        const current = (context ?? {})[input.value_field];
        const valueError = errors?.[input.value_field];
        // A radio needs a value of its own for "not managed", which the form holds as ""
        const UNMANAGED = '__unmanaged';
        const segments: Segment[] = [
            { value: UNMANAGED, label: __(input.unmanaged) },
            ...input.modes.map((option) => ({
                value: option.value,
                label: __(option.label),
                description: option.description ? __(option.description) : null,
                emphasis: true,
            })),
        ];
        // Becoming managed starts from the app's default; switching between modes keeps the value
        const pick = (picked: string) => {
            const next = picked === UNMANAGED ? '' : picked;
            if (next !== mode) {
                onChange(next, !managed && next !== '' ? { [input.value_field]: input.default_value } : undefined);
            }
        };
        const setValue = (next: unknown) => onChange(mode, { [input.value_field]: next });
        return (
            <div data-invalid={!!(error || valueError)} className="grid gap-3 py-4 md:grid-cols-[minmax(0,1fr)_20rem] md:items-center md:gap-8">
                <div className="min-w-0 space-y-0.5">
                    <p id={`${id}-label`} className="text-sm font-medium">
                        {label}
                    </p>
                    {field.help && <p className="text-xs text-muted-foreground">{__(field.help)}</p>}
                    {field.note && <p className="text-xs text-muted-foreground">{__(field.note)}</p>}
                    {(error || valueError) && <FieldError>{error ?? valueError}</FieldError>}
                </div>
                <div className="grid gap-2">
                    <SegmentedControl value={managed ? mode : UNMANAGED} segments={segments} onValueChange={pick} aria-labelledby={`${id}-label`} />
                    {managed &&
                        (input.options.length === 0 ? (
                            <label className="flex h-9 cursor-pointer items-center justify-between rounded-md border px-3 text-sm">
                                <span className="text-muted-foreground">{__(current === true ? 'On' : 'Off')}</span>
                                <Switch checked={current === true} onCheckedChange={(on) => setValue(on)} aria-label={__('Value')} />
                            </label>
                        ) : (
                            <Select value={current === null || current === undefined ? '' : String(current)} onValueChange={setValue}>
                                <SelectTrigger className="w-full" aria-label={__('Value')}>
                                    <SelectValue placeholder={__('Select an option')} />
                                </SelectTrigger>
                                <SelectContent>
                                    {input.options.map((option) => (
                                        <SelectItem key={option.value} value={option.value}>
                                            {__(option.label)}
                                        </SelectItem>
                                    ))}
                                </SelectContent>
                            </Select>
                        ))}
                </div>
            </div>
        );
    }

    if (field.input.type === 'hidden') {
        return null;
    }

    if (field.input.type === 'checkboxes') {
        const checked = Array.isArray(value) ? (value as string[]) : [];
        const toggle = (option: string, on: boolean) => onChange(on ? [...checked, option] : checked.filter((item) => item !== option));
        const source = field.input.options_field ? (context ?? {})[field.input.options_field] : undefined;
        const options = field.input.options_field
            ? Array.isArray(source)
                ? (source as Choice[])
                : []
            : (remoteOptions ?? optionsFor(field, field.input.options, context ?? {}));
        const values = options.map((option) => option.value);
        const allChecked = values.every((option) => checked.includes(option));

        return (
            <FieldSet data-invalid={!!error}>
                <div className="flex items-center justify-between gap-2">
                    <FieldLegend variant="label" className="mb-0">
                        {label}
                    </FieldLegend>
                    {field.input.bulk_toggleable && (
                        <Button type="button" variant="link" size="xs" className="h-auto px-0" onClick={() => onChange(allChecked ? [] : values)}>
                            {allChecked ? __('Deselect all') : __('Select all')}
                        </Button>
                    )}
                </div>
                {help}
                <div className="grid gap-3 sm:grid-cols-2">
                    {options.map((option) => (
                        <Field key={option.value} orientation="horizontal">
                            <Checkbox
                                id={`${id}-${option.value}`}
                                checked={checked.includes(option.value)}
                                onCheckedChange={(on) => toggle(option.value, on === true)}
                            />
                            <FieldContent>
                                <FieldLabel htmlFor={`${id}-${option.value}`}>{__(option.label)}</FieldLabel>
                                {option.description && <FieldDescription>{__(option.description)}</FieldDescription>}
                            </FieldContent>
                        </Field>
                    ))}
                </div>
                {invalid}
            </FieldSet>
        );
    }

    if (field.input.type === 'buttons') {
        const picked = field.input.options.find((option) => option.value === value);
        const description = picked?.description ?? field.help;
        return (
            <Field data-invalid={!!error}>
                {labelRow}
                <div id={id} role="radiogroup" aria-label={label} className="flex flex-wrap">
                    {field.input.options.map((option, index, options) => {
                        const Icon = option.icon ? icons[option.icon] : null;
                        const selected = option.value === value;
                        return (
                            <Button
                                key={option.value}
                                type="button"
                                role="radio"
                                aria-checked={selected}
                                variant={selected ? 'default' : 'outline'}
                                size="sm"
                                className={cn(
                                    'rounded-none first:rounded-l-md last:rounded-r-md',
                                    index > 0 && 'border-l-0',
                                    index < options.length - 1 && selected && 'border-r-0',
                                )}
                                onClick={() => onChange(option.value)}
                            >
                                {Icon && <Icon />}
                                {__(option.label)}
                            </Button>
                        );
                    })}
                </div>
                {description && <FieldDescription>{__(description)}</FieldDescription>}
                {invalid}
            </Field>
        );
    }

    if (field.input.type === 'multi_select') {
        return (
            <Field data-invalid={!!error}>
                {labelRow}
                <MultiSelect
                    id={id}
                    options={withCreated(remoteOptions ?? optionsFor(field, field.input.options, context ?? {}), created)}
                    value={Array.isArray(value) ? (value as string[]) : []}
                    placeholder={placeholder}
                    reorderable={field.input.reorderable}
                    onChange={onChange}
                />
                {help}
                {invalid}
            </Field>
        );
    }

    if (field.input.type === 'search_select') {
        const scope = context ?? {};
        return (
            <Field data-invalid={!!error}>
                {labelRow}
                <SearchSelect
                    id={id}
                    url={field.input.url}
                    params={Object.fromEntries(field.input.sends.map((name) => [name, scope[name]]))}
                    labels={field.input.labels}
                    single={field.input.single}
                    post={field.input.post}
                    reorderable={field.input.reorderable}
                    value={Array.isArray(value) ? (value as string[]) : []}
                    placeholder={placeholder}
                    onChange={onChange}
                />
                {help}
                {invalid}
            </Field>
        );
    }

    if (field.input.type === 'table_select') {
        return (
            <Field data-invalid={!!error}>
                {labelRow}
                <TableSelect
                    id={id}
                    url={field.input.url}
                    columns={field.input.columns}
                    labels={field.input.labels}
                    button={field.input.button}
                    heading={field.input.heading}
                    value={Array.isArray(value) ? (value as string[]) : []}
                    onChange={onChange}
                />
                {help}
                {invalid}
            </Field>
        );
    }

    if (field.input.type === 'tags') {
        return (
            <Field data-invalid={!!error}>
                {labelRow}
                <TagsInput
                    id={id}
                    value={Array.isArray(value) ? (value as string[]) : []}
                    suggestions={field.input.suggestions}
                    placeholder={placeholder}
                    onChange={onChange}
                />
                {help}
                {invalid}
            </Field>
        );
    }

    if (field.input.type === 'list') {
        return (
            <Field data-invalid={!!error}>
                {labelRow}
                <ListInput
                    id={id}
                    value={Array.isArray(value) ? (value as string[]) : []}
                    placeholder={placeholder}
                    maxItems={field.input.max_items}
                    addLabel={field.input.add_label}
                    itemAction={field.input.item_action}
                    running={running}
                    onAction={onAction}
                    onChange={onChange}
                />
                {help}
                {invalid}
            </Field>
        );
    }

    if (field.input.type === 'summary') {
        return <SummaryCard {...field.input} />;
    }

    if (field.input.type === 'panel') {
        return (
            <InfoPanel
                icon={field.input.icon}
                value={field.input.value}
                help={field.help}
                actions={field.actions.filter((action) => isVisible(action, context ?? {}))}
                running={running}
                onAction={onAction}
            />
        );
    }

    if (field.input.type === 'callout') {
        const tone = field.input.tone;
        const variant = tone === 'danger' ? 'destructive' : tone === 'info' || tone === 'success' || tone === 'warning' ? tone : 'default';
        const Icon = tone === 'warning' || tone === 'danger' ? TriangleAlert : tone === 'success' ? CircleCheck : Info;
        return (
            <Alert variant={variant}>
                <Icon />
                {field.input.title && <AlertTitle>{__(field.input.title)}</AlertTitle>}
                <AlertDescription className="whitespace-pre-line">
                    {__(field.input.description)}
                    {field.input.code && (
                        <pre className="mt-2 w-full overflow-x-auto rounded-md bg-muted p-3 font-mono text-xs whitespace-pre text-foreground">
                            <code>{field.input.code}</code>
                        </pre>
                    )}
                </AlertDescription>
            </Alert>
        );
    }

    if (field.input.type === 'preview') {
        return (
            <PreviewButton
                label={field.label}
                tooltip={field.input.tooltip}
                url={field.input.url}
                sends={field.input.sends}
                post={field.input.post}
                context={context ?? {}}
            />
        );
    }
    if (field.input.type === 'actions') {
        return (
            <div className="flex h-full flex-wrap items-end gap-2">
                {field.input.actions
                    .filter((action) => isVisible(action, context ?? {}))
                    .map((action) => {
                        const Icon = action.icon ? icons[action.icon] : null;
                        const busy = running === action.name;
                        if (action.link) {
                            return (
                                <Button key={action.name} type="button" variant="outline" asChild>
                                    <a
                                        href={action.url}
                                        target={action.new_tab ? '_blank' : undefined}
                                        rel={action.new_tab ? 'noreferrer' : undefined}
                                    >
                                        {Icon && <Icon />}
                                        {__(action.label)}
                                    </a>
                                </Button>
                            );
                        }
                        return (
                            <Button
                                key={action.name}
                                type="button"
                                variant="outline"
                                title={action.tooltip ? __(action.tooltip) : undefined}
                                disabled={busy || !onAction}
                                onClick={() => onAction?.(action)}
                            >
                                {busy ? <Spinner /> : Icon && <Icon />}
                                {__(action.label)}
                            </Button>
                        );
                    })}
            </div>
        );
    }

    if (field.input.type === 'repeater') {
        return (
            <Field data-invalid={!!error}>
                {/* A repeater that's its section's only field may go unlabeled */}
                {field.label && <FieldLabel>{label}</FieldLabel>}
                {help}
                <RepeaterInput
                    id={id}
                    name={field.name}
                    value={Array.isArray(value) ? (value as RepeaterItem[]) : []}
                    fields={field.input.fields}
                    columns={field.input.columns}
                    addLabel={field.input.add_label}
                    itemLabel={field.input.item_label}
                    newItemLabel={field.input.new_item_label}
                    itemDefaults={field.input.item_defaults}
                    itemAction={field.input.item_action}
                    reorderable={field.input.reorderable}
                    itemLabelJoined={field.input.item_label_joined}
                    disabledBy={field.input.disabled_by}
                    fixed={field.input.fixed}
                    addable={isVisible({ visible_when: field.input.addable_when }, context ?? {})}
                    keptWhen={field.input.kept_when}
                    headerFields={field.input.header_fields}
                    collapsedByDefault={field.input.collapsed}
                    context={context ?? {}}
                    errors={errors ?? {}}
                    running={running}
                    onAction={onAction}
                    onChange={onChange}
                />
            </Field>
        );
    }

    if (field.input.type === 'image') {
        return (
            <Field>
                <FieldLabel>{label}</FieldLabel>
                {field.input.url ? (
                    <img src={field.input.url} alt={label} className="max-h-80 w-auto self-start rounded-lg border bg-background object-contain" />
                ) : (
                    <p className="rounded-lg border border-dashed p-6 text-sm text-muted-foreground">{__(field.input.empty)}</p>
                )}
                {help}
            </Field>
        );
    }

    if (field.input.type === 'display') {
        return (
            <Field>
                <FieldLabel>{label}</FieldLabel>
                <p className="text-sm text-muted-foreground">{field.input.content}</p>
                {help}
            </Field>
        );
    }

    return (
        <Field data-invalid={!!error}>
            {labelRow}
            {field.input.type === 'select' && (
                <div className="flex items-center gap-1">
                    <Select value={text} onValueChange={onChange} required={required}>
                        <SelectTrigger id={id} className="w-full">
                            <SelectValue placeholder={placeholder ?? __('Select an option')} />
                        </SelectTrigger>
                        <SelectContent>
                            {selectOptions(
                                field.input.options_field,
                                context,
                                withCreated(remoteOptions ?? optionsFor(field, field.input.options, context ?? {}), created),
                            ).map((option) => (
                                <SelectItem key={option.value} value={option.value}>
                                    {__(option.label)}
                                </SelectItem>
                            ))}
                        </SelectContent>
                    </Select>
                    {/* An optional select can go back to none (its placeholder) */}
                    {!required && text !== '' && (
                        <Button type="button" variant="ghost" size="icon-sm" aria-label={__('Clear')} onClick={() => onChange('')}>
                            <X />
                        </Button>
                    )}
                </div>
            )}
            {field.input.type === 'file' && field.input.preview !== null && (
                <FilePreview value={value} fallback={field.input.preview} onRemove={() => onChange('')} />
            )}
            {field.input.type === 'stream_picker' && <StreamPicker url={field.input.url} onChange={onChange} />}
            {field.input.type === 'tmdb_search' && <TmdbSearch kind={field.input.kind} url={field.input.url} value={value} onChange={onChange} />}
            {field.input.type === 'file' && (
                <FileUpload
                    id={id}
                    accept={field.input.accept}
                    maxMegabytes={field.input.max_megabytes}
                    required={required}
                    value={value}
                    onChange={onChange}
                />
            )}
            {(field.input.type === 'date' || field.input.type === 'datetime') && (
                <DatePicker
                    id={id}
                    value={text}
                    time={field.input.type === 'datetime'}
                    clearable={!required && !locked}
                    disabled={locked}
                    placeholder={placeholder}
                    onChange={onChange}
                />
            )}
            {(field.input.type === 'text' || field.input.type === 'email' || field.input.type === 'cron') &&
                (field.suffix || field.copyable || field.asset_picker || (onAction && field.actions.length > 0) || inlineTester ? (
                    <InputGroup>
                        <InputGroupInput
                            id={id}
                            type={inputType(field.input.type)}
                            value={text}
                            placeholder={placeholder}
                            required={required}
                            readOnly={locked}
                            onChange={(event) => onChange(event.target.value)}
                        />
                        <InputGroupAddon align="inline-end">
                            {field.suffix && <InputGroupText>{field.suffix}</InputGroupText>}
                            {field.copyable && text !== '' && <CopyButton text={text} />}
                            {field.asset_picker && !locked && <AssetPicker picker={field.asset_picker} onPick={onChange} />}
                            {onAction &&
                                field.actions.map((action) => (
                                    <FieldActionButton
                                        key={action.name}
                                        action={action}
                                        running={running === action.name}
                                        onRun={() => onAction(action)}
                                    />
                                ))}
                            {inlineTester}
                        </InputGroupAddon>
                    </InputGroup>
                ) : (
                    <Input
                        id={id}
                        type={inputType(field.input.type)}
                        value={text}
                        placeholder={placeholder}
                        required={required}
                        readOnly={locked}
                        onChange={(event) => onChange(event.target.value)}
                    />
                ))}
            {field.input.type === 'number' && (
                <Input
                    id={id}
                    type="number"
                    inputMode={field.input.step !== null && field.input.step < 1 ? 'decimal' : 'numeric'}
                    step={field.input.step ?? 1}
                    min={field.input.min ?? undefined}
                    max={field.input.max ?? undefined}
                    value={text}
                    placeholder={placeholder}
                    required={required}
                    onChange={(event) => onChange(event.target.value)}
                />
            )}
            {field.input.type === 'textarea' && (
                <Textarea id={id} value={text} required={required} onChange={(event) => onChange(event.target.value)} />
            )}
            {field.input.type === 'password' && (
                <InputGroup>
                    <InputGroupInput
                        id={id}
                        type={revealed ? 'text' : 'password'}
                        autoComplete="new-password"
                        value={text}
                        required={required}
                        onChange={(event) => onChange(event.target.value)}
                    />
                    <InputGroupAddon align="inline-end">
                        <InputGroupButton
                            size="icon-xs"
                            aria-label={revealed ? __('Hide password') : __('Show password')}
                            onClick={() => setRevealed(!revealed)}
                        >
                            {revealed ? <EyeOff /> : <Eye />}
                        </InputGroupButton>
                        {field.input.generate && (
                            <InputGroupButton
                                size="icon-xs"
                                aria-label={__('Generate password')}
                                onClick={() => {
                                    onChange(
                                        field.input.type === 'password' && field.input.url_safe ? generateUrlSafePassword() : generatePassword(),
                                    );
                                    setRevealed(true);
                                }}
                            >
                                <WandSparkles />
                            </InputGroupButton>
                        )}
                    </InputGroupAddon>
                </InputGroup>
            )}
            {help}
            {invalid}
        </Field>
    );
}

/**
 * A file field's image: the picked file, else the stored one (with a button that removes it),
 * else the default.
 */
function FilePreview({ value, fallback, onRemove }: { value: FieldValue; fallback: string; onRemove: () => void }) {
    const picked = useMemo(() => (value instanceof File ? URL.createObjectURL(value) : null), [value]);
    useEffect(() => () => (picked ? URL.revokeObjectURL(picked) : undefined), [picked]);
    const stored = typeof value === 'string' && value !== '' ? value : null;
    const source = picked ?? stored ?? fallback;

    return (
        <div className="flex items-start gap-2">
            <a href={source} target="_blank" rel="noreferrer" className="shrink-0">
                <img src={source} alt="" className="h-20 max-w-40 rounded-md border bg-muted object-contain" />
            </a>
            {stored && !picked && (
                <Button type="button" variant="ghost" size="icon-sm" aria-label={__('Remove')} onClick={onRemove}>
                    <X />
                </Button>
            )}
        </div>
    );
}

/** A button that copies a field's value (the `copy-to-clipboard` hint). */
export function CopyButton({ text }: { text: string }) {
    const [copied, setCopied] = useState(false);
    useEffect(() => {
        if (!copied) return;
        const timer = window.setTimeout(() => setCopied(false), 1500);
        return () => window.clearTimeout(timer);
    }, [copied]);

    return (
        <Button type="button" variant="ghost" size="icon-xs" aria-label={__('Copy')} onClick={() => void copyText(text).then(setCopied)}>
            {copied ? <Check /> : <Copy />}
        </Button>
    );
}

/** A select's options: another field's list of choices once it holds some, else its own. */
function selectOptions(optionsField: string | null, context: Record<string, unknown> | undefined, own: Choice[]): Choice[] {
    const source = optionsField ? (context ?? {})[optionsField] : undefined;
    return Array.isArray(source) && source.length > 0 ? (source as Choice[]) : own;
}
