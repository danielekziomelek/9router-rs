//! Dashboard SPA serving: the vendored 9router-go `web/` bundle,
//! embedded at compile time by `build.rs` when `web/dist` exists.
//!
//! Behavior mirrors 9router-go's `web/embed.go` handler: existing
//! files serve as themselves (precompressed `.br`/`.gz` variant
//! negotiated from `Accept-Encoding`), a missing path with a file
//! extension is a 404 (never HTML for a script), everything else
//! is a client-side route answered with `index.html`. Hashed
//! `assets/` are immutable-cached; the entry document and service
//! worker are no-cache. Provider artwork requested as `.png`
//! falls back to the `.svg` sibling.
//!
//! `web/dist` is never committed (CI builds it with Bun +
//! vite-plus), so a plain `cargo build` embeds nothing and SPA
//! routes serve a placeholder explaining how to build the bundle.

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::Response;

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

/// True when a real dashboard bundle was embedded at build time.
pub fn bundled() -> bool {
    !FILES.is_empty()
}

const PLACEHOLDER: &str = "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>9router-rs dashboard</title></head><body style=\"font-family:system-ui;\
background:#0b0e13;color:#e1e2ea;padding:2rem\">\
<h1>9router-rs dashboard not bundled</h1>\
<p>This binary was built without <code>web/dist</code>. Build the dashboard \
with Bun + vite-plus, then rebuild:</p>\
<pre>cd web &amp;&amp; bun install --frozen-lockfile &amp;&amp; bun run build\n\
cd .. &amp;&amp; cargo build --release</pre>\
<p>Release and CI builds bundle the dashboard automatically. \
The API is unaffected: <a href=\"/health\" style=\"color:#7dd3fc\">/health</a></p>\
</body></html>\n";

fn lookup(name: &str) -> Option<&'static [u8]> {
    FILES
        .iter()
        .find(|(path, _)| *path == name)
        .map(|(_, bytes)| *bytes)
}

/// What a request path resolves to in the embedded bundle.
#[derive(Debug, PartialEq, Eq)]
enum Resolution {
    /// Serve this embedded file (path inside the bundle).
    File(String),
    /// Client-side route: serve `index.html`.
    Spa,
    /// Missing asset: 404.
    NotFound,
    /// No bundle embedded: placeholder page.
    Placeholder,
}

fn resolve(path: &str) -> Resolution {
    if FILES.is_empty() {
        // Asset-shaped requests still 404; page routes get the
        // placeholder so the operator learns why it is empty.
        let name = path.trim_start_matches('/');
        if is_asset_path(name) {
            return Resolution::NotFound;
        }
        return Resolution::Placeholder;
    }
    let name = path.trim_start_matches('/');
    let name = if name.is_empty() { "index.html" } else { name };
    if lookup(name).is_some() {
        return Resolution::File(name.to_string());
    }
    // No binary favicon.ico is vendored (snapshot pushes are
    // UTF-8 only); browsers probing it get the SVG icon.
    if name == "favicon.ico" && lookup("favicon.svg").is_some() {
        return Resolution::File("favicon.svg".to_string());
    }
    if is_asset_path(name) {
        // Provider artwork is sometimes SVG-only; the frontend
        // requests `.png`, so serve the `.svg` sibling.
        if let Some(stem) = name
            .strip_prefix("providers/")
            .and_then(|rest| rest.strip_suffix(".png"))
        {
            let svg = format!("providers/{stem}.svg");
            if lookup(&svg).is_some() {
                return Resolution::File(svg);
            }
        }
        return Resolution::NotFound;
    }
    if lookup("index.html").is_some() {
        Resolution::Spa
    } else {
        Resolution::NotFound
    }
}

/// A path whose last segment carries a non-HTML extension names a
/// file, not a client-side route.
fn is_asset_path(name: &str) -> bool {
    let base = name.rsplit('/').next().unwrap_or(name);
    base.contains('.') && !base.to_ascii_lowercase().ends_with(".html")
}

fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or_default();
    match ext {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/vnd.microsoft.icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Pick the precompressed variant the client's `Accept-Encoding`
/// allows: explicit `br`/`gzip` only, highest q wins, brotli
/// breaks ties. Returns (encoding, file suffix).
fn negotiate_encoding(header_value: &str) -> Option<(&'static str, &'static str)> {
    let mut best: Option<(&'static str, &'static str, f32, u8)> = None;
    for part in header_value.split(',') {
        let mut fields = part.split(';');
        let name = fields
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let (encoding, suffix, rank) = match name.as_str() {
            "br" => ("br", ".br", 0u8),
            "gzip" => ("gzip", ".gz", 1u8),
            _ => continue,
        };
        let mut q = 1.0f32;
        for field in fields {
            let field = field.trim();
            if let Some(value) = field
                .strip_prefix("q=")
                .or_else(|| field.strip_prefix("Q="))
            {
                q = value.parse().unwrap_or(q);
            }
        }
        if q <= 0.0 {
            continue;
        }
        let better = match best {
            None => true,
            Some((_, _, best_q, best_rank)) => {
                q.total_cmp(&best_q).is_gt() || (q.total_cmp(&best_q).is_eq() && rank < best_rank)
            }
        };
        if better {
            best = Some((encoding, suffix, q, rank));
        }
    }
    best.map(|(encoding, suffix, _, _)| (encoding, suffix))
}

fn cache_control(name: &str) -> Option<&'static str> {
    match name {
        "index.html" => Some("no-cache"),
        "sw.js" => Some("no-cache, no-store, must-revalidate"),
        _ if name.starts_with("assets/") => Some("public, max-age=31536000, immutable"),
        _ => None,
    }
}

/// Parse a single `Range: bytes=start-end` against `len`.
/// Returns the inclusive byte span, or None to serve whole.
fn parse_range(value: &str, len: usize) -> Option<(usize, usize)> {
    let spec = value.strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    if start.is_empty() {
        // Suffix range: last N bytes.
        let suffix: usize = end.parse().ok()?;
        if suffix == 0 || len == 0 {
            return None;
        }
        return Some((len.saturating_sub(suffix), len - 1));
    }
    let start: usize = start.parse().ok()?;
    if start >= len {
        return None;
    }
    let end = if end.is_empty() {
        len - 1
    } else {
        end.parse::<usize>().ok()?.min(len - 1)
    };
    (end >= start).then_some((start, end))
}

fn serve_file(name: &str, headers: &HeaderMap) -> Response {
    let Some(bytes) = lookup(name) else {
        return not_found();
    };
    // Precompressed variant, when the client accepts it and the
    // build produced one; a missing variant falls back to plain.
    let accept = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let (body_bytes, encoding) = match negotiate_encoding(accept) {
        Some((encoding, suffix)) => match lookup(&format!("{name}{suffix}")) {
            Some(variant) => (variant, Some(encoding)),
            None => (bytes, None),
        },
        None => (bytes, None),
    };

    let range = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| parse_range(value, body_bytes.len()));

    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, content_type(name))
        .header(header::VARY, "Accept-Encoding")
        .header(header::ACCEPT_RANGES, "bytes");
    if let Some(cache) = cache_control(name) {
        builder = builder.header(header::CACHE_CONTROL, cache);
    }
    if name == "sw.js" {
        builder = builder.header("Service-Worker-Allowed", "/");
    }
    if let Some(encoding) = encoding {
        builder = builder.header(header::CONTENT_ENCODING, encoding);
    }
    let (status, slice) = match range {
        Some((start, end)) => {
            builder = builder.header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{}", body_bytes.len()),
            );
            (StatusCode::PARTIAL_CONTENT, &body_bytes[start..=end])
        }
        None => (StatusCode::OK, body_bytes),
    };
    builder
        .status(status)
        .header(header::CONTENT_LENGTH, slice.len())
        .body(Body::from(slice))
        .unwrap_or_else(|_| not_found())
}

fn not_found() -> Response {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from("404 page not found\n"))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// Handler for every dashboard page/asset route.
pub async fn serve(uri: Uri, headers: HeaderMap) -> Response {
    match resolve(uri.path()) {
        Resolution::File(name) => serve_file(&name, &headers),
        Resolution::Spa => serve_file("index.html", &headers),
        Resolution::NotFound => not_found(),
        Resolution::Placeholder => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-cache")
            .body(Body::from(PLACEHOLDER))
            .unwrap_or_else(|_| not_found()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_negotiation() {
        assert_eq!(negotiate_encoding(""), None);
        assert_eq!(negotiate_encoding("gzip, deflate, br"), Some(("br", ".br")));
        assert_eq!(negotiate_encoding("gzip"), Some(("gzip", ".gz")));
        assert_eq!(
            negotiate_encoding("br;q=0.5, gzip;q=0.9"),
            Some(("gzip", ".gz"))
        );
        assert_eq!(negotiate_encoding("br;q=0"), None);
        assert_eq!(negotiate_encoding("*"), None);
    }

    #[test]
    fn asset_paths() {
        assert!(is_asset_path("assets/index-abc.js"));
        assert!(is_asset_path("favicon.ico"));
        assert!(!is_asset_path("dashboard/usage"));
        assert!(!is_asset_path("dashboard/page.html"));
        assert!(!is_asset_path(""));
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-3", 10), Some((0, 3)));
        assert_eq!(parse_range("bytes=5-", 10), Some((5, 9)));
        assert_eq!(parse_range("bytes=-4", 10), Some((6, 9)));
        assert_eq!(parse_range("bytes=8-99", 10), Some((8, 9)));
        assert_eq!(parse_range("bytes=10-11", 10), None);
        assert_eq!(parse_range("bytes=0-1,4-5", 10), None);
        assert_eq!(parse_range("items=0-1", 10), None);
    }

    #[test]
    fn resolve_matches_bundle_state() {
        if bundled() {
            assert_eq!(resolve("/"), Resolution::File("index.html".to_string()));
            assert_eq!(resolve("/dashboard/usage"), Resolution::Spa);
            assert_eq!(resolve("/assets/nope-123.js"), Resolution::NotFound);
            assert_eq!(resolve("/sw.js"), Resolution::File("sw.js".to_string()));
        } else {
            assert_eq!(resolve("/dashboard"), Resolution::Placeholder);
            assert_eq!(resolve("/"), Resolution::Placeholder);
            assert_eq!(resolve("/assets/index-abc.js"), Resolution::NotFound);
        }
    }

    #[test]
    fn cache_policy() {
        assert_eq!(cache_control("index.html"), Some("no-cache"));
        assert_eq!(
            cache_control("assets/index-abc.js"),
            Some("public, max-age=31536000, immutable")
        );
        assert_eq!(cache_control("providers/kilocode.png"), None);
    }
}
