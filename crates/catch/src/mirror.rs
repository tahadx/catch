//! Optional transport mirrors for GitHub and HuggingFace file links.
//!
//! The queue keeps the URL the user gave us. Mirrors are only tried as an
//! alternate *transport* for that URL, so dedupe, `catch refresh`, resume
//! manifests and saved-file history all keep pointing at the original.
//!
//! Keep this deliberately narrow: a mirror template is only applied to links
//! that are actual files (GitHub release assets/source archives and
//! HuggingFace `resolve` links). Rewriting a repository page would hand the
//! user an HTML page named like a download.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Github,
    HuggingFace,
}

impl Kind {
    fn from_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "github" | "gh" => Some(Self::Github),
            "huggingface" | "hf" => Some(Self::HuggingFace),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirror {
    pub kind: Kind,
    /// `https://gh-proxy.com/{url}` or `https://hf-mirror.com/{path}`.
    /// A bare base URL is accepted and gets the matching placeholder.
    pub template: String,
}

/// Shown in a fresh shell.json entry and in the panel before the first save.
pub const DEFAULT_MIRRORS_JSON: &str = r#"[{"kind":"github","template":"https://gh-proxy.com/{url}"},{"kind":"huggingface","template":"https://hf-mirror.com/{path}"}]"#;

/// Mirrors configured for this process: `CATCH_MIRRORS` first, then the
/// widget entry in shell.json, then the two defaults.
pub fn configured() -> Vec<Mirror> {
    if let Ok(raw) = std::env::var("CATCH_MIRRORS") {
        if let Ok(value) = serde_json::from_str::<Value>(&raw) {
            // An explicit `[]` disables mirrors for this process; malformed
            // JSON falls through to the widget setting.
            if value.is_array() {
                return parse(&value);
            }
        }
    }
    if let Some(value) = shell_setting() {
        let mirrors = parse(&value);
        if !mirrors.is_empty() {
            return mirrors;
        }
        // An explicitly empty list means "do not use mirrors"; do not
        // resurrect the defaults behind the user's back. The widget stores
        // JSON as a string, so check both shapes.
        if explicitly_empty(&value) {
            return Vec::new();
        }
    }
    parse(
        &serde_json::from_str(DEFAULT_MIRRORS_JSON)
            .expect("the built-in mirror defaults are valid JSON"),
    )
}

fn explicitly_empty(value: &Value) -> bool {
    let value = match value {
        Value::String(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(parsed) => parsed,
            Err(_) => return false,
        },
        other => other.clone(),
    };
    value.as_array().is_some_and(Vec::is_empty)
}

fn shell_setting() -> Option<Value> {
    let home = std::env::var_os("HOME")?;
    let shell = std::path::PathBuf::from(home).join(".config/omarchy/shell.json");
    let text = std::fs::read_to_string(shell).ok()?;
    let root: Value = serde_json::from_str(&text).ok()?;
    crate::state::find_widget_entry(&root)?
        .get("mirrors")
        .cloned()
}

/// Parse the stored value. The widget stores a JSON string because Omarchy's
/// widget settings are scalar; raw arrays are accepted too so a hand-edited
/// shell.json or CATCH_MIRRORS stays usable.
pub fn parse(value: &Value) -> Vec<Mirror> {
    let owned;
    let value = match value {
        Value::String(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(parsed) => {
                owned = parsed;
                &owned
            }
            Err(_) => return Vec::new(),
        },
        other => other,
    };
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let kind = Kind::from_str(item.get("kind")?.as_str()?)?;
            let template = item.get("template")?.as_str()?.trim();
            let template = normalize_template(kind, template)?;
            Some(Mirror { kind, template })
        })
        .collect()
}

fn normalize_template(kind: Kind, template: &str) -> Option<String> {
    if !(template.starts_with("https://") || template.starts_with("http://")) {
        return None;
    }
    if template.contains("{url}") || template.contains("{path}") {
        return Some(template.to_string());
    }
    let placeholder = match kind {
        Kind::Github => "{url}",
        Kind::HuggingFace => "{path}",
    };
    Some(format!("{}/{placeholder}", template.trim_end_matches('/')))
}

fn classify(source: &str) -> Option<Kind> {
    let url = reqwest::Url::parse(source).ok()?;
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let path = url.path();
    let github = (host == "github.com"
        && (path.contains("/releases/download/")
            || path.contains("/releases/latest/download/")
            || path.contains("/archive/")))
        || host == "raw.githubusercontent.com"
        || host == "codeload.github.com";
    if github {
        return Some(Kind::Github);
    }
    if host == "huggingface.co" && path.contains("/resolve/") {
        return Some(Kind::HuggingFace);
    }
    None
}

/// URLs to try, in order: configured mirrors first. The caller falls back to
/// the original URL when this is empty or every mirror probe fails.
pub fn candidates(source: &str) -> Vec<String> {
    let Some(kind) = classify(source) else {
        return Vec::new();
    };
    let url = match reqwest::Url::parse(source) {
        Ok(url) => url,
        Err(_) => return Vec::new(),
    };
    let mut out: Vec<String> = Vec::new();
    for mirror in configured().into_iter().filter(|m| m.kind == kind) {
        let candidate = apply(&mirror, source, &url);
        if candidate != source && !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

fn apply(mirror: &Mirror, source: &str, url: &reqwest::Url) -> String {
    if mirror.template.contains("{url}") {
        return mirror.template.replace("{url}", source);
    }
    let path = url.path().trim_start_matches('/');
    let tail = match url.query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_string(),
    };
    if let Some(at) = mirror.template.find("{path}") {
        // `https://hf-mirror.com/{path}` already has the slash before the
        // placeholder; a template written without it gets one added.
        let replacement = if mirror.template[..at].ends_with('/') {
            tail
        } else {
            format!("/{tail}")
        };
        return mirror.template.replace("{path}", &replacement);
    }
    format!("{}/{}", mirror.template.trim_end_matches('/'), tail)
}

/// First reachable mirror, or the original URL. A cheap one-byte ranged GET
/// is enough to reject dead proxies and HTML login walls before a transfer
/// starts; the actual download probes again for sizing.
pub async fn pick(source: &str) -> String {
    for candidate in candidates(source) {
        match crate::download::probe_remote(&candidate).await {
            Ok(_) => {
                eprintln!("catch: fetching through mirror {candidate}");
                return candidate;
            }
            Err(error) => {
                eprintln!("catch: mirror {candidate} unavailable ({error:#}); trying the next one");
            }
        }
    }
    source.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> Vec<Mirror> {
        parse(
            &serde_json::from_str(DEFAULT_MIRRORS_JSON)
                .expect("the built-in mirror defaults are valid JSON"),
        )
    }

    #[test]
    fn classifies_only_file_links() {
        assert_eq!(
            classify("https://github.com/tahadx/catch/releases/download/v0.1.1/catch"),
            Some(Kind::Github)
        );
        assert_eq!(
            classify("https://github.com/tahadx/catch/archive/refs/heads/main.tar.gz"),
            Some(Kind::Github)
        );
        assert_eq!(
            classify("https://raw.githubusercontent.com/tahadx/catch/main/README.md"),
            Some(Kind::Github)
        );
        assert_eq!(
            classify("https://huggingface.co/openai-community/gpt2/resolve/main/config.json"),
            Some(Kind::HuggingFace)
        );
        assert_eq!(
            classify("https://huggingface.co/datasets/foo/bar/resolve/main/data.json"),
            Some(Kind::HuggingFace)
        );
        assert_eq!(classify("https://github.com/tahadx/catch"), None);
        assert_eq!(
            classify("https://huggingface.co/openai-community/gpt2"),
            None
        );
        // Lookalike hosts must not match.
        assert_eq!(
            classify("https://github.com.evil.test/a/releases/download/x"),
            None
        );
        assert_eq!(
            classify("https://huggingface.co.evil.test/a/resolve/x"),
            None
        );
    }

    #[test]
    fn defaults_rewrite_github_and_huggingface() {
        assert_eq!(
            candidates("https://github.com/o/r/releases/download/v1/file.zip"),
            vec!["https://gh-proxy.com/https://github.com/o/r/releases/download/v1/file.zip"]
        );
        assert_eq!(
            candidates("https://huggingface.co/o/r/resolve/main/config.json?download=true"),
            vec!["https://hf-mirror.com/o/r/resolve/main/config.json?download=true"]
        );
        assert!(candidates("https://example.com/file.zip").is_empty());
        assert!(defaults().iter().any(|m| m.kind == Kind::Github));
        assert!(defaults().iter().any(|m| m.kind == Kind::HuggingFace));
    }

    #[test]
    fn custom_templates_and_bare_bases() {
        let mirrors = parse(&serde_json::json!([
            {"kind": "github", "template": "https://mirror.test/gh"},
            {"kind": "huggingface", "template": "https://mirror.test/hf/{path}"}
        ]));
        assert_eq!(
            apply(
                &mirrors[0],
                "https://github.com/o/r/archive/main.zip",
                &reqwest::Url::parse("https://github.com/o/r/archive/main.zip").unwrap()
            ),
            "https://mirror.test/gh/https://github.com/o/r/archive/main.zip"
        );
        assert_eq!(
            apply(
                &mirrors[1],
                "https://huggingface.co/o/r/resolve/main/a.bin",
                &reqwest::Url::parse("https://huggingface.co/o/r/resolve/main/a.bin").unwrap()
            ),
            "https://mirror.test/hf/o/r/resolve/main/a.bin"
        );
    }

    #[test]
    fn parses_string_and_array_forms_and_rejects_junk() {
        let from_string = parse(&Value::String(
            r#"[{"kind":"hf","template":"https://hf-mirror.com/{path}"}]"#.to_string(),
        ));
        assert_eq!(from_string.len(), 1);
        assert_eq!(from_string[0].kind, Kind::HuggingFace);
        assert!(parse(&Value::String("not json".into())).is_empty());
        assert!(parse(&serde_json::json!([{"kind":"ftp","template":"ftp://x"}])).is_empty());
        assert!(
            parse(&serde_json::json!([{"kind":"github","template":"file:///etc/passwd"}]))
                .is_empty()
        );
    }
}
