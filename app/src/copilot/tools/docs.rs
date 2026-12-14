//! `SearchDocsTool`: the documentation, searched through the index the docs site publishes.

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::copilot::docs::{self, DOCS_URL};
use crate::copilot::{Context, Tool, schema, string};

const MAX_RESULTS: usize = 4;
const MAX_SECTION_CHARACTERS: usize = 1800;

pub struct SearchDocs;

impl Tool for SearchDocs {
    fn name(&self) -> &'static str {
        "search_docs"
    }

    fn label(&self) -> &'static str {
        "Search the documentation"
    }

    fn description(&self, _: &Context) -> String {
        "Search the M3U Editor documentation (editor, proxy, integrations, M3U TV, plugins, AI Copilot) for how features work, how to configure them, and troubleshooting. Always use this before answering \"how do I\" or \"what does\" questions, and cite the returned URL in your answer.".to_owned()
    }

    fn parameters(&self, _: &Context) -> Value {
        schema(
            json!({"query": {"type": "string", "description": "Search term or question to look up in the docs"}}),
            &["query"],
        )
    }

    fn run<'a>(&'a self, _: &'a Context, arguments: Value) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let Some(query) = string(&arguments, "query") else {
                return Ok("Please provide a search query.".to_owned());
            };
            let Some(index) = docs::load_index().await? else {
                return Ok(format!(
                    "The documentation index could not be loaded. Tell the user to browse the docs at {DOCS_URL}/docs instead."
                ));
            };
            let results = docs::search(&index, &query, MAX_RESULTS);
            if results.is_empty() {
                return Ok(format!(
                    "No documentation found matching '{query}'. Browse the docs at {DOCS_URL}/docs"
                ));
            }
            let mut lines = vec![format!("Documentation results for '{query}':"), String::new()];
            for result in results {
                lines.push(if result.heading == result.page {
                    format!("## {}", result.page)
                } else {
                    format!("## {} > {}", result.page, result.heading)
                });
                lines.push(format!("URL: {}", result.url));
                lines.push(String::new());
                lines.push(strimwidth(&result.text, MAX_SECTION_CHARACTERS));
                lines.push(String::new());
            }
            Ok(lines.join("\n"))
        })
    }
}

/// `mb_strimwidth($text, 0, $width, '...')`.
fn strimwidth(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let kept: String = text.chars().take(width - 3).collect();
    format!("{kept}...")
}
