//! R05 page metadata: the head blocks of `layouts/base.html.j2` (title,
//! description, Open Graph), rendered with test pages over the real layouts, and
//! the rwfw pages that fill them. The Turbo visit that swaps them is in `e2e.rs`.

mod common;

use common::TestApp;
use rwfw_core::view::{TemplateRoot, ViewRenderer};
use serde_json::{Value, json};

/// The `content` of the first `<meta {attr}="{name}">`, with MiniJinja's `&#x2f;`
/// turned back into `/` so URLs read plainly. Other entities stay.
fn meta(html: &str, attr: &str, name: &str) -> Option<String> {
    let open = format!(r#"<meta {attr}="{name}" content=""#);
    let start = html.find(&open)? + open.len();
    let end = start + html[start..].find('"')?;
    Some(html[start..end].replace("&#x2f;", "/"))
}

fn title(html: &str) -> String {
    let start = html.find("<title>").expect("<title>") + "<title>".len();
    let end = start + html[start..].find("</title>").expect("</title>");
    html[start..end].replace("&#x2f;", "/")
}

fn canonical(html: &str) -> Option<String> {
    let open = r#"<link rel="canonical" href=""#;
    let start = html.find(open)? + open.len();
    let end = start + html[start..].find('"')?;
    Some(html[start..end].replace("&#x2f;", "/"))
}

struct Pages {
    renderer: ViewRenderer,
    _dir: std::path::PathBuf,
}

impl Pages {
    /// Test pages in a temp dir, in front of the rwfw-app layouts.
    fn new(tag: &str, pages: &[(&str, &str)]) -> Self {
        let dir = std::env::temp_dir().join(format!("rwfw_head_{tag}_{}", std::process::id()));
        for (name, source) in pages {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, source).unwrap();
        }
        let layouts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/templates");
        let renderer =
            ViewRenderer::new(vec![TemplateRoot::app(&dir), TemplateRoot::app(&layouts)]);
        Self {
            renderer,
            _dir: dir,
        }
    }

    fn render(&self, page: &str, ctx: Value) -> String {
        self.renderer
            .render_to_string(
                page,
                rwfw_core::reactive::minijinja::Value::from_serialize(ctx),
            )
            .unwrap()
    }
}

const POST_PAGE: &str = r#"{% extends "layouts/app.html.j2" %}
{% block title %}{{ post.title }}{% endblock %}
{% block description %}{{ post.body | striptags | truncate(40) }}{% endblock %}
{% block image %}{{ post.image }}{% endblock %}
{% block og_type %}article{% endblock %}
{% block canonical %}{{ post.path }}{% endblock %}
{% block robots %}noindex{% endblock %}
{% block content %}<article id="post">{{ post.body }}</article>{% endblock %}"#;

fn post(image: &str) -> Value {
    json!({
        "title": "Hotwire <em>Rocks</em>",
        "body": "<p>A long body that goes well past forty characters in all.</p>",
        "image": image,
        "path": "/blog/posts/7",
    })
}

#[test]
fn a_page_without_head_blocks_gets_the_app_name_and_no_description() {
    let pages = Pages::new(
        "plain",
        &[(
            "plain.html.j2",
            r#"{% extends "layouts/app.html.j2" %}{% block content %}<p>hi</p>{% endblock %}"#,
        )],
    );
    let html = pages.render("plain", json!({ "app_title": "Acme" }));

    assert_eq!(title(&html), "Acme");
    assert_eq!(meta(&html, "property", "og:title").as_deref(), Some("Acme"));
    assert_eq!(
        meta(&html, "property", "og:site_name").as_deref(),
        Some("Acme")
    );
    assert_eq!(
        meta(&html, "property", "og:type").as_deref(),
        Some("website")
    );
    assert_eq!(
        meta(&html, "name", "twitter:card").as_deref(),
        Some("summary")
    );
    for (attr, name) in [
        ("name", "description"),
        ("property", "og:description"),
        ("property", "og:image"),
        ("property", "og:url"),
        ("name", "robots"),
    ] {
        assert_eq!(meta(&html, attr, name), None, "{name}");
    }
    assert_eq!(canonical(&html), None);

    // No shared props at all: the layout still names the page.
    let bare = pages.render("plain", json!({}));
    assert_eq!(title(&bare), "RWFW");
}

#[test]
fn a_page_fills_the_title_description_and_open_graph() {
    let pages = Pages::new("post", &[("post.html.j2", POST_PAGE)]);
    let html = pages.render(
        "post",
        json!({ "app_title": "Acme", "app_url": "https://acme.test", "post": post("/media/7.png") }),
    );

    // `<em>` is text of the title, not markup: it stays, escaped.
    assert_eq!(title(&html), "Hotwire &lt;em&gt;Rocks&lt;/em&gt; · Acme");
    assert_eq!(
        meta(&html, "property", "og:title").as_deref(),
        Some("Hotwire &lt;em&gt;Rocks&lt;/em&gt;")
    );
    assert_eq!(
        meta(&html, "property", "og:site_name").as_deref(),
        Some("Acme")
    );
    // Jinja2 drops the last word of the cut even when it fits whole.
    let description = "A long body that goes well past...";
    assert_eq!(
        meta(&html, "name", "description").as_deref(),
        Some(description)
    );
    assert_eq!(
        meta(&html, "property", "og:description").as_deref(),
        Some(description)
    );
    assert_eq!(
        meta(&html, "property", "og:type").as_deref(),
        Some("article")
    );
    assert_eq!(meta(&html, "name", "robots").as_deref(), Some("noindex"));
    assert_eq!(
        meta(&html, "name", "twitter:card").as_deref(),
        Some("summary_large_image")
    );
    // Paths become absolute with app_url.
    assert_eq!(
        meta(&html, "property", "og:image").as_deref(),
        Some("https://acme.test/media/7.png")
    );
    assert_eq!(
        meta(&html, "property", "og:url").as_deref(),
        Some("https://acme.test/blog/posts/7")
    );
    assert_eq!(
        canonical(&html).as_deref(),
        Some("https://acme.test/blog/posts/7")
    );
    // The body itself is untouched.
    assert!(html.contains(r#"<article id="post">&lt;p&gt;A long body"#));
}

#[test]
fn urls_stay_as_written_without_app_url_or_when_not_a_path() {
    let pages = Pages::new("urls", &[("post.html.j2", POST_PAGE)]);

    let html = pages.render("post", json!({ "post": post("/media/7.png") }));
    assert_eq!(
        meta(&html, "property", "og:image").as_deref(),
        Some("/media/7.png")
    );
    assert_eq!(canonical(&html).as_deref(), Some("/blog/posts/7"));

    for image in ["https://cdn.test/7.png", "//cdn.test/7.png"] {
        let html = pages.render(
            "post",
            json!({ "app_url": "https://acme.test", "post": post(image) }),
        );
        assert_eq!(meta(&html, "property", "og:image").as_deref(), Some(image));
    }
}

#[test]
fn quotes_and_tags_in_a_block_are_escaped_once_in_the_attribute() {
    let pages = Pages::new(
        "quotes",
        &[(
            "quotes.html.j2",
            r#"{% extends "layouts/app.html.j2" %}
{% block title %}O "melhor" & <b>maior</b>{% endblock %}
{% block description %}Diz "oi" a {{ name }}{% endblock %}
{% block content %}x{% endblock %}"#,
        )],
    );
    let html = pages.render(
        "quotes",
        json!({ "app_title": "Acme", "name": "O'Brien & <Co>" }),
    );

    assert_eq!(title(&html), "O &quot;melhor&quot; &amp; maior · Acme");
    assert_eq!(
        meta(&html, "name", "description").as_deref(),
        Some("Diz &quot;oi&quot; a O&#x27;Brien &amp; &lt;Co&gt;")
    );
}

const SITE_LAYOUT: &str = r#"{% extends "layouts/base.html.j2" %}
{% block description %}Acme makes anvils.{% endblock %}
{% block image %}/static/card.png{% endblock %}
{% block body %}<main>{% block content %}{% endblock %}</main>{% endblock %}"#;

#[test]
fn the_app_layout_sets_defaults_that_a_page_replaces_or_extends() {
    let pages = Pages::new(
        "defaults",
        &[
            ("layouts/site.html.j2", SITE_LAYOUT),
            (
                "default.html.j2",
                r#"{% extends "layouts/site.html.j2" %}{% block content %}x{% endblock %}"#,
            ),
            (
                "extends.html.j2",
                r#"{% extends "layouts/site.html.j2" %}{% block description %}Anvil 3000. {{ super() }}{% endblock %}{% block content %}x{% endblock %}"#,
            ),
            (
                "replaces.html.j2",
                r#"{% extends "layouts/site.html.j2" %}{% block image %}https://cdn.test/anvil.png{% endblock %}{% block content %}x{% endblock %}"#,
            ),
        ],
    );
    let ctx = json!({ "app_title": "Acme", "app_url": "https://acme.test" });

    let html = pages.render("default", ctx.clone());
    assert_eq!(
        meta(&html, "name", "description").as_deref(),
        Some("Acme makes anvils.")
    );
    assert_eq!(
        meta(&html, "property", "og:image").as_deref(),
        Some("https://acme.test/static/card.png")
    );

    let html = pages.render("extends", ctx.clone());
    assert_eq!(
        meta(&html, "name", "description").as_deref(),
        Some("Anvil 3000. Acme makes anvils.")
    );

    let html = pages.render("replaces", ctx);
    assert_eq!(
        meta(&html, "property", "og:image").as_deref(),
        Some("https://cdn.test/anvil.png")
    );
    assert_eq!(
        meta(&html, "name", "description").as_deref(),
        Some("Acme makes anvils.")
    );
}

#[test]
fn the_layout_names_do_not_reach_the_page() {
    // The layout computes page_title, description, image... inside a `with`: a
    // prop of the same name still reaches the page's blocks.
    let pages = Pages::new(
        "shadow",
        &[(
            "shadow.html.j2",
            r#"{% extends "layouts/app.html.j2" %}
{% block title %}From the block{% endblock %}
{% block content %}<p id="props">[{{ page_title }}|{{ description }}|{{ image }}|{{ site_name }}|{{ head_title }}]</p>{% endblock %}"#,
        )],
    );
    let html = pages.render(
        "shadow",
        json!({ "page_title": "PROP", "description": "DESC", "image": "IMG" }),
    );
    assert!(
        html.contains(r#"<p id="props">[PROP|DESC|IMG||]</p>"#),
        "{html}"
    );
    assert_eq!(title(&html), "From the block · RWFW");
}

#[test]
fn a_frame_request_still_gets_only_its_block() {
    let pages = Pages::new("frame", &[("post.html.j2", POST_PAGE)]);
    let html = pages
        .renderer
        .render_block(
            "post",
            "content",
            rwfw_core::reactive::minijinja::Value::from_serialize(json!({ "post": post("") })),
        )
        .unwrap();
    assert!(html.starts_with(r#"<article id="post">"#), "{html}");
    assert!(!html.contains("<title>") && !html.contains("og:"), "{html}");
}

#[tokio::test]
async fn rwfw_pages_carry_the_app_name_in_the_title() {
    let app = TestApp::spawn().await.expect("test app");

    let login = app
        .get("/auth/login")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(title(&login), "Sign In · RWFW");

    app.login_admin().await;
    let home = app.get("/home").send().await.unwrap();
    assert_eq!(home.status().as_u16(), 200);
    assert_eq!(title(&home.text().await.unwrap()), "RWFW");
}

#[tokio::test]
async fn a_blog_post_page_describes_itself_for_link_previews() {
    let app = TestApp::spawn_with(|config| {
        config
            .with_override("app.title", "Acme")
            .unwrap()
            .with_override("app.url", "https://acme.test/")
            .unwrap()
    })
    .await
    .expect("test app");
    app.login_admin().await;

    let token = app.csrf_token("/blog/posts/create").await;
    let body = "Turbo swaps the head on every visit, so each page can describe itself. \
                This sentence makes the body longer than the hundred and sixty characters a \
                description keeps, and this one makes sure of it.";
    let res = app
        .post("/blog/posts")
        .header("x-csrf-token", &token)
        .form(&[("title", "Metadata \"per\" page"), ("body", body)])
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 303);
    let location = res.headers()["location"].to_str().unwrap().to_string();

    let html = app
        .get(&location)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(title(&html), "Metadata &quot;per&quot; page · Acme");
    assert_eq!(
        meta(&html, "property", "og:title").as_deref(),
        Some("Metadata &quot;per&quot; page")
    );
    assert_eq!(
        meta(&html, "property", "og:type").as_deref(),
        Some("article")
    );
    let description = meta(&html, "name", "description").expect("description");
    assert!(
        description.starts_with("Turbo swaps the head on every visit"),
        "{description}"
    );
    assert!(
        description.ends_with("...") && description.chars().count() <= 160,
        "{description}"
    );
    assert_eq!(
        meta(&html, "property", "og:url"),
        Some(format!("https://acme.test{location}"))
    );
    assert_eq!(
        canonical(&html),
        Some(format!("https://acme.test{location}"))
    );
    assert_eq!(
        meta(&html, "name", "twitter:card").as_deref(),
        Some("summary")
    );
}
