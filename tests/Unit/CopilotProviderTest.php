<?php

use App\Support\CopilotProvider;

it('defines OpenCode provider aliases with the correct defaults', function (): void {
    expect(CopilotProvider::options())
        ->toHaveKey('opencode_zen', 'OpenCode Zen')
        ->toHaveKey('opencode_go', 'OpenCode Go');

    expect(CopilotProvider::defaultUrl('opencode_zen'))->toBe(CopilotProvider::OPENCODE_URL)
        ->and(CopilotProvider::defaultModel('opencode_zen'))->toBe('gpt-5.4-mini');

    expect(CopilotProvider::defaultUrl('opencode_go'))->toBe(CopilotProvider::OPENCODE_GO_URL)
        ->and(CopilotProvider::defaultModel('opencode_go'))->toBe('deepseek-v4.1-flash');
});

it('lists providers whose base URL can be overridden in Copilot settings', function (): void {
    expect(CopilotProvider::supportsCustomUrl('opencode_zen'))->toBeTrue()
        ->and(CopilotProvider::supportsCustomUrl('opencode_go'))->toBeTrue()
        ->and(CopilotProvider::supportsCustomUrl('deepseek'))->toBeFalse();
});

it('registers OpenCode aliases in Laravel AI config with endpoint root URLs', function (): void {
    expect(config('ai.providers.opencode_zen.driver'))->toBe('openai')
        ->and(config('ai.providers.opencode_zen.url'))->toBe(CopilotProvider::OPENCODE_URL)
        ->and(config('ai.providers.opencode_go.driver'))->toBe('deepseek')
        ->and(config('ai.providers.opencode_go.url'))->toBe(CopilotProvider::OPENCODE_GO_URL);
});

it('expands the documented OpenCode Go base URL to its chat completions root', function (): void {
    expect(CopilotProvider::normalizeUrl('opencode_go', 'https://opencode.ai/inference/go'))->toBe(CopilotProvider::OPENCODE_GO_URL)
        ->and(CopilotProvider::normalizeUrl('opencode_go', 'https://opencode.ai/inference/go/'))->toBe(CopilotProvider::OPENCODE_GO_URL)
        ->and(CopilotProvider::normalizeUrl('opencode_go', CopilotProvider::OPENCODE_GO_URL))->toBe(CopilotProvider::OPENCODE_GO_URL)
        ->and(CopilotProvider::normalizeUrl('opencode_go', 'https://proxy.example.com/v1'))->toBe('https://proxy.example.com/v1')
        ->and(CopilotProvider::normalizeUrl('openai', 'https://opencode.ai/inference/go'))->toBe('https://opencode.ai/inference/go');
});

it('sends a stable x-opencode-session header only for OpenCode Go', function (): void {
    expect(CopilotProvider::requestHeaders('opencode_go', 'conversation-123'))->toBe(['x-opencode-session' => 'conversation-123'])
        ->and(CopilotProvider::requestHeaders('opencode_go')['x-opencode-session'])->not->toBeEmpty()
        ->and(CopilotProvider::requestHeaders('opencode_zen', 'conversation-123'))->toBe([])
        ->and(CopilotProvider::requestHeaders('openai', 'conversation-123'))->toBe([]);
});

it('defines the local Unsloth Studio provider with the correct defaults', function (): void {
    expect(CopilotProvider::options())->toHaveKey('unsloth_studio', 'Unsloth Studio (Local)');

    expect(CopilotProvider::defaultUrl('unsloth_studio'))->toBe(CopilotProvider::UNSLOTH_URL)
        ->and(CopilotProvider::defaultModel('unsloth_studio'))->toBe('default')
        ->and(CopilotProvider::supportsCustomUrl('unsloth_studio'))->toBeTrue();
});

it('registers Unsloth Studio in Laravel AI config as an OpenAI-compatible endpoint', function (): void {
    expect(config('ai.providers.unsloth_studio.driver'))->toBe('openai')
        ->and(config('ai.providers.unsloth_studio.url'))->toBe(CopilotProvider::UNSLOTH_URL);
});

it('only requires an API key for providers that cannot run keyless', function (): void {
    expect(CopilotProvider::requiresApiKey('ollama'))->toBeFalse()
        ->and(CopilotProvider::requiresApiKey('unsloth_studio'))->toBeFalse()
        ->and(CopilotProvider::requiresApiKey('openai'))->toBeTrue()
        ->and(CopilotProvider::requiresApiKey(null))->toBeTrue();
});
