//! Machine translation for Laravel for Rust through MyMemory (`api.mymemory.translated.net`,
//! free, no key): protected terms, `code`, vendor/package ids and CamelCase identifiers are kept
//! verbatim; text over 450 bytes is sent sentence by sentence; quota warnings (which MyMemory
//! sends as HTTP 200) become [`Error::Quota`] with the seconds until the reset; results are cached
//! by text and locale pair so the same text never spends the quota twice.

use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::Duration;

use laravel::cache;
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::http::client::{self, PendingRequest};
use laravel::time::{Timestamp, ToSpan};
use regex::Regex;
use serde_json::Value;

const MAX_BYTES: usize = 450;
const ENDPOINT: &str = "https://api.mymemory.translated.net/get";

#[derive(Debug)]
pub enum Error {
    /// The daily quota is spent: try again in `retry_after` seconds.
    Quota {
        message: String,
        retry_after: u64,
    },
    /// MyMemory answered without a translation.
    Failed(String),
    Http(client::Error),
    /// The cache failed.
    Cache(laravel::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Quota { message, .. } => write!(f, "MyMemory quota exceeded: {message}"),
            Self::Failed(message) => write!(f, "MyMemory translation failed: {message}"),
            Self::Http(error) => write!(f, "{error}"),
            Self::Cache(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<client::Error> for Error {
    fn from(error: client::Error) -> Self {
        Self::Http(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Package config, from `AUTO_TRANSLATE_*` / `MYMEMORY_*`.
#[derive(Debug, Clone)]
pub struct AutoTranslateConfig {
    /// `AUTO_TRANSLATE_CACHE`, default true; `AUTO_TRANSLATE_CACHE_STORE` (default store).
    pub cache: bool,
    pub cache_store: Option<String>,
    /// 30 days.
    pub cache_ttl: Duration,
    /// Names kept verbatim ("Filament" would come back as "filamento"). Longer terms win.
    pub protected_terms: Vec<String>,
    /// `MYMEMORY_EMAIL`: raises the free quota from ~5k to ~50k characters a day.
    pub email: Option<String>,
    pub timeout: Duration,
    /// App locale → MyMemory code (it reads `pt` as pt-PT).
    pub locales: BTreeMap<String, String>,
}

impl Default for AutoTranslateConfig {
    fn default() -> Self {
        Self {
            cache: true,
            cache_store: None,
            cache_ttl: Duration::from_secs(60 * 60 * 24 * 30),
            protected_terms: [
                "Laravel",
                "Laravel Zero",
                "Filament",
                "Livewire",
                "Alpine.js",
                "Tailwind",
                "Blade",
                "Eloquent",
                "Pest",
                "PHPUnit",
                "Composer",
                "Packagist",
                "npm",
                "pnpm",
                "Horizon",
                "Spatie",
                "GitHub",
            ]
            .map(str::to_owned)
            .to_vec(),
            email: None,
            timeout: Duration::from_secs(15),
            locales: [("pt", "pt-BR"), ("pt_BR", "pt-BR")]
                .map(|(a, b)| (a.to_owned(), b.to_owned()))
                .into(),
        }
    }
}

fn config() -> AutoTranslateConfig {
    laravel::config::config()
        .section::<AutoTranslateConfig>()
        .clone()
}

/// Swap protected spans for `T0X`-style placeholders, which MyMemory keeps verbatim.
fn protect(text: &str, terms: &[String]) -> (String, Vec<(String, String)>) {
    let mut terms: Vec<&String> = terms.iter().filter(|term| !term.is_empty()).collect();
    terms.sort_by_key(|term| std::cmp::Reverse(term.len()));
    let mut patterns = vec![r"`[^`]+`".to_owned(), r"\b[\w.-]+/[\w.-]+\b".to_owned()];
    if !terms.is_empty() {
        let alternatives: Vec<String> = terms.iter().map(|term| regex::escape(term)).collect();
        patterns.push(format!(r"\b(?:{})\b", alternatives.join("|")));
    }
    patterns.push(r"\b[A-Z][a-z]+[A-Z]\w*\b".to_owned());
    let Ok(pattern) = Regex::new(&patterns.join("|")) else {
        return (text.to_owned(), Vec::new());
    };
    let mut tokens = Vec::new();
    let masked = pattern.replace_all(text, |captures: &regex::Captures<'_>| {
        let key = format!("T{}X", tokens.len());
        tokens.push((key.clone(), captures[0].to_owned()));
        key
    });
    (masked.into_owned(), tokens)
}

fn restore(text: &str, tokens: &[(String, String)]) -> String {
    // Longest keys first, so T1X never eats into T10X.
    let mut sorted: Vec<&(String, String)> = tokens.iter().collect();
    sorted.sort_by_key(|(key, _)| std::cmp::Reverse(key.len()));
    sorted.iter().fold(text.to_owned(), |text, (key, value)| {
        text.replace(key, value)
    })
}

/// Split after `.`, `!` or `?` plus whitespace.
fn sentences(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if matches!(ch, '.' | '!' | '?')
            && chars.peek().is_some_and(|(_, next)| next.is_whitespace())
        {
            parts.push(&text[start..=index]);
            while chars.peek().is_some_and(|(_, next)| next.is_whitespace()) {
                chars.next();
            }
            start = chars.peek().map_or(text.len(), |(next, _)| *next);
        }
    }
    if start < text.len() {
        parts.push(&text[start..]);
    }
    parts
}

/// Cut a sentence between words into pieces of at most [`MAX_BYTES`].
fn wrap(sentence: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut current = String::new();
    for word in sentence.split_whitespace() {
        if !current.is_empty() && current.len() + 1 + word.len() > MAX_BYTES {
            pieces.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        pieces.push(current);
    }
    pieces
}

/// Pieces of at most 450 bytes, sentence by sentence (MyMemory takes 500).
// ponytail: a single word over 450 bytes (a URL) still goes in one request and fails.
#[must_use]
pub fn chunks(text: &str) -> Vec<String> {
    if text.len() <= MAX_BYTES {
        return vec![text.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    for sentence in sentences(text) {
        let pieces = if sentence.len() > MAX_BYTES {
            wrap(sentence)
        } else {
            vec![sentence.to_owned()]
        };
        for piece in pieces {
            if !current.is_empty() && current.len() + 1 + piece.len() > MAX_BYTES {
                chunks.push(std::mem::take(&mut current));
                current = piece;
            } else if current.is_empty() {
                current = piece;
            } else {
                current.push(' ');
                current.push_str(&piece);
            }
        }
    }
    chunks.push(current);
    chunks
}

static NEXT_AVAILABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)NEXT AVAILABLE IN (\d+) HOURS? (\d+) MINUTES? (\d+) SECONDS?")
        .expect("valid regex")
});

/// Seconds until the quota resets: from "NEXT AVAILABLE IN 02 HOURS 52 MINUTES 24 SECONDS", or
/// until the next midnight UTC.
#[must_use]
pub fn retry_after(warning: &str) -> u64 {
    if let Some(m) = NEXT_AVAILABLE.captures(warning) {
        let n = |i: usize| m[i].parse::<u64>().unwrap_or(0);
        return n(1) * 3600 + n(2) * 60 + n(3);
    }
    let now = u64::try_from(Timestamp::now().as_second()).unwrap_or(0);
    86_400 - now % 86_400
}

/// `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;` and numeric entities.
fn decode_entities(text: &str) -> String {
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"&(#x[0-9a-fA-F]+|#[0-9]+|amp|lt|gt|quot|apos);").expect("valid regex")
    });
    ENTITY
        .replace_all(text, |c: &regex::Captures<'_>| {
            let name = &c[1];
            let decoded = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if name.starts_with("#x") => u32::from_str_radix(&name[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                _ => name[1..].parse().ok().and_then(char::from_u32),
            };
            decoded.map_or_else(|| c[0].to_owned(), String::from)
        })
        .into_owned()
}

fn code(config: &AutoTranslateConfig, locale: &str) -> String {
    config
        .locales
        .get(locale)
        .cloned()
        .unwrap_or_else(|| locale.replace('_', "-"))
}

async fn request(config: &AutoTranslateConfig, text: &str, from: &str, to: &str) -> Result<String> {
    let mut query = vec![
        ("q", text.to_owned()),
        (
            "langpair",
            format!("{}|{}", code(config, from), code(config, to)),
        ),
    ];
    if let Some(email) = &config.email {
        query.push(("de", email.clone()));
    }
    let response = PendingRequest::new()
        .timeout(config.timeout)
        .accept_json()
        .get(ENDPOINT)
        .query(query)
        .send()
        .await?;
    let body: Value = response.json().unwrap_or_default();
    let translated = body["responseData"]["translatedText"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let details = body["responseDetails"].as_str().unwrap_or_default();
    let warning = format!("{translated} {details}");
    // Quota errors can come back as HTTP 200 with the warning as the "translation".
    if warning.contains("MYMEMORY WARNING") {
        return Err(Error::Quota {
            message: warning.trim().to_owned(),
            retry_after: retry_after(&warning),
        });
    }
    let status = body["responseStatus"]
        .as_i64()
        .or_else(|| body["responseStatus"].as_str()?.parse().ok());
    if response.failed() || status != Some(200) || translated.is_empty() {
        let reason = if details.is_empty() {
            response.status().to_string()
        } else {
            details.to_owned()
        };
        return Err(Error::Failed(reason));
    }
    Ok(decode_entities(&translated))
}

async fn translate_uncached(
    config: &AutoTranslateConfig,
    text: &str,
    from: &str,
    to: &str,
) -> Result<String> {
    let (masked, tokens) = protect(text, &config.protected_terms);
    let mut parts = Vec::new();
    for chunk in chunks(&masked) {
        parts.push(request(config, &chunk, from, to).await?);
    }
    Ok(restore(&parts.join(" "), &tokens))
}

/// Translate `text` from one app locale to another (`en` → `pt_BR`), cached when enabled.
///
/// # Errors
///
/// [`Error::Quota`] when the daily quota is spent, [`Error::Failed`] / [`Error::Http`] otherwise.
pub async fn translate(text: &str, from: &str, to: &str) -> Result<String> {
    let config = config();
    if !config.cache {
        return translate_uncached(&config, text, from, to).await;
    }
    let key = format!(
        "auto-translate:{}",
        sha1_smol::Sha1::from(format!("{from}|{to}|{text}")).digest()
    );
    let store = match &config.cache_store {
        Some(name) => cache::store(name),
        None => cache::manager().default_store(),
    }
    .map_err(Error::Cache)?;
    if let Some(hit) = store.get::<String>(&key).await.map_err(Error::Cache)? {
        return Ok(hit);
    }
    let translated = translate_uncached(&config, text, from, to).await?;
    let ttl = i64::try_from(config.cache_ttl.as_secs())
        .unwrap_or(i64::MAX)
        .seconds();
    store
        .put(&key, &translated, ttl)
        .await
        .map_err(Error::Cache)?;
    Ok(translated)
}

/// The result of [`translate_all`].
#[derive(Debug, Default)]
pub struct Translations {
    pub translated: BTreeMap<String, String>,
    pub failed: BTreeMap<String, String>,
    /// Set when the quota ran out: the remaining locales were not tried. Retry in this many seconds.
    pub retry_after: Option<u64>,
}

impl Translations {
    /// Every target translated.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.failed.is_empty() && self.retry_after.is_none()
    }
}

/// Translate into every target locale, stopping at the first quota error. Blank text gives
/// nothing to translate.
pub async fn translate_all(text: &str, from: &str, targets: &[&str]) -> Translations {
    let mut result = Translations::default();
    let text = text.trim();
    if text.is_empty() {
        return result;
    }
    for &locale in targets {
        match translate(text, from, locale).await {
            Ok(translated) => {
                result.translated.insert(locale.to_owned(), translated);
            }
            Err(Error::Quota { retry_after, .. }) => {
                result.retry_after = Some(retry_after);
                break;
            }
            Err(error) => {
                result.failed.insert(locale.to_owned(), error.to_string());
            }
        }
    }
    result
}

/// Reads `AUTO_TRANSLATE_CACHE`, `AUTO_TRANSLATE_CACHE_STORE` and `MYMEMORY_EMAIL`. Change the
/// rest with `config.section_mut::<AutoTranslateConfig>()`.
pub struct AutoTranslateServiceProvider;

impl ServiceProvider for AutoTranslateServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        let text = |name: &str| env.get::<String>(name).filter(|value| !value.is_empty());
        config.set(AutoTranslateConfig {
            cache: env.get("AUTO_TRANSLATE_CACHE").unwrap_or(true),
            cache_store: text("AUTO_TRANSLATE_CACHE_STORE"),
            email: text("MYMEMORY_EMAIL"),
            ..AutoTranslateConfig::default()
        });
    }

    fn register(&self, _app: &mut Registrar) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_terms_code_packages_and_camel_case() {
        let terms = vec!["Laravel".to_owned(), "Laravel Zero".to_owned()];
        let (masked, tokens) = protect(
            "Use `php artisan` with Laravel Zero and jeffersongoncalves/cli in MyClass.",
            &terms,
        );
        assert_eq!(masked, "Use T0X with T1X and T2X in T3X.");
        assert_eq!(
            restore("Use T0X with T1X and T2X in T3X.", &tokens),
            "Use `php artisan` with Laravel Zero and jeffersongoncalves/cli in MyClass."
        );
    }

    #[test]
    fn chunks_long_text_by_sentence() {
        let sentence = format!("{}.", "word ".repeat(40).trim());
        let text = [sentence.as_str(); 4].join(" ");
        let parts = chunks(&text);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| p.len() <= MAX_BYTES));
        assert_eq!(parts.join(" "), text);
        assert_eq!(chunks("short"), ["short"]);
    }

    #[test]
    fn reads_the_retry_time_and_decodes_entities() {
        assert_eq!(
            retry_after("MYMEMORY WARNING: NEXT AVAILABLE IN 02 HOURS 52 MINUTES 24 SECONDS"),
            10_344
        );
        assert!(retry_after("MYMEMORY WARNING") <= 86_400);
        assert_eq!(
            decode_entities("it&#39;s &quot;ok&quot; &amp; &#x263A;"),
            "it's \"ok\" & ☺"
        );
    }
}
