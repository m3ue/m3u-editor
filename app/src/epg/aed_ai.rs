//! `AedAiRegexSuggestionService`: the prompt that asks the configured AI provider to fill an AED
//! profile from sample channel titles, and the answer read back into the profile's fields.

use serde_json::{Map, Value, json};

/// `languageOptions()`: the output languages offered, then Custom.
pub const LANGUAGES: [&str; 10] = [
    "English",
    "German",
    "French",
    "Spanish",
    "Italian",
    "Portuguese",
    "Dutch",
    "Polish",
    "Turkish",
    "Custom",
];

/// The fields a suggestion fills, with `defaultSuggestions()`.
pub fn defaults() -> Map<String, Value> {
    let Value::Object(defaults) = json!({
        "title_regex": "",
        "team_delimiter": "",
        "time_regex": "",
        "time_format": "",
        "date_regex": "",
        "date_format": "",
        "source_timezone": "UTC",
        "output_timezone": "UTC",
        "event_duration_minutes": 180,
        "title_format": "{title}",
        "description_format": "",
        "pre_event_format": "",
        "post_event_format": "",
        "no_event_format": "{channel}",
        "category": "",
    }) else {
        unreachable!()
    };
    defaults
}

/// `defaultLanguage()`: the language of the user's locale, else English.
pub fn default_language(locale: &str) -> &'static str {
    match locale.replace('_', "-").to_lowercase().as_str() {
        "de" | "de-de" | "de-at" | "de-ch" => "German",
        "fr" | "fr-fr" | "fr-ca" => "French",
        "es" | "es-es" | "es-mx" => "Spanish",
        "it" | "it-it" => "Italian",
        "pt" | "pt-br" | "pt-pt" => "Portuguese",
        "nl" | "nl-nl" => "Dutch",
        "pl" | "pl-pl" => "Polish",
        "tr" | "tr-tr" => "Turkish",
        _ => "English",
    }
}

fn normalized(language: &str) -> &str {
    match language.trim() {
        "" => "English",
        language => language,
    }
}

/// `buildSystemPrompt()`.
pub fn system_prompt(language: &str) -> String {
    let language = normalized(language);
    format!(
        r#"You are an expert PHP regex engineer for IPTV AED profiles.

Analyse IPTV channel titles and return one JSON object that fills the complete AED profile. Return only JSON. No markdown. No code fences. No explanation.

Rules:
- Return exactly these keys: title_regex, team_delimiter, time_regex, time_format, date_regex, date_format, source_timezone, output_timezone, event_duration_minutes, title_format, description_format, pre_event_format, post_event_format, no_event_format, category.
- Use PHP regex fragments without delimiters. Do not wrap regex with slashes.
- Regex patterns must work with preg_match('/' . pattern . '/u', title).
- Prefer capture group 1 for extracted title, time, and date.
- For title_regex, extract the meaningful event name. Do not include numeric prefixes, channel branding, quality tags, language tags, or trailing date/time blocks.
- If home and away teams are clear, set team_delimiter to a literal delimiter that splits the final title. Otherwise use an empty string.
- For time_regex, capture only the time string. For date_regex, capture only the date string.
- For time_format and date_format, use PHP date formats that match the captured strings. Separate alternatives with | when needed.
- Infer source_timezone from explicit timezone abbreviations. ET, EST, EDT means America/New_York. CT, CST, CDT means America/Chicago. MT, MST, MDT means America/Denver. PT, PST, PDT means America/Los_Angeles. GMT or UTC means UTC. BST means Europe/London. CET or CEST means Europe/Paris.
- Set output_timezone to the user's desired display timezone when obvious from the samples. Otherwise use UTC.
- Set event_duration_minutes to a reasonable duration based on the samples. Use 180 when unknown.
- Output formats may use only these variables: {{title}}, {{team1}}, {{team2}}, {{channel}}, {{date}}, {{time}}, {{time_until}}.
- Keep variable names exactly unchanged and in English, including braces.
- Write all human-facing text in {language}. This includes title_format wording, description_format wording, pre_event_format, post_event_format, no_event_format, and category.
- category should be a concise EPG category in {language} when possible. Prefer a simple category such as Sports, Movie, Series, News, Kids, Documentary, Music, or Education translated to {language}.
- Never return null. Use empty strings only when the field should be left blank.

Example JSON shape:
{{"title_regex":"^EVENT\\s*\\d+:\\s*(.+?)\\s*\\(","team_delimiter":" vs ","time_regex":"(\\d{{1,2}}:\\d{{2}}\\s*[AP]M)\\s+ET","time_format":"g:i A","date_regex":"\\((\\d{{1,2}}\\.\\d{{1,2}})","date_format":"n.j","source_timezone":"America/New_York","output_timezone":"Europe/Berlin","event_duration_minutes":180,"title_format":"{{title}}","description_format":"{{title}} am {{date}} um {{time}}","pre_event_format":"Live in {{time_until}}: {{title}}","post_event_format":"Sendeschluss","no_event_format":"{{channel}}","category":"Sport"}}"#
    )
}

/// `buildUserPrompt()`: up to 20 titles, those shaped `Prefix: event` preferred.
pub fn user_prompt(titles: &[String], language: &str) -> String {
    let titles: Vec<&str> = titles
        .iter()
        .map(|title| title.trim())
        .filter(|title| !title.is_empty())
        .collect();
    let structured: Vec<&str> = titles
        .iter()
        .copied()
        .filter(|title| {
            title
                .find(':')
                .is_some_and(|at| title[at + 1..].trim_start().chars().next().is_some())
        })
        .collect();
    let preferred = if structured.is_empty() { titles } else { structured };
    let samples = preferred.into_iter().take(20).collect::<Vec<_>>().join("\n");
    format!(
        "Target output language: {}\n\nAnalyse these channel titles:\n\n{samples}",
        normalized(language)
    )
}

/// `parseResponse()`: the JSON object in the answer (code fences dropped), its known fields
/// over the defaults. `None` when there's no JSON object to read.
pub fn parse(text: &str) -> Option<Map<String, Value>> {
    let text = text.trim();
    let object = match (text.find('{'), text.rfind('}')) {
        (Some(start), Some(end)) if start < end => &text[start..=end],
        _ => text,
    };
    let Ok(Value::Object(suggested)) = serde_json::from_str::<Value>(object) else {
        return None;
    };
    let mut fields = defaults();
    for (name, value) in fields.iter_mut() {
        if let Some(suggestion) = suggested.get(name) {
            *value = suggestion.clone();
        }
    }
    Some(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_object_out_of_a_fenced_answer() {
        let fields = parse("```json\n{\"title_regex\":\"^(.+)$\",\"category\":\"Sport\",\"extra\":1}\n```").unwrap();
        assert_eq!(fields["title_regex"], json!("^(.+)$"));
        assert_eq!(fields["category"], json!("Sport"));
        assert_eq!(fields["no_event_format"], json!("{channel}"));
        assert!(!fields.contains_key("extra"));
        assert!(parse("no json here").is_none());
    }

    #[test]
    fn prefers_structured_titles_and_the_locale_language() {
        let titles = vec![
            "ESPN".to_owned(),
            "PPV 1: Team A vs Team B".to_owned(),
            "PPV 2:".to_owned(),
        ];
        assert!(user_prompt(&titles, "").ends_with("channel titles:\n\nPPV 1: Team A vs Team B"));
        assert!(user_prompt(&titles, "German").starts_with("Target output language: German"));
        assert_eq!(default_language("de_AT"), "German");
        assert_eq!(default_language("zh_CN"), "English");
        assert!(system_prompt("French").contains("Write all human-facing text in French."));
        assert!(system_prompt("French").contains("{title}, {team1}"));
    }
}
