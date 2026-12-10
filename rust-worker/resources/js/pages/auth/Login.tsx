import { Form, Head } from '@inertiajs/react';
import { type KeyboardEvent } from 'react';

import { type PageProps } from '@/wayfinder/pages';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Checkbox } from '@/components/ui/checkbox';
import { Field, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { __ } from '@/lib/i18n';

/**
 * Enter in a text field submits, as a form's implicit submission should. Password manager
 * extensions that overlay the fields can swallow the browser's own, so it's asked for here
 * (`requestSubmit()` still checks the required fields first).
 */
function submitOnEnter(event: KeyboardEvent<HTMLFormElement>) {
    const target = event.target;
    if (event.key === 'Enter' && target instanceof HTMLInputElement && target.type !== 'checkbox') {
        event.preventDefault();
        event.currentTarget.requestSubmit();
    }
}

export default function Login({ action }: PageProps<'auth/Login'>) {
    return (
        <div className="flex min-h-svh items-center justify-center bg-muted/40 p-6">
            <Head title={__('Sign in')} />
            <Card className="w-full max-w-sm">
                <CardHeader className="items-center text-center">
                    <img src="/logo.svg" alt="" className="mx-auto mb-2 size-12" />
                    <CardTitle className="text-xl">{__('Sign in')}</CardTitle>
                    <CardDescription>M3U Editor</CardDescription>
                </CardHeader>
                <CardContent>
                    <Form action={action} method="post" resetOnError={['password']} onKeyDown={submitOnEnter}>
                        {({ errors, processing }) => (
                            <FieldGroup>
                                <Field data-invalid={!!errors.login}>
                                    <FieldLabel htmlFor="login">{__('Login')}</FieldLabel>
                                    <Input id="login" name="login" autoComplete="username" required autoFocus />
                                    {errors.login && <FieldError>{errors.login}</FieldError>}
                                </Field>
                                <Field data-invalid={!!errors.password}>
                                    <FieldLabel htmlFor="password">{__('Password')}</FieldLabel>
                                    <Input
                                        id="password"
                                        name="password"
                                        type="password"
                                        autoComplete="current-password"
                                        required
                                    />
                                    {errors.password && <FieldError>{errors.password}</FieldError>}
                                </Field>
                                <Field orientation="horizontal">
                                    <Checkbox id="remember" name="remember" value="1" />
                                    <FieldLabel htmlFor="remember" className="font-normal">
                                        {__('Remember me')}
                                    </FieldLabel>
                                </Field>
                                <Button type="submit" disabled={processing} className="w-full">
                                    {__('Sign in')}
                                </Button>
                            </FieldGroup>
                        )}
                    </Form>
                </CardContent>
            </Card>
        </div>
    );
}
