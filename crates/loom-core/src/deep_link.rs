//! Parsing for the links that open one session in a Loom client.
//!
//! Two forms name a session: a browser page reads `?session=<id>` from its own
//! query string, and a desktop link handler receives `loom://session/<id>` as
//! an argument. Both carry the session id and, at most, the worker URL; neither
//! carries a credential, because a link is pasted into chats, issues, and
//! bookmarks where a token would leak. A token in a link is refused rather than
//! silently ignored.

use crate::{AgentSessionId, LoomError};

/// The `loom://session/` link form a desktop client registers as a handler.
const LINK_PREFIX: &str = "loom://session";

/// The worker and session a `loom://session/<id>` link names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionLink {
    pub session: AgentSessionId,
    /// The worker the link names, when it carries a `remote` parameter.
    pub remote: Option<String>,
}

impl SessionLink {
    /// Parses `loom://session/<id>` or `loom://session/<id>?remote=<url>`.
    ///
    /// The scheme and the `session` host are matched case-insensitively, as URL
    /// schemes are, and both the id and the remote value are percent-decoded. A
    /// fragment is ignored: it cannot name anything in a client.
    pub fn parse(link: &str) -> Result<Self, LoomError> {
        let link = link.trim();
        let target = link.split('#').next().unwrap_or_default();
        let (target, query) = match target.split_once('?') {
            Some((target, query)) => (target, query),
            None => (target, ""),
        };
        let Some(raw_session) = strip_link_prefix(target) else {
            return Err(LoomError::invalid_request(format!(
                "'{link}' is not a session link; the form is loom://session/<session-id> with an \
                 optional ?remote=<worker-url>"
            )));
        };
        let session_text = percent_decode(raw_session.trim_end_matches('/'))?;
        let session = session_text.trim().parse::<AgentSessionId>().map_err(|_| {
            LoomError::invalid_request(format!(
                "the session link names '{session_text}', which is not a session id"
            ))
        })?;
        let mut remote = None;
        for (name, value) in query_pairs(query) {
            match percent_decode(name)?.as_str() {
                "remote" => {
                    if remote.is_some() {
                        return Err(LoomError::invalid_request(
                            "the session link names more than one remote worker",
                        ));
                    }
                    let value = percent_decode(value)?;
                    let value = value.trim();
                    if value.is_empty() {
                        return Err(LoomError::invalid_request(
                            "the session link's remote parameter is empty",
                        ));
                    }
                    remote = Some(value.to_owned());
                }
                "token" | "access_token" => {
                    return Err(LoomError::invalid_request(
                        "a session link must not carry a token: links are shared, so the worker \
                         token belongs in LOOM_TOKEN or the client's credential store instead",
                    ));
                }
                other => {
                    return Err(LoomError::invalid_request(format!(
                        "session link parameter '{other}' is not supported; only remote is"
                    )));
                }
            }
        }
        Ok(Self { session, remote })
    }
}

/// The `session` parameter of a page's query string, percent-decoded.
///
/// The value is returned as written rather than as a parsed id: a page that
/// names an id no worker lists, or one that is not an id at all, tells the
/// person what the link asked for before falling back to the normal view.
pub fn session_parameter(search: &str) -> Option<String> {
    query_pairs(search)
        .filter(|(name, _)| (*name).eq_ignore_ascii_case("session"))
        .find_map(|(_, value)| percent_decode(value).ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Strips `loom://session` and its separating slash, ignoring case.
fn strip_link_prefix(target: &str) -> Option<&str> {
    let head = target.get(..LINK_PREFIX.len())?;
    if !head.eq_ignore_ascii_case(LINK_PREFIX) {
        return None;
    }
    target[LINK_PREFIX.len()..].strip_prefix('/')
}

/// The raw `name=value` pairs of a query string, with the leading `?` and empty
/// pairs ignored. A pair without `=` carries an empty value.
fn query_pairs(query: &str) -> impl Iterator<Item = (&str, &str)> {
    query
        .trim_start_matches('?')
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
}

/// Decodes the `%XX` escapes of a URL component.
///
/// A `+` is kept as written: it is only a space in a form-encoded body, and a
/// session link is a URL, so treating it as one would corrupt a value that
/// contains it.
fn percent_decode(raw: &str) -> Result<String, LoomError> {
    if !raw.contains('%') {
        return Ok(raw.to_owned());
    }
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let escape = raw.get(index + 1..index + 3).ok_or_else(|| {
                LoomError::invalid_request(format!("'{raw}' ends in a partial percent escape"))
            })?;
            let byte = u8::from_str_radix(escape, 16).map_err(|_| {
                LoomError::invalid_request(format!(
                    "'{raw}' contains the percent escape '%{escape}', which is not hexadecimal"
                ))
            })?;
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded)
        .map_err(|_| LoomError::invalid_request(format!("'{raw}' does not decode as UTF-8")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_link_names_one_session() {
        let session = AgentSessionId::new();
        let link = SessionLink::parse(&format!("loom://session/{session}")).unwrap();
        assert_eq!(link.session, session);
        assert_eq!(link.remote, None);

        // A trailing slash and a fragment name the same session.
        let link = SessionLink::parse(&format!("loom://session/{session}/#run")).unwrap();
        assert_eq!(link.session, session);
    }

    #[test]
    fn a_session_link_carries_the_worker_url() {
        let session = AgentSessionId::new();
        let link = SessionLink::parse(&format!(
            "loom://session/{session}?remote=ws%3A%2F%2F127.0.0.1%3A8791%2Fws"
        ))
        .unwrap();
        assert_eq!(link.remote.as_deref(), Some("ws://127.0.0.1:8791/ws"));

        // A URL needs no escapes when nothing in it is special.
        let link = SessionLink::parse(&format!(
            "loom://session/{session}?remote=wss://loom.example/ws"
        ))
        .unwrap();
        assert_eq!(link.remote.as_deref(), Some("wss://loom.example/ws"));
    }

    #[test]
    fn a_session_link_refuses_a_token() {
        let session = AgentSessionId::new();
        for parameter in ["token", "access_token"] {
            let error = SessionLink::parse(&format!("loom://session/{session}?{parameter}=secret"))
                .unwrap_err();
            assert_eq!(error.code, crate::ErrorCode::InvalidRequest);
            assert!(
                error.message.contains("must not carry a token"),
                "unexpected message: {}",
                error.message
            );
        }
    }

    #[test]
    fn a_session_link_refuses_what_it_cannot_open() {
        let session = AgentSessionId::new();
        let cases = [
            format!("https://example.com/session/{session}"),
            format!("loom://project/{session}"),
            "loom://session/not-a-session".to_owned(),
            "loom://session/".to_owned(),
            format!("loom://session/{session}?remote="),
            format!("loom://session/{session}?model=fast"),
            format!("loom://session/{session}?remote=ws://worker/ws&remote=ws://other/ws"),
        ];
        for case in cases {
            assert!(
                SessionLink::parse(&case).is_err(),
                "{case} should not parse as a session link"
            );
        }
    }

    #[test]
    fn a_malformed_percent_escape_is_an_error() {
        let session = AgentSessionId::new();
        let error =
            SessionLink::parse(&format!("loom://session/{session}?remote=ws%3A%2")).unwrap_err();
        assert!(
            error.message.contains("percent escape"),
            "{}",
            error.message
        );
        let error =
            SessionLink::parse(&format!("loom://session/{session}?remote=%zz")).unwrap_err();
        assert!(error.message.contains("hexadecimal"), "{}", error.message);
    }

    #[test]
    fn the_page_query_names_the_session_to_open() {
        let session = AgentSessionId::new();
        assert_eq!(
            session_parameter(&format!("?remote=ws://worker/ws&session={session}")),
            Some(session.to_string())
        );
        assert_eq!(
            session_parameter(&format!("session={session}")),
            Some(session.to_string())
        );
        // A page without the parameter, or with an empty one, has no link.
        assert_eq!(session_parameter("?remote=ws://worker/ws"), None);
        assert_eq!(session_parameter("?session="), None);
        assert_eq!(session_parameter(""), None);
        // The value is returned as written so the client can report an id it
        // cannot parse instead of silently opening something else.
        assert_eq!(
            session_parameter("?session=not-a-session").as_deref(),
            Some("not-a-session")
        );
        assert_eq!(session_parameter("?session=a%2Db").as_deref(), Some("a-b"));
    }
}
