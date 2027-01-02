import { Fragment, type ReactNode, useId } from 'react';

import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type ColumnSpan, type Field, type FieldsetHead } from '@/wayfinder/pages';

/** A grid's columns on wider screens (`FormSection::columns`, `Fieldset::columns`); one on narrow ones. */
export const gridColumns: Record<number, string> = {
    1: 'grid-cols-1',
    2: 'grid-cols-1 md:grid-cols-2',
    3: 'grid-cols-1 md:grid-cols-3',
    4: 'grid-cols-1 md:grid-cols-4',
};

/** A field's width in its grid (`Field::column_span`). */
function columnSpan(span: ColumnSpan): string | undefined {
    if (span === 'full') {
        return 'col-span-full';
    }
    if (span === 'one') {
        return undefined;
    }
    return { 2: 'md:col-span-2', 3: 'md:col-span-3', 4: 'md:col-span-4' }[span.columns];
}

/** The fields in order, in runs of neighbors that share a fieldset (or have none). */
function runsOf(fields: Field[]): { head: FieldsetHead | null; fields: Field[] }[] {
    const runs: { head: FieldsetHead | null; fields: Field[] }[] = [];
    for (const field of fields) {
        const last = runs.at(-1);
        if (last && last.head?.label === field.fieldset?.label) {
            last.fields.push(field);
        } else {
            runs.push({ head: field.fieldset, fields: [field] });
        }
    }
    return runs;
}

/**
 * A grid's visible fields, each drawn by `children`, with a fieldset's (`FormSection::fieldset`)
 * boxed together under its title. Given only visible fields, a box goes with its last one.
 */
export function FieldLayout({ fields, children }: { fields: Field[]; children: (field: Field) => ReactNode }) {
    const cells = (run: Field[]) =>
        run.map((field) => (
            <div key={field.name} className={columnSpan(field.column_span)}>
                {children(field)}
            </div>
        ));
    return runsOf(fields).map((run) =>
        run.head ? (
            <FieldsetBox key={`fieldset:${run.head.label}`} head={run.head}>
                {cells(run.fields)}
            </FieldsetBox>
        ) : (
            <Fragment key={run.fields[0].name}>{cells(run.fields)}</Fragment>
        ),
    );
}

function FieldsetBox({ head, children }: { head: FieldsetHead; children: ReactNode }) {
    const id = useId();
    return (
        <div role="group" aria-labelledby={id} className="col-span-full grid min-w-0 gap-5 rounded-xl border bg-muted/30 p-4 sm:p-5">
            <div className="grid gap-1">
                <h3 id={id} className="text-sm font-semibold">
                    {__(head.label)}
                </h3>
                {head.description && <p className="text-sm text-muted-foreground">{__(head.description)}</p>}
            </div>
            <div className={cn('grid items-start gap-x-6 gap-y-6', gridColumns[head.columns])}>{children}</div>
        </div>
    );
}
