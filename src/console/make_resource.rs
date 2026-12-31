//! `make:resource`, in place of `make:filament-resource`: a UI page on the resource kit
//! (`http::handlers::ui::resource`) listing a model, with its policy, search, sort, pages and delete actions,
//! from the stubs in `stubs/`, in a domain's module (`http::handlers::ui::<domain>`, made if it's new). With
//! `--form` it adds the create and edit pages, a form of the model's fields saved through a fill struct. It
//! registers the page's module and routes in the domain, and marks its sidebar entry as ported.

use std::fs;
use std::path::Path;

use laravel::console::{Console, command};

const HANDLER_STUB: &str = include_str!("../../stubs/resource.rs.stub");
const PAGE_STUB: &str = include_str!("../../stubs/resource-page.tsx.stub");
const FORM_STUB: &str = include_str!("../../stubs/resource-form.rs.stub");
const EDIT_PAGE_STUB: &str = include_str!("../../stubs/resource-edit.tsx.stub");

/// The fields a form leaves out unless `--fields` names them: the keys, owner and timestamps.
const NOT_FORM_FIELDS: &[&str] = &["id", "user_id", "uuid", "created_at", "updated_at"];

/// Where `make:resource` adds routes in a domain's `mod.rs`.
pub const ROUTES_MARKER: &str = "// make:resource adds routes above this line";

/// Where `make:resource` adds a new domain's routes in `src/http/handlers/ui/mod.rs`.
pub const DOMAINS_MARKER: &str = "// make:resource adds domains above this line";

/// A new domain's `mod.rs`, before its first page is registered.
const DOMAIN_MODULE: &str = "//! TODO say what this domain's pages cover.\n\nuse crate::http::access::OpenTo;\nuse laravel::prelude::*;\n\n/// The domain's pages.\npub(super) fn routes(route: &mut Router) {\n    // make:resource adds routes above this line\n}\n";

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
    /// Add create and edit pages, a form of the model's fields.
    #[arg(long)]
    form: bool,
    /// The form's fields, comma separated. Defaults to every text, number and toggle field but
    /// the keys, owner and timestamps.
    #[arg(long)]
    fields: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let root = std::env::current_dir()?;
    if !root.join("src/http/handlers/ui/resource/mod.rs").is_file() {
        console.error("Run make:resource from the project's folder.");
        return Ok(());
    }
    let Some(fields_of) = model_fields(&root.join("src/models"), &model) else {
        console.error(format!("No `pub struct {model}` model in src/models."));
        return Ok(());
    };
    let columns: Vec<String> = match columns {
        Some(columns) => columns.split(',').map(|column| column.trim().to_owned()).collect(),
        None if fields_of.iter().any(|(name, _)| name == "name") => vec!["name".to_owned()],
        None => vec!["id".to_owned()],
    };
    let Some(columns) = columns
        .iter()
        .map(|column| fields_of.iter().find(|(name, _)| name == column).cloned().ok_or(column))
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
    if owned && !fields_of.iter().any(|(name, _)| name == "user_id") {
        console.error(format!(
            "{model} has no `user_id` field to scope by: pass --admin for an admins-only page."
        ));
        return Ok(());
    }

    let form_fields = if form {
        let named: Vec<(String, String)> = match fields {
            Some(names) => {
                let mut named = Vec::new();
                for name in names.split(',').map(str::trim) {
                    let Some(field) = fields_of.iter().find(|(field, _)| field == name) else {
                        console.error(format!("{model} has no `{name}` field."));
                        return Ok(());
                    };
                    if form_field(&field.0, &field.1).is_none() {
                        console.error(format!(
                            "`{name}` is a `{}`, which the form can't draw yet: leave it out and add its field by hand.",
                            field.1
                        ));
                        return Ok(());
                    }
                    named.push(field.clone());
                }
                named
            }
            None => fields_of
                .iter()
                .filter(|(name, kind)| !NOT_FORM_FIELDS.contains(&name.as_str()) && form_field(name, kind).is_some())
                .cloned()
                .collect(),
        };
        if named.is_empty() {
            console.error(format!("{model} has no fields the form can draw: pass --fields."));
            return Ok(());
        }
        named
    } else {
        Vec::new()
    };

    let spec = Spec::new(&model, path, title, columns, owned).with_form(form_fields);
    let domain_dir = root.join(format!("src/http/handlers/ui/{domain}"));
    let (handler, form_handler) = if spec.has_form() {
        let folder = domain_dir.join(&spec.module);
        (folder.join("mod.rs"), Some(folder.join("form.rs")))
    } else {
        (domain_dir.join(format!("{}.rs", spec.module)), None)
    };
    let page = root.join(format!("resources/js/pages/{}/Index.tsx", spec.page_dir));
    let edit_page = root.join(format!("resources/js/pages/{}/Edit.tsx", spec.page_dir));
    let module_file = domain_dir.join(format!("{}.rs", spec.module));
    for file in [&handler, &page, &edit_page, &module_file] {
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

    fs::create_dir_all(handler.parent().expect("a handler has a directory"))?;
    fs::write(&handler, spec.render(HANDLER_STUB))?;
    fs::create_dir_all(page.parent().expect("a page has a directory"))?;
    fs::write(&page, spec.render(PAGE_STUB))?;
    console.success(format!("Created {}", relative(&root, &handler)));
    console.success(format!("Created {}", relative(&root, &page)));
    if let Some(form_handler) = &form_handler {
        fs::write(form_handler, spec.render(FORM_STUB))?;
        fs::write(&edit_page, spec.render(EDIT_PAGE_STUB))?;
        console.success(format!("Created {}", relative(&root, form_handler)));
        console.success(format!("Created {}", relative(&root, &edit_page)));
    }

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
    if spec.has_form() {
        console.line("  - Fill in the form's doc comment, then its fields' help, sections and validation (see the UI resources section of AGENTS.md).");
    }
    console.line("  - Add its new strings to every lang/*.json, then run `m3ue-worker lang:merge-conflicts`.");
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
    /// The form's fields, none without `--form`.
    form: Vec<(String, String)>,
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
            form: Vec::new(),
        }
    }

    /// With create and edit pages of these fields.
    pub fn with_form(mut self, fields: Vec<(String, String)>) -> Self {
        self.form = fields;
        self
    }

    fn has_form(&self) -> bool {
        !self.form.is_empty()
    }

    /// The model in words, for one record (`playlist alias`).
    fn singular(&self) -> String {
        split_words(&self.model).join(" ").to_lowercase()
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
                    "    pub fn view_any(_user: &User) -> bool {{\n        true\n    }}\n\n    pub fn update(user: &User, {var}: &{model}) -> bool {{\n        {var}.user_id == user.id\n    }}\n\n    pub fn delete(user: &User, {var}: &{model}) -> bool {{\n        {var}.user_id == user.id\n    }}",
                    var = self.var,
                    model = self.model
                ),
                format!(".filter({}::user_id.eq(user.id))", self.model),
            )
        } else {
            (
                format!(
                    "    pub fn view_any(user: &User) -> bool {{\n        user.is_admin\n    }}\n\n    pub fn update(user: &User, _{var}: &{model}) -> bool {{\n        user.is_admin\n    }}\n\n    pub fn delete(user: &User, _{var}: &{model}) -> bool {{\n        user.is_admin\n    }}",
                    var = self.var,
                    model = self.model
                ),
                String::new(),
            )
        };
        let (form_module, row_action_names, header_actions, edit_action) = if self.has_form() {
            (
                "\npub(super) mod form;\n".to_owned(),
                "\"delete\", \"edit\"",
                format!(
                    "Action::visit(\"create\", \"New {}\", \"{}/create\")",
                    self.singular(),
                    self.path
                ),
                format!(
                    "            Action::visit(\"edit\", \"Edit\", \"{}/{{key}}/edit\").icon_only(),\n",
                    self.path
                ),
            )
        } else {
            (String::new(), "\"delete\"", String::new(), String::new())
        };
        let form_fields: Vec<(String, String)> = self
            .form
            .iter()
            .filter_map(|(name, kind)| form_field(name, kind))
            .collect();
        let fields = form_fields
            .iter()
            .map(|(field, _)| format!("        {field},"))
            .collect::<Vec<_>>()
            .join("\n");
        let inputs = form_fields
            .iter()
            .map(|(_, input)| input.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let values = self
            .form
            .iter()
            .filter(|(name, kind)| form_field(name, kind).is_some())
            .map(|(name, _)| format!("        (\"{name}\".to_owned(), json!({}.{name})),", self.var))
            .collect::<Vec<_>>()
            .join("\n");
        let (owner, owner_note) = if self.owned {
            (".user_id(user.id)", " or `user_id`, which `store` sets")
        } else {
            ("", "")
        };
        stub.replace("{{ model }}", &self.model)
            .replace("{{ form_module }}", &form_module)
            .replace("{{ row_action_names }}", row_action_names)
            .replace("{{ header_actions }}", &header_actions)
            .replace("{{ edit_action }}", &edit_action)
            .replace("{{ fields }}", &fields)
            .replace("{{ inputs }}", &inputs)
            .replace("{{ values }}", &values)
            .replace("{{ owner }}", owner)
            .replace("{{ owner_note }}", owner_note)
            .replace("{{ singular }}", &self.singular())
            .replace("{{ singular_title }}", &split_words(&self.model).join(" "))
            .replace("{{ page_dir }}", &self.page_dir)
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
    let mut routes = vec![
        format!("route.get(\"{path}\", {module}::index);"),
        format!("route.delete(\"{path}\", {module}::destroy_selected);"),
        format!("route.delete(\"{path}/{{record}}\", {module}::destroy);"),
    ];
    if spec.has_form() {
        routes.extend([
            format!("route.get(\"{path}/create\", {module}::form::create);"),
            format!("route.post(\"{path}\", {module}::form::store);"),
            format!("route.get(\"{path}/{{record}}/edit\", {module}::form::edit);"),
            format!("route.put(\"{path}/{{record}}\", {module}::form::update);"),
        ]);
    }
    let access = if spec.owned { "any_user" } else { "admins" };
    let routes: String = routes.iter().map(|route| format!("{indent}    {route}\n")).collect();
    let routes = format!("route.open_to(super::gate::{access}()).group(|route| {{\n{routes}{indent}}});\n{indent}");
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

/// A form field for a model field: its `Field` and its fill struct line, or `None` for a type
/// the generator doesn't draw (timestamps, JSON, lists).
fn form_field(name: &str, kind: &str) -> Option<(String, String)> {
    let label = split_words(&pascal(name)).join(" ");
    let (field, input) = match kind {
        "String" => (
            format!("Field::text(\"{name}\", \"{label}\")"),
            format!("    #[validate(required, max_length(255), label = \"{label}\")]\n    {name}: String,"),
        ),
        "Option<String>" => (
            format!("Field::text(\"{name}\", \"{label}\")"),
            format!("    #[validate(max_length(255), label = \"{label}\")]\n    {name}: Option<String>,"),
        ),
        "bool" => (
            format!("Field::toggle(\"{name}\", \"{label}\")"),
            format!("    #[serde(default)]\n    {name}: bool,"),
        ),
        "i16" | "i32" | "i64" => (
            format!("Field::number(\"{name}\", \"{label}\", None, None)"),
            format!("    #[validate(required, label = \"{label}\")]\n    {name}: {kind},"),
        ),
        "Option<i16>" | "Option<i32>" | "Option<i64>" => (
            format!("Field::number(\"{name}\", \"{label}\", None, None)"),
            format!("    {name}: {kind},"),
        ),
        "f32" | "f64" => (
            format!("Field::number(\"{name}\", \"{label}\", None, None).step(0.01)"),
            format!("    #[validate(required, label = \"{label}\")]\n    {name}: {kind},"),
        ),
        "Option<f32>" | "Option<f64>" => (
            format!("Field::number(\"{name}\", \"{label}\", None, None).step(0.01)"),
            format!("    {name}: {kind},"),
        ),
        _ => return None,
    };
    Some((field, input))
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
    fn renders_a_form() {
        let spec = spec().with_form(vec![
            ("name".to_owned(), "String".to_owned()),
            ("enabled".to_owned(), "bool".to_owned()),
        ]);
        let handler = spec.render(HANDLER_STUB);
        assert!(handler.contains("pub(super) mod form;"));
        assert!(handler.contains(".actions(&[\"delete\", \"edit\"])"));
        assert!(handler.contains("Action::visit(\"create\", \"New playlist alias\", \"/playlist-aliases/create\")"));
        let form = spec.render(FORM_STUB);
        assert!(!form.contains("{{"));
        assert!(form.contains("#[page(\"playlist-aliases/Edit\")]"));
        assert!(form.contains("Field::text(\"name\", \"Name\"),"));
        assert!(form.contains(".rules_from::<PlaylistAliasForm>()"));
        assert!(form.contains("Field::toggle(\"enabled\", \"Enabled\"),"));
        assert!(form.contains("#[serde(default)]\n    enabled: bool,"));
        assert!(form.contains("PlaylistAlias::create().user_id(user.id).fill(input)"));
        assert!(!spec.render(EDIT_PAGE_STUB).contains("{{"));
        assert_eq!(form_field("updated_at", "Option<Timestamp>"), None);

        let routes = register(DOMAIN_MODULE, &spec).unwrap();
        assert!(routes.contains("route.get(\"/playlist-aliases/create\", playlist_aliases::form::create);"));
        assert!(routes.contains("route.put(\"/playlist-aliases/{record}\", playlist_aliases::form::update);"));
    }

    #[test]
    fn registers_the_module_and_routes() {
        let source = "mod auth;\nmod backups;\npub mod resource;\n\nfn routes() {\n        route.get(\"/backups\", backups::index);\n        // make:resource adds routes above this line\n}\n";
        let registered = register(source, &spec()).unwrap();
        assert_eq!(
            registered,
            "mod auth;\nmod backups;\nmod playlist_aliases;\npub mod resource;\n\nfn routes() {\n        route.get(\"/backups\", backups::index);\n        route.open_to(super::gate::any_user()).group(|route| {\n            route.get(\"/playlist-aliases\", playlist_aliases::index);\n            route.delete(\"/playlist-aliases\", playlist_aliases::destroy_selected);\n            route.delete(\"/playlist-aliases/{record}\", playlist_aliases::destroy);\n        });\n        // make:resource adds routes above this line\n}\n"
        );
        assert_eq!(register("mod auth;\n", &spec()), None);
    }

    #[test]
    fn registers_a_new_domains_first_page() {
        let registered = register(DOMAIN_MODULE, &spec()).unwrap();
        assert_eq!(
            registered,
            "//! TODO say what this domain's pages cover.\n\nmod playlist_aliases;\n\nuse crate::http::access::OpenTo;\nuse laravel::prelude::*;\n\n/// The domain's pages.\npub(super) fn routes(route: &mut Router) {\n    route.open_to(super::gate::any_user()).group(|route| {\n        route.get(\"/playlist-aliases\", playlist_aliases::index);\n        route.delete(\"/playlist-aliases\", playlist_aliases::destroy_selected);\n        route.delete(\"/playlist-aliases/{record}\", playlist_aliases::destroy);\n    });\n    // make:resource adds routes above this line\n}\n"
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
