//! The access tokens a browser keeps for the additional workers it connected.
//!
//! The list of workers is shared through the first worker's workspace config,
//! so a reloaded page learns their addresses, but their tokens are secrets
//! that never travel: a native client keeps them in its credential store, and
//! this is the browser's counterpart, one `localStorage` entry holding a JSON
//! object from address to token. A worker connected without a token keeps no
//! entry, and signs in with GitHub as before.
//!
//! The map is plain data so it is the same on every target; only reading and
//! writing the entry is the browser's.

use std::collections::BTreeMap;

/// An address without a trailing slash, so the same worker is found whether it
/// was typed with one or not.
fn normalized(url: &str) -> String {
    url.trim().trim_end_matches('/').to_owned()
}

fn parse(serialized: Option<&str>) -> BTreeMap<String, String> {
    serialized
        .and_then(|serialized| serde_json::from_str(serialized).ok())
        .unwrap_or_default()
}

/// The token stored for `url`, if any.
pub(crate) fn token_for(serialized: Option<&str>, url: &str) -> Option<String> {
    parse(serialized)
        .remove(&normalized(url))
        .filter(|token| !token.trim().is_empty())
}

/// `token` when it names one, otherwise the token kept for `url`, so a worker
/// reached by address alone still connects with the credential this browser
/// holds for it.
pub(crate) fn or_kept(token: String, serialized: Option<&str>, url: &str) -> String {
    if !token.trim().is_empty() || url.trim().is_empty() {
        return token;
    }
    token_for(serialized, url).unwrap_or_default()
}

/// The entry after storing `token` for `url`; an empty token forgets it.
pub(crate) fn with_token(serialized: Option<&str>, url: &str, token: &str) -> String {
    let mut tokens = parse(serialized);
    let key = normalized(url);
    if token.trim().is_empty() {
        tokens.remove(&key);
    } else {
        tokens.insert(key, token.trim().to_owned());
    }
    serde_json::to_string(&tokens).unwrap_or_default()
}

/// The entry after forgetting `url`.
pub(crate) fn without(serialized: Option<&str>, url: &str) -> String {
    with_token(serialized, url, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_token_falls_back_to_the_one_kept_for_the_address() {
        let stored = with_token(None, "wss://a.example/ws", "kept");
        let kept = Some(stored.as_str());
        assert_eq!(or_kept(String::new(), kept, "wss://a.example/ws"), "kept");
        assert_eq!(
            or_kept("given".to_owned(), kept, "wss://a.example/ws"),
            "given"
        );
        assert_eq!(or_kept(String::new(), kept, "wss://b.example/ws"), "");
        assert_eq!(or_kept(String::new(), kept, ""), "");
        assert_eq!(or_kept(String::new(), None, "wss://a.example/ws"), "");
    }

    #[test]
    fn a_token_is_found_by_address_with_or_without_a_trailing_slash() {
        let stored = with_token(None, "wss://a.example/ws/", "secret");
        assert_eq!(
            token_for(Some(&stored), "wss://a.example/ws").as_deref(),
            Some("secret")
        );
        assert_eq!(token_for(Some(&stored), "wss://b.example/ws"), None);
    }

    #[test]
    fn each_worker_keeps_its_own_token_and_an_empty_one_forgets() {
        let stored = with_token(None, "wss://a.example/ws", "one");
        let stored = with_token(Some(&stored), "wss://b.example/ws", "two");
        assert_eq!(
            token_for(Some(&stored), "wss://a.example/ws").as_deref(),
            Some("one")
        );
        let stored = with_token(Some(&stored), "wss://a.example/ws", "  ");
        assert_eq!(token_for(Some(&stored), "wss://a.example/ws"), None);
        assert_eq!(
            token_for(Some(&stored), "wss://b.example/ws").as_deref(),
            Some("two")
        );
        let stored = without(Some(&stored), "wss://b.example/ws");
        assert_eq!(stored, "{}");
    }

    #[test]
    fn a_missing_or_malformed_entry_is_empty() {
        assert_eq!(token_for(None, "wss://a.example/ws"), None);
        assert_eq!(token_for(Some("not json"), "wss://a.example/ws"), None);
        let stored = with_token(Some("not json"), "wss://a.example/ws", "x");
        assert_eq!(
            token_for(Some(&stored), "wss://a.example/ws").as_deref(),
            Some("x")
        );
    }
}
