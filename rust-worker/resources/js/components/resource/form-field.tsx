import { Eye, EyeOff, WandSparkles } from 'lucide-react';
import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
    Field,
    FieldContent,
    FieldDescription,
    FieldError,
    FieldLabel,
    FieldLegend,
    FieldSet,
} from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from '@/components/ui/input-group';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Switch } from '@/components/ui/switch';
import { Textarea } from '@/components/ui/textarea';
import { __ } from '@/lib/i18n';
import { type Field as FieldDefinition } from '@/wayfinder/pages';

/** What a form holds for a field. */
export type FieldValue = string | boolean | string[] | File | null;

/** A field's starting value: the row's, else the field's default. */
export function initialValue(field: FieldDefinition, values?: Record<string, unknown>): FieldValue {
    const value = values?.[field.name];
    if (value !== undefined && value !== null) {
        return value as FieldValue;
    }
    switch (field.input.type) {
        case 'toggle':
            return field.input.default;
        case 'checkboxes':
            return field.input.default;
        case 'file':
            return null;
        case 'password':
            return '';
        default:
            return field.input.default ?? '';
    }
}

/** Whether a field shows: always, or while the toggle it follows is on. */
export function isVisible(field: FieldDefinition, data: Record<string, unknown>): boolean {
    return field.visible_when === null || data[field.visible_when] === true;
}

/** `Str::password(16)`: letters, numbers and symbols, from the browser's secure random source. */
function generatePassword(length = 16): string {
    const letters = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ';
    const numbers = '0123456789';
    const symbols = '~!#$%^&*()-_.,<>?/\\{}[]|:;';
    const pick = (set: string, count: number) =>
        Array.from(crypto.getRandomValues(new Uint32Array(count)), (n) => set[n % set.length]);
    // One of each kind, then any, shuffled
    const chars = [
        ...pick(letters, 1),
        ...pick(numbers, 1),
        ...pick(symbols, 1),
        ...pick(letters + numbers + symbols, length - 3),
    ];
    const order = crypto.getRandomValues(new Uint32Array(chars.length));
    return chars
        .map((char, index) => [order[index], char] as const)
        .sort(([a], [b]) => a - b)
        .map(([, char]) => char)
        .join('');
}

/** One field of an action's form, as `resource::Field` describes it. */
export function FormField({
    field,
    value,
    error,
    onChange,
}: {
    field: FieldDefinition;
    value: FieldValue;
    error?: string;
    onChange: (value: FieldValue) => void;
}) {
    const [revealed, setRevealed] = useState(false);
    const id = `field-${field.name}`;
    const label = __(field.label);
    const help = field.help && <FieldDescription>{__(field.help)}</FieldDescription>;
    const invalid = error && <FieldError>{error}</FieldError>;
    const text = typeof value === 'string' ? value : '';

    if (field.input.type === 'toggle') {
        return (
            <Field orientation="horizontal" data-invalid={!!error}>
                <Switch id={id} checked={value === true} onCheckedChange={(checked) => onChange(checked)} />
                <FieldContent>
                    <FieldLabel htmlFor={id}>{label}</FieldLabel>
                    {help}
                    {invalid}
                </FieldContent>
            </Field>
        );
    }

    if (field.input.type === 'checkboxes') {
        const checked = Array.isArray(value) ? value : [];
        const toggle = (option: string, on: boolean) =>
            onChange(on ? [...checked, option] : checked.filter((item) => item !== option));
        const values = field.input.options.map((option) => option.value);
        const allChecked = values.every((option) => checked.includes(option));

        return (
            <FieldSet data-invalid={!!error}>
                <div className="flex items-center justify-between gap-2">
                    <FieldLegend variant="label" className="mb-0">
                        {label}
                    </FieldLegend>
                    {field.input.bulk_toggleable && (
                        <Button
                            type="button"
                            variant="link"
                            size="xs"
                            className="h-auto px-0"
                            onClick={() => onChange(allChecked ? [] : values)}
                        >
                            {allChecked ? __('Deselect all') : __('Select all')}
                        </Button>
                    )}
                </div>
                {help}
                <div className="grid gap-3 sm:grid-cols-2">
                    {field.input.options.map((option) => (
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

    return (
        <Field data-invalid={!!error}>
            <FieldLabel htmlFor={id}>{label}</FieldLabel>
            {field.input.type === 'select' && (
                <Select value={text} onValueChange={onChange} required={field.required}>
                    <SelectTrigger id={id} className="w-full">
                        <SelectValue placeholder={__('Select an option')} />
                    </SelectTrigger>
                    <SelectContent>
                        {field.input.options.map((option) => (
                            <SelectItem key={option.value} value={option.value}>
                                {__(option.label)}
                            </SelectItem>
                        ))}
                    </SelectContent>
                </Select>
            )}
            {field.input.type === 'file' && (
                <Input
                    id={id}
                    type="file"
                    accept={field.input.accept.join(',')}
                    required={field.required}
                    onChange={(event) => onChange(event.target.files?.[0] ?? null)}
                />
            )}
            {(field.input.type === 'text' || field.input.type === 'email') && (
                <Input
                    id={id}
                    type={field.input.type}
                    value={text}
                    required={field.required}
                    onChange={(event) => onChange(event.target.value)}
                />
            )}
            {field.input.type === 'textarea' && (
                <Textarea
                    id={id}
                    value={text}
                    required={field.required}
                    onChange={(event) => onChange(event.target.value)}
                />
            )}
            {field.input.type === 'password' && (
                <InputGroup>
                    <InputGroupInput
                        id={id}
                        type={revealed ? 'text' : 'password'}
                        autoComplete="new-password"
                        value={text}
                        required={field.required}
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
                                    onChange(generatePassword());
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
