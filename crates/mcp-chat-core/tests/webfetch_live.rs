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
