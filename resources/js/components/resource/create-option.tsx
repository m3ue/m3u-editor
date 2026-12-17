import { Plus } from 'lucide-react';
import { type FormEvent, useState } from 'react';
import { toast } from 'sonner';

import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { FieldGroup } from '@/components/ui/field';
import { Spinner } from '@/components/ui/spinner';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { type Choice, type CreateOption } from '@/wayfinder/pages';

import { effectsOf, type FieldValue, FormField, initialValue } from './form-field';

/** What a create route answers (`resource::CreatedOption`). */
type CreatedOption = { option: Choice; title: string; description: string | null };

/**
 * A select's "Create" button (`resource::CreateOption`, Filament's `createOptionForm()`): a
 * dialog of its fields, posted with the form's `sends` fields, whose new option it hands back.
 */
export function CreateOptionButton({
    create,
    context,
    onCreated,
}: {
    create: CreateOption;
    /** The form's values, of which it sends `create.sends`. */
    context: Record<string, unknown>;
    onCreated: (option: Choice) => void;
}) {
    const blank = () => Object.fromEntries(create.fields.map((field) => [field.name, initialValue(field)]));
    const [open, setOpen] = useState(false);
    const [values, setValues] = useState<Record<string, FieldValue>>(blank);
    const [errors, setErrors] = useState<Record<string, string | undefined>>({});
    const [saving, setSaving] = useState(false);

    const reset = (next: boolean) => {
        setOpen(next);
        if (next) {
            setValues(blank());
            setErrors({});
        }
    };

    const submit = async (event: FormEvent) => {
        event.preventDefault();
        setSaving(true);
        try {
            const sent = Object.fromEntries(create.sends.map((name) => [name, context[name] ?? null]));
            const response = await fetchJson(create.url, { method: 'POST', body: JSON.stringify({ ...sent, ...values }) });
            const body = await response.json().catch(() => ({}));
            if (response.status === 422) {
                const found = (body.errors ?? {}) as Record<string, string[]>;
                setErrors(Object.fromEntries(Object.entries(found).map(([name, messages]) => [name, messages[0]])));
                return;
            }
            if (!response.ok) {
                toast.error(__('Something went wrong.'));
                return;
            }
            const created = body as CreatedOption;
            onCreated(created.option);
            toast.success(created.title, { description: created.description ?? undefined });
            setOpen(false);
        } finally {
            setSaving(false);
        }
    };

    return (
        <>
            <Button type="button" variant="link" size="xs" className="h-auto px-0" onClick={() => reset(true)}>
                <Plus />
                {__('Create')}
            </Button>
            <Dialog open={open} onOpenChange={reset}>
                <DialogContent>
                    <form onSubmit={submit} className="grid gap-4">
                        <DialogHeader>
                            <DialogTitle>{__(create.title)}</DialogTitle>
                        </DialogHeader>
                        <FieldGroup>
                            {create.fields.map((field) => (
                                <FormField
                                    key={field.name}
                                    field={field}
                                    value={values[field.name]}
                                    error={errors[field.name]}
                                    context={values}
                                    onChange={(value, others) =>
                                        setValues((current) => ({
                                            ...current,
                                            [field.name]: value,
                                            ...(effectsOf(field, value, current) as Record<string, FieldValue>),
                                            ...(others as Record<string, FieldValue>),
                                        }))
                                    }
                                />
                            ))}
                        </FieldGroup>
                        <DialogFooter>
                            <Button type="button" variant="outline" onClick={() => setOpen(false)}>
                                {__('Cancel')}
                            </Button>
                            <Button type="submit" disabled={saving}>
                                {saving && <Spinner />}
                                {__('Create')}
                            </Button>
                        </DialogFooter>
                    </form>
                </DialogContent>
            </Dialog>
        </>
    );
}
