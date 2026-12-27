<?php

namespace App\Rules;

use App\Settings\GeneralSettings;
use Closure;
use Illuminate\Contracts\Validation\ValidationRule;
use Illuminate\Support\Facades\Validator;
use Illuminate\Translation\PotentiallyTranslatedString;

class UrlIsAllowed implements ValidationRule
{
    /**
     * Create a new rule instance.
     */
    public function __construct()
    {
        //
    }

    /**
     * Why a typed URL may not be requested, or null when it may. For actions
     * that use a field's value before the form, and so this rule, has run.
     */
    public static function refusal(mixed $url): ?string
    {
        return Validator::make(['url' => $url], ['url' => ['bail', 'required', 'url:http,https', new self]])
            ->errors()
            ->first('url') ?: null;
    }

    /**
     * Run the validation rule.
     *
     * @param  Closure(string, ?string=):PotentiallyTranslatedString  $fail
     */
    public function validate(string $attribute, mixed $value, Closure $fail): void
    {
        // Ensure valid URL format and allowed domain if url is provided
        if (str_starts_with(strtolower($value), 'http')) {
            // Config env value takes priority; fall back to GeneralSettings
            $configDomains = config('dev.allowed_playlist_domains');
            if ($configDomains && ! empty($configDomains)) {
                $validUrls = array_map('trim', explode(',', $configDomains));
            } else {
                $settingUrls = app(GeneralSettings::class)->allowed_urls;
                $validUrls = ! empty($settingUrls) ? $settingUrls : null;
            }

            if ($validUrls && ! empty($validUrls)) {
                $isValid = false;
                foreach ($validUrls as $validUrl) {
                    // Convert wildcard to regex
                    $regex = str_replace('\*', '.*', preg_quote($validUrl, '/'));
                    if (preg_match('/^'.$regex.'$/i', $value)) {
                        $isValid = true;
                        break;
                    }
                }
                if (! $isValid) {
                    $fail('URL is not an allowed domain. Please enter a URL from an allowed domains list.');
                }
            }
        }
    }
}
