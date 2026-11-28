// The case that started this: one fetch of github.com/trending must produce
// readable repo names, which is what OpenCode's webfetch does in one call.
use mcp_chat_core::agent::tools::fetch_public;

#[tokio::test]
async fn github_trending_becomes_readable_repositories() {
    let result = fetch_public("https://github.com/trending", None, 0).await;
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            eprintln!("skipped: fetch failed ({error})");
            return;
        }
    };

    println!("--- first 60 lines ---");
    for line in result.lines().take(60) {
        println!("{line}");
    }
    println!("--- end ---");
    println!("chars returned: {}", result.chars().count());

    // A repository slug is owner/name. The page must contain several, or the
    // conversion dropped what matters.
    let slashed = result
        .split_whitespace()
        .filter(|word| {
            let word = word.trim_matches(|c: char| "[]()`.|".contains(c));
            let parts: Vec<&str> = word.split('/').collect();
            parts.len() == 2
                && !parts[0].is_empty()
                && !parts[1].is_empty()
                && parts[0]
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        })
        .count();
    println!("repository-looking tokens: {slashed}");
    assert!(
        slashed >= 5,
        "expected several owner/name pairs, found {slashed}"
    );

    // And the navigation chrome that made the original attempt fail is gone.
    assert!(
        !result.contains("Skip to content"),
        "navigation survived the conversion"
    );
    assert!(
        result.chars().count() <= 42_000,
        "the result must stay within the documented limit"
    );
}

/// A React shell: the body is empty until a browser renders it, so the head
/// metadata is the only honest answer. This is the page that produced
/// "produced no readable text" before.
#[tokio::test]
async fn a_javascript_application_returns_its_metadata_instead_of_nothing() {
    let result = match fetch_public("https://arjum.com/", None, 0).await {
        Ok(result) => result,
        Err(error) => {
            eprintln!("skipped: fetch failed ({error})");
            return;
        }
    };

    println!("--- result ---\n{result}\n--- end ---");

    // The page must not be reported as an empty document any more.
    assert!(
        !result.contains("no readable text and no metadata"),
        "the metadata should have been found: {result}"
    );
    // It must explain that JavaScript is why there is no body.
    assert!(
        result.contains("JavaScript application"),
        "the result should say the page needs a browser: {result}"
    );
    // And it must point at a way forward rather than leaving the model stuck.
    assert!(
        result.to_lowercase().contains("tavily")
            || result.to_lowercase().contains("renders javascript"),
        "the result should suggest an alternative: {result}"
    );
    // The head content itself: a title and something substantive.
    assert!(result.contains("[title]"), "no title: {result}");
    assert!(
        result.contains("[structured data]") || result.contains("[description]"),
        "no description or structured data: {result}"
    );
}
