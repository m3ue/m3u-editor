use std::sync::Arc;

use http::StatusCode;

use super::resolve::{RequestHead, resolve};
use super::schema::Thing;
use super::*;

const URLS: Urls<'static> = Urls {
    origin: "https://example.com",
    page: Some(Page {
        url: "https://example.com/posts/1",
        query: "",
    }),
};

fn config(defaults: Head) -> HeadConfig {
    let mut config = HeadConfig::default();
    config.defaults(defaults);
    config
}

fn page(runtime: Head) -> RequestHead {
    RequestHead {
        runtime,
        ..RequestHead::default()
    }
}

fn document_for(config: &HeadConfig, request: RequestHead, urls: &Urls<'_>) -> Document {
    let (document, problems) = render::render(&resolve(config, "Laravel", request), urls);
    assert_eq!(problems, [], "no schema problems");
    document
}

fn html(defaults: Head, runtime: Head) -> String {
    document_for(&config(defaults), page(runtime), &URLS).html()
}

fn lines(html: &str) -> Vec<&str> {
    html.lines().collect()
}

fn keys(head: &Head) -> Vec<&str> {
    head.elements.keys().map(Key::as_str).collect()
}

fn suffixed() -> Head {
    Head::new().title("Laravel").title_template("%s · Laravel")
}

#[test]
fn a_higher_layer_replaces_a_key_in_its_earlier_position() {
    let base = Head::new().meta("a", "1").meta("b", "2");
    let higher = Head::new().meta("c", "3").meta("b", "4").meta("a", "5");

    assert_eq!(
        lines(&html(Head::new(), base.overlay(higher))),
        [
            "<title>Laravel</title>",
            r#"<meta name="a" content="5">"#,
            r#"<meta name="b" content="4">"#,
            r#"<meta name="c" content="3">"#,
        ]
    );
}

#[test]
fn without_any_title_the_application_name_is_the_title() {
    let config = config(Head::new().title_template("%s · Shop"));

    assert_eq!(
        document_for(&config, RequestHead::default(), &URLS).html(),
        "<title>Laravel</title>"
    );
}

#[test]
fn page_titles_render_through_the_template_of_the_highest_layer() {
    let route = Head::new().title_template("Admin: %s");
    let request = RequestHead {
        route: Some(Arc::new(route)),
        runtime: Head::new().title("Users"),
        status: None,
    };

    assert_eq!(
        document_for(&config(suffixed()), request, &URLS).html(),
        "<title>Admin: Users</title>"
    );
    assert_eq!(
        html(suffixed(), Head::new().title_template("%s | Docs").title("Install")),
        "<title>Install | Docs</title>"
    );
}

#[test]
fn without_a_template_page_titles_end_with_the_application_name() {
    assert_eq!(
        html(Head::new(), Head::new().title("Install")),
        "<title>Install · Laravel</title>"
    );
    assert_eq!(
        html(Head::new().title_template("%s"), Head::new().title("Install")),
        "<title>Install</title>"
    );
}

#[test]
fn exact_titles_skip_the_template() {
    assert_eq!(html(suffixed(), Head::new().exact_title("Home")), "<title>Home</title>");
}

#[test]
fn title_templates_need_exactly_one_placeholder() {
    for template in ["Laravel", "%s · %s"] {
        let panic = std::panic::catch_unwind(|| Head::new().title_template(template)).unwrap_err();

        assert_eq!(
            panic.downcast_ref::<String>().map(String::as_str),
            Some(format!("the title template `{template}` must contain `%s` exactly once").as_str())
        );
    }
}

#[test]
fn runtime_metadata_wins_over_the_route_and_error_metadata_wins_over_both() {
    let mut config = config(suffixed());
    config.errors(Head::new().robots([Robots::NoIndex, Robots::Follow]));
    config.error(404, Head::new().description("Nothing here."));
    let request = |status| RequestHead {
        route: Some(Arc::new(Head::new().title("Route").description("Route page."))),
        runtime: Head::new().title("Runtime"),
        status,
    };

    assert_eq!(
        lines(&document_for(&config, request(None), &URLS).html()),
        [
            "<title>Runtime · Laravel</title>",
            r#"<meta name="description" content="Route page.">"#
        ]
    );
    assert_eq!(
        lines(&document_for(&config, request(Some(StatusCode::NOT_FOUND)), &URLS).html()),
        [
            "<title>Not Found · Laravel</title>",
            r#"<meta name="description" content="Nothing here.">"#,
            r#"<meta name="robots" content="noindex, follow">"#,
        ]
    );
    assert_eq!(
        lines(&document_for(&config, request(Some(StatusCode::FORBIDDEN)), &URLS).html()),
        [
            "<title>Forbidden · Laravel</title>",
            r#"<meta name="description" content="Route page.">"#,
            r#"<meta name="robots" content="noindex, follow">"#,
        ]
    );
}

#[test]
fn a_pages_images_replace_the_defaults_images_but_not_their_videos() {
    let defaults = Head::new()
        .og_image("https://example.com/a.jpg")
        .og_video(OgVideo::new("https://example.com/a.mp4").mime("video/mp4"));
    let expected_video = [
        r#"<meta property="og:video" content="https://example.com/a.mp4">"#,
        r#"<meta property="og:video:type" content="video/mp4">"#,
    ];

    let replaced = html(defaults.clone(), Head::new().og_image("https://example.com/b.jpg"));
    let inherited = html(defaults, Head::new());

    assert_eq!(
        lines(&replaced)[1..],
        [
            r#"<meta property="og:title" content="Laravel">"#,
            r#"<meta property="og:image" content="https://example.com/b.jpg">"#,
            expected_video[0],
            expected_video[1],
        ]
    );
    assert_eq!(
        lines(&inherited)[1..],
        [
            r#"<meta property="og:title" content="Laravel">"#,
            r#"<meta property="og:image" content="https://example.com/a.jpg">"#,
            expected_video[0],
            expected_video[1],
        ]
    );
}

#[test]
fn open_graph_falls_back_to_the_document_title_and_description() {
    let head = Head::new()
        .title("About")
        .description("Who we are.")
        .og_type(OgType::Website);

    assert_eq!(
        lines(&html(suffixed(), head)),
        [
            "<title>About · Laravel</title>",
            r#"<meta name="description" content="Who we are.">"#,
            r#"<meta property="og:type" content="website">"#,
            r#"<meta property="og:title" content="About · Laravel">"#,
            r#"<meta property="og:description" content="Who we are.">"#,
        ]
    );
}

#[test]
fn twitter_falls_back_to_open_graph_then_to_the_document() {
    let from_open_graph = Head::new()
        .title("About")
        .description("Who we are.")
        .og_title("Open Graph title")
        .og_description("Open Graph description")
        .og_image(OgImage::new("https://example.com/a.jpg").alt("A sunrise"))
        .og_image("https://example.com/b.jpg")
        .twitter_card(TwitterCard::Summary);
    let from_document = Head::new()
        .title("About")
        .description("Who we are.")
        .twitter_card(TwitterCard::SummaryLargeImage);

    let from_open_graph = html(Head::new(), from_open_graph);
    let twitter: Vec<_> = lines(&from_open_graph)
        .into_iter()
        .filter(|line| line.contains("twitter:"))
        .collect();

    assert_eq!(
        twitter,
        [
            r#"<meta name="twitter:card" content="summary">"#,
            r#"<meta name="twitter:title" content="Open Graph title">"#,
            r#"<meta name="twitter:description" content="Open Graph description">"#,
            r#"<meta name="twitter:image" content="https://example.com/a.jpg">"#,
            r#"<meta name="twitter:image:alt" content="A sunrise">"#,
        ]
    );
    assert_eq!(
        lines(&html(Head::new(), from_document)),
        [
            "<title>About · Laravel</title>",
            r#"<meta name="description" content="Who we are.">"#,
            r#"<meta name="twitter:card" content="summary_large_image">"#,
            r#"<meta name="twitter:title" content="About · Laravel">"#,
            r#"<meta name="twitter:description" content="Who we are.">"#,
        ]
    );
}

#[test]
fn explicit_values_win_over_fallbacks_even_from_the_defaults() {
    let defaults = suffixed()
        .og_title("Laravel, the site")
        .twitter_card(TwitterCard::Summary)
        .twitter_image(TwitterImage::new("https://example.com/card.png"));
    let head = Head::new()
        .title("About")
        .twitter_title("About us")
        .og_image("https://example.com/a.jpg");

    assert_eq!(
        lines(&html(defaults, head)),
        [
            "<title>About · Laravel</title>",
            r#"<meta property="og:title" content="Laravel, the site">"#,
            r#"<meta property="og:image" content="https://example.com/a.jpg">"#,
            r#"<meta name="twitter:card" content="summary">"#,
            r#"<meta name="twitter:image" content="https://example.com/card.png">"#,
            r#"<meta name="twitter:title" content="About us">"#,
        ]
    );
}

#[test]
fn named_tags_have_readable_keys_and_urls_and_media_are_hashed() {
    let head = Head::new()
        .description("d")
        .canonical()
        .robots(Robots::None)
        .og_type(OgType::Article)
        .twitter_card(TwitterCard::Summary)
        .alternate("fr", "https://example.com/fr")
        .alternate("fr-CA", "https://example.com/fr-ca")
        .prev_page("/posts?page=1")
        .next_page("/posts?page=3")
        .manifest("/site.webmanifest")
        .og_image("https://example.com/a.jpg")
        .theme_color_for(Media::Dark, "#111827")
        .preload("/fonts/inter.woff2", Preload::Font)
        .meta("title", "A title meta")
        .schema(Thing::new("Thing").set("name", "x"));

    assert_eq!(
        keys(&head),
        [
            "description",
            "canonical",
            "robots",
            "og:type",
            "twitter:card",
            "alternate:fr",
            "alternate:fr-ca",
            "prev",
            "next",
            "manifest",
            "og:image:276a1ac00ba4f0ea",
            "theme-color:a085a59f1538c1fd",
            "preload:ddbb2bc46b6d3995",
            "meta:aaf2320646108059",
            "schema:9b13bc9fda7715fe",
        ]
    );
}

#[test]
fn tags_with_a_method_of_their_own_share_its_key() {
    let head = Head::new()
        .og_image(OgImage::new("https://example.com/a.jpg").alt("Replaced"))
        .description("Replaced")
        .meta("description", "Kept")
        .meta("og:image", "https://example.com/a.jpg");

    assert_eq!(keys(&head), ["og:image:276a1ac00ba4f0ea", "description"]);
    assert_eq!(
        lines(&html(Head::new(), head))[1..],
        [
            r#"<meta name="description" content="Kept">"#,
            r#"<meta property="og:title" content="Laravel">"#,
            r#"<meta property="og:description" content="Kept">"#,
            r#"<meta property="og:image" content="https://example.com/a.jpg">"#,
        ]
    );
}

#[test]
fn keyed_tags_carry_their_keys_first() {
    let head = Head::new()
        .description("Who we are.")
        .og_image(OgImage::new("https://example.com/a.jpg").size(1200, 630));

    assert_eq!(
        document_for(&config(Head::new()), page(head), &URLS).keyed(),
        [
            r#"<title data-inertia="title">Laravel</title>"#,
            r#"<meta data-inertia="description" name="description" content="Who we are.">"#,
            r#"<meta data-inertia="og:title" property="og:title" content="Laravel">"#,
            r#"<meta data-inertia="og:description" property="og:description" content="Who we are.">"#,
            r#"<meta data-inertia="og:image:276a1ac00ba4f0ea" property="og:image" content="https://example.com/a.jpg">"#,
            r#"<meta data-inertia="og:image:276a1ac00ba4f0ea:width" property="og:image:width" content="1200">"#,
            r#"<meta data-inertia="og:image:276a1ac00ba4f0ea:height" property="og:image:height" content="630">"#,
        ]
    );
}

#[test]
fn media_paths_resolve_against_the_root_and_keep_the_key_of_the_url_as_written() {
    let head = Head::new().og_image("/a.jpg");
    let other = Urls {
        origin: "https://shop.test",
        page: None,
    };

    assert_eq!(
        document_for(&config(Head::new()), page(head.clone()), &URLS).keyed()[2],
        r#"<meta data-inertia="og:image:355f362d5cc8c315" property="og:image" content="https://example.com/a.jpg">"#,
    );
    assert_eq!(
        document_for(&config(Head::new()), page(head), &other).keyed()[2],
        r#"<meta data-inertia="og:image:355f362d5cc8c315" property="og:image" content="https://shop.test/a.jpg">"#,
    );
}

#[test]
fn links_render_their_attributes_in_family_order() {
    let head = Head::new()
        .preload("/fonts/inter.woff2", Preload::Font)
        .icon(Icon::new("/favicon.svg").mime(ImageType::Svg))
        .feed(Feed::atom("/feed.atom").title("Atom"))
        .alternate("fr", "https://example.com/fr")
        .next_page("/posts?page=3")
        .theme_color_for(Media::Dark, "#111827")
        .link(Link::new("search", "/opensearch.xml").attr("type", "application/opensearchdescription+xml"));

    assert_eq!(
        lines(&html(Head::new(), head))[1..],
        [
            r#"<link rel="next" href="/posts?page=3">"#,
            r#"<link rel="alternate" href="https://example.com/fr" hreflang="fr">"#,
            r#"<link rel="alternate" href="/feed.atom" type="application/atom+xml" title="Atom">"#,
            r#"<link rel="preload" href="/fonts/inter.woff2" as="font" crossorigin>"#,
            r##"<meta name="theme-color" content="#111827" media="(prefers-color-scheme: dark)">"##,
            r#"<link rel="icon" href="/favicon.svg" type="image/svg+xml">"#,
            r#"<link rel="search" href="/opensearch.xml" type="application/opensearchdescription+xml">"#,
        ]
    );
}

#[test]
fn canonical_links_point_at_the_page_or_resolve_against_the_root() {
    let outside_a_request = Urls {
        origin: "https://example.com",
        page: None,
    };
    let render = |head: Head, urls: &Urls<'_>| document_for(&config(Head::new()), page(head), urls).html();

    assert_eq!(
        render(Head::new().canonical(), &URLS),
        "<title>Laravel</title>\n<link rel=\"canonical\" href=\"https://example.com/posts/1\">"
    );
    assert_eq!(
        render(Head::new().canonical(), &outside_a_request),
        "<title>Laravel</title>"
    );
    assert_eq!(
        render(Head::new().canonical_url("/about/"), &outside_a_request),
        "<title>Laravel</title>\n<link rel=\"canonical\" href=\"https://example.com/about\">"
    );
    assert_eq!(
        render(Head::new().canonical_url("https://other.test/a"), &URLS),
        "<title>Laravel</title>\n<link rel=\"canonical\" href=\"https://other.test/a\">"
    );
}

#[test]
fn robots_directives_join_in_order() {
    let head = Head::new().robots([
        Robots::NoIndex,
        Robots::MaxImagePreview(ImagePreview::Large),
        Robots::MaxSnippet(-1),
    ]);

    assert_eq!(
        lines(&html(Head::new(), head))[1],
        r#"<meta name="robots" content="noindex, max-image-preview:large, max-snippet:-1">"#
    );
}

#[test]
fn text_and_attributes_are_escaped() {
    let head = Head::new()
        .title(r#"Tom & "Jerry" <3"#)
        .description(r#""><script>alert('x')</script>"#);

    assert_eq!(
        lines(&html(Head::new(), head)),
        [
            "<title>Tom &amp; &quot;Jerry&quot; &lt;3 · Laravel</title>",
            r#"<meta name="description" content="&quot;&gt;&lt;script&gt;alert(&#039;x&#039;)&lt;/script&gt;">"#,
        ]
    );
}

#[test]
fn json_ld_cant_end_its_script_element() {
    let head = Head::new().schema(Thing::new("Thing").set("name", "</script><script>alert(1)</script> & more"));

    assert_eq!(
        lines(&html(Head::new(), head))[1],
        concat!(
            r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"Thing","#,
            r#""name":"\u003c/script\u003e\u003cscript\u003ealert(1)\u003c/script\u003e \u0026 more"}</script>"#,
        )
    );
}

#[test]
fn ssr_elements_the_server_owns_are_dropped_even_with_a_rewritten_title() {
    let head = Head::new().title("Dashboard").description("Overview.");
    let document = document_for(&config(suffixed()), page(head), &URLS);
    let ssr = [
        r#"<title data-inertia="title">Dashboard · Laravel · Laravel</title>"#.to_owned(),
        "<title>Dashboard</title>".to_owned(),
        r#"<meta data-inertia="description" name="description" content="Stale.">"#.to_owned(),
        r#"<meta data-inertia="author" name="author" content="Taylor">"#.to_owned(),
        r#"<link rel="stylesheet" href="/app.css">"#.to_owned(),
    ];

    assert_eq!(
        render::foreign(&document.keyed(), &ssr).collect::<Vec<_>>(),
        [
            r#"<meta data-inertia="author" name="author" content="Taylor">"#,
            r#"<link rel="stylesheet" href="/app.css">"#,
        ]
    );
}

#[test]
fn ssr_titles_stay_when_the_server_renders_none() {
    let document = render::render(&resolve(&HeadConfig::default(), "", RequestHead::default()), &URLS).0;
    let ssr = ["<title>From the client</title>".to_owned()];

    assert_eq!(
        render::foreign(&document.keyed(), &ssr).collect::<Vec<_>>(),
        ["<title>From the client</title>"]
    );
}
