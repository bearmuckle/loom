//! Pure model-family slug derivation from provider/model identifiers.
//!
//! Used by the upcoming multi-model review slice to avoid selecting two
//! reviewers from the same underlying model family (e.g. two Claude variants
//! or two GPT variants, even when served through different gateways).

use crate::policy::decode_preference_model_id;

/// Derives a deterministic, lowercase ASCII family slug from a model
/// identifier.
///
/// Accepts:
/// - `loom:model:v1:["<provider>","<model>"]` encoded `ModelId`s
/// - `provider/model` (and nested gateway paths like `openrouter/anthropic/claude-3.5-sonnet`)
/// - bare model names (e.g. `claude-sonnet-4`)
///
/// Never panics on empty, whitespace, or malformed inputs.
pub fn model_family(model_id: &str) -> String {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return "unknown".to_owned();
    }

    let (provider, raw_model) = match decode_preference_model_id(trimmed) {
        Some((provider, model)) => (provider, model),
        None => match trimmed.split_once('/') {
            Some((provider, model)) => (provider.trim().to_owned(), model.trim().to_owned()),
            None => (String::new(), trimmed.to_owned()),
        },
    };

    // Use the final path segment for nested gateway IDs (e.g.
    // `openrouter/anthropic/claude-3.5-sonnet` -> `claude-3.5-sonnet`),
    // strip tag suffixes (`:latest`), and strip leading `vendor.` prefixes
    // (e.g. `anthropic.claude-3-5-sonnet` -> `claude-3-5-sonnet`).
    let leaf_raw = raw_model
        .rsplit('/')
        .next()
        .unwrap_or(&raw_model)
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let leaf = strip_known_vendor_dot_prefix(&leaf_raw);

    if let Some(known) = match_known_family(leaf) {
        return known.to_owned();
    }

    // Conservative deterministic fallback: first sanitized segment of the model
    // leaf name, falling back to the sanitized provider name, else `"unknown"`.
    if let Some(slug) = first_slug_segment(leaf) {
        return slug;
    }
    if let Some(slug) = first_slug_segment(&provider.to_ascii_lowercase()) {
        return slug;
    }
    "unknown".to_owned()
}

fn strip_known_vendor_dot_prefix(leaf: &str) -> &str {
    for prefix in [
        "anthropic.",
        "openai.",
        "google.",
        "meta.",
        "mistral.",
        "deepseek.",
        "cohere.",
        "amazon.",
        "xai.",
    ] {
        if let Some(rest) = leaf.strip_prefix(prefix)
            && !rest.is_empty()
        {
            return rest;
        }
    }
    leaf
}

fn match_known_family(leaf: &str) -> Option<&'static str> {
    if leaf.is_empty() {
        return None;
    }
    if starts_with_token(leaf, "claude") {
        return Some("claude");
    }
    if starts_with_token(leaf, "gpt") || starts_with_token(leaf, "chatgpt") {
        return Some("gpt");
    }
    if starts_with_boundary(leaf, "o1")
        || starts_with_boundary(leaf, "o3")
        || starts_with_boundary(leaf, "o4")
    {
        return Some("openai-o");
    }
    if starts_with_token(leaf, "gemini") {
        return Some("gemini");
    }
    if starts_with_token(leaf, "deepseek") {
        return Some("deepseek");
    }
    if starts_with_token(leaf, "llama") || starts_with_token(leaf, "meta-llama") {
        return Some("llama");
    }
    if starts_with_token(leaf, "mistral")
        || starts_with_token(leaf, "mixtral")
        || starts_with_token(leaf, "codestral")
        || starts_with_token(leaf, "devstral")
    {
        return Some("mistral");
    }
    if starts_with_token(leaf, "qwen") {
        return Some("qwen");
    }
    if starts_with_token(leaf, "grok") {
        return Some("grok");
    }
    if starts_with_token(leaf, "kimi") {
        return Some("kimi");
    }
    if starts_with_token(leaf, "glm") {
        return Some("glm");
    }
    if starts_with_token(leaf, "minimax") {
        return Some("minimax");
    }
    if starts_with_token(leaf, "command") {
        return Some("command");
    }
    None
}

/// Matches `prefix` at the start of `value` when followed by end-of-string,
/// separator (`-`, `_`, `.`), or a digit (e.g. `claude3`, `gpt4o`, `llama3`).
fn starts_with_token(value: &str, prefix: &str) -> bool {
    let Some(rest) = value.strip_prefix(prefix) else {
        return false;
    };
    match rest.as_bytes().first() {
        None => true,
        Some(b) => *b == b'-' || *b == b'_' || *b == b'.' || b.is_ascii_digit(),
    }
}

/// Stricter match for short prefixes like `o1`/`o3`/`o4` that must be followed
/// by end-of-string or a separator (`-`, `_`, `.`).
fn starts_with_boundary(value: &str, prefix: &str) -> bool {
    let Some(rest) = value.strip_prefix(prefix) else {
        return false;
    };
    match rest.as_bytes().first() {
        None => true,
        Some(b) => *b == b'-' || *b == b'_' || *b == b'.',
    }
}

fn first_slug_segment(value: &str) -> Option<String> {
    value
        .split(['-', '_', '.', ':', '/', ' '])
        .map(|segment| {
            segment
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>()
        })
        .find(|segment| !segment.is_empty())
}
