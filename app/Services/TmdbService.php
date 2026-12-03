<?php

namespace App\Services;

use App\Settings\GeneralSettings;
use Illuminate\Http\Client\Response;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\RateLimiter;
use Illuminate\Support\Facades\Redis;
use Illuminate\Support\Str;

/**
 * Service for interacting with The Movie Database (TMDB) API.
 * Provides methods to search for movies and TV series and retrieve their metadata IDs.
 */
class TmdbService
{
    protected const BASE_URL = 'https://api.themoviedb.org/3';

    /**
     * Curated TMDB network id → label map used by the "by TV Network" dynamic
     * group source. TMDB v3 has no network-list or network-search endpoint, so
     * the user picks from this static set rather than typing an unknown id.
     * Ids are TMDB's network ids (https://www.themoviedb.org/network/<id>).
     */
    public const TV_NETWORKS = [
        49 => 'HBO',
        213 => 'Netflix',
        1024 => 'Amazon Prime Video',
        2739 => 'Disney+',
        2552 => 'Apple TV+',
        453 => 'Hulu',
        3186 => 'HBO Max',
        4330 => 'Paramount+',
        3353 => 'Peacock',
        174 => 'AMC',
        88 => 'FX',
        67 => 'Showtime',
        2 => 'ABC',
        6 => 'NBC',
        16 => 'CBS',
        19 => 'FOX',
        4 => 'BBC One',
        56 => 'Cartoon Network',
        13 => 'Nickelodeon',
        54 => 'Disney Channel',
    ];

    /**
     * Hard ceiling on the per-rule page count for dynamic-group list
     * collection. Each page is cached individually so this is mostly a
     * safety bound on TMDB API calls, not on member rows.
     */
    public const MAX_DYNAMIC_GROUP_PAGES = 10;

    /**
     * Minimum title similarity (0-100) required for the year-only fallback match
     * in searchMovie() (Strategy 3). A shared release year alone isn't enough to
     * accept a result - without this floor, an unrelated title that merely shares
     * a year with the search can get matched (issue #1590).
     */
    protected const MIN_YEAR_ONLY_MATCH_SIMILARITY = 35.0;

    protected ?string $apiKey;

    protected string $language;

    protected int $rateLimit;

    protected int $confidenceThreshold;

    /**
     * Create a new TmdbService instance.
     */
    public function __construct(?GeneralSettings $settings = null)
    {
        $settings = $settings ?? app(GeneralSettings::class);
        $this->apiKey = $settings->tmdb_api_key;
        $this->language = $settings->tmdb_language ?? 'en-US';
        $this->rateLimit = $settings->tmdb_rate_limit ?? 40;
        $this->confidenceThreshold = $settings->tmdb_confidence_threshold ?? 70; // Lowered from 80 to 70
    }

    /**
     * Check if TMDB integration is configured.
     */
    public function isConfigured(): bool
    {
        return ! empty($this->apiKey);
    }

    /**
     * Search for bounded movie candidates without loading related resources.
     *
     * @return list<array{tmdb_id: int, title: mixed, original_title: mixed, release_date: mixed, overview: mixed}>
     */
    public function searchMovieCandidates(string $title, ?int $year = null, int $limit = 5): array
    {
        return $this->searchCandidates(
            'movie',
            $title,
            $year,
            $limit,
            ['title', 'original_title', 'release_date', 'overview'],
            'year',
        );
    }

    /**
     * Search for bounded TV candidates without loading related resources.
     *
     * @return list<array{tmdb_id: int, name: mixed, original_name: mixed, first_air_date: mixed, overview: mixed}>
     */
    public function searchTvSeriesCandidates(string $name, ?int $year = null, int $limit = 5): array
    {
        return $this->searchCandidates(
            'tv',
            $name,
            $year,
            $limit,
            ['name', 'original_name', 'first_air_date', 'overview'],
            'first_air_date_year',
        );
    }

    /**
     * @param  list<string>  $fields
     * @return list<array<string, mixed>>
     */
    private function searchCandidates(
        string $mediaType,
        string $query,
        ?int $year,
        int $limit,
        array $fields,
        string $yearKey,
    ): array {
        if (! $this->isConfigured()) {
            return [];
        }

        $normalizedQuery = $this->normalizeTitle($query);
        if ($normalizedQuery === '') {
            return [];
        }

        $limit = max(1, min(10, $limit));

        try {
            $this->waitForRateLimit();

            $params = [
                'api_key' => $this->apiKey,
                'query' => $normalizedQuery,
                'language' => $this->language,
                'include_adult' => false,
            ];
            if ($year !== null) {
                $params[$yearKey] = $year;
            }

            $response = Http::timeout(15)->get(self::BASE_URL."/search/{$mediaType}", $params);
            if (! $response->successful()) {
                return [];
            }

            $results = $response->json('results', []);
            if (! is_array($results) || ! array_is_list($results)) {
                return [];
            }

            $candidates = [];
            foreach (array_slice($results, 0, $limit) as $result) {
                if (! is_array($result) || ! is_int($result['id'] ?? null) || $result['id'] < 1) {
                    return [];
                }

                $candidate = ['tmdb_id' => $result['id']];
                foreach ($fields as $field) {
                    if (! array_key_exists($field, $result)
                        || ($result[$field] !== null && ! is_scalar($result[$field]))) {
                        return [];
                    }
                    $candidate[$field] = $result[$field];
                }
                $candidates[] = $candidate;
            }

            return $candidates;
        } catch (\Throwable) {
            return [];
        }
    }

    /**
     * Search for a movie by title and optionally year.
     *
     * @param  string  $title  The movie title to search for
     * @param  int|null  $year  The release year (optional, will be extracted from title if not provided)
     * @param  bool  $tryFallback  Whether to try fallback search strategies
     * @param  bool  $skipYearExtraction  Whether to skip extracting year from title (used internally to prevent infinite recursion)
     * @return array|null Returns movie data with tmdb_id and imdb_id, or null if not found
     */
    public function searchMovie(string $title, ?int $year = null, bool $tryFallback = true, bool $skipYearExtraction = false): ?array
    {
        if (! $this->isConfigured()) {
            Log::warning('TMDB API key not configured');

            return null;
        }

        // Extract year from title if not provided (and not explicitly skipped)
        if ($year === null && ! $skipYearExtraction) {
            $year = self::extractYearFromTitle($title);
        }

        $this->waitForRateLimit();

        try {
            $normalizedTitle = $this->normalizeTitle($title);

            Log::debug('TMDB searching movie', [
                'original' => $title,
                'normalized' => $normalizedTitle,
                'year' => $year,
                'language' => $this->language,
            ]);

            $params = [
                'api_key' => $this->apiKey,
                'query' => $normalizedTitle,
                'language' => $this->language,
                'include_adult' => false,
            ];

            if ($year) {
                $params['year'] = $year;
            }

            $response = Http::timeout(15)->get(self::BASE_URL.'/search/movie', $params);

            if (! $response->successful()) {
                Log::warning('TMDB movie search failed', [
                    'title' => $title,
                    'status' => $response->status(),
                ]);

                return null;
            }

            $results = $response->json('results', []);

            if (empty($results)) {
                // Try without year if we had one
                if ($year) {
                    Log::debug('TMDB: No results with year, retrying without year', ['title' => $normalizedTitle]);

                    return $this->searchMovie($title, null, $tryFallback, skipYearExtraction: true);
                }

                // Try removing subtitle after " - " (common in German titles)
                if ($tryFallback && str_contains($normalizedTitle, ' - ')) {
                    $mainTitle = trim(explode(' - ', $normalizedTitle)[0]);
                    Log::debug('TMDB: No results, trying without subtitle', ['main_title' => $mainTitle]);

                    return $this->searchMovieSimple($mainTitle, TmdbService::extractYearFromTitle($title));
                }

                // Try fallback: search with different language
                if ($tryFallback && $this->language !== 'en-US') {
                    Log::debug('TMDB: No results with language, trying with en-US fallback', ['title' => $normalizedTitle]);
                    $originalLanguage = $this->language;
                    $this->language = 'en-US';
                    $result = $this->searchMovie($title, TmdbService::extractYearFromTitle($title), false);
                    $this->language = $originalLanguage;

                    return $result;
                }

                Log::debug('TMDB: No results found', ['title' => $normalizedTitle]);

                return null;
            }

            Log::debug('TMDB search results', [
                'title' => $normalizedTitle,
                'count' => count($results),
                'first_result' => $results[0]['title'] ?? 'N/A',
            ]);

            // Find best match
            $match = $this->findBestMatch($results, $title, $year, 'title', 'release_date', 'movie');

            if ($match) {
                // Get external IDs (for IMDB)
                $externalIds = $this->getMovieExternalIds($match['id']);

                return [
                    'tmdb_id' => $match['id'],
                    'imdb_id' => $externalIds['imdb_id'] ?? null,
                    'title' => $match['title'] ?? null,
                    'original_title' => $match['original_title'] ?? null,
                    'release_date' => $match['release_date'] ?? null,
                    'confidence' => $match['_confidence'] ?? 0,
                ];
            }

            // No good match - try fallback strategies
            if ($tryFallback) {
                // Strategy 1: Remove subtitle after " - " and search again
                if (str_contains($normalizedTitle, ' - ')) {
                    $mainTitle = trim(explode(' - ', $normalizedTitle)[0]);
                    Log::debug('TMDB: Trying without subtitle', ['main_title' => $mainTitle]);
                    $fallbackResult = $this->searchMovieSimple($mainTitle, $year);
                    if ($fallbackResult) {
                        return $fallbackResult;
                    }
                }

                // Strategy 2: Remove suffix after " : "
                if (str_contains($normalizedTitle, ': ')) {
                    $mainTitle = trim(explode(': ', $normalizedTitle)[0]);
                    Log::debug('TMDB: Trying without colon suffix', ['main_title' => $mainTitle]);
                    $fallbackResult = $this->searchMovieSimple($mainTitle, $year);
                    if ($fallbackResult) {
                        return $fallbackResult;
                    }
                }

                // Strategy 3: Take first result if year matches exactly - but only
                // when the title is at least loosely similar too. A shared year alone
                // isn't a strong enough signal: results with the same release year but
                // an unrelated title would otherwise get matched (issue #1590).
                if (! empty($results) && $year) {
                    $normalizedForFallback = $this->normalizeForComparison($normalizedTitle);
                    foreach ($results as $result) {
                        $resultYear = isset($result['release_date']) ? (int) substr($result['release_date'], 0, 4) : null;
                        if ($resultYear !== $year) {
                            continue;
                        }

                        $resultSimilarity = $this->calculateSimilarity(
                            $normalizedForFallback,
                            $this->normalizeForComparison($result['title'] ?? ''),
                        );
                        if ($resultSimilarity < self::MIN_YEAR_ONLY_MATCH_SIMILARITY) {
                            Log::debug('TMDB: Skipping year-only match, title too dissimilar', [
                                'title' => $result['title'] ?? 'N/A',
                                'year' => $resultYear,
                                'similarity' => $resultSimilarity,
                            ]);

                            continue;
                        }

                        Log::debug('TMDB: Using first result with matching year', [
                            'title' => $result['title'] ?? 'N/A',
                            'year' => $resultYear,
                            'similarity' => $resultSimilarity,
                        ]);
                        $externalIds = $this->getMovieExternalIds($result['id']);

                        return [
                            'tmdb_id' => $result['id'],
                            'imdb_id' => $externalIds['imdb_id'] ?? null,
                            'title' => $result['title'] ?? null,
                            'release_date' => $result['release_date'] ?? null,
                            'confidence' => 50,
                        ];
                    }
                }

                // Strategy 4: Try different language
                $fallbackLang = $this->language === 'en-US' ? 'de-DE' : 'en-US';
                Log::debug('TMDB: Trying with fallback language', [
                    'title' => $normalizedTitle,
                    'fallback_language' => $fallbackLang,
                ]);
                $originalLanguage = $this->language;
                $this->language = $fallbackLang;
                $result = $this->searchMovie($title, $year, false);
                $this->language = $originalLanguage;

                return $result;
            }

            return null;
        } catch (\Exception $e) {
            Log::error('TMDB movie search error', [
                'title' => $title,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    /**
     * Simple movie search that takes the first result if year matches.
     * Used as fallback when main search fails due to localized titles.
     */
    protected function searchMovieSimple(string $title, ?int $year = null): ?array
    {
        $this->waitForRateLimit();

        try {
            $params = [
                'api_key' => $this->apiKey,
                'query' => $title,
                'language' => $this->language,
                'include_adult' => false,
            ];

            if ($year) {
                $params['year'] = $year;
            }

            $response = Http::timeout(15)->get(self::BASE_URL.'/search/movie', $params);

            if (! $response->successful()) {
                return null;
            }

            $results = $response->json('results', []);

            if (empty($results)) {
                // Try without year
                if ($year) {
                    unset($params['year']);
                    $response = Http::timeout(15)->get(self::BASE_URL.'/search/movie', $params);
                    $results = $response->json('results', []);
                }
            }

            if (empty($results)) {
                return null;
            }

            // Take first result - if we have a year, prefer matching year
            $match = $results[0];
            if ($year) {
                foreach ($results as $result) {
                    $resultYear = isset($result['release_date']) ? (int) substr($result['release_date'], 0, 4) : null;
                    if ($resultYear === $year) {
                        $match = $result;
                        break;
                    }
                }
            }

            Log::debug('TMDB simple search found match', [
                'query' => $title,
                'match' => $match['title'] ?? 'N/A',
                'tmdb_id' => $match['id'],
            ]);

            // Get external IDs
            $externalIds = $this->getMovieExternalIds($match['id']);

            return [
                'tmdb_id' => $match['id'],
                'imdb_id' => $externalIds['imdb_id'] ?? null,
                'title' => $match['title'] ?? null,
                'original_title' => $match['original_title'] ?? null,
                'release_date' => $match['release_date'] ?? null,
                'confidence' => 60, // Lower confidence for simple search
            ];
        } catch (\Exception $e) {
            Log::error('TMDB simple search error', [
                'title' => $title,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    /**
     * Search for a TV series by name and optionally year.
     *
     * @param  string  $name  The series name to search for
     * @param  int|null  $year  The first air date year (optional)
     * @return array|null Returns series data with tmdb_id, tvdb_id, and imdb_id, or null if not found
     */
    public function searchTvSeries(string $name, ?int $year = null): ?array
    {
        if (! $this->isConfigured()) {
            Log::warning('TMDB API key not configured');

            return null;
        }

        $this->waitForRateLimit();

        try {
            $normalizedQuery = $this->normalizeTitle($name);

            // Build search language priority list:
            // 1. User's configured language
            // 2. English as fallback (if not already the configured language)
            $searchLanguages = [$this->language];
            if ($this->language !== 'en-US') {
                $searchLanguages[] = 'en-US';
            }

            // Try each language
            foreach ($searchLanguages as $lang) {
                $params = [
                    'api_key' => $this->apiKey,
                    'query' => $normalizedQuery,
                    'language' => $lang,
                    'include_adult' => false,
                ];

                if ($year) {
                    $params['first_air_date_year'] = $year;
                }

                Log::debug('TMDB: Searching for TV series', [
                    'original_name' => $name,
                    'normalized_query' => $normalizedQuery,
                    'year' => $year,
                    'language' => $lang,
                ]);

                $response = Http::timeout(15)->get(self::BASE_URL.'/search/tv', $params);

                if (! $response->successful()) {
                    Log::warning('TMDB TV search failed', [
                        'name' => $name,
                        'normalized_query' => $normalizedQuery,
                        'year' => $year,
                        'language' => $lang,
                        'status' => $response->status(),
                        'response' => $response->body(),
                    ]);

                    continue;
                }

                $results = $response->json('results', []);

                Log::debug('TMDB: TV search results', [
                    'name' => $name,
                    'normalized_query' => $normalizedQuery,
                    'year' => $year,
                    'language' => $lang,
                    'result_count' => count($results),
                    'first_results' => array_slice($results, 0, 3),
                ]);

                if (! empty($results)) {
                    // Try to find best match with this language
                    $match = $this->findBestMatch($results, $name, $year, 'name', 'first_air_date', 'tv');

                    if ($match) {
                        // Found a good match, use it!
                        Log::debug('TMDB: Best match found', [
                            'search_name' => $name,
                            'matched_name' => $match['name'] ?? null,
                            'tmdb_id' => $match['id'],
                            'first_air_date' => $match['first_air_date'] ?? null,
                            'confidence' => $match['_confidence'] ?? 0,
                            'language_used' => $lang,
                        ]);

                        // Get external IDs (for TVDB and IMDB)
                        $externalIds = $this->getTvExternalIds($match['id']);

                        Log::debug('TMDB: External IDs retrieved', [
                            'tmdb_id' => $match['id'],
                            'tvdb_id' => $externalIds['tvdb_id'] ?? null,
                            'imdb_id' => $externalIds['imdb_id'] ?? null,
                        ]);

                        return [
                            'tmdb_id' => $match['id'],
                            'tvdb_id' => $externalIds['tvdb_id'] ?? null,
                            'imdb_id' => $externalIds['imdb_id'] ?? null,
                            'name' => $match['name'] ?? null,
                            'original_name' => $match['original_name'] ?? null,
                            'first_air_date' => $match['first_air_date'] ?? null,
                            'confidence' => $match['_confidence'] ?? 0,
                        ];
                    }
                }
            }

            // No good match found with any language, try without year as fallback
            if ($year) {
                Log::debug('TMDB: No results with year, retrying without year', [
                    'name' => $name,
                    'year' => $year,
                ]);

                return $this->searchTvSeries($name, null);
            }

            Log::info('TMDB: No TV series found', [
                'name' => $name,
                'normalized_query' => $normalizedQuery,
            ]);

            return null;
        } catch (\Exception $e) {
            Log::error('TMDB TV search error', [
                'name' => $name,
                'year' => $year,
                'error' => $e->getMessage(),
                'trace' => $e->getTraceAsString(),
            ]);

            return null;
        }
    }

    /**
     * Get external IDs for a movie (IMDB, etc.).
     */
    public function getMovieExternalIds(int $tmdbId): array
    {
        $this->waitForRateLimit();

        try {
            $response = Http::timeout(15)->get(
                self::BASE_URL."/movie/{$tmdbId}/external_ids",
                ['api_key' => $this->apiKey]
            );

            if ($response->successful()) {
                return $response->json();
            }
        } catch (\Exception $e) {
            Log::error('TMDB get movie external IDs error', [
                'tmdb_id' => $tmdbId,
                'error' => $e->getMessage(),
            ]);
        }

        return [];
    }

    /**
     * Get external IDs for a TV series (TVDB, IMDB, etc.).
     */
    public function getTvExternalIds(int $tmdbId): array
    {
        $this->waitForRateLimit();

        try {
            $response = Http::timeout(15)->get(
                self::BASE_URL."/tv/{$tmdbId}/external_ids",
                ['api_key' => $this->apiKey]
            );

            if ($response->successful()) {
                return $response->json();
            }
        } catch (\Exception $e) {
            Log::error('TMDB get TV external IDs error', [
                'tmdb_id' => $tmdbId,
                'error' => $e->getMessage(),
            ]);
        }

        return [];
    }

    /**
     * Resolve a TMDB entity by external ID.
     *
     * Supported sources: imdb_id, tvdb_id, tmdb_id.
     * Returns a normalized payload with `_media_type` = tv|movie.
     *
     * @param  string|null  $mediaType  Optional hint ('tv' or 'movie') used only when
     *                                  $source is 'tmdb_id' to skip probing the wrong
     *                                  endpoint and avoid a wasted API call.
     * @return array<string, mixed>|null
     */
    public function findByExternalId(string $id, string $source, ?string $mediaType = null): ?array
    {
        if (! $this->isConfigured()) {
            return null;
        }

        $id = trim($id);
        $source = trim($source);
        if ($id === '') {
            return null;
        }

        // Native TMDB IDs are not supported by /find — probe the details endpoints directly.
        // getTvSeriesDetails() / getMovieDetails() each call waitForRateLimit() internally,
        // so we intentionally skip the explicit waitForRateLimit() call here.
        if ($source === 'tmdb_id') {
            $tmdbId = (int) preg_replace('/\D+/', '', $id);
            if ($tmdbId <= 0) {
                return null;
            }

            if ($mediaType !== 'movie') {
                $tvDetails = $this->getTvSeriesDetails($tmdbId);
                if (is_array($tvDetails)) {
                    $tvDetails['_media_type'] = 'tv';

                    return $tvDetails;
                }
            }

            if ($mediaType !== 'tv') {
                $movieDetails = $this->getMovieDetails($tmdbId);
                if (is_array($movieDetails)) {
                    $movieDetails['_media_type'] = 'movie';

                    return $movieDetails;
                }
            }

            return null;
        }

        if (! in_array($source, ['imdb_id', 'tvdb_id'], true)) {
            return null;
        }

        $this->waitForRateLimit();

        try {
            $response = Http::timeout(15)->get(
                self::BASE_URL.'/find/'.urlencode($id),
                [
                    'api_key' => $this->apiKey,
                    'external_source' => $source,
                    'language' => $this->language,
                ]
            );

            if (! $response->successful()) {
                Log::warning('TMDB find by external id failed', [
                    'id' => $id,
                    'source' => $source,
                    'status' => $response->status(),
                ]);

                return null;
            }

            $payload = $response->json();
            $tvResults = $payload['tv_results'] ?? [];
            $movieResults = $payload['movie_results'] ?? [];

            $tvResult = $tvResults[0] ?? null;
            $movieResult = $movieResults[0] ?? null;

            if (! is_array($tvResult) && ! is_array($movieResult)) {
                return null;
            }

            if (is_array($tvResult) && ! is_array($movieResult)) {
                return $this->normalizeFindResult($tvResult, 'tv');
            }

            if (! is_array($tvResult) && is_array($movieResult)) {
                return $this->normalizeFindResult($movieResult, 'movie');
            }

            // If both exist, pick the more popular entry.
            $tvPopularity = (float) ($tvResult['popularity'] ?? 0);
            $moviePopularity = (float) ($movieResult['popularity'] ?? 0);

            return $tvPopularity >= $moviePopularity
                ? $this->normalizeFindResult($tvResult, 'tv')
                : $this->normalizeFindResult($movieResult, 'movie');
        } catch (\Throwable $e) {
            Log::error('TMDB find by external id error', [
                'id' => $id,
                'source' => $source,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    /**
     * Search across movie + TV in one call and return the best normalized hit.
     *
     * @return array<string, mixed>|null
     */
    public function searchMulti(string $query): ?array
    {
        if (! $this->isConfigured()) {
            return null;
        }

        $query = trim($query);
        if ($query === '') {
            return null;
        }

        $this->waitForRateLimit();

        try {
            $response = Http::timeout(15)->get(self::BASE_URL.'/search/multi', [
                'api_key' => $this->apiKey,
                'query' => $this->normalizeTitle($query),
                'language' => $this->language,
                'include_adult' => 'false',
            ]);

            if (! $response->successful()) {
                Log::warning('TMDB multi search failed', [
                    'query' => $query,
                    'status' => $response->status(),
                ]);

                return null;
            }

            $results = collect($response->json('results', []))
                ->filter(fn (array $row): bool => in_array($row['media_type'] ?? '', ['tv', 'movie'], true))
                ->values()
                ->all();

            if (empty($results)) {
                return null;
            }

            $tvCandidates = array_values(array_filter($results, fn (array $row): bool => ($row['media_type'] ?? '') === 'tv'));
            $movieCandidates = array_values(array_filter($results, fn (array $row): bool => ($row['media_type'] ?? '') === 'movie'));

            $tvMatch = ! empty($tvCandidates)
                ? $this->findBestMatch($tvCandidates, $query, null, 'name', 'first_air_date', 'tv')
                : null;
            $movieMatch = ! empty($movieCandidates)
                ? $this->findBestMatch($movieCandidates, $query, null, 'title', 'release_date', 'movie')
                : null;

            $best = null;
            if ($tvMatch && $movieMatch) {
                $tvConfidence = (int) ($tvMatch['_confidence'] ?? 0);
                $movieConfidence = (int) ($movieMatch['_confidence'] ?? 0);

                if ($tvConfidence === $movieConfidence) {
                    $tvPopularity = (float) ($tvMatch['popularity'] ?? 0);
                    $moviePopularity = (float) ($movieMatch['popularity'] ?? 0);
                    $best = $tvPopularity >= $moviePopularity ? $tvMatch : $movieMatch;
                } else {
                    $best = $tvConfidence > $movieConfidence ? $tvMatch : $movieMatch;
                }
            } else {
                $best = $tvMatch ?? $movieMatch;
            }

            if (! is_array($best)) {
                $best = $results[0];
            }

            $mediaType = $best['media_type'] ?? (isset($best['name']) ? 'tv' : 'movie');

            return $this->normalizeFindResult($best, $mediaType);
        } catch (\Throwable $e) {
            Log::error('TMDB multi search error', [
                'query' => $query,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    /**
     * Normalize a TMDB result payload to the shape expected by plugin enrichers.
     *
     * @param  array<string, mixed>  $result
     * @return array<string, mixed>
     */
    private function normalizeFindResult(array $result, string $mediaType): array
    {
        $posterUrl = null;
        if (! empty($result['poster_path'])) {
            $posterUrl = 'https://image.tmdb.org/t/p/w500'.$result['poster_path'];
        }

        $backdropUrl = null;
        if (! empty($result['backdrop_path'])) {
            $backdropUrl = 'https://image.tmdb.org/t/p/original'.$result['backdrop_path'];
        }

        return [
            'tmdb_id' => $result['id'] ?? null,
            'name' => $result['name'] ?? null,
            'title' => $result['title'] ?? null,
            'original_name' => $result['original_name'] ?? null,
            'original_title' => $result['original_title'] ?? null,
            'first_air_date' => $result['first_air_date'] ?? null,
            'release_date' => $result['release_date'] ?? null,
            'overview' => $result['overview'] ?? null,
            'poster_url' => $posterUrl,
            'backdrop_url' => $backdropUrl,
            'popularity' => $result['popularity'] ?? null,
            '_media_type' => $mediaType,
            '_confidence' => $result['_confidence'] ?? null,
        ];
    }

    /**
     * Get full TV series details from TMDB.
     * Returns poster, overview, genres, rating, etc.
     *
     * @param  int  $tmdbId  The TMDB ID of the TV series
     * @return array|null Full series details or null on error
     */
    public function getTvSeriesDetails(int $tmdbId): ?array
    {
        $this->waitForRateLimit();

        try {
            $response = Http::timeout(15)->get(
                self::BASE_URL."/tv/{$tmdbId}",
                [
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'append_to_response' => 'external_ids,credits,videos,images,recommendations,content_ratings',
                    'include_image_language' => substr($this->language, 0, 2).',en,null',
                ]
            );

            if (! $response->successful()) {
                Log::warning('TMDB: Failed to get TV series details', [
                    'tmdb_id' => $tmdbId,
                    'status' => $response->status(),
                ]);

                return null;
            }

            $data = $response->json();

            // Extract external IDs
            $imdbId = $data['external_ids']['imdb_id'] ?? null;
            $tvdbId = $data['external_ids']['tvdb_id'] ?? null;

            // Build poster URL
            $posterUrl = null;
            if (! empty($data['poster_path'])) {
                $posterUrl = 'https://image.tmdb.org/t/p/w500'.$data['poster_path'];
            }

            // Build backdrop URL
            $backdropUrl = null;
            if (! empty($data['backdrop_path'])) {
                $backdropUrl = 'https://image.tmdb.org/t/p/original'.$data['backdrop_path'];
            }

            // Transparent title logo (clearlogo), language-ranked
            $logoUrl = $this->pickBestLogo($data['images']['logos'] ?? []);

            // Extract genres as comma-separated string
            $genres = collect($data['genres'] ?? [])->pluck('name')->implode(', ');

            // Extract cast (top 10 actors)
            $cast = null;
            if (! empty($data['credits']['cast'])) {
                $cast = collect($data['credits']['cast'])
                    ->take(10)
                    ->pluck('name')
                    ->implode(', ');
            }

            // Rich cast list (id/name/character/photo) for structured client
            // rendering - persisted downstream so client detail endpoints
            // never make a live TMDB call.
            $castList = $this->reshapeRichCast($data['credits']['cast'] ?? []);

            // Extract director(s) from crew
            $director = null;
            if (! empty($data['credits']['crew'])) {
                $directors = collect($data['credits']['crew'])
                    ->filter(fn ($crew) => $crew['job'] === 'Director')
                    ->pluck('name')
                    ->implode(', ');

                if (! empty($directors)) {
                    $director = $directors;
                }
            }

            $youtubeTrailer = $this->pickYoutubeTrailer($data, ['Trailer', 'Teaser']);

            return [
                'tmdb_id' => $data['id'] ?? null,
                'tvdb_id' => $tvdbId,
                'imdb_id' => $imdbId,
                'name' => $data['name'] ?? null,
                'original_name' => $data['original_name'] ?? null,
                'overview' => $data['overview'] ?? null,
                'poster_url' => $posterUrl,
                'backdrop_url' => $backdropUrl,
                'logo_url' => $logoUrl,
                'first_air_date' => $data['first_air_date'] ?? null,
                'genres' => $genres,
                'vote_average' => $data['vote_average'] ?? null,
                'vote_count' => $data['vote_count'] ?? null,
                'status' => $data['status'] ?? null,
                'number_of_seasons' => $data['number_of_seasons'] ?? null,
                'number_of_episodes' => $data['number_of_episodes'] ?? null,
                'cast' => $cast,
                'cast_list' => $castList,
                'director' => $director,
                'youtube_trailer' => $youtubeTrailer,
                'certification' => $this->pickUsContentRating($data['content_ratings']['results'] ?? []),
                'networks' => $this->reshapeCompanies($data['networks'] ?? []),
                'recommendations' => $this->reshapeRecommendations($data['recommendations']['results'] ?? [], 'tv'),
            ];
        } catch (\Exception $e) {
            Log::error('TMDB get TV series details error', [
                'tmdb_id' => $tmdbId,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    /**
     * Get full movie details from TMDB.
     * Returns poster, overview, genres, rating, etc.
     *
     * @param  int  $tmdbId  The TMDB ID of the movie
     * @return array|null Full movie details or null on error
     */
    public function getMovieDetails(int $tmdbId): ?array
    {
        $this->waitForRateLimit();

        try {
            $response = Http::timeout(15)->get(
                self::BASE_URL."/movie/{$tmdbId}",
                [
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'append_to_response' => 'external_ids,credits,videos,images,recommendations,release_dates',
                    'include_image_language' => substr($this->language, 0, 2).',en,null',
                ]
            );

            if (! $response->successful()) {
                Log::warning('TMDB: Failed to get movie details', [
                    'tmdb_id' => $tmdbId,
                    'status' => $response->status(),
                ]);

                return null;
            }

            $data = $response->json();

            // Build poster URL
            $posterUrl = null;
            if (! empty($data['poster_path'])) {
                $posterUrl = 'https://image.tmdb.org/t/p/w500'.$data['poster_path'];
            }

            // Build backdrop URL
            $backdropUrl = null;
            if (! empty($data['backdrop_path'])) {
                $backdropUrl = 'https://image.tmdb.org/t/p/original'.$data['backdrop_path'];
            }

            // Transparent title logo (clearlogo), language-ranked
            $logoUrl = $this->pickBestLogo($data['images']['logos'] ?? []);

            // Extract genres as comma-separated string
            $genres = collect($data['genres'] ?? [])->pluck('name')->implode(', ');

            // Extract cast (limit to first 10)
            $cast = [];
            if (! empty($data['credits']['cast'])) {
                $cast = collect($data['credits']['cast'])
                    ->take(10)
                    ->pluck('name')
                    ->toArray();
            }

            // Rich cast list (id/name/character/photo) for structured client
            // rendering - persisted downstream so client detail endpoints
            // never make a live TMDB call.
            $castList = $this->reshapeRichCast($data['credits']['cast'] ?? []);

            // Extract director(s)
            $directors = [];
            if (! empty($data['credits']['crew'])) {
                $directors = collect($data['credits']['crew'])
                    ->filter(fn ($person) => $person['job'] === 'Director')
                    ->pluck('name')
                    ->toArray();
            }

            $youtubeTrailer = $this->pickYoutubeTrailer($data, ['Trailer']);

            return [
                'tmdb_id' => $data['id'] ?? null,
                'imdb_id' => $data['imdb_id'] ?? $data['external_ids']['imdb_id'] ?? null,
                'title' => $data['title'] ?? null,
                'original_title' => $data['original_title'] ?? null,
                'overview' => $data['overview'] ?? null,
                'poster_url' => $posterUrl,
                'backdrop_url' => $backdropUrl,
                'logo_url' => $logoUrl,
                'release_date' => $data['release_date'] ?? null,
                'genres' => $genres,
                'vote_average' => $data['vote_average'] ?? null,
                'vote_count' => $data['vote_count'] ?? null,
                'runtime' => $data['runtime'] ?? null,
                'status' => $data['status'] ?? null,
                'cast' => $cast,
                'cast_list' => $castList,
                'director' => $directors,
                'youtube_trailer' => $youtubeTrailer,
                'certification' => $this->pickUsCertification($data['release_dates']['results'] ?? []),
                'studios' => $this->reshapeCompanies($data['production_companies'] ?? []),
                'recommendations' => $this->reshapeRecommendations($data['recommendations']['results'] ?? [], 'movie'),
            ];
        } catch (\Exception $e) {
            Log::error('TMDB get movie details error', [
                'tmdb_id' => $tmdbId,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    /**
     * Get full details for a VOD item's TMDB ID, trying the movie endpoint first
     * and falling back to the TV series endpoint when the ID isn't a movie.
     *
     * Movie and TV series have separate id numbering on TMDB, so a stored
     * tmdb_id that was actually matched (or manually picked) as a TV series
     * previously returned nothing from getMovieDetails(), silently leaving
     * VOD items like a TV series mapped onto a movie id with no plot/artwork
     * ever fetched (issue #1590). The TV result is remapped onto the same
     * movie-shaped keys so callers don't need to branch on media type.
     *
     * @param  string|null  $knownMediaType  'movie' or 'tv' if already known (e.g. from a
     *                                       previous successful lookup), to skip straight to
     *                                       the right endpoint instead of trying movie first.
     * @return array|null Movie-shaped details, with 'media_type' set to 'movie' or 'tv'
     */
    public function getMovieDetailsWithTvFallback(int $tmdbId, ?string $knownMediaType = null): ?array
    {
        if ($knownMediaType === 'tv') {
            $tvFirst = $this->mapTvDetailsToMovieShape($tmdbId);
            if ($tvFirst) {
                return $tvFirst;
            }
        }

        $details = $this->getMovieDetails($tmdbId);
        if ($details) {
            $details['media_type'] = 'movie';

            return $details;
        }

        if ($knownMediaType === 'tv') {
            // Already tried above.
            return null;
        }

        $tvDetails = $this->mapTvDetailsToMovieShape($tmdbId);
        if ($tvDetails) {
            Log::info('TMDB: Movie lookup failed, found a matching TV series instead', [
                'tmdb_id' => $tmdbId,
            ]);
        }

        return $tvDetails;
    }

    /**
     * Fetch TV series details and remap them onto the same keys getMovieDetails()
     * returns, so callers can handle either media type uniformly.
     */
    private function mapTvDetailsToMovieShape(int $tmdbId): ?array
    {
        $tvDetails = $this->getTvSeriesDetails($tmdbId);
        if (! $tvDetails) {
            return null;
        }

        return [
            'tmdb_id' => $tvDetails['tmdb_id'],
            'imdb_id' => $tvDetails['imdb_id'],
            'title' => $tvDetails['name'],
            'original_title' => $tvDetails['original_name'],
            'overview' => $tvDetails['overview'],
            'poster_url' => $tvDetails['poster_url'],
            'backdrop_url' => $tvDetails['backdrop_url'],
            'logo_url' => $tvDetails['logo_url'],
            'release_date' => $tvDetails['first_air_date'],
            'genres' => $tvDetails['genres'],
            'vote_average' => $tvDetails['vote_average'],
            'vote_count' => $tvDetails['vote_count'],
            'runtime' => null,
            'status' => $tvDetails['status'],
            'cast' => $tvDetails['cast'],
            'cast_list' => $tvDetails['cast_list'],
            'director' => $tvDetails['director'],
            'youtube_trailer' => $tvDetails['youtube_trailer'],
            'certification' => $tvDetails['certification'],
            'studios' => $tvDetails['networks'],
            'recommendations' => $tvDetails['recommendations'],
            'media_type' => 'tv',
        ];
    }

    /**
     * Pick the US certification (e.g. "PG-13", "R") from a TMDB movie
     * `release_dates.results` array.
     *
     * TMDB lists one entry per release (premiere, theatrical, digital, ...) and many
     * carry a blank certification, so blanks are skipped and theatrical releases are
     * preferred, then limited theatrical, digital, physical, TV and premiere.
     *
     * @param  array<int, array{iso_3166_1?: string, release_dates?: array<int, array{certification?: string, type?: int}>}>  $countries
     */
    private function pickUsCertification(array $countries): ?string
    {
        $usReleases = collect($countries)->firstWhere('iso_3166_1', 'US')['release_dates'] ?? [];

        $typePriority = [3 => 0, 2 => 1, 4 => 2, 5 => 3, 6 => 4, 1 => 5];

        $certification = collect($usReleases)
            ->filter(fn (array $release): bool => trim($release['certification'] ?? '') !== '')
            ->sortBy(fn (array $release): int => $typePriority[$release['type'] ?? 0] ?? 99)
            ->first()['certification'] ?? null;

        return $certification !== null ? trim($certification) : null;
    }

    /**
     * Pick the US TV rating (e.g. "TV-MA", "TV-14") from a TMDB series
     * `content_ratings.results` array.
     *
     * @param  array<int, array{iso_3166_1?: string, rating?: string}>  $ratings
     */
    private function pickUsContentRating(array $ratings): ?string
    {
        $rating = trim(collect($ratings)->firstWhere('iso_3166_1', 'US')['rating'] ?? '');

        return $rating !== '' ? $rating : null;
    }

    /**
     * Reshape a TMDB series `networks` or movie `production_companies` array to
     * id/name/logo - both share the same shape. Network ids match TV_NETWORKS /
     * `with_networks`, and `name` is what NfoService writes as <studio>.
     *
     * @param  array<int, array{id?: int, name?: string, logo_path?: string|null}>  $companies
     * @return list<array{id: int, name: string, logo: string|null}>
     */
    private function reshapeCompanies(array $companies): array
    {
        return collect($companies)
            ->filter(fn (array $company): bool => ! empty($company['id']) && ! empty($company['name']))
            ->map(fn (array $company): array => [
                'id' => (int) $company['id'],
                'name' => $company['name'],
                'logo' => ! empty($company['logo_path']) ? 'https://image.tmdb.org/t/p/w300'.$company['logo_path'] : null,
            ])
            ->values()
            ->all();
    }

    /**
     * Pick the best transparent title logo from a TMDB `images.logos` array.
     *
     * Preference order: the configured language, then English, then a
     * language-neutral logo. Within a language the highest-voted file wins.
     * Returns null when the payload carries no usable logo.
     *
     * @param  array<int, array<string, mixed>>  $logos
     */
    private function pickBestLogo(array $logos): ?string
    {
        if (empty($logos)) {
            return null;
        }

        $preferred = substr($this->language, 0, 2);
        $languageRank = fn (?string $code): int => match ($code) {
            $preferred => 0,
            'en' => 1,
            default => 2,
        };

        $candidates = array_values(array_filter(
            $logos,
            fn ($logo) => ! empty($logo['file_path'])
        ));

        usort($candidates, function ($a, $b) use ($languageRank) {
            $rankDelta = $languageRank($a['iso_639_1'] ?? null) <=> $languageRank($b['iso_639_1'] ?? null);
            if ($rankDelta !== 0) {
                return $rankDelta;
            }

            return (float) ($b['vote_average'] ?? 0) <=> (float) ($a['vote_average'] ?? 0);
        });

        return isset($candidates[0]['file_path'])
            ? self::rasterLogoUrl('https://image.tmdb.org/t/p/w500'.$candidates[0]['file_path'])
            : null;
    }

    /**
     * [$url] with a TMDB SVG title logo swapped for the PNG rendition TMDB
     * serves at the same path. Clients draw title logos as raster images (an
     * SVG fails and shows the plain title instead), and resizing skips SVG.
     * Any other URL is returned unchanged.
     */
    public static function rasterLogoUrl(?string $url): ?string
    {
        if ($url === null || ! str_starts_with($url, 'https://image.tmdb.org/')) {
            return $url;
        }

        return preg_replace('/\.svg$/i', '.png', $url);
    }

    /**
     * Reshape a raw TMDB `credits.cast` array into the m3u-tv wire contract.
     * Top 15 billed members, one entry per person.
     *
     * @param  array<int, array<string, mixed>>  $rawCast
     * @return array<int, array{id: ?int, name: string, character: string, photo: ?string}>
     */
    private function reshapeRichCast(array $rawCast): array
    {
        return collect($rawCast)
            ->take(15)
            ->map(fn ($p) => [
                'id' => isset($p['id']) ? (int) $p['id'] : null,
                'name' => $p['name'] ?? '',
                'character' => $p['character'] ?? '',
                'photo' => ! empty($p['profile_path'])
                    ? 'https://image.tmdb.org/t/p/w185'.$p['profile_path']
                    : null,
            ])
            ->values()
            ->all();
    }

    /**
     * Reshape a TMDB `recommendations.results` page into the minimal shape
     * needed to later match a recommendation against the user's own library
     * (by `tmdb_id`) or, for AIOStreams, to link straight to a `tmdb:{id}`
     * meta lookup. Capped at 12 - this is a "more like this" row, not a feed.
     *
     * @param  array<int, array<string, mixed>>  $results
     * @return array<int, array{tmdb_id: int, title: string, poster_url: ?string, media_type: string}>
     */
    private function reshapeRecommendations(array $results, string $mediaType): array
    {
        return collect($results)
            ->filter(fn ($r) => ! empty($r['id']))
            ->take(12)
            ->map(fn ($r) => [
                'tmdb_id' => (int) $r['id'],
                'title' => $r['title'] ?? $r['name'] ?? '',
                'poster_url' => ! empty($r['poster_path'])
                    ? 'https://image.tmdb.org/t/p/w342'.$r['poster_path']
                    : null,
                'media_type' => $mediaType,
            ])
            ->values()
            ->all();
    }

    /**
     * Fetch cast for a movie from TMDB credits endpoint.
     *
     * @return array<int, array{actor: string, character: string, photo: ?string}>
     */
    public function getMovieCast(int $tmdbId): array
    {
        if (! $this->isConfigured()) {
            return [];
        }

        $cacheKey = "tmdb_movie_cast_v2_{$tmdbId}_{$this->language}";

        return Cache::remember($cacheKey, now()->addMinutes(60), function () use ($tmdbId) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(
                    self::BASE_URL."/movie/{$tmdbId}/credits",
                    ['api_key' => $this->apiKey, 'language' => $this->language]
                );

                if (! $response->successful()) {
                    return [];
                }

                return collect($response->json()['cast'] ?? [])
                    ->take(15)
                    ->map(fn ($p) => [
                        'id' => (int) ($p['id'] ?? 0),
                        'actor' => $p['name'] ?? '',
                        'character' => $p['character'] ?? '',
                        'photo' => ! empty($p['profile_path'])
                            ? 'https://image.tmdb.org/t/p/w185'.$p['profile_path']
                            : null,
                    ])
                    ->values()
                    ->all();
            } catch (\Exception) {
                return [];
            }
        });
    }

    /**
     * Get cast for a TV series from TMDB.
     * Returns the same shape as TvMazeService cast so it can be used as a fallback.
     *
     * @return array<int, array{id: int, actor: string, character: string, photo: ?string}>
     */
    public function getTvCast(int $tmdbId): array
    {
        if (! $this->isConfigured()) {
            return [];
        }

        // v2: the mapped row gained an `id` field. Bumping the key avoids
        // serving pre-upgrade cache entries (shaped without `id`) for up to
        // 60 minutes, which would emit `cast_list[].id = null` downstream.
        // Mirrors the getMovieCast() v1 -> v2 bump in #1212.
        $cacheKey = "tmdb_tv_cast_v2_{$tmdbId}_{$this->language}";

        return Cache::remember($cacheKey, now()->addMinutes(60), function () use ($tmdbId) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(
                    self::BASE_URL."/tv/{$tmdbId}/credits",
                    ['api_key' => $this->apiKey, 'language' => $this->language]
                );

                if (! $response->successful()) {
                    return [];
                }

                return collect($response->json()['cast'] ?? [])
                    ->take(15)
                    ->map(fn ($p) => [
                        'id' => (int) ($p['id'] ?? 0),
                        'actor' => $p['name'] ?? '',
                        'character' => $p['character'] ?? '',
                        'photo' => ! empty($p['profile_path'])
                            ? 'https://image.tmdb.org/t/p/w185'.$p['profile_path']
                            : null,
                    ])
                    ->values()
                    ->all();
            } catch (\Exception) {
                return [];
            }
        });
    }

    /**
     * Get alternative titles for a TV series.
     * Returns titles in different languages/regions.
     *
     * @param  int  $tmdbId  The TMDB ID of the TV series
     * @return array Array of alternative titles with country codes
     */
    public function getTvAlternativeTitles(int $tmdbId): array
    {
        $cacheKey = "tmdb_tv_alt_titles_{$tmdbId}";

        // Cache alternative titles for 24 hours
        return Cache::remember($cacheKey, 86400, function () use ($tmdbId) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(
                    self::BASE_URL."/tv/{$tmdbId}/alternative_titles",
                    ['api_key' => $this->apiKey]
                );

                if ($response->successful()) {
                    $data = $response->json();

                    return $data['results'] ?? [];
                }
            } catch (\Exception $e) {
                Log::error('TMDB get TV alternative titles error', [
                    'tmdb_id' => $tmdbId,
                    'error' => $e->getMessage(),
                ]);
            }

            return [];
        });
    }

    /**
     * Get alternative titles for a movie.
     * Returns titles in different languages/regions.
     *
     * @param  int  $tmdbId  The TMDB ID of the movie
     * @return array Array of alternative titles with country codes
     */
    public function getMovieAlternativeTitles(int $tmdbId): array
    {
        $cacheKey = "tmdb_movie_alt_titles_{$tmdbId}";

        // Cache alternative titles for 24 hours
        return Cache::remember($cacheKey, 86400, function () use ($tmdbId) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(
                    self::BASE_URL."/movie/{$tmdbId}/alternative_titles",
                    ['api_key' => $this->apiKey]
                );

                if ($response->successful()) {
                    $data = $response->json();

                    return $data['titles'] ?? [];
                }
            } catch (\Exception $e) {
                Log::error('TMDB get movie alternative titles error', [
                    'tmdb_id' => $tmdbId,
                    'error' => $e->getMessage(),
                ]);
            }

            return [];
        });
    }

    /**
     * Check if a search term matches any of the alternative titles.
     *
     * @param  string  $searchTerm  The original search term
     * @param  array  $alternativeTitles  Array of alternative titles from TMDB
     * @return array|null Returns ['matched' => true, 'title' => '...', 'country' => '...'] or null
     */
    protected function matchAlternativeTitle(string $searchTerm, array $alternativeTitles): ?array
    {
        $normalizedSearch = $this->normalizeForComparison($searchTerm);

        foreach ($alternativeTitles as $alt) {
            $altTitle = $alt['title'] ?? $alt['name'] ?? null;
            if (! $altTitle) {
                continue;
            }

            $normalizedAlt = $this->normalizeForComparison($altTitle);

            // Exact match
            if ($normalizedSearch === $normalizedAlt) {
                return [
                    'matched' => true,
                    'title' => $altTitle,
                    'country' => $alt['iso_3166_1'] ?? 'unknown',
                    'confidence' => 100,
                ];
            }

            // High similarity match (>= 90%)
            $similarity = $this->calculateSimilarity($normalizedSearch, $normalizedAlt);
            if ($similarity >= 90) {
                return [
                    'matched' => true,
                    'title' => $altTitle,
                    'country' => $alt['iso_3166_1'] ?? 'unknown',
                    'confidence' => (int) $similarity,
                ];
            }
        }

        return null;
    }

    /**
     * Find the best match from search results based on title and year.
     *
     * @param  array  $results  Search results from TMDB
     * @param  string  $searchTitle  The original search title
     * @param  int|null  $searchYear  The year to match
     * @param  string  $titleField  The field name for the title ('name' for TV, 'title' for movies)
     * @param  string  $dateField  The field name for the date ('first_air_date' for TV, 'release_date' for movies)
     * @param  string  $type  The type of entity: 'tv' or 'movie'
     * @return array|null The best matching result or null
     */
    protected function findBestMatch(array $results, string $searchTitle, ?int $searchYear, string $titleField, string $dateField, string $type = 'tv'): ?array
    {
        // Compare against both the original title and the simplified API query.
        // The API query may drop localized subtitles, while TMDB can still return the exact full title.
        $normalizedSearch = $this->normalizeForComparison($this->normalizeTitle($searchTitle));
        $normalizedFullSearch = $this->normalizeForComparison($searchTitle);
        $bestMatch = null;
        $bestScore = 0;
        $bestMatchIsExactFullTitle = false;
        $exactYearMatch = null;

        foreach ($results as $result) {
            $resultTitle = $result[$titleField] ?? '';
            $resultDate = $result[$dateField] ?? '';
            $resultYear = $resultDate ? (int) substr($resultDate, 0, 4) : null;

            // Calculate title similarity against the full title and simplified API query.
            $normalizedResult = $this->normalizeForComparison($resultTitle);
            $similarity = max(
                $this->calculateSimilarity($normalizedSearch, $normalizedResult),
                $this->calculateSimilarity($normalizedFullSearch, $normalizedResult),
            );
            $isExactFullTitleMatch = $normalizedFullSearch === $normalizedResult;

            // Check if search matches original title/name exactly (for localized content)
            $originalField = isset($result['original_name']) ? 'original_name' : 'original_title';
            if (isset($result[$originalField]) && $result[$originalField] !== $resultTitle) {
                $normalizedOriginal = $this->normalizeForComparison($result[$originalField]);
                $originalSimilarity = max(
                    $this->calculateSimilarity($normalizedSearch, $normalizedOriginal),
                    $this->calculateSimilarity($normalizedFullSearch, $normalizedOriginal),
                );

                // Exact match on original title/name should be 100% confidence
                if ($normalizedSearch === $normalizedOriginal || $normalizedFullSearch === $normalizedOriginal) {
                    $similarity = 100;
                    $isExactFullTitleMatch = $isExactFullTitleMatch || $normalizedFullSearch === $normalizedOriginal;
                } else {
                    $similarity = max($similarity, $originalSimilarity);
                }
            }

            // Year matching bonus/penalty
            $yearScore = 0;
            $isExactYearMatch = false;
            if ($searchYear && $resultYear) {
                $yearDiff = abs($searchYear - $resultYear);
                if ($yearDiff === 0) {
                    $yearScore = 15; // Exact year match bonus
                    $isExactYearMatch = true;
                } elseif ($yearDiff === 1) {
                    $yearScore = 10; // ±1 year tolerance bonus
                } elseif ($yearDiff <= 2) {
                    $yearScore = 5; // ±2 year tolerance small bonus
                } else {
                    $yearScore = -10; // Year mismatch penalty
                }
            }

            // Popularity bonus (TMDB returns more popular results first)
            $popularityBonus = isset($result['popularity']) ? min(10, $result['popularity'] / 10) : 0;
            $totalScore = $similarity + $yearScore + $popularityBonus;

            if ($isExactFullTitleMatch && ! $bestMatchIsExactFullTitle
                || $isExactFullTitleMatch === $bestMatchIsExactFullTitle && $totalScore > $bestScore) {
                $bestScore = $totalScore;
                $bestMatch = $result;
                $bestMatchIsExactFullTitle = $isExactFullTitleMatch;
                $bestMatch['_confidence'] = (int) min(100, $similarity);
            }

            // Track if we have an exact year match (useful for localized titles)
            if ($isExactYearMatch && $exactYearMatch === null) {
                $exactYearMatch = $result;
                $exactYearMatch['_confidence'] = (int) min(100, $similarity);
            }
        }

        // Only return if confidence meets threshold
        if ($bestMatch && ($bestMatch['_confidence'] ?? 0) >= $this->confidenceThreshold) {
            Log::debug('TMDB match found', [
                'search' => $searchTitle,
                'match' => $bestMatch[$titleField] ?? 'unknown',
                'confidence' => $bestMatch['_confidence'],
            ]);

            return $bestMatch;
        }

        // FALLBACK 1: Check alternative titles for low-confidence matches
        // This is the most reliable way to match localized titles like "Unsere kleine Farm" → "Little House on the Prairie"
        if ($bestMatch && ($bestMatch['_confidence'] ?? 0) < $this->confidenceThreshold) {
            $tmdbId = $bestMatch['id'] ?? null;
            if ($tmdbId) {
                Log::debug('TMDB: Checking alternative titles for low-confidence match', [
                    'search' => $searchTitle,
                    'tmdb_id' => $tmdbId,
                    'current_confidence' => $bestMatch['_confidence'] ?? 0,
                    'type' => $type,
                ]);

                $alternativeTitles = $type === 'tv'
                    ? $this->getTvAlternativeTitles($tmdbId)
                    : $this->getMovieAlternativeTitles($tmdbId);

                if (! empty($alternativeTitles)) {
                    $altMatch = $this->matchAlternativeTitle($searchTitle, $alternativeTitles);
                    if ($altMatch && $altMatch['matched']) {
                        Log::debug('TMDB match found via alternative titles', [
                            'search' => $searchTitle,
                            'match' => $bestMatch[$titleField] ?? 'unknown',
                            'alt_title_matched' => $altMatch['title'],
                            'alt_country' => $altMatch['country'],
                            'confidence' => $altMatch['confidence'],
                        ]);
                        $bestMatch['_confidence'] = $altMatch['confidence'];
                        $bestMatch['_matched_via'] = 'alternative_title';
                        $bestMatch['_alt_title'] = $altMatch['title'];
                        $bestMatch['_alt_country'] = $altMatch['country'];

                        return $bestMatch;
                    }
                }
            }
        }

        // FALLBACK 2: If only 1 result with exact year match, accept it
        // This handles cases where alternative titles don't exist but TMDB clearly found the right show
        if (count($results) === 1 && $exactYearMatch !== null) {
            Log::debug('TMDB match accepted (single result with exact year match - likely localized title)', [
                'search' => $searchTitle,
                'match' => $exactYearMatch[$titleField] ?? 'unknown',
                'confidence' => $exactYearMatch['_confidence'] ?? 0,
                'year' => $searchYear,
            ]);
            $exactYearMatch['_confidence'] = max($exactYearMatch['_confidence'] ?? 0, 70); // Boost confidence

            return $exactYearMatch;
        }

        // FALLBACK 3: If only 1 result and no year provided, accept with lower confidence
        // This handles cases where we search a localized title and TMDB finds the correct show
        if (count($results) === 1 && $searchYear === null) {
            $singleResult = $results[0];
            $singleResult['_confidence'] = max($bestMatch['_confidence'] ?? 0, 60);
            Log::debug('TMDB match accepted (single result, no year filter - likely localized title)', [
                'search' => $searchTitle,
                'match' => $singleResult[$titleField] ?? 'unknown',
                'confidence' => $singleResult['_confidence'],
            ]);

            return $singleResult;
        }

        // If no match meets threshold but we have results, log for debugging
        if ($bestMatch) {
            Log::debug('TMDB match below confidence threshold', [
                'search' => $searchTitle,
                'normalized_search' => $normalizedSearch,
                'best_match' => $bestMatch[$titleField] ?? 'unknown',
                'confidence' => $bestMatch['_confidence'] ?? 0,
                'threshold' => $this->confidenceThreshold,
            ]);
        }

        return null;
    }

    /**
     * Calculate similarity between two strings (0-100).
     */
    protected function calculateSimilarity(string $str1, string $str2): float
    {
        // Exact match
        if ($str1 === $str2) {
            return 100;
        }

        // Use similar_text for percentage
        similar_text($str1, $str2, $percent);

        // Also check Levenshtein for short strings
        $maxLen = max(strlen($str1), strlen($str2));
        if ($maxLen > 0 && $maxLen < 255) {
            $levenshtein = levenshtein($str1, $str2);
            $levenshteinPercent = (1 - ($levenshtein / $maxLen)) * 100;

            // Use the higher of the two scores
            $percent = max($percent, $levenshteinPercent);
        }

        return $percent;
    }

    /**
     * Normalize a title for search queries.
     */
    protected function normalizeTitle(string $title): string
    {
        // Remove special bullet/marker characters: ●, •, ★, etc. and everything after them
        $title = preg_replace('/\s*[●•★☆■□▪▫►▶◄◀→←↑↓✓✔✗✘].*$/u', '', $title);

        // Remove audio/language info in parentheses: "(Multi)", "(Dolby Atmos)", "(DTS-HD)", etc.
        $title = preg_replace('/\s*\((?:Multi|Dual(?:\s+Audio)?|Dolby(?:\s*Atmos)?|Vision|DTS(?:-HD)?|TrueHD|Digital|HDR|HDR10\+?|Directors?\s*Cut)\)/i', '', $title);

        // Remove brackets with technical info: [4K], [UHD], [DE], etc.
        $title = preg_replace('/[\s\/|,.:;_!?-]*\[[^\]]*\][\s\/|,.:;_!?-]*/u', ' ', $title);

        // Remove year in parentheses from title (will be used as separate param)
        // Replace with a space to avoid collapsing adjacent words (e.g., "Alarum (2025) Extra" -> "Alarum Extra", not "AlarumExtra")
        $title = preg_replace('/\s*\(\d{4}\)\s*/', ' ', $title);

        // Remove standalone quality tokens anywhere in the title.
        // Token delimiters prevent short markers such as HD and SD from corrupting words like Wednesday.
        $title = preg_replace('/(?:^|[\s\p{P}]+|(?<=[\s\p{P}]))(4K\s*[\/-]?\s*U?HD|UHD|FHD|HD|SD|720p|1080p|2160p|4K|REMUX|BluRay|Blu-Ray|BDRip|WEBRip|WEB-DL|HDRip|HDTV|DVDRip)(?:[\s\p{P}]+|$)/iu', ' ', $title);

        // Remove release group tags at end of title: "-LAMA", "-YTS", "-SPARKS", etc.
        // Also handles patterns like "5 1-LAMA" (residual metadata after year/quality removal)
        $title = preg_replace('/\s+\d[\d\s]*-[A-Za-z]+\s*$/', '', $title);
        $title = preg_replace('/\s+-[A-Z][A-Za-z]{1,10}\s*$/', '', $title);

        // Remove German subtitle after " - " (e.g., "See - Reich der Blinden" -> "See")
        // Only if the subtitle starts with a German article or common German word
        $title = preg_replace('/\s+-\s+(Die|Der|Das|Ein|Eine|Reich|Zeit|Land|Haus)\s+\S+.*$/iu', '', $title);

        // Remove language tags: DE, EN, FR, GER, ENG, German, English, French, Multi, etc.
        // Includes French version markers: VOSTFR, VOSTR, VOST, VFF, VFQ, VF, VO
        // Order matters: longest French markers must come before shorter ones (e.g., VOSTFR before VOST before VO).
        // Requires whitespace before the tag to avoid stripping parts of words (e.g., "X-Men" losing "en")
        $title = preg_replace('/\s+[-\s]*(VOSTFR|VOSTR|VOST|VFF|VFQ|VF|VO|DE|EN|FR|GER|ENG|FRE|FRA|German|English|French|Fran[cç]ais|Deutsch|Multi|Dual|Audio)\s*$/iu', '', $title);

        // Remove year at end of title (will be extracted separately): "Atlas 2024" -> "Atlas"
        $title = preg_replace('/\s+\d{4}\s*$/', '', $title);

        // Remove or replace problematic apostrophes and special quotes
        // TMDB search often fails with apostrophes, so we remove them
        $title = str_replace("'", '', $title);  // Regular apostrophe
        $title = str_replace('`', '', $title);  // Backtick
        $title = preg_replace('/\x{2018}|\x{2019}/u', '', $title); // Unicode apostrophes

        // Remove leading/trailing special characters and whitespace
        $title = preg_replace('/^[\s\-:●•]+/', '', $title);
        $title = preg_replace('/[\s\-:●•]+$/', '', $title);

        // Normalize multiple spaces to single space
        $title = preg_replace('/\s+/', ' ', $title);

        return trim($title);
    }

    /**
     * Normalize a string for comparison (more aggressive normalization).
     */
    protected function normalizeForComparison(string $str): string
    {
        // Convert to lowercase
        $str = Str::lower($str);

        // Remove year in parentheses
        $str = preg_replace('/\s*\(\d{4}\)\s*/', ' ', $str);

        // Remove special characters and punctuation
        $str = preg_replace('/[^\p{L}\p{N}\s]/u', ' ', $str);

        // Normalize whitespace
        $str = preg_replace('/\s+/', ' ', $str);

        return trim($str);
    }

    /**
     * Wait for rate limit if needed.
     */
    protected function waitForRateLimit(): void
    {
        if (app(RustWorker::class)->isEnabled()) {
            $this->waitForSharedRateLimit();

            return;
        }

        $key = 'tmdb-api-rate-limit';

        // Use Laravel's rate limiter to enforce a per-second limit.
        if (RateLimiter::tooManyAttempts($key, $this->rateLimit)) {
            $secondsUntilAvailable = RateLimiter::availableIn($key);

            if ($secondsUntilAvailable > 0) {
                usleep($secondsUntilAvailable * 1000000);
            }
        }

        RateLimiter::hit($key, 1);
    }

    /**
     * The per-second TMDB budget shared with the Rust worker (`tmdb::wait_for_rate_limit()`):
     * a counter per second of Redis server time on the worker's unprefixed connection, so
     * both workers' requests count against the one limit. Proceeds if Redis is unavailable.
     */
    protected function waitForSharedRateLimit(): void
    {
        while (true) {
            try {
                $waitMs = (int) Redis::connection('rust-worker')->command('eval', [
                    <<<'LUA'
                        local now = redis.call('TIME')
                        local key = KEYS[1] .. ':' .. now[1]
                        local count = redis.call('INCR', key)
                        if count == 1 then redis.call('EXPIRE', key, 2) end
                        if count <= tonumber(ARGV[1]) then return 0 end
                        return 1000 - math.floor(tonumber(now[2]) / 1000)
                        LUA,
                    1,
                    'tmdb_requests:window',
                    max(1, $this->rateLimit),
                ]);
            } catch (\Throwable $e) {
                Log::warning('TMDB shared rate limit unavailable: '.$e->getMessage());

                return;
            }

            if ($waitMs <= 0) {
                return;
            }

            usleep(min(1000, $waitMs) * 1000);
        }
    }

    /**
     * What the Rust worker needs for its TMDB requests (`tmdb::Config`), or null when TMDB
     * isn't configured.
     *
     * @return array{api_key: string, language: string, rate_limit: int}|null
     */
    public function rustConfig(): ?array
    {
        if (! $this->isConfigured()) {
            return null;
        }

        return [
            'api_key' => (string) $this->apiKey,
            'language' => $this->language,
            'rate_limit' => $this->rateLimit,
        ];
    }

    /**
     * Extract year from a title string.
     *
     * @param  string  $title  Title that may contain year in format "Title (YYYY)" or "Title YYYY" or "Title YYYY 4KUHD"
     * @return int|null The extracted year or null
     */
    public static function extractYearFromTitle(string $title): ?int
    {
        // Match year in parentheses first: "Title (2023)"
        if (preg_match('/\((\d{4})\)/', $title, $matches)) {
            $year = (int) $matches[1];
            if ($year >= 1900 && $year <= (int) date('Y') + 2) {
                return $year;
            }
        }

        // Match year before quality suffix: "Title 2023 4KUHD"
        if (preg_match('/\s(\d{4})\s*(?:4K|UHD|HD|FHD|720p|1080p|2160p)/i', $title, $matches)) {
            $year = (int) $matches[1];
            if ($year >= 1900 && $year <= (int) date('Y') + 2) {
                return $year;
            }
        }

        // Match year before language/version tag: "Title 2023 VOSTFR", "Title 1998 GER", "Title 2003 Français"
        if (preg_match('/\s(\d{4})\s+(?:VOSTFR|VOSTR|VOST|VFF|VFQ|VF|VO|DE|EN|FR|GER|ENG|FRE|FRA|German|English|French|Fran[cç]ais|Deutsch|Multi|Dual|Audio)\s*$/iu', $title, $matches)) {
            $year = (int) $matches[1];
            if ($year >= 1900 && $year <= (int) date('Y') + 2) {
                return $year;
            }
        }

        // Match year at end: "Title 2023"
        if (preg_match('/\s(\d{4})\s*$/', $title, $matches)) {
            $year = (int) $matches[1];
            if ($year >= 1900 && $year <= (int) date('Y') + 2) {
                return $year;
            }
        }

        return null;
    }

    /**
     * Search for TV series and return multiple results for manual selection.
     *
     * @param  string  $query  The search query (title)
     * @param  int|null  $year  The release year (optional)
     * @param  string|null  $language  Override the default language (optional)
     * @return array Returns array of search results with poster, name, year, overview
     */
    public function searchTvSeriesManual(string $query, ?int $year = null, ?string $language = null): array
    {
        if (! $this->isConfigured()) {
            Log::warning('TMDB API key not configured');

            return [];
        }

        [$idMatch, $idOnly] = $this->resolveManualIdQuery($query, 'tv', $language);
        $fallback = $idMatch ? [$idMatch] : [];
        if ($idOnly) {
            return $fallback;
        }

        $this->waitForRateLimit();

        try {
            // Auto-extract year from the raw query if none provided, then normalize
            // the query so localized/quality/language tags don't break the API match.
            $year = $year ?? self::extractYearFromTitle($query);
            $rawQuery = $query;
            $query = $this->normalizeTitle($query);

            $params = [
                'api_key' => $this->apiKey,
                'query' => $query,
                'language' => $language ?? $this->language,
                'include_adult' => false,
            ];

            if ($year) {
                $params['first_air_date_year'] = $year;
            }

            Log::debug('TMDB: Manual TV search', [
                'raw_query' => $rawQuery,
                'query' => $query,
                'year' => $year,
                'language' => $params['language'],
            ]);

            $response = Http::timeout(15)->get(self::BASE_URL.'/search/tv', $params);

            if (! $response->successful()) {
                Log::warning('TMDB manual TV search failed', [
                    'query' => $query,
                    'status' => $response->status(),
                ]);

                return $fallback;
            }

            $results = collect($response->json('results', []))
                ->take(10)
                ->map(fn (array $result): array => $this->mapManualTvResult($result))
                ->all();

            return $this->prependManualIdMatch($idMatch, $results);
        } catch (\Exception $e) {
            Log::error('TMDB manual TV search exception', [
                'query' => $query,
                'error' => $e->getMessage(),
            ]);

            return $fallback;
        }
    }

    /**
     * Search for movies and return multiple results for manual selection.
     *
     * @param  string  $query  The search query (title)
     * @param  int|null  $year  The release year (optional)
     * @param  string|null  $language  Override the default language (optional)
     * @return array Returns array of search results with poster, title, year, overview
     */
    public function searchMovieManual(string $query, ?int $year = null, ?string $language = null): array
    {
        if (! $this->isConfigured()) {
            Log::warning('TMDB API key not configured');

            return [];
        }

        [$idMatch, $idOnly] = $this->resolveManualIdQuery($query, 'movie', $language);
        $fallback = $idMatch ? [$idMatch] : [];
        if ($idOnly) {
            return $fallback;
        }

        $this->waitForRateLimit();

        try {
            // Auto-extract year from the raw query if none provided, then normalize
            // the query so localized/quality/language tags don't break the API match.
            $year = $year ?? self::extractYearFromTitle($query);
            $rawQuery = $query;
            $query = $this->normalizeTitle($query);

            $params = [
                'api_key' => $this->apiKey,
                'query' => $query,
                'language' => $language ?? $this->language,
                'include_adult' => false,
            ];

            if ($year) {
                $params['primary_release_year'] = $year;
            }

            Log::debug('TMDB: Manual movie search', [
                'raw_query' => $rawQuery,
                'query' => $query,
                'year' => $year,
                'language' => $params['language'],
            ]);

            $response = Http::timeout(15)->get(self::BASE_URL.'/search/movie', $params);

            if (! $response->successful()) {
                Log::warning('TMDB manual movie search failed', [
                    'query' => $query,
                    'status' => $response->status(),
                ]);

                return $fallback;
            }

            $results = collect($response->json('results', []))
                ->take(10)
                ->map(fn (array $result): array => $this->mapManualMovieResult($result))
                ->all();

            return $this->prependManualIdMatch($idMatch, $results);
        } catch (\Exception $e) {
            Log::error('TMDB manual movie search exception', [
                'query' => $query,
                'error' => $e->getMessage(),
            ]);

            return $fallback;
        }
    }

    /**
     * Resolve a manual search query that names a TMDB ID directly.
     *
     * A bare number ("603") is looked up by ID and still title-searched, since
     * plenty of titles are numeric ("1917", "24"). An explicit "tmdb:603" or a
     * themoviedb.org link is an ID lookup only. A link for the other media type
     * (a /tv/ link in a movie search) resolves to no match, as TMDB movie and TV
     * IDs are separate namespaces.
     *
     * @param  'tv'|'movie'  $type
     * @return array{0: array<string, mixed>|null, 1: bool} [ID match, whether to skip the title search]
     */
    protected function resolveManualIdQuery(string $query, string $type, ?string $language = null): array
    {
        $query = trim($query);

        if (preg_match('~themoviedb\.org/(?:[a-z]{2}(?:-[A-Z]{2})?/)?(movie|tv)/(\d+)~i', $query, $matches)) {
            $idMatch = strtolower($matches[1]) === $type
                ? $this->findManualResultById($type, (int) $matches[2], $language)
                : null;

            return [$idMatch, true];
        }

        if (preg_match('/^tmdb\s*[:#-]?\s*(\d+)$/i', $query, $matches)) {
            return [$this->findManualResultById($type, (int) $matches[1], $language), true];
        }

        if (preg_match('/^\d+$/', $query)) {
            return [$this->findManualResultById($type, (int) $query, $language), false];
        }

        return [null, false];
    }

    /**
     * Fetch a single TMDB title by ID, shaped like a manual search result.
     *
     * @param  'tv'|'movie'  $type
     * @return array<string, mixed>|null
     */
    protected function findManualResultById(string $type, int $tmdbId, ?string $language = null): ?array
    {
        if ($tmdbId <= 0) {
            return null;
        }

        $this->waitForRateLimit();

        try {
            $response = Http::timeout(15)->get(self::BASE_URL."/{$type}/{$tmdbId}", [
                'api_key' => $this->apiKey,
                'language' => $language ?? $this->language,
            ]);

            if (! $response->successful() || ! $response->json('id')) {
                return null;
            }

            // The details endpoints return the same fields the mappers read from search results
            return $type === 'tv'
                ? $this->mapManualTvResult($response->json())
                : $this->mapManualMovieResult($response->json());
        } catch (\Exception $e) {
            Log::error('TMDB manual ID lookup exception', [
                'type' => $type,
                'tmdb_id' => $tmdbId,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    /**
     * Put the ID match first and drop it from the title results if repeated.
     *
     * @param  array<string, mixed>|null  $idMatch
     * @param  array<int, array<string, mixed>>  $results
     * @return array<int, array<string, mixed>>
     */
    protected function prependManualIdMatch(?array $idMatch, array $results): array
    {
        if (! $idMatch) {
            return $results;
        }

        $others = array_filter($results, fn (array $result): bool => (int) $result['id'] !== (int) $idMatch['id']);

        return [$idMatch, ...array_values($others)];
    }

    /**
     * @param  array<string, mixed>  $result  A TMDB TV search result or details payload
     * @return array<string, mixed>
     */
    protected function mapManualTvResult(array $result): array
    {
        return [
            'id' => $result['id'],
            'name' => $result['name'] ?? $result['original_name'] ?? 'Unknown',
            'original_name' => $result['original_name'] ?? null,
            'first_air_date' => $result['first_air_date'] ?? null,
            'year' => ! empty($result['first_air_date']) ? substr($result['first_air_date'], 0, 4) : null,
            'overview' => Str::limit($result['overview'] ?? '', 200),
            'poster_path' => $result['poster_path'] ?? null,
            'vote_average' => $result['vote_average'] ?? null,
            'origin_country' => implode(', ', $result['origin_country'] ?? []),
        ];
    }

    /**
     * @param  array<string, mixed>  $result  A TMDB movie search result or details payload
     * @return array<string, mixed>
     */
    protected function mapManualMovieResult(array $result): array
    {
        return [
            'id' => $result['id'],
            'title' => $result['title'] ?? $result['original_title'] ?? 'Unknown',
            'name' => $result['title'] ?? $result['original_title'] ?? 'Unknown',
            'original_title' => $result['original_title'] ?? null,
            'original_name' => $result['original_title'] ?? null,
            'release_date' => $result['release_date'] ?? null,
            'year' => ! empty($result['release_date']) ? substr($result['release_date'], 0, 4) : null,
            'overview' => Str::limit($result['overview'] ?? '', 200),
            'poster_path' => $result['poster_path'] ?? null,
            'vote_average' => $result['vote_average'] ?? null,
        ];
    }

    /**
     * Apply a manually selected TMDB result to a series.
     *
     * @param  int  $tmdbId  The TMDB ID to apply
     * @return array|null Returns the full metadata with external IDs, or null on error
     */
    public function applyTvSeriesSelection(int $tmdbId): ?array
    {
        if (! $this->isConfigured()) {
            return null;
        }

        $this->waitForRateLimit();

        try {
            // Get external IDs (TVDB, IMDB)
            $externalIds = $this->getTvExternalIds($tmdbId);

            // Get series details for the name
            $params = [
                'api_key' => $this->apiKey,
                'language' => $this->language,
            ];

            $response = Http::timeout(15)->get(self::BASE_URL."/tv/{$tmdbId}", $params);

            if (! $response->successful()) {
                Log::warning('TMDB: Failed to get TV series details', [
                    'tmdb_id' => $tmdbId,
                    'status' => $response->status(),
                ]);

                return null;
            }

            $details = $response->json();

            return [
                'tmdb_id' => $tmdbId,
                'tvdb_id' => $externalIds['tvdb_id'] ?? null,
                'imdb_id' => $externalIds['imdb_id'] ?? null,
                'name' => $details['name'] ?? null,
                'original_name' => $details['original_name'] ?? null,
                'first_air_date' => $details['first_air_date'] ?? null,
                'confidence' => 100, // Manual selection = 100% confidence
            ];
        } catch (\Exception $e) {
            Log::error('TMDB: Error applying TV series selection', [
                'tmdb_id' => $tmdbId,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    /**
     * Apply a manually selected TMDB result to a movie/VOD.
     *
     * @param  int  $tmdbId  The TMDB ID to apply
     * @return array|null Returns the full metadata with external IDs, or null on error
     */
    public function applyMovieSelection(int $tmdbId): ?array
    {
        if (! $this->isConfigured()) {
            return null;
        }

        $this->waitForRateLimit();

        try {
            // Get external IDs (IMDB)
            $externalIds = $this->getMovieExternalIds($tmdbId);

            // Get movie details for the title
            $params = [
                'api_key' => $this->apiKey,
                'language' => $this->language,
            ];

            $response = Http::timeout(15)->get(self::BASE_URL."/movie/{$tmdbId}", $params);

            if (! $response->successful()) {
                Log::warning('TMDB: Failed to get movie details', [
                    'tmdb_id' => $tmdbId,
                    'status' => $response->status(),
                ]);

                return null;
            }

            $details = $response->json();

            return [
                'tmdb_id' => $tmdbId,
                'imdb_id' => $externalIds['imdb_id'] ?? null,
                'title' => $details['title'] ?? null,
                'original_title' => $details['original_title'] ?? null,
                'release_date' => $details['release_date'] ?? null,
                'confidence' => 100, // Manual selection = 100% confidence
            ];
        } catch (\Exception $e) {
            Log::error('TMDB: Error applying movie selection', [
                'tmdb_id' => $tmdbId,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    /**
     * Get detailed information about a TV series season including episodes.
     *
     * @param  int  $tmdbId  The TMDB ID of the TV series
     * @param  int  $seasonNumber  The season number
     * @return array|null Season details with episodes or null on error
     */
    public function getSeasonDetails(int $tmdbId, int $seasonNumber): ?array
    {
        $this->waitForRateLimit();

        try {
            $response = $this->requestSeasonDetails($tmdbId, $seasonNumber);

            if (! $response->successful()) {
                $this->logSeasonDetailsFailure($tmdbId, $seasonNumber, $response->status());

                return null;
            }

            return $this->mapSeasonDetails((array) $response->json(), $seasonNumber);
        } catch (\Exception $e) {
            $this->logSeasonDetailsError($tmdbId, $seasonNumber, $e);

            return null;
        }
    }

    /**
     * Retrieve a season while preserving the distinction between absence and failures.
     *
     * Unlike getSeasonDetails(), the response is validated against the requested season
     * and a verified TMDB "resource not found" is reported separately from errors.
     *
     * @return array{status: 'found'|'not_found'|'error', payload?: array<string, mixed>}
     */
    public function getSeasonDetailsResult(int $tmdbId, int $seasonNumber): array
    {
        if ($tmdbId < 1 || $seasonNumber < 0 || ! $this->isConfigured()) {
            return ['status' => 'error'];
        }

        $cacheKey = $this->seasonResultCacheKey($tmdbId, $seasonNumber);
        $cached = Cache::get($cacheKey);
        if (is_array($cached)) {
            /** @var array{status: 'found'|'not_found', payload?: array<string, mixed>} $cached */
            return $cached;
        }

        try {
            $this->waitForRateLimit();
            $response = $this->requestSeasonDetails($tmdbId, $seasonNumber);

            if ($response->status() === 404 && $this->isTmdbResourceNotFound($response->json())) {
                $result = ['status' => 'not_found'];
                Cache::put($cacheKey, $result, now()->addHour());

                return $result;
            }

            if (! $response->successful()) {
                $this->logSeasonDetailsFailure($tmdbId, $seasonNumber, $response->status());

                return ['status' => 'error'];
            }

            $data = $response->json();
            if (! $this->isValidSeasonDetails($data, $seasonNumber)) {
                return ['status' => 'error'];
            }

            $result = ['status' => 'found', 'payload' => $this->mapSeasonDetails($data, $seasonNumber)];
            Cache::put($cacheKey, $result, now()->addHour());

            return $result;
        } catch (\Throwable $e) {
            $this->logSeasonDetailsError($tmdbId, $seasonNumber, $e);

            return ['status' => 'error'];
        }
    }

    /**
     * Look up several seasons of one series, appending them (and their videos) to
     * the series request instead of making one request per season.
     *
     * Each season gets the same result as getSeasonDetailsResult(), and shares its
     * cache. A season TMDB does not list for the series is left out of the result.
     * TMDB caps appends at 20 per request, so each request covers 10 seasons.
     *
     * @param  array<int, int>  $seasonNumbers
     * @return array<int, array{status: 'found'|'not_found'|'error', payload?: array<string, mixed>}> keyed by season number
     */
    public function getSeasonDetailsResults(int $tmdbId, array $seasonNumbers): array
    {
        $seasonNumbers = array_values(array_unique(array_filter($seasonNumbers, fn ($number) => $number >= 0)));

        if ($tmdbId < 1 || ! $this->isConfigured()) {
            return array_fill_keys($seasonNumbers, ['status' => 'error']);
        }

        $results = [];
        $pending = [];

        foreach ($seasonNumbers as $seasonNumber) {
            $cached = Cache::get($this->seasonResultCacheKey($tmdbId, $seasonNumber));

            if (is_array($cached)) {
                $results[$seasonNumber] = $cached;
            } else {
                $pending[] = $seasonNumber;
            }
        }

        foreach (array_chunk($pending, 10) as $group) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(self::BASE_URL."/tv/{$tmdbId}", [
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'append_to_response' => collect($group)
                        ->flatMap(fn (int $number) => ["season/{$number}", "season/{$number}/videos"])
                        ->implode(','),
                ]);
            } catch (\Throwable $e) {
                Log::error('TMDB get seasons error', [
                    'tmdb_id' => $tmdbId,
                    'seasons' => $group,
                    'error' => $e->getMessage(),
                ]);

                $results += array_fill_keys($group, ['status' => 'error']);

                continue;
            }

            if ($response->status() === 404 && $this->isTmdbResourceNotFound($response->json())) {
                // TMDB has no such series, so it lists none of these seasons.
                continue;
            }

            $data = $response->json();

            if (! $response->successful() || ! is_array($data['seasons'] ?? null)) {
                Log::warning('TMDB: Failed to get seasons', [
                    'tmdb_id' => $tmdbId,
                    'seasons' => $group,
                    'status' => $response->status(),
                ]);

                $results += array_fill_keys($group, ['status' => 'error']);

                continue;
            }

            $listedSeasons = collect($data['seasons'])
                ->filter(fn ($season) => is_array($season) && isset($season['season_number']))
                ->keyBy('season_number');

            foreach ($group as $seasonNumber) {
                $listedSeason = $listedSeasons->get($seasonNumber);

                if ($listedSeason === null) {
                    continue;
                }

                $season = $data["season/{$seasonNumber}"] ?? null;

                if (! is_array($season)) {
                    // TMDB lists the season but left it out of the append, so ask for it
                    // directly to tell a missing season apart from a failed lookup.
                    $results[$seasonNumber] = $this->getSeasonDetailsResult($tmdbId, $seasonNumber);

                    continue;
                }

                // Appended seasons carry `_id` rather than `id`; the season list has the real ID.
                $season['id'] ??= $listedSeason['id'] ?? null;
                $season['videos'] = $data["season/{$seasonNumber}/videos"] ?? [];

                if (! $this->isValidSeasonDetails($season, $seasonNumber)) {
                    $this->logSeasonDetailsFailure($tmdbId, $seasonNumber, $response->status());
                    $results[$seasonNumber] = ['status' => 'error'];

                    continue;
                }

                $result = ['status' => 'found', 'payload' => $this->mapSeasonDetails($season, $seasonNumber)];
                Cache::put($this->seasonResultCacheKey($tmdbId, $seasonNumber), $result, now()->addHour());
                $results[$seasonNumber] = $result;
            }
        }

        return $results;
    }

    private function seasonResultCacheKey(int $tmdbId, int $seasonNumber): string
    {
        return "tmdb_season_result_v1_{$tmdbId}_{$seasonNumber}_{$this->language}";
    }

    private function requestSeasonDetails(int $tmdbId, int $seasonNumber): Response
    {
        return Http::timeout(15)->get(
            self::BASE_URL."/tv/{$tmdbId}/season/{$seasonNumber}",
            [
                'api_key' => $this->apiKey,
                'language' => $this->language,
                'append_to_response' => 'videos',
            ]
        );
    }

    /**
     * Pick the first YouTube video of an allowed type from a TMDB response's
     * appended `videos` and return its watch URL.
     *
     * @param  array<string, mixed>  $data
     * @param  list<string>  $types
     */
    private function pickYoutubeTrailer(array $data, array $types): ?string
    {
        $trailer = collect($data['videos']['results'] ?? [])
            ->first(fn ($video) => ($video['site'] ?? null) === 'YouTube'
                && in_array($video['type'] ?? null, $types, true)
                && ! empty($video['key']));

        return $trailer ? 'https://www.youtube.com/watch?v='.$trailer['key'] : null;
    }

    /**
     * Map a TMDB season response to the shape shared by both season lookups.
     *
     * `season_id` is TMDB's ID for the season itself, not the series ID used to request it.
     *
     * @param  array<string, mixed>  $data
     * @return array<string, mixed>
     */
    private function mapSeasonDetails(array $data, int $seasonNumber): array
    {
        $posterPath = $data['poster_path'] ?? null;

        return [
            'season_id' => $data['id'] ?? null,
            'season_number' => $data['season_number'] ?? $seasonNumber,
            'name' => $data['name'] ?? null,
            'overview' => $data['overview'] ?? null,
            'air_date' => $data['air_date'] ?? null,
            'poster_path' => $posterPath,
            'poster_url' => is_string($posterPath) ? "https://image.tmdb.org/t/p/w500{$posterPath}" : null,
            'youtube_trailer' => $this->pickYoutubeTrailer($data, ['Trailer', 'Teaser']),
            'episodes' => collect($data['episodes'] ?? [])->map(function ($episode) {
                return [
                    'id' => $episode['id'] ?? null,
                    'tmdb_id' => $episode['id'] ?? null,
                    'episode_number' => $episode['episode_number'] ?? null,
                    'name' => $episode['name'] ?? null,
                    'overview' => $episode['overview'] ?? null,
                    'air_date' => $episode['air_date'] ?? null,
                    'still_path' => $episode['still_path'] ?? null,
                    'vote_average' => $episode['vote_average'] ?? null,
                    'vote_count' => $episode['vote_count'] ?? null,
                    'runtime' => $episode['runtime'] ?? null,
                ];
            })->toArray(),
        ];
    }

    /**
     * @phpstan-assert-if-true array<string, mixed> $data
     */
    private function isValidSeasonDetails(mixed $data, int $seasonNumber): bool
    {
        if (! is_array($data)
            || ! is_int($data['id'] ?? null)
            || $data['id'] < 1
            || ($data['season_number'] ?? null) !== $seasonNumber
            || ! is_array($data['episodes'] ?? null)
            || ! array_is_list($data['episodes'])) {
            return false;
        }

        foreach ($data['episodes'] as $episode) {
            if (! is_array($episode)) {
                return false;
            }
        }

        return true;
    }

    /**
     * TMDB status code 34 is its documented "resource not found" response.
     */
    private function isTmdbResourceNotFound(mixed $data): bool
    {
        return is_array($data) && ($data['status_code'] ?? null) === 34;
    }

    private function logSeasonDetailsFailure(int $tmdbId, int $seasonNumber, int $status): void
    {
        Log::warning('TMDB: Failed to get season details', [
            'tmdb_id' => $tmdbId,
            'season' => $seasonNumber,
            'status' => $status,
        ]);
    }

    private function logSeasonDetailsError(int $tmdbId, int $seasonNumber, \Throwable $e): void
    {
        Log::error('TMDB get season details error', [
            'tmdb_id' => $tmdbId,
            'season' => $seasonNumber,
            'error' => $e->getMessage(),
        ]);
    }

    /**
     * Fetch trending content (movies + TV or a specific type).
     *
     * @param  string  $mediaType  'all', 'movie', or 'tv'
     * @param  string  $timeWindow  'day' or 'week'
     * @param  int  $page  1-based TMDB page number. Each page returns ~20 items.
     * @return array<int, array<string, mixed>>
     */
    public function getTrending(string $mediaType = 'all', string $timeWindow = 'week', int $page = 1): array
    {
        if (! $this->isConfigured()) {
            return [];
        }

        $cacheKey = "tmdb_trending_{$mediaType}_{$timeWindow}_{$page}_{$this->language}";

        return Cache::remember($cacheKey, now()->addMinutes(30), function () use ($mediaType, $timeWindow, $page) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(
                    self::BASE_URL."/trending/{$mediaType}/{$timeWindow}",
                    [
                        'api_key' => $this->apiKey,
                        'language' => $this->language,
                        'page' => $page,
                    ]
                );

                if (! $response->successful()) {
                    return [];
                }

                return collect($response->json()['results'] ?? [])
                    ->map(fn ($item) => $this->normalizeDiscoverResult($item, $item['media_type'] ?? $mediaType))
                    ->filter(fn ($item) => $item['tmdb_id'] > 0 && in_array($item['media_type'], ['movie', 'tv'], true))
                    ->values()
                    ->all();
            } catch (\Exception $e) {
                Log::error('TMDB: getTrending error', ['error' => $e->getMessage()]);

                return [];
            }
        });
    }

    /**
     * Fetch popular movies.
     *
     * @return array<int, array<string, mixed>>
     */
    public function getPopularMovies(int $page = 1): array
    {
        if (! $this->isConfigured()) {
            return [];
        }

        $cacheKey = "tmdb_popular_movies_{$page}_{$this->language}";

        return Cache::remember($cacheKey, now()->addMinutes(30), function () use ($page) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(self::BASE_URL.'/movie/popular', [
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'page' => $page,
                ]);

                if (! $response->successful()) {
                    return [];
                }

                return collect($response->json()['results'] ?? [])
                    ->map(fn ($item) => $this->normalizeDiscoverResult($item, 'movie'))
                    ->filter(fn ($item) => $item['tmdb_id'] > 0)
                    ->values()
                    ->all();
            } catch (\Exception $e) {
                Log::error('TMDB: getPopularMovies error', ['error' => $e->getMessage()]);

                return [];
            }
        });
    }

    /**
     * Fetch popular TV series.
     *
     * @return array<int, array<string, mixed>>
     */
    public function getPopularTv(int $page = 1): array
    {
        if (! $this->isConfigured()) {
            return [];
        }

        $cacheKey = "tmdb_popular_tv_{$page}_{$this->language}";

        return Cache::remember($cacheKey, now()->addMinutes(30), function () use ($page) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(self::BASE_URL.'/tv/popular', [
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'page' => $page,
                ]);

                if (! $response->successful()) {
                    return [];
                }

                return collect($response->json()['results'] ?? [])
                    ->map(fn ($item) => $this->normalizeDiscoverResult($item, 'tv'))
                    ->filter(fn ($item) => $item['tmdb_id'] > 0)
                    ->values()
                    ->all();
            } catch (\Exception $e) {
                Log::error('TMDB: getPopularTv error', ['error' => $e->getMessage()]);

                return [];
            }
        });
    }

    /**
     * Fetch upcoming movies.
     *
     * @return array<int, array<string, mixed>>
     */
    public function getUpcomingMovies(int $page = 1): array
    {
        if (! $this->isConfigured()) {
            return [];
        }

        $cacheKey = "tmdb_upcoming_movies_{$page}_{$this->language}";

        return Cache::remember($cacheKey, now()->addHours(1), function () use ($page) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(self::BASE_URL.'/movie/upcoming', [
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'page' => $page,
                ]);

                if (! $response->successful()) {
                    return [];
                }

                return collect($response->json()['results'] ?? [])
                    ->map(fn ($item) => $this->normalizeDiscoverResult($item, 'movie'))
                    ->filter(fn ($item) => $item['tmdb_id'] > 0)
                    ->values()
                    ->all();
            } catch (\Exception $e) {
                Log::error('TMDB: getUpcomingMovies error', ['error' => $e->getMessage()]);

                return [];
            }
        });
    }

    /**
     * Fetch movies currently in theatres ("now playing"). Mirrors
     * getUpcomingMovies() — endpoint `/movie/now_playing`, same cache TTL
     * (1 hr) since theatre lineups shift on the same order of magnitude.
     *
     * @return array<int, array<string, mixed>>
     */
    public function getNowPlayingMovies(int $page = 1): array
    {
        if (! $this->isConfigured()) {
            return [];
        }

        $cacheKey = "tmdb_now_playing_movies_{$page}_{$this->language}";

        return Cache::remember($cacheKey, now()->addHours(1), function () use ($page) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(self::BASE_URL.'/movie/now_playing', [
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'page' => $page,
                ]);

                if (! $response->successful()) {
                    return [];
                }

                return collect($response->json()['results'] ?? [])
                    ->map(fn ($item) => $this->normalizeDiscoverResult($item, 'movie'))
                    ->filter(fn ($item) => $item['tmdb_id'] > 0)
                    ->values()
                    ->all();
            } catch (\Exception $e) {
                Log::error('TMDB: getNowPlayingMovies error', ['error' => $e->getMessage()]);

                return [];
            }
        });
    }

    /**
     * Fetch movie genre list.
     *
     * @return array<int, array{id: int, name: string}>
     */
    public function getMovieGenres(): array
    {
        if (! $this->isConfigured()) {
            return [];
        }

        $cacheKey = 'tmdb_genres_movie_'.$this->language;
        $cached = Cache::get($cacheKey);
        if (is_array($cached) && $cached !== []) {
            return $cached;
        }

        $this->waitForRateLimit();

        try {
            $response = Http::timeout(15)->get(self::BASE_URL.'/genre/movie/list', [
                'api_key' => $this->apiKey,
                'language' => $this->language,
            ]);

            if (! $response->successful()) {
                return [];
            }

            $genres = collect($response->json()['genres'] ?? [])
                ->map(fn ($g) => ['id' => (int) $g['id'], 'name' => $g['name']])
                ->all();

            // Only cache a real result - never a failed/empty lookup, or a single
            // transient outage would suppress genre data for 24h.
            if ($genres !== []) {
                Cache::put($cacheKey, $genres, now()->addHours(24));
            }

            return $genres;
        } catch (\Exception $e) {
            Log::error('TMDB: getMovieGenres error', ['error' => $e->getMessage()]);

            return [];
        }
    }

    /**
     * Fetch TV genre list.
     *
     * @return array<int, array{id: int, name: string}>
     */
    public function getTvGenres(): array
    {
        if (! $this->isConfigured()) {
            return [];
        }

        $cacheKey = 'tmdb_genres_tv_'.$this->language;
        $cached = Cache::get($cacheKey);
        if (is_array($cached) && $cached !== []) {
            return $cached;
        }

        $this->waitForRateLimit();

        try {
            $response = Http::timeout(15)->get(self::BASE_URL.'/genre/tv/list', [
                'api_key' => $this->apiKey,
                'language' => $this->language,
            ]);

            if (! $response->successful()) {
                return [];
            }

            $genres = collect($response->json()['genres'] ?? [])
                ->map(fn ($g) => ['id' => (int) $g['id'], 'name' => $g['name']])
                ->all();

            // See getMovieGenres(): never cache a failed/empty lookup.
            if ($genres !== []) {
                Cache::put($cacheKey, $genres, now()->addHours(24));
            }

            return $genres;
        } catch (\Exception $e) {
            Log::error('TMDB: getTvGenres error', ['error' => $e->getMessage()]);

            return [];
        }
    }

    /**
     * Discover movies with optional filters.
     *
     * @param  array<string, mixed>  $params  TMDB /discover/movie query params
     * @return array<int, array<string, mixed>>
     */
    /**
     * Discover movies with optional filters.
     *
     * @param  array<string, mixed>  $params  TMDB /discover/movie query params
     * @return array{results: array<int, array<string, mixed>>, total_pages: int}
     */
    public function discoverMovies(array $params = []): array
    {
        if (! $this->isConfigured()) {
            return ['results' => [], 'total_pages' => 0];
        }

        $cacheKey = 'tmdb_discover_movie_'.md5(serialize($params)).'_'.$this->language;

        return Cache::remember($cacheKey, now()->addMinutes(30), function () use ($params) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(self::BASE_URL.'/discover/movie', array_merge([
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'sort_by' => 'popularity.desc',
                ], $params));

                if (! $response->successful()) {
                    return ['results' => [], 'total_pages' => 0];
                }

                $json = $response->json();

                return [
                    'results' => collect($json['results'] ?? [])
                        ->map(fn ($item) => $this->normalizeDiscoverResult($item, 'movie'))
                        ->filter(fn ($item) => $item['tmdb_id'] > 0)
                        ->values()
                        ->all(),
                    'total_pages' => (int) ($json['total_pages'] ?? 1),
                ];
            } catch (\Exception $e) {
                Log::error('TMDB: discoverMovies error', ['error' => $e->getMessage()]);

                return ['results' => [], 'total_pages' => 0];
            }
        });
    }

    /**
     * Discover TV series with optional filters.
     *
     * @param  array<string, mixed>  $params  TMDB /discover/tv query params
     * @return array<int, array<string, mixed>>
     */
    /**
     * Discover TV series with optional filters.
     *
     * @param  array<string, mixed>  $params  TMDB /discover/tv query params
     * @return array{results: array<int, array<string, mixed>>, total_pages: int}
     */
    public function discoverTv(array $params = []): array
    {
        if (! $this->isConfigured()) {
            return ['results' => [], 'total_pages' => 0];
        }

        $cacheKey = 'tmdb_discover_tv_'.md5(serialize($params)).'_'.$this->language;

        return Cache::remember($cacheKey, now()->addMinutes(30), function () use ($params) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(self::BASE_URL.'/discover/tv', array_merge([
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'sort_by' => 'popularity.desc',
                ], $params));

                if (! $response->successful()) {
                    return ['results' => [], 'total_pages' => 0];
                }

                $json = $response->json();

                return [
                    'results' => collect($json['results'] ?? [])
                        ->map(fn ($item) => $this->normalizeDiscoverResult($item, 'tv'))
                        ->filter(fn ($item) => $item['tmdb_id'] > 0)
                        ->values()
                        ->all(),
                    'total_pages' => (int) ($json['total_pages'] ?? 1),
                ];
            } catch (\Exception $e) {
                Log::error('TMDB: discoverTv error', ['error' => $e->getMessage()]);

                return ['results' => [], 'total_pages' => 0];
            }
        });
    }

    /**
     * Fetch available streaming providers for a media type + region, sorted by display priority.
     *
     * @return array<int, array{id: int, name: string, logo: string|null}>
     */
    public function getWatchProviders(string $mediaType = 'movie', string $region = 'US'): array
    {
        if (! $this->isConfigured()) {
            return [];
        }

        $cacheKey = "tmdb_watch_providers_{$mediaType}_{$region}";

        return Cache::remember($cacheKey, now()->addDay(), function () use ($mediaType, $region) {
            try {
                $response = Http::timeout(15)->get(self::BASE_URL."/watch/providers/{$mediaType}", [
                    'api_key' => $this->apiKey,
                    'watch_region' => $region,
                    'language' => $this->language,
                ]);

                if (! $response->successful()) {
                    return [];
                }

                return collect($response->json()['results'] ?? [])
                    ->sortBy('display_priority')
                    ->map(fn ($p) => [
                        'id' => $p['provider_id'],
                        'name' => $p['provider_name'],
                        'logo' => ! empty($p['logo_path'])
                            ? 'https://image.tmdb.org/t/p/w45'.$p['logo_path']
                            : null,
                    ])
                    ->values()
                    ->all();
            } catch (\Exception $e) {
                Log::error('TMDB: getWatchProviders error', ['error' => $e->getMessage()]);

                return [];
            }
        });
    }

    /**
     * Resolve the TMDB result list for a single dynamic-group rule across all
     * requested pages, deduplicated by tmdb_id.
     *
     * Shared by SyncDynamicGroups (which only needs the ids) and the playlist
     * form's per-rule preview action (which also displays titles) so the two
     * can never drift apart. Every underlying list endpoint caches per page,
     * so repeated calls (e.g. re-opening the preview) are cheap.
     *
     * @param  string  $type  'vod' or 'series'
     * @param  string  $source  trending|popular|now_playing|upcoming|top_genre|tmdb_network|provider
     * @param  array<string, mixed>  $params  The rule's tmdb_params
     * @return array<int, array<string, mixed>> Normalized discover results (tmdb_id, title, year, …)
     */
    public function collectDynamicGroupResults(string $type, string $source, array $params): array
    {
        $pages = (int) ($params['pages'] ?? 3);
        $pages = max(1, min(self::MAX_DYNAMIC_GROUP_PAGES, $pages));
        $results = [];

        switch ($source) {
            case 'trending':
                $mediaType = $type === 'series' ? 'tv' : 'movie';
                $window = (string) ($params['time_window'] ?? 'week');
                for ($p = 1; $p <= $pages; $p++) {
                    $results = array_merge($results, $this->getTrending($mediaType, $window, $p));
                }
                break;

            case 'popular':
                for ($p = 1; $p <= $pages; $p++) {
                    $page = $type === 'series'
                        ? $this->getPopularTv($p)
                        : $this->getPopularMovies($p);
                    $results = array_merge($results, $page);
                }
                break;

            case 'now_playing':
                if ($type !== 'vod') {
                    break;
                }
                for ($p = 1; $p <= $pages; $p++) {
                    $results = array_merge($results, $this->getNowPlayingMovies($p));
                }
                break;

            case 'upcoming':
                if ($type !== 'vod') {
                    break;
                }
                for ($p = 1; $p <= $pages; $p++) {
                    $results = array_merge($results, $this->getUpcomingMovies($p));
                }
                break;

            case 'top_genre':
                $genreId = (int) ($params['genre_id'] ?? 0);
                if ($genreId <= 0) {
                    break;
                }
                $discoverParams = [
                    'with_genres' => $genreId,
                    'sort_by' => 'vote_average.desc',
                    'vote_count.gte' => 200,
                ];
                $results = $this->collectDiscoverPages(
                    fn (int $p) => $type === 'series'
                        ? $this->discoverTv($discoverParams + ['page' => $p])
                        : $this->discoverMovies($discoverParams + ['page' => $p]),
                    $pages,
                );
                break;

            case 'tmdb_network':
                if ($type !== 'series') {
                    break;
                }
                $networkId = (int) ($params['network_id'] ?? 0);
                if ($networkId <= 0) {
                    break;
                }
                $results = $this->collectDiscoverPages(
                    fn (int $p) => $this->discoverTv([
                        'with_networks' => $networkId,
                        'page' => $p,
                    ]),
                    $pages,
                );
                break;

            case 'provider':
                $providerId = (int) ($params['provider_id'] ?? 0);
                if ($providerId <= 0) {
                    break;
                }
                $region = strtoupper((string) ($params['region'] ?? 'US'));
                $discoverParams = [
                    'with_watch_providers' => $providerId,
                    'watch_region' => $region,
                ];
                $results = $this->collectDiscoverPages(
                    fn (int $p) => $type === 'series'
                        ? $this->discoverTv($discoverParams + ['page' => $p])
                        : $this->discoverMovies($discoverParams + ['page' => $p]),
                    $pages,
                );
                break;

            default:
                // Unknown source — skip silently. Validated at the form layer
                // but defensive coding here means a future source added to
                // the enum without updating this switch fails open (no rows).
                break;
        }

        return collect($results)
            ->unique(fn (array $item): int => (int) ($item['tmdb_id'] ?? 0))
            ->values()
            ->all();
    }

    /**
     * Drive the paged discover calls and stop when TMDB reports it has no
     * more pages.
     *
     * @param  callable(int): array{results: array<int, array<string, mixed>>, total_pages: int}  $discover
     * @return array<int, array<string, mixed>>
     */
    private function collectDiscoverPages(callable $discover, int $maxPages): array
    {
        $all = [];
        $totalPages = PHP_INT_MAX;

        for ($p = 1; $p <= $maxPages && $p <= $totalPages; $p++) {
            $page = $discover($p);
            $all = array_merge($all, $page['results'] ?? []);
            $totalPages = (int) ($page['total_pages'] ?? $p);
        }

        return $all;
    }

    /**
     * Normalize a single TMDB discover/trending result to the standard discover card shape.
     *
     * @param  array<string, mixed>  $item
     * @return array<string, mixed>
     */
    private function normalizeDiscoverResult(array $item, string $mediaType = 'movie'): array
    {
        $title = $mediaType === 'tv'
            ? ($item['name'] ?? $item['title'] ?? 'Unknown')
            : ($item['title'] ?? $item['name'] ?? 'Unknown');

        $date = $mediaType === 'tv'
            ? ($item['first_air_date'] ?? null)
            : ($item['release_date'] ?? null);

        return [
            'tmdb_id' => (int) ($item['id'] ?? 0),
            'title' => $title,
            'media_type' => $mediaType,
            'year' => $date ? substr((string) $date, 0, 4) : null,
            'overview' => $item['overview'] ?? null,
            'poster_url' => ! empty($item['poster_path']) ? 'https://image.tmdb.org/t/p/w500'.$item['poster_path'] : null,
            'backdrop_url' => ! empty($item['backdrop_path']) ? 'https://image.tmdb.org/t/p/original'.$item['backdrop_path'] : null,
            'vote_average' => isset($item['vote_average']) && $item['vote_average'] > 0
                ? round((float) $item['vote_average'], 1)
                : null,
            'genre_ids' => $item['genre_ids'] ?? [],
        ];
    }

    /**
     * Fetch a person's TMDB profile (name, photo, bio).
     *
     * @return array{name: string, photo: ?string, bio: ?string}|null
     */
    public function getPersonDetails(int $personId): ?array
    {
        if (! $this->isConfigured() || $personId <= 0) {
            return null;
        }

        $cacheKey = "tmdb_person_{$personId}_{$this->language}";

        return Cache::remember($cacheKey, now()->addDay(), function () use ($personId) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(self::BASE_URL."/person/{$personId}", [
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                ]);

                if (! $response->successful()) {
                    return null;
                }

                $data = $response->json();

                return [
                    'name' => $data['name'] ?? 'Unknown',
                    'photo' => ! empty($data['profile_path'])
                        ? 'https://image.tmdb.org/t/p/w185'.$data['profile_path']
                        : null,
                    'bio' => $data['biography'] ?? null,
                ];
            } catch (\Exception $e) {
                Log::error('TMDB getPersonDetails error', [
                    'person_id' => $personId,
                    'error' => $e->getMessage(),
                ]);

                return null;
            }
        });
    }

    /**
     * Fetch a person's combined movie + TV filmography from TMDB.
     *
     * @return array<int, array<string, mixed>>
     */
    public function getPersonCombinedCredits(int $personId): array
    {
        if (! $this->isConfigured() || $personId <= 0) {
            return [];
        }

        $cacheKey = "tmdb_person_combined_credits_{$personId}_{$this->language}";

        return Cache::remember($cacheKey, now()->addDay(), function () use ($personId) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(self::BASE_URL."/person/{$personId}/combined_credits", [
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                ]);

                if (! $response->successful()) {
                    return [];
                }

                $cast = $response->json()['cast'] ?? [];

                return collect($cast)
                    ->map(function ($item) {
                        $mediaType = $item['media_type'] ?? 'movie';
                        $title = $mediaType === 'tv'
                            ? ($item['name'] ?? $item['original_name'] ?? 'Unknown')
                            : ($item['title'] ?? $item['original_title'] ?? 'Unknown');
                        $date = $mediaType === 'tv'
                            ? ($item['first_air_date'] ?? null)
                            : ($item['release_date'] ?? null);
                        $year = $date ? substr((string) $date, 0, 4) : null;
                        $yearInt = $year !== null ? (int) $year : 0;
                        $sortDate = $date ?? '0000-00-00';

                        return [
                            'tmdb_id' => (int) ($item['id'] ?? 0),
                            'title' => $title,
                            'media_type' => $mediaType,
                            'character' => $item['character'] ?? null,
                            'year' => $year,
                            'year_int' => $yearInt,
                            'sort_date' => $sortDate,
                            'poster_url' => ! empty($item['poster_path'])
                                ? 'https://image.tmdb.org/t/p/w500'.$item['poster_path']
                                : null,
                        ];
                    })
                    ->filter(fn ($item) => $item['tmdb_id'] > 0)
                    ->sortByDesc('sort_date')
                    ->values()
                    ->all();
            } catch (\Exception $e) {
                Log::error('TMDB getPersonCombinedCredits error', [
                    'person_id' => $personId,
                    'error' => $e->getMessage(),
                ]);

                return [];
            }
        });
    }

    /**
     * Search for a person by name on TMDB. Returns the top match's TMDB id, or null.
     *
     * Used as a fallback when a filmography page is opened with only a name and
     * no personId (e.g. older cached cast data that lacks the person id field).
     */
    public function searchPersonIdByName(string $name): ?int
    {
        if (! $this->isConfigured() || trim($name) === '') {
            return null;
        }

        $cacheKey = 'tmdb_person_search_'.md5($name.'_'.$this->language);

        $id = Cache::remember($cacheKey, now()->addDay(), function () use ($name) {
            $this->waitForRateLimit();

            try {
                $response = Http::timeout(15)->get(self::BASE_URL.'/search/person', [
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'query' => $name,
                    'include_adult' => 'false',
                ]);

                if (! $response->successful()) {
                    return null;
                }

                $first = $response->json()['results'][0] ?? null;

                return $first ? (int) $first['id'] : null;
            } catch (\Exception $e) {
                Log::error('TMDB searchPersonIdByName error', [
                    'name' => $name,
                    'error' => $e->getMessage(),
                ]);

                return null;
            }
        });

        return $id ?: null;
    }

    /**
     * Get all seasons for a TV series.
     *
     * Pass $withEpisodesFor to also attach each listed season's `episodes`
     * (runtime, vote_average, ...) in the same request via TMDB's
     * `append_to_response=season/N` - TMDB caps appends at 20 per request, so
     * anything past that is ignored rather than costing extra calls.
     *
     * Pass $nullOnError to get null (instead of []) when the lookup failed, so a
     * caller can tell a failure apart from a series TMDB verifiably has no seasons
     * for (an empty season list, or TMDB's "resource not found").
     *
     * @param  int  $tmdbId  The TMDB ID of the TV series
     * @param  array<int, int>  $withEpisodesFor  Season numbers to attach episodes for
     * @return array|null Array of season data, or null on failure when $nullOnError is set
     */
    public function getAllSeasons(int $tmdbId, array $withEpisodesFor = [], bool $nullOnError = false): ?array
    {
        $failed = $nullOnError ? null : [];

        $this->waitForRateLimit();

        $appendSeasons = array_slice(array_values(array_unique($withEpisodesFor)), 0, 20);

        try {
            $response = Http::timeout(15)->get(
                self::BASE_URL."/tv/{$tmdbId}",
                array_filter([
                    'api_key' => $this->apiKey,
                    'language' => $this->language,
                    'append_to_response' => implode(',', array_map(fn ($number) => "season/{$number}", $appendSeasons)),
                ], fn ($value) => $value !== '')
            );

            if ($response->status() === 404 && $this->isTmdbResourceNotFound($response->json())) {
                return [];
            }

            if (! $response->successful()) {
                Log::warning('TMDB: Failed to get TV series for seasons', [
                    'tmdb_id' => $tmdbId,
                    'status' => $response->status(),
                ]);

                return $failed;
            }

            $data = $response->json();
            if (! is_array($data['seasons'] ?? null)) {
                return $failed;
            }

            return array_map(function ($season) use ($data) {
                $appended = $data['season/'.($season['season_number'] ?? '')] ?? null;
                if (is_array($appended['episodes'] ?? null)) {
                    $season['episodes'] = $appended['episodes'];
                }

                return $season;
            }, $data['seasons']);
        } catch (\Exception $e) {
            Log::error('TMDB get all seasons error', [
                'tmdb_id' => $tmdbId,
                'error' => $e->getMessage(),
            ]);

            return $failed;
        }
    }
}
