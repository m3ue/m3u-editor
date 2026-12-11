import { type KeyboardEvent, type ReactNode } from 'react';

import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';

/** A guest page's card (sign-in, the two-factor challenge): the logo, a title, and its form. */
export function AuthCard({ title, description, children }: { title: string; description?: string; children: ReactNode }) {
    return (
        <div className="flex min-h-svh items-center justify-center bg-muted/40 p-6">
            <Card className="w-full max-w-sm">
                <CardHeader className="items-center text-center">
                    <img src="/logo.svg" alt="" className="mx-auto mb-2 size-12" />
                    <CardTitle className="text-xl">{title}</CardTitle>
                    <CardDescription>{description ?? 'M3U Editor'}</CardDescription>
                </CardHeader>
                <CardContent>{children}</CardContent>
            </Card>
        </div>
    );
}

/**
 * Enter in a text field submits, as a form's implicit submission should. Password manager
 * extensions that overlay the fields can swallow the browser's own, so it's asked for here
 * (`requestSubmit()` still checks the required fields first).
 */
export function submitOnEnter(event: KeyboardEvent<HTMLFormElement>) {
    const target = event.target;
    if (event.key === 'Enter' && target instanceof HTMLInputElement && target.type !== 'checkbox') {
        event.preventDefault();
        event.currentTarget.requestSubmit();
    }
}
