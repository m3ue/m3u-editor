<?php

namespace App\Support;

use Illuminate\Support\Str;

final class CopilotProvider
{
    public const OPENCODE_URL = 'https://opencode.ai/zen/v1';

    /**
     * OpenCode Go has its own gateway (separate from Zen). This is the OpenAI-compatible
     * chat root the DeepSeek driver appends /chat/completions to.
     */
    public const OPENCODE_GO_URL = 'https://opencode.ai/inference/go/openai/v1';

    /**
     * The Go base URL as shown in the OpenCode docs, without the protocol path.
     */
    private const OPENCODE_GO_BASE_URL = 'https://opencode.ai/inference/go';

    public const UNSLOTH_URL = 'http://localhost:8888/v1';

    private const DEFAULT_OPENAI_URL = 'https://api.openai.com/v1';

    /**
     * @return array<string, string>
     */
    public static function options(): array
    {
        return [
            'openai' => 'OpenAI',
            'opencode_zen' => 'OpenCode Zen',
            'opencode_go' => 'OpenCode Go',
            'anthropic' => 'Anthropic',
            'gemini' => 'Google Gemini',
            'mistral' => 'Mistral',
            'groq' => 'Groq',
            'deepseek' => 'DeepSeek',
            'xai' => 'xAI (Grok)',
            'minimax' => 'MiniMax',
            'openrouter' => 'OpenRouter',
            'ollama' => 'Ollama (Local)',
            'unsloth_studio' => 'Unsloth Studio (Local)',
        ];
    }

    public static function defaultModel(?string $provider): string
    {
        return match ($provider) {
            'anthropic' => 'claude-sonnet-4-6',
            'gemini' => 'gemini-2.5-flash',
            'mistral' => 'mistral-large-latest',
            'groq' => 'llama-3.3-70b-versatile',
            'deepseek' => 'deepseek-v4-flash',
            'opencode_go' => 'deepseek-v4.1-flash',
            'xai' => 'grok-3',
            'minimax' => 'MiniMax-M2.7',
            'openrouter' => 'openai/gpt-5.4',
            'ollama' => 'llama3',
            'unsloth_studio' => 'default',
            default => 'gpt-5.4-mini',
        };
    }

    public static function defaultUrl(?string $provider): string
    {
        return match ($provider) {
            'ollama' => 'http://localhost:11434',
            'unsloth_studio' => self::UNSLOTH_URL,
            'minimax' => 'https://api.minimax.io/v1',
            'opencode_zen' => self::OPENCODE_URL,
            'opencode_go' => self::OPENCODE_GO_URL,
            default => self::DEFAULT_OPENAI_URL,
        };
    }

    /**
     * Normalize a user-entered base URL. OpenCode documents the Go base as
     * /inference/go, but chat completions live under /inference/go/openai/v1,
     * so the bare base would 404 ("Unknown model").
     */
    public static function normalizeUrl(?string $provider, string $url): string
    {
        if ($provider === 'opencode_go' && rtrim($url, '/') === self::OPENCODE_GO_BASE_URL) {
            return self::OPENCODE_GO_URL;
        }

        return $url;
    }

    /**
     * Extra HTTP headers a provider requires on every request. OpenCode Go rejects
     * requests without an x-opencode-session header (missing_session_id), and wants
     * it stable for a conversation so it can route turns to the same backend.
     *
     * @return array<string, string>
     */
    public static function requestHeaders(?string $provider, ?string $sessionId = null): array
    {
        if ($provider !== 'opencode_go') {
            return [];
        }

        return ['x-opencode-session' => filled($sessionId) ? $sessionId : (string) Str::uuid()];
    }

    public static function supportsCustomUrl(?string $provider): bool
    {
        return in_array($provider, ['openai', 'opencode_zen', 'opencode_go', 'ollama', 'minimax', 'unsloth_studio'], true);
    }

    /**
     * Local providers can run without an API key (Ollama never needs one, Unsloth Studio
     * only when keyless API access is enabled in its settings).
     */
    public static function requiresApiKey(?string $provider): bool
    {
        return ! in_array($provider, ['ollama', 'unsloth_studio'], true);
    }
}
