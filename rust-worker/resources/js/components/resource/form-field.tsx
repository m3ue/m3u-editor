import { Field, FieldDescription, FieldError, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Switch } from '@/components/ui/switch';
import { __ } from '@/lib/i18n';
import { type Field as FieldDefinition } from '@/wayfinder/pages';

/** What a form holds for a field. */
export type FieldValue = string | boolean | File | null;

/** A field's starting value. */
export function initialValue(field: FieldDefinition): FieldValue {
    switch (field.input.type) {
        case 'toggle':
            return field.input.default;
        case 'file':
            return null;
        default:
            return field.input.default ?? '';
    }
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
    const id = `field-${field.name}`;
    const label = __(field.label);
    const help = field.help && <FieldDescription>{__(field.help)}</FieldDescription>;
    const invalid = error && <FieldError>{error}</FieldError>;

    if (field.input.type === 'toggle') {
        return (
            <Field orientation="horizontal" data-invalid={!!error}>
                <Switch id={id} checked={value === true} onCheckedChange={(checked) => onChange(checked)} />
                <div className="grid gap-1">
                    <FieldLabel htmlFor={id}>{label}</FieldLabel>
                    {help}
                    {invalid}
                </div>
            </Field>
        );
    }

    return (
        <Field data-invalid={!!error}>
            <FieldLabel htmlFor={id}>{label}</FieldLabel>
            {field.input.type === 'select' && (
                <Select
                    value={typeof value === 'string' ? value : ''}
                    onValueChange={onChange}
                    required={field.required}
                >
                    <SelectTrigger id={id} className="w-full">
                        <SelectValue placeholder={__('Select an option')} />
                    </SelectTrigger>
                    <SelectContent>
                        {field.input.options.map((option) => (
                            <SelectItem key={option.value} value={option.value}>
                                {option.label}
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
            {field.input.type === 'text' && (
                <Input
                    id={id}
                    value={typeof value === 'string' ? value : ''}
                    required={field.required}
                    onChange={(event) => onChange(event.target.value)}
                />
            )}
            {help}
            {invalid}
        </Field>
    );
}
