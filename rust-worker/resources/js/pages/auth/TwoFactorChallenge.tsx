import { Form, Head } from '@inertiajs/react';
import { useState } from 'react';

import { AuthCard, submitOnEnter } from '@/components/auth-card';
import { Button } from '@/components/ui/button';
import { Field, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { __ } from '@/lib/i18n';

/** The code from the user's authenticator app, or one of their recovery codes. */
export default function TwoFactorChallenge() {
    const [recovery, setRecovery] = useState(false);

    return (
        <AuthCard
            title={__('Two-factor authentication')}
            description={
                recovery
                    ? __('Enter one of your emergency recovery codes.')
                    : __('Enter the code from your authenticator app.')
            }
        >
            <Head title={__('Two-factor authentication')} />
            <Form action="/two-factor-challenge" method="post" resetOnError onKeyDown={submitOnEnter}>
                {({ errors, processing }) => (
                    <FieldGroup>
                        {recovery ? (
                            <Field data-invalid={!!errors.recovery_code}>
                                <FieldLabel htmlFor="recovery_code">{__('Recovery code')}</FieldLabel>
                                <Input
                                    key="recovery_code"
                                    id="recovery_code"
                                    name="recovery_code"
                                    autoComplete="one-time-code"
                                    required
                                    autoFocus
                                />
                                {errors.recovery_code && <FieldError>{errors.recovery_code}</FieldError>}
                            </Field>
                        ) : (
                            <Field data-invalid={!!errors.code}>
                                <FieldLabel htmlFor="code">{__('Code')}</FieldLabel>
                                <Input
                                    key="code"
                                    id="code"
                                    name="code"
                                    inputMode="numeric"
                                    autoComplete="one-time-code"
                                    maxLength={6}
                                    required
                                    autoFocus
                                />
                                {errors.code && <FieldError>{errors.code}</FieldError>}
                            </Field>
                        )}
                        <Button type="submit" disabled={processing} className="w-full">
                            {__('Sign in')}
                        </Button>
                        <Button type="button" variant="link" onClick={() => setRecovery(!recovery)}>
                            {recovery ? __('Use an authentication code') : __('Use a recovery code')}
                        </Button>
                    </FieldGroup>
                )}
            </Form>
        </AuthCard>
    );
}
