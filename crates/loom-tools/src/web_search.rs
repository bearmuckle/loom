use super::*;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WebSearchRequest {
    pub query: String,
    pub max_results: usize,
    pub domains: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub source: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WebSearchResponse {
    pub query: String,
    pub results: Vec<WebSearchResult>,
}

pub trait WebSearchProvider: Send + Sync {
    fn search(&self, request: &WebSearchRequest) -> std::result::Result<WebSearchResponse, String>;
}

#[derive(Clone, Debug)]
pub struct HtmlSearchProvider {
    endpoint: String,
}

impl Default for HtmlSearchProvider {
    fn default() -> Self {
        Self {
            endpoint: DEFAULT_WEB_SEARCH_ENDPOINT.to_owned(),
        }
    }
}

impl HtmlSearchProvider {
    pub fn new(endpoint: impl Into<String>) -> std::result::Result<Self, String> {
        let endpoint = endpoint.into().trim_end_matches('/').to_owned();
        let parsed =
            Url::parse(&endpoint).map_err(|error| format!("invalid web search URL: {error}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("web search URL must use http or https".to_owned());
        }
        if parsed.host_str().is_none() {
            return Err("web search URL must include a host".to_owned());
        }
        Ok(Self { endpoint })
    }
}

impl WebSearchProvider for HtmlSearchProvider {
    fn search(&self, request: &WebSearchRequest) -> std::result::Result<WebSearchResponse, String> {
        let mut url = Url::parse(&self.endpoint)
            .map_err(|error| format!("could not build web search request URL: {error}"))?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("q", &request.query);
        }
        let (status, body) = run_async(async {
            let client = shared_http_client()?;
            let mut response = client
                .get(url.as_str())
                .timeout(WEB_SEARCH_TIMEOUT)
                .header("User-Agent", "Loom/0.1 (web search)")
                .send()
                .await
                .map_err(|error| format!("web search request failed: {error}"))?;
            let status = response.status().as_u16();
            let limit = MAX_WEB_SEARCH_BODY_BYTES as usize;
            let mut bytes = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| format!("could not read web search response: {error}"))?
            {
                let remaining = limit.saturating_sub(bytes.len());
                if remaining == 0 {
                    break;
                }
                let take = chunk.len().min(remaining);
                bytes.extend_from_slice(&chunk[..take]);
                if bytes.len() >= limit {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            Ok::<_, String>((status, text))
        })?;
        if status >= 400 {
            return Err(format!(
                "web search provider rejected the request (HTTP {status}): {}",
                truncate_text(&body, 512)
            ));
        }
        let document = Html::parse_document(&body);
        let result_selector = Selector::parse(".result")
            .map_err(|error| format!("could not parse result selector: {error}"))?;
        let title_selector = Selector::parse(".result__a")
            .map_err(|error| format!("could not parse title selector: {error}"))?;
        let snippet_selector = Selector::parse(".result__snippet")
            .map_err(|error| format!("could not parse snippet selector: {error}"))?;
        let results = document
            .select(&result_selector)
            .filter_map(|result| {
                let title = result
                    .select(&title_selector)
                    .next()
                    .map(element_text)
                    .filter(|title| !title.is_empty())?;
                let href = result
                    .select(&title_selector)
                    .next()
                    .and_then(|element| element.value().attr("href"))
                    .and_then(normalize_search_url)?;
                if !domain_is_allowed(&href, &request.domains) {
                    return None;
                }
                Some(WebSearchResult {
                    title: truncate_text(&title, MAX_WEB_SEARCH_TITLE_BYTES),
                    url: truncate_text(&href, MAX_WEB_SEARCH_URL_BYTES),
                    snippet: result
                        .select(&snippet_selector)
                        .next()
                        .map(element_text)
                        .map(|snippet| truncate_text(&snippet, MAX_WEB_SEARCH_SNIPPET_BYTES))
                        .unwrap_or_default(),
                    source: Some("html-search".to_owned()),
                })
            })
            .take(request.max_results)
            .collect();
        Ok(WebSearchResponse {
            query: request.query.clone(),
            results,
        })
    }
}

pub(super) fn normalize_domains(domains: Vec<String>) -> std::result::Result<Vec<String>, String> {
    let mut normalized = Vec::with_capacity(domains.len());
    for domain in domains {
        let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
        if domain.is_empty()
            || domain.contains('/')
            || domain.contains(':')
            || domain.contains(char::is_whitespace)
        {
            return Err(format!("invalid search domain '{domain}'"));
        }
        if !normalized.contains(&domain) {
            normalized.push(domain);
        }
    }
    Ok(normalized)
}

pub(super) fn domain_is_allowed(value: &str, domains: &[String]) -> bool {
    if domains.is_empty() {
        return true;
    }
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    domains
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

pub(super) fn normalize_search_url(value: &str) -> Option<String> {
    let value = value.trim();
    let absolute = if value.starts_with("//") {
        format!("https:{value}")
    } else {
        value.to_owned()
    };
    let parsed = Url::parse(&absolute)
        .or_else(|_| Url::parse(&format!("https://html.duckduckgo.com{value}")))
        .ok()?;
    if parsed
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case("duckduckgo.com"))
        && parsed.path() == "/l/"
    {
        return parsed
            .query_pairs()
            .find(|(key, _)| key == "uddg")
            .map(|(_, value)| value.into_owned());
    }
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.to_string())
}

pub(super) fn element_text(element: scraper::ElementRef<'_>) -> String {
    element
        .text()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_owned()
}

pub(super) fn truncate_text(value: &str, max_bytes: usize) -> String {
    let mut output = String::new();
    for character in value.chars() {
        if output.len().saturating_add(character.len_utf8()) > max_bytes {
            break;
        }
        output.push(character);
    }
    if value.len() > output.len() {
        output.push_str("...");
    }
    output
}
