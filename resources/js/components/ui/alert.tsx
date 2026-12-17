import * as React from 'react';
import { cva, type VariantProps } from 'class-variance-authority';
import { cn } from 'cn';

const alertVariants = cva(
    "group/alert relative grid w-full gap-0.5 rounded-lg border px-4 py-3 text-left text-sm has-data-[slot=alert-action]:relative has-data-[slot=alert-action]:pr-18 has-[>svg]:grid-cols-[auto_1fr] has-[>svg]:gap-x-2.5 *:[svg]:row-span-2 *:[svg]:translate-y-0.5 *:[svg]:text-current *:[svg:not([class*='size-'])]:size-4",
    {
        variants: {
            // The tones are the toasts' rich colors (`--notice-*` in app.css), so a notice reads as one
            variant: {
                default: 'bg-card text-card-foreground',
                info: 'border-(--notice-info-border) bg-(--notice-info-bg) text-(--notice-info-text) *:data-[slot=alert-description]:text-current/90',
                success:
                    'border-(--notice-success-border) bg-(--notice-success-bg) text-(--notice-success-text) *:data-[slot=alert-description]:text-current/90',
                warning:
                    'border-(--notice-warning-border) bg-(--notice-warning-bg) text-(--notice-warning-text) *:data-[slot=alert-description]:text-current/90',
                destructive:
                    'border-(--notice-error-border) bg-(--notice-error-bg) text-(--notice-error-text) *:data-[slot=alert-description]:text-current/90',
            },
        },
        defaultVariants: {
            variant: 'default',
        },
    },
);

function Alert({ className, variant, ...props }: React.ComponentProps<'div'> & VariantProps<typeof alertVariants>) {
    return <div data-slot="alert" role="alert" className={cn(alertVariants({ variant }), className)} {...props} />;
}

function AlertTitle({ className, ...props }: React.ComponentProps<'div'>) {
    return (
        <div
            data-slot="alert-title"
            className={cn(
                'font-medium group-has-[>svg]/alert:col-start-2 [&_a]:underline [&_a]:underline-offset-3 [&_a]:hover:text-foreground',
                className,
            )}
            {...props}
        />
    );
}

function AlertDescription({ className, ...props }: React.ComponentProps<'div'>) {
    return (
        <div
            data-slot="alert-description"
            className={cn(
                'text-sm text-balance text-muted-foreground md:text-pretty [&_a]:underline [&_a]:underline-offset-3 [&_a]:hover:text-foreground [&_p:not(:last-child)]:mb-4',
                className,
            )}
            {...props}
        />
    );
}

function AlertAction({ className, ...props }: React.ComponentProps<'div'>) {
    return <div data-slot="alert-action" className={cn('absolute top-2.5 right-3', className)} {...props} />;
}

export { Alert, AlertTitle, AlertDescription, AlertAction };
