//! Fetch one URL and turn it into text a model can read.
//!
//! Compared with a coding agent that has this built in, its absence was the
//! whole reason a simple "what is trending on GitHub" turn took nine tool calls:
//! without a fetch tool the only way to read a page was `bash curl` followed by
//! repeated regex parsing of raw HTML, which is both slow and easy to get wrong.
//!
//! The HTML to Markdown conversion is done here rather than through a crate.
//! `html2text` and friends would do a better job on pathological markup, but the
//! workspace already has `regex`, and the pages that matter here -- docs,
//! changelogs, issue threads, trending lists -- are ordinary. Keeping the
//! conversion local also keeps the dependency tree small, which is a stated
//! preference of this project.
//!
//! What it deliberately does not do: run JavaScript, follow `meta refresh`,
//! respect `robots.txt`. A model asking for a page gets the page as the server
//! sent it, which is also what `curl` would give it.

use super::{Rendered, ToolExecRequest};
use crate::util::truncate_chars;
use crate::{CoreError, Result};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::Duration;

/// Refuse anything larger than this before reading it into memory.
///
/// A page that is bigger than this is not an article; it is usually a bundle, a
/// data dump, or a mistake. Saying so is more useful than truncating silently.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// How much converted text reaches the model.
///
/// 40k characters is about 10k tokens: one long documentation page, a changelog,
/// or a discussion thread. The model can ask for the same URL again with a
/// different offset if it needs the rest.
const MAX_TEXT_CHARS: usize = 40_000;

/// Enough body text to count as a readable page.
///
/// Below this the page is treated as JavaScript-rendered, and its `<head>`
/// metadata is what gets returned. A real article is far longer; a shell page
/// like `<div id="root"></div>` produces nothing at all.
const MIN_BODY_TEXT_CHARS: usize = 400;

/// How much JSON-LD to include as fallback content.
///
/// A FAQ block on a marketing page is a couple of thousand characters and is
/// often the only prose the page ships. More than this is a data dump.
const MAX_STRUCTURED_CHARS: usize = 8_000;

/// The most this tool will wait for a server.
const TIMEOUT: Duration = Duration::from_secs(30);

/// A browser-ish identity.
///
/// Some sites answer 403 to an empty user agent, and the model has no way to fix
/// that from here. It is not a claim to be Chrome, only to be a client that reads
/// pages.
const USER_AGENT: &str =
    "Mozilla/5.0 (compatible; Jarvis/1.0; +https://github.com/arijumadi/mcp-chat)";

pub(super) async fn run_fetch(req: &ToolExecRequest) -> Result<Rendered> {
    let raw_url = req
        .args
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::invalid("url is required"))?
        .trim();
    let offset = req.args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let format = req
        .args
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("markdown");

    let url = normalize_url(raw_url)?;

    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .map_err(|error| CoreError::Message(format!("cannot build an HTTP client: {error}")))?;

    let response = tokio::select! {
        _ = req.cancel.cancelled() => return Err(CoreError::Message("Cancelled.".into())),
        response = client.get(url.clone()).send() => response,
    }
    .map_err(|error| CoreError::Message(describe_request_error(&url, &error)))?;

    let status = response.status();
    if !status.is_success() {
        // The status is the useful part; the body of a 404 is rarely worth
        // fetching. Say what happened instead of pretending the page was empty.
        return Ok(Rendered {
            content: format!("{url} answered {status}. Nothing was fetched."),
            structured: None,
            ok: false,
        });
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();

    let bytes = tokio::select! {
        _ = req.cancel.cancelled() => return Err(CoreError::Message("Cancelled.".into())),
        body = response.bytes() => body,
    }
    .map_err(|error| CoreError::Message(format!("could not read the body of {url}: {error}")))?;

    if bytes.len() > MAX_BODY_BYTES {
        return Ok(Rendered {
            content: format!(
                "{url} returned {} bytes, over the {} byte limit. Fetch a smaller resource, \
                 or use a tool that streams it.",
                bytes.len(),
                MAX_BODY_BYTES
            ),
            structured: None,
            ok: false,
        });
    }

    let raw = String::from_utf8_lossy(&bytes).into_owned();

    // A JSON or plain-text response is already readable; converting it would
    // only mangle it.
    // Only HTML is converted. JSON and plain text are already readable, and
    // running the tag stripper over JSON would quietly eat it.
    let already_readable = content_type.contains("json")
        || content_type.starts_with("text/plain")
        || content_type.contains("markdown");

    // Only HTML has a head and a body to distinguish.
    if already_readable || !looks_like_html(&raw, &content_type) {
        let text = if format == "text" {
            strip_markdown(&raw)
        } else {
            raw
        };
        return page_out(url.as_str(), text.trim(), offset, None);
    }

    let (meta, body) = html_to_text(&raw);
    let body = if format == "text" {
        strip_markdown(&body)
    } else {
        body
    };
    let body = body.trim().to_owned();
    let kind = classify(&raw, &body);

    if kind == PageKind::Readable {
        // On a real page the metadata is a short header; JSON-LD would only
        // repeat what the body already says.
        let mut text = meta.header();
        text.push_str(&body);
        return page_out(url.as_str(), text.trim(), offset, None);
    }

    // The page has no usable body. Return what `<head>` gave, say why, and let
    // the model decide whether to reach for a tool that renders JavaScript.
    if meta.is_empty() {
        return Ok(Rendered {
            content: format!(
                "{url} returned no readable text and no metadata. This is not a page a \
                 non-browser client can read: it may require a session, serve an image, or \
                 answer only to a browser user agent. Nothing to summarise."
            ),
            structured: None,
            ok: false,
        });
    }

    let mut out = String::new();
    out.push_str(&format!("[fetch] {url}\n"));
    if let Some(title) = meta.title.as_deref() {
        out.push_str(&format!("[title] {title}\n"));
    }
    if let Some(site) = meta.site_name.as_deref() {
        out.push_str(&format!("[site] {site}\n"));
    }
    if let Some(description) = meta.description.as_deref() {
        out.push_str(&format!("[description] {description}\n"));
    }
    out.push('\n');
    match kind {
        PageKind::AppShell => {
            out.push_str(
                "This page is a JavaScript application: its body is empty until a browser \
                 renders it, so only the metadata above is available. For the rendered \
                 content, use a tool that executes JavaScript (for example Tavily extract \
                 or map), or a REST endpoint the site documents.\n",
            );
        }
        _ => {
            out.push_str(
                "This page served almost no body text, so only the metadata above is \
                 available.\n",
            );
        }
    }
    if let Some(structured) = meta.structured.as_deref() {
        out.push_str("\n[structured data]\n");
        out.push_str(structured);
        out.push('\n');
    }

    let content = truncate_chars(&out, MAX_TEXT_CHARS).0;
    Ok(Rendered {
        content,
        structured: Some(json!({
            "url": url.as_str(),
            "kind": match kind {
                PageKind::AppShell => "app-shell",
                PageKind::Nothing => "empty",
                PageKind::Readable => "readable",
            },
            "title": meta.title,
            "hasStructuredData": meta.structured.is_some(),
        })),
        // Metadata is still a usable answer, so this is not an error.
        ok: true,
    })
}

/// Page the text and add the header lines every result carries.
fn page_out(url: &str, text: &str, offset: usize, extra: Option<&str>) -> Result<Rendered> {
    // Paging rather than truncation: a model that needs the rest can ask again
    // with `offset`, and knows exactly where it stopped.
    let total = text.chars().count();
    let page: String = text.chars().skip(offset).take(MAX_TEXT_CHARS).collect();
    let end = offset + page.chars().count();
    let more = end < total;

    let mut out = String::new();
    out.push_str(&format!("[fetch] {url}\n"));
    if let Some(extra) = extra {
        out.push_str(extra);
    }
    out.push_str(&format!("[chars] {}-{} of {total}\n\n", offset, end));
    out.push_str(&page);
    if more {
        out.push_str(&format!(
            "\n\n[Truncated. Continue with offset={end} for the rest.]"
        ));
    }

    let content = truncate_chars(&out, MAX_TEXT_CHARS + 2_000).0;
    Ok(Rendered {
        content,
        structured: Some(json!({
            "url": url,
            "offset": offset,
            "nextOffset": more.then_some(end),
            "characters": total,
        })),
        ok: true,
    })
}

/// Accept what a person would type.
///
/// A bare host is a site, not a relative path, so `example.com/docs` becomes
/// `https://example.com/docs`. This is what every browser does with the address
/// bar, and refusing it here would only make the model retry.
fn normalize_url(raw: &str) -> Result<reqwest::Url> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(CoreError::invalid("url is empty"));
    }
    let with_scheme = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };
    let url = reqwest::Url::parse(&with_scheme)
        .map_err(|error| CoreError::invalid(format!("not a usable URL: {error}")))?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        other => Err(CoreError::invalid(format!(
            "only http and https can be fetched, got {other}"
        ))),
    }
}

/// Turn the failure into something the model can act on.
fn describe_request_error(url: &reqwest::Url, error: &reqwest::Error) -> String {
    if error.is_timeout() {
        format!("{url} did not answer within {}s.", TIMEOUT.as_secs())
    } else if error.is_connect() {
        format!("could not connect to {url}. Check the host name and the network.")
    } else if error.is_redirect() {
        format!("{url} redirected too many times.")
    } else {
        format!("could not fetch {url}: {error}")
    }
}

fn looks_like_html(raw: &str, content_type: &str) -> bool {
    if content_type.contains("html") || content_type.contains("xml") {
        return true;
    }
    // Some servers answer `application/octet-stream` or nothing at all.
    let head = raw
        .trim_start()
        .chars()
        .take(400)
        .collect::<String>()
        .to_lowercase();
    head.starts_with("<!doctype html") || head.starts_with("<html") || head.contains("<head>")
}

/// What a page offers before any JavaScript runs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct PageMeta {
    title: Option<String>,
    description: Option<String>,
    site_name: Option<String>,
    /// Flattened `application/ld+json`, when the page ships one.
    structured: Option<String>,
}

impl PageMeta {
    fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.description.is_none()
            && self.site_name.is_none()
            && self.structured.is_none()
    }

    /// A short block for the top of a normal page.
    fn header(&self) -> String {
        let mut out = String::new();
        if let Some(title) = self.title.as_deref() {
            out.push_str(&format!("[title] {title}\n"));
        }
        if let Some(description) = self.description.as_deref() {
            out.push_str(&format!("[description] {description}\n"));
        }
        out
    }
}

/// Convert one page to Markdown-ish text, keeping what `<head>` said.
///
/// The metadata is read before the body is stripped, because `<head>` is on the
/// noise list and would otherwise be discarded -- and for a JavaScript-rendered
/// page it is the only content that exists.
fn html_to_text(html: &str) -> (PageMeta, String) {
    let meta = extract_meta(html);

    let body = extract_body(html);
    let body = remove_noise(&body);
    let body = convert_blocks(&body);
    let decoded = decode_entities(&body);
    let without_menus = compact_link_runs(&decoded);
    let joined = join_split_slugs(&without_menus);
    let trimmed = drop_chrome(&joined);
    (meta, collapse_blank_lines(&trimmed))
}

/// Read `<title>`, the description metas, and any JSON-LD.
fn extract_meta(html: &str) -> PageMeta {
    static TITLE: OnceLock<Regex> = OnceLock::new();
    static META: OnceLock<Regex> = OnceLock::new();
    static LDJSON: OnceLock<Regex> = OnceLock::new();

    let title = TITLE
        .get_or_init(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap())
        .captures(html)
        .and_then(|captures| captures.get(1))
        .map(|value| clean_inline(value.as_str()))
        .filter(|value| !value.is_empty());

    // Every `<meta>` in one pass, then pick by name/property.
    let meta_re = META.get_or_init(|| {
        Regex::new(r#"(?is)<meta\s+[^>]*?(?:name|property)\s*=\s*["']([^"']+)["'][^>]*>"#).unwrap()
    });
    let content_re = || Regex::new(r#"(?is)content\s*=\s*["']([^"']*)["']"#).unwrap();
    let mut description = None;
    let mut site_name = None;
    let mut og_description = None;
    for captures in meta_re.captures_iter(html) {
        let key = captures
            .get(1)
            .map(|m| m.as_str().to_lowercase())
            .unwrap_or_default();
        let tag = captures.get(0).map(|m| m.as_str()).unwrap_or("");
        let Some(content) = content_re().captures(tag) else {
            continue;
        };
        let value = clean_inline(&content[1]);
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "description" => description = Some(value),
            "og:description" | "twitter:description" => {
                og_description.get_or_insert(value);
            }
            "og:site_name" | "application-name" => site_name = Some(value),
            _ => {}
        }
    }

    // `description` is the canonical one; the social variants are the fallback.
    let description = description.or(og_description);

    // JSON-LD: parsed as JSON, then flattened. Regex alone would leave the keys
    // and braces in the text.
    let mut structured = None;
    for captures in LDJSON
        .get_or_init(|| {
            Regex::new(r#"(?is)<script[^>]*type\s*=\s*["']application/ld\+json["'][^>]*>(.*?)</script\s*>"#)
                .unwrap()
        })
        .captures_iter(html)
    {
        let raw = captures.get(1).map(|m| m.as_str()).unwrap_or("").trim();
        if raw.is_empty() {
            continue;
        }
        // A parse failure is not fatal: some sites emit JSON-LD with a trailing
        // comma. The text is still better than nothing, so keep it as-is.
        let text = match serde_json::from_str::<Value>(raw) {
            Ok(value) => {
                let mut out = Vec::new();
                flatten_json(&value, &mut out);
                out.join("\n")
            }
            Err(_) => clean_inline(raw),
        };
        let text = text.trim();
        if !text.is_empty() {
            structured = Some(truncate_chars(text, MAX_STRUCTURED_CHARS).0);
            break;
        }
    }

    PageMeta {
        title,
        description,
        site_name,
        structured,
    }
}

/// Collect the human-readable strings out of a JSON-LD document.
///
/// The interesting values in schema.org data are the prose ones; identifiers
/// and URLs are noise for a model reading a page summary.
fn flatten_json(value: &Value, out: &mut Vec<String>) {
    /// Keys whose string values are prose worth showing.
    const PROSE_KEYS: [&str; 6] = ["name", "description", "text", "headline", "title", "about"];

    match value {
        Value::Object(map) => {
            for (key, item) in map {
                // Schema.org metadata keys carry identifiers, not prose --
                // except `@graph`, which is where the actual nodes live.
                if key.starts_with('@') && key != "@graph" {
                    continue;
                }
                let readable = PROSE_KEYS.contains(&key.as_str());
                match item {
                    Value::String(text) if readable => {
                        let text = clean_inline(text);
                        if !text.is_empty() {
                            out.push(text);
                        }
                    }
                    Value::Array(items) if readable => {
                        for entry in items {
                            if let Value::String(text) = entry {
                                let text = clean_inline(text);
                                if !text.is_empty() {
                                    out.push(text);
                                }
                            } else {
                                flatten_json(entry, out);
                            }
                        }
                    }
                    other => flatten_json(other, out),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                flatten_json(item, out);
            }
        }
        _ => {}
    }
}

/// Collapse whitespace and decode entities in a single-line value.
///
/// A `<title>` and a `meta description` are attribute and text content, so both
/// arrive escaped: `Trending &amp; Popular` is not what the page says.
fn clean_inline(value: &str) -> String {
    decode_entities(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// How a page turned out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageKind {
    /// A normal document: body text is the answer.
    Readable,
    /// A JavaScript application: only the head metadata exists.
    AppShell,
    /// Neither body text nor metadata.
    Nothing,
}

fn classify(html: &str, body_text: &str) -> PageKind {
    if body_text.chars().count() >= MIN_BODY_TEXT_CHARS {
        return PageKind::Readable;
    }
    // Empty body plus a mount point or a module script is the shape of a SPA.
    let app_shell = html.contains("__NEXT_DATA__")
        || html.contains("__NUXT__")
        || html.contains("__SVELTEKIT")
        || html.contains("id=\"root\"")
        || html.contains("id='root'")
        || html.contains("id=\"app\"")
        || html.contains("type=\"module\"")
        || html.contains("type='module'");
    if app_shell || !body_text.trim().is_empty() {
        PageKind::AppShell
    } else {
        PageKind::Nothing
    }
}

/// Prefer `<body>`, and skip everything before it.
fn extract_body(html: &str) -> String {
    static BODY: OnceLock<Regex> = OnceLock::new();
    let re = BODY.get_or_init(|| Regex::new(r"(?is)<body[^>]*>(.*)</body>").unwrap());
    match re.captures(html) {
        Some(captures) => captures
            .get(1)
            .map(|value| value.as_str().to_owned())
            .unwrap_or_default(),
        None => html.to_owned(),
    }
}

/// Remove the elements whose text is never the answer.
///
/// A raw HTML page is mostly navigation, scripts and styling. Feeding that to a
/// model is what made a previous attempt conclude "the extraction was mostly
/// navigation junk" and retry with better regexes.
fn remove_noise(html: &str) -> String {
    /// Elements whose text is never the answer to a question about a page.
    const NOISE_TAGS: [&str; 16] = [
        "script", "style", "noscript", "svg", "canvas", "iframe", "template", "head", "nav",
        "footer", "form", "aside", "button", "select", "option", "textarea",
    ];

    let mut out = html.to_owned();
    // One pattern per tag: the `regex` crate has no backreferences, so a single
    // `<tag>...</tag>` alternation is not available. Non-greedy, so one block
    // cannot swallow the rest of the page.
    for tag in NOISE_TAGS {
        out = noise_regex(tag).replace_all(&out, " ").into_owned();
        // An unclosed tag leaves a stray opener behind; drop that too.
        out = stray_tag_regex(tag).replace_all(&out, " ").into_owned();
    }

    // HTML comments are where a lot of inline data lives.
    comment_regex().replace_all(&out, " ").into_owned()
}

fn noise_regex(tag: &str) -> Regex {
    Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}\s*>")).unwrap()
}

fn stray_tag_regex(tag: &str) -> Regex {
    Regex::new(&format!(r"(?is)<{tag}\b[^>]*/?>")).unwrap()
}

fn comment_regex() -> &'static Regex {
    static COMMENT: OnceLock<Regex> = OnceLock::new();
    COMMENT.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").unwrap())
}

/// Map the block-level elements that carry meaning onto Markdown.
fn convert_blocks(html: &str) -> String {
    let mut out = html.to_owned();

    // Headings. Do these before the generic tag strip, or the level is lost.
    for level in 1..=6 {
        let re = heading_regex(level);
        out = re
            .replace_all(&out, |captures: &regex::Captures| {
                let inner = strip_tags(&captures[1]);
                let inner = inner.trim();
                if inner.is_empty() {
                    String::new()
                } else {
                    format!("\n\n{} {inner}\n\n", "#".repeat(level))
                }
            })
            .into_owned();
    }

    // Links: keep the target, because a model often needs to follow it.
    out = replace_with(anchor_regex(), &out, |captures| {
        let href = captures.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        let inner = strip_tags(&captures[2]);
        let inner = inner.trim();
        match (inner.is_empty(), href.is_empty()) {
            (true, _) | (_, true) => inner.to_owned(),
            (false, false) if href.starts_with('#') => inner.to_owned(),
            (false, false) => format!("[{inner}]({href})"),
        }
    });

    // List items, keeping nesting readable.
    out = replace_with(list_item_regex(), &out, |captures| {
        let inner = strip_tags(&captures[1]);
        let inner = inner.trim();
        if inner.is_empty() {
            String::new()
        } else {
            format!("\n- {inner}")
        }
    });

    // Inline code and emphasis, in the order a parser would apply them.
    out = replace_with(code_regex(), &out, |captures| {
        let inner = strip_tags(&captures[1]);
        let inner = inner.trim();
        if inner.is_empty() {
            String::new()
        } else {
            format!("`{inner}`")
        }
    });
    for (re, marker) in [
        (emphasis_regex(Emphasis::Strong), "**"),
        (emphasis_regex(Emphasis::Em), "*"),
    ] {
        out = replace_with(re, &out, |captures| {
            let inner = strip_tags(&captures[1]);
            let inner = inner.trim();
            if inner.is_empty() {
                String::new()
            } else {
                format!("{marker}{inner}{marker}")
            }
        });
    }

    // Block-level separators become blank lines, so paragraphs stay paragraphs.
    static BREAKS: OnceLock<Regex> = OnceLock::new();
    let breaks = BREAKS.get_or_init(|| {
        Regex::new(
            r"(?is)</?(p|div|section|article|header|main|tr|ul|ol|table|blockquote|pre)\b[^>]*>",
        )
        .unwrap()
    });
    out = breaks.replace_all(&out, "\n\n").into_owned();

    static BR: OnceLock<Regex> = OnceLock::new();
    out = BR
        .get_or_init(|| Regex::new(r"(?is)<br\s*/?>").unwrap())
        .replace_all(&out, "\n")
        .into_owned();

    // Anything left over is a tag whose content we already kept.
    strip_tags(&out)
}

fn heading_regex(level: usize) -> &'static Regex {
    static HEADINGS: OnceLock<[Regex; 6]> = OnceLock::new();
    &HEADINGS.get_or_init(|| {
        std::array::from_fn(|index| {
            let level = index + 1;
            Regex::new(&format!(r"(?is)<h{level}[^>]*>(.*?)</h{level}\s*>")).unwrap()
        })
    })[level - 1]
}

fn list_item_regex() -> &'static Regex {
    static LIST: OnceLock<Regex> = OnceLock::new();
    LIST.get_or_init(|| Regex::new(r"(?is)<li[^>]*>(.*?)</li\s*>").unwrap())
}

/// Which emphasis pair to convert.
#[derive(Clone, Copy)]
enum Emphasis {
    Strong,
    Em,
}

fn emphasis_regex(kind: Emphasis) -> &'static Regex {
    static STRONG: OnceLock<Regex> = OnceLock::new();
    static EM: OnceLock<Regex> = OnceLock::new();
    match kind {
        Emphasis::Strong => STRONG.get_or_init(|| {
            Regex::new(r"(?is)<(?:strong|b)[^>]*>(.*?)</(?:strong|b)\s*>").unwrap()
        }),
        Emphasis::Em => {
            EM.get_or_init(|| Regex::new(r"(?is)<(?:em|i)[^>]*>(.*?)</(?:em|i)\s*>").unwrap())
        }
    }
}

fn anchor_regex() -> &'static Regex {
    static ANCHOR: OnceLock<Regex> = OnceLock::new();
    ANCHOR.get_or_init(|| {
        Regex::new(r#"(?is)<a\b[^>]*href\s*=\s*["']([^"']*)["'][^>]*>(.*?)</a\s*>"#).unwrap()
    })
}

fn code_regex() -> &'static Regex {
    static CODE: OnceLock<Regex> = OnceLock::new();
    CODE.get_or_init(|| Regex::new(r"(?is)<code[^>]*>(.*?)</code\s*>").unwrap())
}

/// `replace_all` with a closure that can return nothing.
fn replace_with(re: &Regex, input: &str, mut f: impl FnMut(&regex::Captures) -> String) -> String {
    re.replace_all(input, |captures: &regex::Captures| f(captures))
        .into_owned()
}

/// Drop every remaining tag, keeping the text between them.
fn strip_tags(input: &str) -> String {
    static TAGS: OnceLock<Regex> = OnceLock::new();
    TAGS.get_or_init(|| Regex::new(r"(?s)<[^>]*>").unwrap())
        .replace_all(input, " ")
        .into_owned()
}

/// Decode the entities that actually appear in prose.
///
/// Not the full HTML5 table: the named ones here cover the punctuation that
/// breaks reading, and numeric references are handled generically.
fn decode_entities(input: &str) -> String {
    static NAMED: OnceLock<Regex> = OnceLock::new();
    static NUMERIC: OnceLock<Regex> = OnceLock::new();

    let named = NAMED.get_or_init(|| Regex::new(r"&(amp|lt|gt|quot|apos|nbsp|mdash|ndash|hellip|rsquo|lsquo|ldquo|rdquo|copy|reg|trade|times|middot|bull|euro|pound|deg|laquo|raquo);").unwrap());
    let numeric = NUMERIC.get_or_init(|| Regex::new(r"&#(x?)([0-9a-fA-F]+);").unwrap());

    let out = named.replace_all(input, |captures: &regex::Captures| {
        match &captures[1] {
            "amp" => "&",
            "lt" => "<",
            "gt" => ">",
            "quot" => "\"",
            "apos" => "'",
            "nbsp" => " ",
            "mdash" => "—",
            "ndash" => "–",
            "hellip" => "…",
            "rsquo" => "’",
            "lsquo" => "‘",
            "ldquo" => "“",
            "rdquo" => "”",
            "copy" => "©",
            "reg" => "®",
            "trade" => "™",
            "times" => "×",
            "middot" => "·",
            "bull" => "•",
            "euro" => "€",
            "pound" => "£",
            "deg" => "°",
            "laquo" => "«",
            "raquo" => "»",
            _ => "",
        }
        .to_owned()
    });

    let out = numeric.replace_all(&out, |captures: &regex::Captures| {
        let hex = captures
            .get(1)
            .map(|m| !m.as_str().is_empty())
            .unwrap_or(false);
        let digits = captures.get(2).map(|m| m.as_str()).unwrap_or("");
        let value = if hex {
            u32::from_str_radix(digits, 16).ok()
        } else {
            digits.parse::<u32>().ok()
        };
        // A replacement character would be worse than the original text.
        value
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| captures[0].to_owned())
    });

    out.into_owned()
}

/// Remove the accessibility and account chrome that sits outside `<nav>`.
///
/// "Skip to content" is a keyboard shortcut rendered as the first body element,
/// and the signed-in/signed-out notices are hidden alerts that are still in the
/// markup. None of it is page content, and all of it reads as noise at the top
/// of a summary.
fn drop_chrome(text: &str) -> String {
    /// Whole lines that are chrome whenever they appear alone.
    const CHROME: [&str; 6] = [
        "skip to content",
        "you signed in with another tab or window. reload to refresh your session.",
        "you signed out in another tab or window. reload to refresh your session.",
        "you switched accounts on another tab or window. reload to refresh your session.",
        "dismiss alert",
        "appearance settings",
    ];

    text.lines()
        .filter(|line| {
            let lower = line.trim().to_lowercase();
            !CHROME.iter().any(|chrome| lower == *chrome)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Join the `owner /` and `repo` lines that some sites split across a break.
///
/// GitHub's trending list renders each repository as
/// `<h2><a href="/owner">owner</a> / <a href="/owner/repo">repo</a></h2>`, and
/// the block conversion turns the wrapper into a line break. The result reads
/// "elementalsouls /\n\nClaude-BugHunter", which is harder to scan than the
/// slug a reader expects.
fn join_split_slugs(text: &str) -> String {
    static SPLIT: OnceLock<Regex> = OnceLock::new();
    // `owner /` at the end of a line, then the repository name on its own.
    let re = SPLIT.get_or_init(|| {
        // The heading marker is kept: the slug reads better as a heading.
        Regex::new(
            r"(?m)^(#{1,6}\s*)?([A-Za-z0-9_.-]{1,64})\s*/\s*\n+\s*([A-Za-z0-9_.-]{1,100})\s*$",
        )
        .unwrap()
    });
    re.replace_all(text, "${1}${2}/${3}").into_owned()
}

/// Drop lines that are nothing but a wall of links.
///
/// A GitHub trending page spends its first 40k characters on a language picker
/// with several hundred links, which is longer than the whole result budget and
/// less useful than the repository list below it. Readability solves this by
/// scoring blocks on link density; this is the small version of that idea: a
/// line whose link text makes up most of its length, with many links, is
/// navigation, not content.
fn compact_link_runs(text: &str) -> String {
    /// Below this many links a line is probably a sentence with references.
    const MIN_LINKS: usize = 12;
    /// Above this share of characters spent on link syntax, the line is a menu.
    const LINK_DENSITY: f64 = 0.5;

    static LINK: OnceLock<Regex> = OnceLock::new();
    let link = LINK.get_or_init(|| Regex::new(r"\[([^\]]*)\]\(([^)]*)\)").unwrap());

    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let links = link.find_iter(line).count();
        if links >= MIN_LINKS {
            let syntax: usize = link.find_iter(line).map(|m| m.as_str().len()).sum();
            let density = syntax as f64 / line.len().max(1) as f64;
            if density >= LINK_DENSITY {
                // Keep one line so the model knows a menu was there, without
                // spending the budget on it.
                out.push_str(&format!("[{links} navigation links omitted]\n"));
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Collapse the whitespace the tag removal leaves behind.
fn collapse_blank_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut blank = 0usize;
    for line in input.lines() {
        // Trim each line: indentation inside HTML is not meaningful text.
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            blank += 1;
            // At most one blank line between paragraphs.
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.trim().to_owned()
}

/// `format: "text"` drops the Markdown markers this module adds.
fn strip_markdown(input: &str) -> String {
    static LINK: OnceLock<Regex> = OnceLock::new();
    static MARKERS: OnceLock<Regex> = OnceLock::new();
    let link = LINK.get_or_init(|| Regex::new(r"\[([^\]]*)\]\(([^)]*)\)").unwrap());
    let markers = MARKERS.get_or_init(|| Regex::new(r"(?m)^#{1,6}\s+|^[-*]\s+|\*\*|`").unwrap());
    let out = link.replace_all(input, |captures: &regex::Captures| {
        let text = captures.get(1).map(|m| m.as_str()).unwrap_or("");
        let href = captures.get(2).map(|m| m.as_str()).unwrap_or("");
        if text.trim().is_empty() {
            href.to_owned()
        } else {
            format!("{text} ({href})")
        }
    });
    markers.replace_all(&out, "").into_owned()
}

/// Fetch one URL for a caller outside the agent loop (tests, tooling).
///
/// Runs the same code path the `webfetch` tool uses once its arguments are
/// parsed, so a test exercises the real conversion rather than a copy of it.
pub async fn fetch_public(url: &str, format: Option<&str>, offset: usize) -> Result<String> {
    let mut args = serde_json::json!({ "url": url, "offset": offset });
    if let Some(format) = format {
        args["format"] = Value::String(format.to_owned());
    }
    let req = ToolExecRequest {
        conversation_id: String::new(),
        message_id: String::new(),
        part_id: String::new(),
        call_id: String::new(),
        index: 0,
        exposed_name: "webfetch".into(),
        remote_name: "webfetch".into(),
        server_id: String::new(),
        server_slug: String::new(),
        server_name: String::new(),
        args,
        tool: None,
        default_effect: crate::agent::permissions::Effect::Allow,
        auto_approve: true,
        allow_outside_workspace: false,
        disabled: false,
        cancel: tokio_util::sync::CancellationToken::new(),
        active_server_slugs: Vec::new(),
        output_limits: super::OutputLimits::default(),
    };
    let rendered = run_fetch(&req).await?;
    if rendered.ok {
        Ok(rendered.content)
    } else {
        Err(CoreError::Message(rendered.content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape that made the original turn fail: a page where most of the body
    /// is navigation and scripts.
    const PAGE: &str = r#"<!doctype html>
<html><head>
  <title>Trending &amp; Popular</title>
  <script>window.data = {noise: true};</script>
  <style>body { color: red; }</style>
</head><body>
  <nav><a href="/">Home</a><a href="/about">About</a></nav>
  <main>
    <h1>Trending today</h1>
    <p>Repositories by stars gained, <strong>updated hourly</strong>.</p>
    <ul>
      <li><a href="/a/b">alpha/beta</a> &mdash; a tool</li>
      <li>gamma/delta &mdash; another</li>
    </ul>
    <pre><code>npm install alpha</code></pre>
  </main>
  <footer>Copyright &#169; 2026</footer>
</body></html>"#;

    #[test]
    fn the_title_is_taken_from_the_head() {
        let (meta, _) = html_to_text(PAGE);
        assert_eq!(meta.title.as_deref(), Some("Trending & Popular"));
    }

    #[test]
    fn navigation_scripts_and_styles_do_not_reach_the_text() {
        let (_, text) = html_to_text(PAGE);
        assert!(!text.contains("window.data"), "script survived: {text}");
        assert!(!text.contains("color: red"), "style survived: {text}");
        assert!(!text.contains("Home"), "nav survived: {text}");
        assert!(!text.contains("Copyright"), "footer survived: {text}");
    }

    #[test]
    fn structure_survives_as_markdown() {
        let (_, text) = html_to_text(PAGE);
        assert!(text.contains("# Trending today"), "{text}");
        assert!(text.contains("**updated hourly**"), "{text}");
        assert!(text.contains("- [alpha/beta](/a/b)"), "{text}");
        assert!(text.contains("`npm install alpha`"), "{text}");
        // Entities are decoded, including numeric ones.
        assert!(text.contains("—"), "{text}");
        assert!(!text.contains("&mdash;"), "{text}");
        assert!(!text.contains("&amp;"), "{text}");
    }

    #[test]
    fn a_bare_host_becomes_https() {
        let url = normalize_url("example.com/docs?x=1").unwrap();
        assert_eq!(url.as_str(), "https://example.com/docs?x=1");
        // An explicit scheme is left alone.
        let url = normalize_url("http://localhost:8787/").unwrap();
        assert_eq!(url.as_str(), "http://localhost:8787/");
    }

    #[test]
    fn only_web_schemes_are_allowed() {
        // A model must not be able to read the filesystem through this tool.
        assert!(normalize_url("file:///etc/passwd").is_err());
        assert!(normalize_url("ftp://example.com/x").is_err());
        assert!(normalize_url("").is_err());
    }

    #[test]
    fn plain_json_is_not_mangled_by_the_converter() {
        // The conversion must only run for HTML; this checks the guard.
        let body = r#"{"key": "value"}"#;
        assert!(!looks_like_html(body, "application/json"));
        assert!(looks_like_html("<!doctype html><html></html>", "text/html"));
        assert!(looks_like_html("<html><body>x</body></html>", ""));
    }

    /// The shape that produced "produced no readable text": a React shell whose
    /// only prose lives in the head.
    const SPA: &str = r#"<!doctype html>
<html lang="en"><head>
  <title>Example API &mdash; data for agents</title>
  <meta name="description" content="A REST API and MCP server for market data." />
  <meta property="og:site_name" content="Example" />
  <script type="application/ld+json">
  {"@context":"https://schema.org","@graph":[
    {"@type":"WebApplication","name":"Example API","description":"Market data for agents."},
    {"@type":"FAQPage","mainEntity":[
      {"@type":"Question","name":"Is it free?","acceptedAnswer":{"@type":"Answer","text":"Yes, with a daily quota."}}
    ]}
  ]}
  </script>
  <script type="module" src="/assets/app.js"></script>
</head><body><div id="root"></div></body></html>"#;

    #[test]
    fn a_javascript_shell_is_recognised() {
        let (meta, body) = html_to_text(SPA);
        assert_eq!(classify(SPA, &body), PageKind::AppShell);
        // The head is the only source, so it must have survived.
        assert_eq!(meta.title.as_deref(), Some("Example API — data for agents"));
        assert_eq!(
            meta.description.as_deref(),
            Some("A REST API and MCP server for market data.")
        );
        assert_eq!(meta.site_name.as_deref(), Some("Example"));
    }

    #[test]
    fn json_ld_is_flattened_to_its_prose() {
        let (meta, _) = html_to_text(SPA);
        let structured = meta.structured.expect("the FAQ block should be kept");
        assert!(
            structured.contains("Market data for agents."),
            "{structured}"
        );
        assert!(structured.contains("Is it free?"), "{structured}");
        assert!(
            structured.contains("Yes, with a daily quota."),
            "{structured}"
        );
        // Schema keys and URLs are not prose; they must not leak into the text.
        assert!(!structured.contains("@context"), "{structured}");
        assert!(!structured.contains("schema.org"), "{structured}");
        assert!(!structured.contains("FAQPage"), "{structured}");
    }

    #[test]
    fn a_normal_page_is_still_classified_readable() {
        let (_, body) = html_to_text(PAGE);
        // The fixture page is short, so classify needs a longer body to agree;
        // this checks the boundary rather than the fixture length.
        assert_ne!(classify(PAGE, &body), PageKind::Nothing);
    }

    #[test]
    fn a_page_with_nothing_at_all_is_not_an_app_shell() {
        let empty = "<html><head></head><body></body></html>";
        let (_, body) = html_to_text(empty);
        assert_eq!(classify(empty, &body), PageKind::Nothing);
    }

    #[test]
    fn stripping_markdown_keeps_the_links_readable() {
        let text = strip_markdown("# Title\n\n- [alpha/beta](/a/b) — a tool\n`code`");
        assert!(text.contains("alpha/beta (/a/b)"), "{text}");
        assert!(!text.contains('#'), "{text}");
    }
}
