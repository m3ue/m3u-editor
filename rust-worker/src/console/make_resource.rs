//! `make:resource`, in place of `make:filament-resource`: a UI page on the resource kit
//! (`http::handlers::ui::resource`) listing a model, with its policy, search, sort, pages and delete actions,
//! from the stubs in `stubs/`, in a domain's module (`http::handlers::ui::<domain>`, made if it's new). It
//! registers the page's module and routes in the domain, and marks its sidebar entry as ported.

use std::fs;
use std::path::Path;

use laravel::console::{Console, command};

const HANDLER_STUB: &str = include_str!("../../stubs/resource.rs.stub");
const PAGE_STUB: &str = include_str!("../../stubs/resource-page.tsx.stub");

/// Where `make:resource` adds routes in a domain's `mod.rs`.
pub const ROUTES_MARKER: &str = "// make:resource adds routes above this line";

/// Where `make:resource` adds a new domain's routes in `src/http/handlers/ui/mod.rs`.
pub const DOMAINS_MARKER: &str = "// make:resource adds domains above this line";

/// A new domain's `mod.rs`, before its first page is registered.
const DOMAIN_MODULE: &str = "//! TODO say what this domain's pages cover.\n\nuse laravel::prelude::*;\n\n/// The domain's pages.\npub(super) fn routes(route: &mut Router) {\n    // make:resource adds routes above this line\n}\n";

/// Create a UI page listing a model, on the resource kit.
#[command("make:resource")]
pub async fn make_resource(
    /// The model, as named in `crate::models` (e.g. Network).
    model: String,
    /// The UI domain the page belongs to, its module under `src/http/handlers/ui` (e.g. `epg`, `playlists`).
    #[arg(long)]
    domain: String,
    /// The page's path. Defaults to the model's plural in kebab case (/networks).
    #[arg(long)]
    path: Option<String>,
    /// The page's title. Defaults to the model's plural in words (Networks).
    #[arg(long)]
    title: Option<String>,
    /// The model's fields to show as columns, comma separated. Defaults to `name`, else `id`.
    #[arg(long)]
    columns: Option<String>,
    /// Admins only, rather than each user seeing their own records (by `user_id`).
    #[arg(long)]
    admin: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    let root = std::env::current_dir()?;
    if !root.join("src/http/handlers/ui/resource/mod.rs").is_file() {
        console.error("Run make:resource from the worker's directory (rust-worker).");
        return Ok(());
    }
    let Some(fields) = model_fields(&root.join("src/models"), &model) else {
        console.error(format!("No `pub struct {model}` model in src/models."));
        return Ok(());
    };
    let columns: Vec<String> = match columns {
        Some(columns) => columns.split(',').map(|column| column.trim().to_owned()).collect(),
        None if fields.iter().any(|(name, _)| name == "name") => vec!["name".to_owned()],
        None => vec!["id".to_owned()],
    };
    let Some(columns) = columns
        .iter()
        .map(|column| fields.iter().find(|(name, _)| name == column).cloned().ok_or(column))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|column| console.error(format!("{model} has no `{column}` field.")))
        .ok()
    else {
        return Ok(());
    };
    if domain.is_empty()
        || !domain
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        console.error("The domain is a module name in snake case (e.g. `epg`).");
        return Ok(());
    }
    let owned = !admin;
    if owned && !fields.iter().any(|(name, _)| name == "user_id") {
        console.error(format!(
            "{model} has no `user_id` field to scope by: pass --admin for an admins-only page."
        ));
        return Ok(());
    }

    let spec = Spec::new(&model, path, title, columns, owned);
    let domain_dir = root.join(format!("src/http/handlers/ui/{domain}"));
    let handler = domain_dir.join(format!("{}.rs", spec.module));
    let page = root.join(format!("resources/js/pages/{}/Index.tsx", spec.page_dir));
    for file in [&handler, &page] {
        if file.exists() {
            console.error(format!("{} already exists.", relative(&root, file)));
            return Ok(());
        }
    }

    let domain_module = domain_dir.join("mod.rs");
    if !domain_module.exists() {
        let routes = root.join("src/http/handlers/ui/mod.rs");
        let Some(source) = register_domain(&fs::read_to_string(&routes)?, &domain) else {
            console.error(format!(
                "Couldn't find `{DOMAINS_MARKER}` in src/http/handlers/ui/mod.rs: add the `{domain}` domain yourself."
            ));
            return Ok(());
        };
        fs::create_dir_all(&domain_dir)?;
        fs::write(&domain_module, DOMAIN_MODULE)?;
        fs::write(&routes, source)?;
        console.success(format!(
            "Created the {domain} domain in {}",
            relative(&root, &domain_module)
        ));
    }

    fs::write(&handler, spec.render(HANDLER_STUB))?;
    fs::create_dir_all(page.parent().expect("a page has a directory"))?;
    fs::write(&page, spec.render(PAGE_STUB))?;
    console.success(format!("Created {}", relative(&root, &handler)));
    console.success(format!("Created {}", relative(&root, &page)));

    let shown = relative(&root, &domain_module);
    match register(&fs::read_to_string(&domain_module)?, &spec) {
        Some(source) => {
            fs::write(&domain_module, source)?;
            console.success(format!("Registered its module and routes in {shown}"));
        }
        None => console.error(format!(
            "Couldn't find `{ROUTES_MARKER}` in {shown}: add the module and routes yourself."
        )),
    }

    let panel = root.join("src/http/handlers/ui/not_ported.rs");
    if let Some(source) = fs::read_to_string(&panel)
        .ok()
        .and_then(|source| port_index(&source, &spec.path))
    {
        fs::write(&panel, source)?;
        console.success(format!("Took {} over in src/http/handlers/ui/not_ported.rs", spec.path));
    }

    let navigation = root.join("resources/js/components/navigation.ts");
    if let Some(source) = fs::read_to_string(&navigation)
        .ok()
        .and_then(|source| mark_ported(&source, &spec.path))
    {
        fs::write(&navigation, source)?;
        console.success("Marked its sidebar entry as ported");
    } else {
        console.line(format!("No sidebar entry for {} to mark as ported.", spec.path));
    }

    console.line("");
    console.line("Next:");
    console.line("  - Fill in the module's doc comment, columns, actions and policy.");
    console.line("  - Add its new strings to every lang/*.json, then run `php artisan lang:merge-conflicts`.");
    console.line("  - Run `m3ue-worker wayfinder:generate` and `npm run build`.");
    Ok(())
}

/// What a resource's files are built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    model: String,
    /// The handler's module (`networks`).
    module: String,
    /// The pages directory (`networks`).
    page_dir: String,
    path: String,
    title: String,
    /// The variable for one record (`network`).
    var: String,
    columns: Vec<(String, String)>,
    owned: bool,
}

impl Spec {
    pub fn new(
        model: &str,
        path: Option<String>,
        title: Option<String>,
        columns: Vec<(String, String)>,
        owned: bool,
    ) -> Self {
        let words = split_words(model);
        let mut plural = words.clone();
        if let Some(last) = plural.last_mut() {
            *last = pluralize(last);
        }
        let lower: Vec<String> = plural.iter().map(|word| word.to_lowercase()).collect();
        let path = path
            .map(|path| format!("/{}", path.trim_matches('/')))
            .unwrap_or_else(|| format!("/{}", lower.join("-")));
        Self {
            model: model.to_owned(),
            module: lower.join("_"),
            page_dir: lower.join("-"),
            path,
            title: title.unwrap_or_else(|| plural.join(" ")),
            var: words
                .iter()
                .map(|word| word.to_lowercase())
                .collect::<Vec<_>>()
                .join("_"),
            columns,
            owned,
        }
    }

    fn page(&self) -> String {
        format!("{}/Index", self.page_dir)
    }

    /// The stub with its placeholders filled.
    pub fn render(&self, stub: &str) -> String {
        let quoted = |names: Vec<&str>| {
            names
                .iter()
                .map(|name| format!("\"{name}\""))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let texts: Vec<&str> = self
            .columns
            .iter()
            .filter(|(_, kind)| is_text(kind))
            .map(|(name, _)| name.as_str())
            .collect();
        let sortable: Vec<&str> = self
            .columns
            .iter()
            .filter(|(_, kind)| !kind.starts_with("Option<Vec") && !kind.starts_with("Vec"))
            .map(|(name, _)| name.as_str())
            .collect();
        let columns = self
            .columns
            .iter()
            .map(|(name, kind)| {
                let label = split_words(&pascal(name)).join(" ");
                let column = if kind == "bool" { "boolean" } else { "text" };
                let sortable = if sortable.contains(&name.as_str()) {
                    ".sortable()"
                } else {
                    ""
                };
                format!("            Column::{column}(\"{name}\", \"{label}\"){sortable},")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let cells = self
            .columns
            .iter()
            .map(|(name, kind)| format!("                .cell(\"{name}\", {})", cell(name, kind)))
            .collect::<Vec<_>>()
            .join("\n");
        let (policy, scope) = if self.owned {
            (
                format!(
                    "    pub fn view_any(_user: &User) -> bool {{\n        true\n    }}\n\n    pub fn delete(user: &User, {var}: &{model}) -> bool {{\n        {var}.user_id == user.id\n    }}",
                    var = self.var,
                    model = self.model
                ),
                format!(".filter({}::user_id.eq(user.id))", self.model),
            )
        } else {
            (
                format!(
                    "    pub fn view_any(user: &User) -> bool {{\n        user.is_admin\n    }}\n\n    pub fn delete(user: &User, _{var}: &{model}) -> bool {{\n        user.is_admin\n    }}",
                    var = self.var,
                    model = self.model
                ),
                String::new(),
            )
        };
        stub.replace("{{ model }}", &self.model)
            .replace("{{ title }}", &self.title)
            .replace("{{ words }}", &self.title.to_lowercase())
            .replace("{{ page }}", &self.page())
            .replace("{{ path }}", &self.path)
            .replace("{{ var }}", &self.var)
            .replace("{{ policy }}", &policy)
            .replace("{{ scope }}", &scope)
            .replace("{{ searchable }}", &quoted(texts))
            .replace("{{ sortable }}", &quoted(sortable))
            .replace("{{ columns }}", &columns)
            .replace("{{ cells }}", &cells)
    }
}

/// The routes file with the resource's module and routes added, `None` without the marker.
pub fn register(source: &str, spec: &Spec) -> Option<String> {
    let marker = source.find(ROUTES_MARKER)?;
    let indent: String = source[..marker]
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect();
    let (module, path) = (&spec.module, &spec.path);
    let routes = format!(
        "route.get(\"{path}\", {module}::index);\n{indent}route.delete(\"{path}\", {module}::destroy_selected);\n{indent}route.delete(\"{path}/{{record}}\", {module}::destroy);\n{indent}"
    );
    let mut source = format!("{}{routes}{}", &source[..marker], &source[marker..]);

    // The module, in order among the others
    let declaration = format!("mod {module};");
    let lines: Vec<&str> = source.lines().collect();
    let modules: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            line.starts_with("mod ") || line.starts_with("pub mod ") || line.starts_with("pub(crate) mod ")
        })
        .map(|(index, _)| index)
        .collect();
    let name_of = |line: &str| {
        line.rsplit(' ')
            .next()
            .unwrap_or_default()
            .trim_end_matches(';')
            .to_owned()
    };
    let first_use = lines.iter().position(|line| line.starts_with("use "));
    let mut lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    match modules
        .iter()
        .find(|index| name_of(lines[**index].as_str()) > *module)
        .copied()
        .or_else(|| modules.last().map(|last| last + 1))
    {
        Some(at) => lines.insert(at, declaration),
        // A new domain's first module goes above its imports
        None => {
            let at = first_use?;
            lines.insert(at, String::new());
            lines.insert(at, declaration);
        }
    }
    source = lines.join("\n") + "\n";
    Some(source)
}

/// `src/http/handlers/ui/mod.rs` with a new domain's module and routes added, `None` without the marker.
pub fn register_domain(source: &str, domain: &str) -> Option<String> {
    let marker = source.find(DOMAINS_MARKER)?;
    let indent: String = source[..marker]
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect();
    let source = format!(
        "{}{domain}::routes(route);\n{indent}{}",
        &source[..marker],
        &source[marker..]
    );
    let lines: Vec<&str> = source.lines().collect();
    let name_of = |line: &str| {
        line.rsplit(' ')
            .next()
            .unwrap_or_default()
            .trim_end_matches(';')
            .to_owned()
    };
    let modules: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            line.starts_with("mod ") || line.starts_with("pub mod ") || line.starts_with("pub(crate) mod ")
        })
        .map(|(index, _)| index)
        .collect();
    let at = modules
        .iter()
        .find(|index| name_of(lines[**index]).as_str() > domain)
        .copied()
        .or_else(|| modules.last().map(|last| last + 1))?;
    let mut lines: Vec<String> = lines.into_iter().map(str::to_owned).collect();
    lines.insert(at, format!("mod {domain};"));
    Some(lines.join("\n") + "\n")
}

/// `not_ported.rs` with the path's list page added to `PORTED`, `None` when it isn't an old
/// panel path (or is already ported). The pages under it stay not ported.
pub fn port_index(source: &str, path: &str) -> Option<String> {
    let segment = path.trim_start_matches('/');
    if segment.contains('/') || !source.contains(&format!("    \"{segment}\",\n")) {
        return None;
    }
    let opening = "const PORTED: &[&str] = &[";
    let start = source.find(opening)? + opening.len();
    let end = start + source[start..].find("];")?;
    let mut ported: Vec<String> = source[start..end]
        .split(',')
        .map(|entry| entry.trim().trim_matches('"').to_owned())
        .filter(|entry| !entry.is_empty())
        .collect();
    if ported.iter().any(|entry| entry == segment) {
        return None;
    }
    ported.push(segment.to_owned());
    ported.sort();
    let list = ported
        .iter()
        .map(|entry| format!("\"{entry}\""))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("{}{list}{}", &source[..start], &source[end..]))
}

/// `navigation.ts` with the entry or tab at `path` marked `ported: true`, `None` without one.
pub fn mark_ported(source: &str, path: &str) -> Option<String> {
    let href = format!("href: '{path}'");
    let start = source
        .find(&format!("{href},"))
        .or_else(|| source.find(&format!("{href} }}")))?;
    let line_end = source[start..].find('\n').map_or(source.len(), |end| start + end);
    if source[start..line_end].contains("ported:") {
        return None;
    }
    Some(format!(
        "{}{href}, ported: true{}",
        &source[..start],
        &source[start + href.len()..]
    ))
}

/// A model's fields and their types, from `pub struct {model} {` in a file under `models`.
fn model_fields(models: &Path, model: &str) -> Option<Vec<(String, String)>> {
    let opening = format!("pub struct {model} {{");
    fs::read_dir(models).ok()?.flatten().find_map(|entry| {
        let source = fs::read_to_string(entry.path()).ok()?;
        let body = &source[source.find(&opening)? + opening.len()..];
        let body = &body[..body.find("\n}")?];
        Some(
            body.lines()
                .filter_map(|line| {
                    let (name, kind) = line.trim().strip_prefix("pub ")?.split_once(':')?;
                    Some((name.trim().to_owned(), kind.trim().trim_end_matches(',').to_owned()))
                })
                .collect(),
        )
    })
}

fn is_text(kind: &str) -> bool {
    kind == "String" || kind == "Option<String>"
}

/// The cell's value for a field: JSON-ready types as they are, others as text.
fn cell(name: &str, kind: &str) -> String {
    match kind {
        "String" | "Option<String>" => format!("record.{name}.clone()"),
        "bool" | "i16" | "i32" | "i64" | "f32" | "f64" | "Option<bool>" | "Option<i16>" | "Option<i32>"
        | "Option<i64>" | "Option<f64>" => format!("record.{name}"),
        kind if kind.starts_with("Option<") => format!("record.{name}.as_ref().map(ToString::to_string)"),
        _ => format!("record.{name}.to_string()"),
    }
}

/// `PlaylistAlias` as `["Playlist", "Alias"]`; `epg_map` as `["Epg", "Map"]` after `pascal`.
fn split_words(name: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for c in name.chars() {
        if c.is_uppercase() || words.is_empty() {
            words.push(c.to_string());
        } else if let Some(word) = words.last_mut() {
            word.push(c);
        }
    }
    words
}

fn pascal(snake: &str) -> String {
    snake
        .split('_')
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect()
}

fn pluralize(word: &str) -> String {
    let lower = word.to_lowercase();
    if lower.ends_with('y') && !["ay", "ey", "oy", "uy"].iter().any(|end| lower.ends_with(end)) {
        format!("{}ies", &word[..word.len() - 1])
    } else if ["s", "x", "z", "ch", "sh"].iter().any(|end| lower.ends_with(end)) {
        format!("{word}es")
    } else {
        format!("{word}s")
    }
}

fn relative(root: &Path, file: &Path) -> String {
    file.strip_prefix(root).unwrap_or(file).display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec::new(
            "PlaylistAlias",
            None,
            None,
            vec![
                ("name".to_owned(), "String".to_owned()),
                ("enabled".to_owned(), "bool".to_owned()),
                ("updated_at".to_owned(), "Option<Timestamp>".to_owned()),
            ],
            true,
        )
    }

    #[test]
    fn names_follow_the_model() {
        let spec = spec();
        assert_eq!(spec.module, "playlist_aliases");
        assert_eq!(spec.page_dir, "playlist-aliases");
        assert_eq!(spec.path, "/playlist-aliases");
        assert_eq!(spec.title, "Playlist Aliases");
        assert_eq!(spec.var, "playlist_alias");
        assert_eq!(pluralize("Category"), "Categories");
        assert_eq!(pluralize("Day"), "Days");
        assert_eq!(
            Spec::new("Epg", Some("epgs/".into()), None, vec![], false).path,
            "/epgs"
        );
    }

    #[test]
    fn renders_columns_cells_and_scope() {
        let handler = spec().render(HANDLER_STUB);
        assert!(!handler.contains("{{"));
        assert!(handler.contains("const SEARCHABLE: &[&str] = &[\"name\"];"));
        assert!(handler.contains("Column::boolean(\"enabled\", \"Enabled\").sortable(),"));
        assert!(handler.contains("Column::text(\"updated_at\", \"Updated At\").sortable(),"));
        assert!(handler.contains(".cell(\"updated_at\", record.updated_at.as_ref().map(ToString::to_string))"));
        assert!(handler.contains("PlaylistAlias::query().filter(PlaylistAlias::user_id.eq(user.id))"));
        assert!(handler.contains("playlist_alias.user_id == user.id"));
        assert!(handler.contains("\"/playlist-aliases/{key}\""));
        assert!(!spec().render(PAGE_STUB).contains("{{"));
    }

    #[test]
    fn registers_the_module_and_routes() {
        let source = "mod auth;\nmod backups;\npub mod resource;\n\nfn routes() {\n        route.get(\"/backups\", backups::index);\n        // make:resource adds routes above this line\n}\n";
        let registered = register(source, &spec()).unwrap();
        assert_eq!(
            registered,
            "mod auth;\nmod backups;\nmod playlist_aliases;\npub mod resource;\n\nfn routes() {\n        route.get(\"/backups\", backups::index);\n        route.get(\"/playlist-aliases\", playlist_aliases::index);\n        route.delete(\"/playlist-aliases\", playlist_aliases::destroy_selected);\n        route.delete(\"/playlist-aliases/{record}\", playlist_aliases::destroy);\n        // make:resource adds routes above this line\n}\n"
        );
        assert_eq!(register("mod auth;\n", &spec()), None);
    }

    #[test]
    fn registers_a_new_domains_first_page() {
        let registered = register(DOMAIN_MODULE, &spec()).unwrap();
        assert_eq!(
            registered,
            "//! TODO say what this domain's pages cover.\n\nmod playlist_aliases;\n\nuse laravel::prelude::*;\n\n/// The domain's pages.\npub(super) fn routes(route: &mut Router) {\n    route.get(\"/playlist-aliases\", playlist_aliases::index);\n    route.delete(\"/playlist-aliases\", playlist_aliases::destroy_selected);\n    route.delete(\"/playlist-aliases/{record}\", playlist_aliases::destroy);\n    // make:resource adds routes above this line\n}\n"
        );
    }

    #[test]
    fn registers_a_new_domain() {
        let source = "mod admin;\nmod epg;\npub mod resource;\n\nfn routes() {\n            epg::routes(route);\n            // make:resource adds domains above this line\n}\n";
        assert_eq!(
            register_domain(source, "networks").unwrap(),
            "mod admin;\nmod epg;\nmod networks;\npub mod resource;\n\nfn routes() {\n            epg::routes(route);\n            networks::routes(route);\n            // make:resource adds domains above this line\n}\n"
        );
        assert_eq!(register_domain("mod epg;\n", "networks"), None);
    }

    #[test]
    fn takes_the_list_page_from_the_panel() {
        let source =
            "const PORTED: &[&str] = &[];\n\nconst PANEL_PATHS: &[&str] = &[\n    \"groups\",\n    \"networks\",\n];\n";
        let once = port_index(source, "/networks").unwrap();
        assert!(once.starts_with("const PORTED: &[&str] = &[\"networks\"];\n"));
        let twice = port_index(&once, "/groups").unwrap();
        assert!(twice.starts_with("const PORTED: &[&str] = &[\"groups\", \"networks\"];\n"));
        assert_eq!(port_index(&twice, "/groups"), None);
        assert_eq!(port_index(source, "/backups"), None);
    }

    #[test]
    fn marks_the_sidebar_entry_ported() {
        let source = "{ title: 'Networks', href: '/networks', icon: Rss },\n{ title: 'Groups', href: '/groups' },\n";
        assert_eq!(
            mark_ported(source, "/networks").unwrap(),
            "{ title: 'Networks', href: '/networks', ported: true, icon: Rss },\n{ title: 'Groups', href: '/groups' },\n"
        );
        assert_eq!(
            mark_ported(source, "/groups").unwrap(),
            "{ title: 'Networks', href: '/networks', icon: Rss },\n{ title: 'Groups', href: '/groups', ported: true },\n"
        );
        assert_eq!(mark_ported(source, "/missing"), None);
        assert_eq!(mark_ported(&mark_ported(source, "/groups").unwrap(), "/groups"), None);
    }
}
