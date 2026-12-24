//! T1b RTK: tool-output compression engine +
//! `POST /api/tokensaver/rtk/test` /
//! `GET /api/tokensaver/rtk/filters` (replacing the T1a 501
//! named gaps), wired into the chat apply chain ahead of the
//! T1a style savers (Go `applyTokenSavers` order: RTK first).
//!
//! Ported from 9router-go @ `82f140b`
//! (`internal/tokensaver/{rtk,filters,compress,preserve,
//! base64_blob,build_go,build_cpp,build_ninja,hexdump,
//! npm_ls,test_coverage,git_diff_lockfile,
//! devserver_requests}.go` + the 68 embedded
//! `filters/*.json`, vendored verbatim under `rtk_filters/`,
//! and `internal/handlers/dashboard/tokensaver.go`
//! `HandleTestRTK`/`HandleGetRTKFilters`), three-way checked
//! against decolua/9router @ `44e0aa4` (`open-sse/rtk/`:
//! normalize stage, Read-tool exemption, `DISABLED_FILTERS`,
//! raw cap — Go's expanded filter catalog and the dashboard
//! test/filters contract govern, JS has neither endpoint).
//! REA-allow, dedup, compact, safe-cleanup, injection guard
//! and Headroom stay out (separate toggles/units).
//!
//! Bounds: filter regexes compile once per process; a text
//! is scanned by the matched filter's patterns only (plus
//! catalog pattern probes on the content lane), so work is
//! linear in input size per pattern and nothing is retained
//! (the test sample is answered, never logged or stored).
//! The dashboard route cap (2MiB + 256KiB) bounds the test
//! endpoint; chat tool text is char-capped at `maxChars`
//! (default the 10MiB raw cap) after compression, as in Go.

// Go `int` line/char arithmetic ported as i64; inputs are
// route/body capped, so the casts cannot wrap in practice.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use router_translator::value::Value;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

pub const RAW_CAP: usize = 10 * 1024 * 1024;
const SMART_TRUNC_MIN: i64 = 250;
const SMART_TRUNC_HEAD: i64 = 120;
const SMART_TRUNC_TAIL: i64 = 60;
const MIN_COMPRESS_SIZE: usize = 500;

/// Go `RTKConfig`. Zero values are meaningful (a test
/// request `config` replaces the stored config wholesale),
/// so deserialization defaults every field to zero.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RtkConfig {
    pub mode: String,
    pub intensity: String,
    pub max_lines: i64,
    pub max_chars: i64,
    pub deduplicate: bool,
    pub categories: Option<BTreeMap<String, bool>>,
    pub filters: Option<BTreeMap<String, bool>>,
    pub raw_retention: String,
}

/// Go `DefaultRTKConfig`.
#[must_use]
pub fn default_config() -> RtkConfig {
    RtkConfig {
        mode: "simple".to_string(),
        intensity: "standard".to_string(),
        max_lines: SMART_TRUNC_MIN,
        max_chars: RAW_CAP as i64,
        deduplicate: true,
        categories: Some(
            ["git", "build", "test", "package", "docker", "system"]
                .into_iter()
                .map(|cat| (cat.to_string(), true))
                .collect(),
        ),
        filters: None,
        raw_retention: "never".to_string(),
    }
}

/// Go `RTKCompressResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompressResult {
    pub original_tokens: usize,
    pub compressed_tokens: usize,
    pub saved_tokens: usize,
    pub saved_pct: f64,
    pub text: String,
    pub detected_category: String,
    pub matched_filter: String,
    pub techniques_used: Vec<String>,
}

impl CompressResult {
    pub fn to_json(&self) -> Json {
        // Go field order; matchedFilter omitempty.
        let mut out = serde_json::Map::new();
        out.insert("originalTokens".into(), json!(self.original_tokens));
        out.insert("compressedTokens".into(), json!(self.compressed_tokens));
        out.insert("savedTokens".into(), json!(self.saved_tokens));
        out.insert("savedPct".into(), json!(self.saved_pct));
        out.insert("text".into(), json!(self.text));
        out.insert("detectedCategory".into(), json!(self.detected_category));
        if !self.matched_filter.is_empty() {
            out.insert("matchedFilter".into(), json!(self.matched_filter));
        }
        out.insert("techniquesUsed".into(), json!(self.techniques_used));
        Json::Object(out)
    }
}

/// Go `RTKCategoryCount`: one filter's savings over the tool
/// outputs of a request. Keyed by matched filter id (Go calls
/// the map category counts; the keys are filter ids).
/// Counts only — no sample or content is ever retained.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CategoryCount {
    pub count: i64,
    pub tokens_saved: i64,
    pub compressed_outputs: i64,
}

/// Go `RTKCategoryCounts`: per-filter breakdown for one request.
pub type CategoryCounts = BTreeMap<String, CategoryCount>;

impl CategoryCount {
    fn add(&mut self, saved_tokens: usize) {
        self.count += 1;
        self.compressed_outputs += 1;
        self.tokens_saved += i64::try_from(saved_tokens).unwrap_or(i64::MAX);
    }
}

/// Outcome of [`compress_messages`]: the (possibly unchanged)
/// body plus counts-only savings. `tokens_saved` is Go's
/// whole-body estimator (`len(body)/4` before minus after,
/// floored); per-filter `tokensSaved` sums the per-leaf
/// ceil/4 estimator, so the two need not agree exactly —
/// both are Go's own numbers, stated not reconciled.
#[derive(Debug, Clone, PartialEq)]
pub struct MessagesOutcome {
    pub body: Value,
    pub changed: bool,
    pub categories: CategoryCounts,
    pub tokens_saved: i64,
    pub original_tokens: i64,
}

fn resolve_limits(cfg: &RtkConfig) -> (i64, i64) {
    let mut max_lines = cfg.max_lines;
    if max_lines <= 0 {
        max_lines = SMART_TRUNC_MIN;
    }
    let mut max_chars = cfg.max_chars;
    if max_chars <= 0 {
        max_chars = RAW_CAP as i64;
    }
    match cfg.intensity.to_lowercase().as_str() {
        "minimal" => {
            max_lines *= 2;
            max_chars *= 2;
        }
        "aggressive" => {
            max_lines /= 2;
            if max_lines < SMART_TRUNC_HEAD + SMART_TRUNC_TAIL {
                max_lines = SMART_TRUNC_HEAD + SMART_TRUNC_TAIL;
            }
            max_chars /= 2;
            if max_chars < 100_000 {
                max_chars = 100_000;
            }
        }
        _ => {}
    }
    (max_lines, max_chars)
}

fn is_cat_enabled(cfg: &RtkConfig, cat: &str) -> bool {
    match &cfg.categories {
        None => true,
        Some(cats) => cats.get(cat).copied().unwrap_or(true),
    }
}

fn filter_enabled_by_id(cfg: &RtkConfig, id: &str) -> bool {
    match &cfg.filters {
        None => true,
        Some(filters) => filters.get(id).copied().unwrap_or(true),
    }
}

fn regex(slot: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    slot.get_or_init(|| Regex::new(pattern).expect("static pattern"))
}

/// Go `DeduplicateLines`: consecutive identical (or
/// trim-identical non-empty) runs of 3+ collapse to the
/// first line plus a repeat counter.
#[must_use]
pub fn deduplicate_lines(s: &str) -> (String, bool) {
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() < 2 {
        return (s.to_string(), false);
    }
    let mut result: Vec<String> = Vec::with_capacity(lines.len());
    let mut changed = false;
    let mut i = 0;
    while i < lines.len() {
        let current = lines[i];
        let trimmed = current.trim();
        let mut j = i + 1;
        while j < lines.len()
            && (lines[j] == current || (!trimmed.is_empty() && lines[j].trim() == trimmed))
        {
            j += 1;
        }
        let count = j - i;
        result.push(current.to_string());
        if count >= 3 {
            result.push(format!("... (repeated {} times)", count - 1));
            changed = true;
            i = j;
        } else if count == 2 {
            result.push(lines[i + 1].to_string());
            i = j;
        } else {
            i += 1;
        }
    }
    if !changed {
        return (s.to_string(), false);
    }
    (result.join("\n"), true)
}

/// Go `DetectCategory`.
#[must_use]
pub fn detect_category(s: &str) -> &'static str {
    static GIT_LOG: OnceLock<Regex> = OnceLock::new();
    static TS_ERROR: OnceLock<Regex> = OnceLock::new();
    static ESLINT: OnceLock<Regex> = OnceLock::new();
    static GO_BUILD: OnceLock<Regex> = OnceLock::new();
    static LS_LINE: OnceLock<Regex> = OnceLock::new();
    static PS_AUX: OnceLock<Regex> = OnceLock::new();
    static DOCKER_PS: OnceLock<Regex> = OnceLock::new();
    static KUBECTL: OnceLock<Regex> = OnceLock::new();
    let trimmed = s.trim();
    if trimmed.starts_with("diff --git")
        || trimmed.starts_with("--- a/")
        || regex(&GIT_LOG, r"^([a-f0-9]{7,40}\s|commit\s[a-f0-9]{7,})").is_match(trimmed)
        || trimmed.contains("On branch ")
        || trimmed.contains("Changes to be committed:")
        || trimmed.contains("Changes not staged for commit:")
        || trimmed.contains("Untracked files:")
    {
        return "git";
    }
    if regex(&TS_ERROR, r"error TS\d+:").is_match(trimmed)
        || (trimmed.contains("Found ") && trimmed.contains(" error"))
        || regex(&ESLINT, r"\d+:\d+\s+error\s+").is_match(trimmed)
        || trimmed.contains("[vite]")
        || trimmed.contains("[webpack]")
        || trimmed.contains("Module build failed")
        || trimmed.contains("Failed to compile")
        || regex(&GO_BUILD, r"(?m)^.*\.go:\d+:\d+: ").is_match(trimmed)
    {
        return "build";
    }
    if ((trimmed.contains("PASS ") || trimmed.contains("FAIL "))
        && (trimmed.contains("Test Suites:") || trimmed.contains("Tests:")))
        || trimmed.contains("expect(received).to")
        || trimmed.contains("=== FAILURES ===")
        || trimmed.contains("=== test session starts ===")
        || trimmed.contains("=== RUN ")
        || trimmed.contains("--- FAIL: ")
        || trimmed.contains("--- PASS: ")
        || (trimmed.contains("running ") && trimmed.contains(" tests\ntest "))
    {
        return "test";
    }
    if trimmed.contains("npm WARN")
        || trimmed.contains("npm ERR!")
        || trimmed.contains("packages are looking for funding")
        || (trimmed.contains("added ") && trimmed.contains("packages in"))
        || trimmed.contains("Requirement already satisfied:")
        || (trimmed.contains("Compiling ") && trimmed.contains("crates"))
        || trimmed.contains("[bun]")
        || trimmed.contains("bun install")
    {
        return "package";
    }
    if regex(&DOCKER_PS, r"(?i)^CONTAINER ID\s+IMAGE").is_match(trimmed)
        || regex(
            &KUBECTL,
            r"(?i)^NAME\s+(?:READY\s+STATUS|TYPE\s+CLUSTER-IP)",
        )
        .is_match(trimmed)
        || trimmed.contains("├──")
        || trimmed.contains("└──")
        || is_grep_output(trimmed)
        || regex(&LS_LINE, r"^[dcbsp-][rwx-]{9}\s+").is_match(trimmed)
        || trimmed.starts_with("total ")
        || regex(&PS_AUX, r"(?i)^USER\s+PID\s+%(?:CPU|MEM)").is_match(trimmed)
        || trimmed.contains("* Connected to ")
        || (trimmed.contains("> GET ") && trimmed.contains("< HTTP/"))
    {
        return "docker";
    }
    "general"
}

fn is_grep_output(s: &str) -> bool {
    let lines: Vec<&str> = s.splitn(4, '\n').collect();
    if lines.len() < 2 {
        return false;
    }
    lines[..3.min(lines.len())]
        .iter()
        .filter(|l| l.splitn(3, ':').count() >= 2)
        .count()
        >= 2
}

/// Go `CompressGitStatus`: strip `(use ...)` hint lines,
/// only when the body looks like git status at all.
#[must_use]
pub fn compress_git_status(s: &str) -> String {
    static MARKER: OnceLock<Regex> = OnceLock::new();
    let marker = regex(
        &MARKER,
        r"^(?:On branch |Your branch |Changes |Untracked files:|nothing to commit|\s*[MADRCU?!]{1,2}\s+\S)",
    );
    let mut result = Vec::new();
    let mut parsed = false;
    for line in s.split('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with("(use \"git add")
            || trimmed.starts_with("(use \"git restore")
            || trimmed.starts_with("(use \"git push")
            || trimmed.starts_with("(commit or discard")
        {
            parsed = true;
            continue;
        }
        if marker.is_match(line) {
            parsed = true;
        }
        result.push(line);
    }
    if !parsed {
        return s.to_string();
    }
    result.join("\n")
}

/// Go `CompressBuildOutput`: collapse progress/deprecated/
/// warn/blank runs, keep every other line in order uncapped.
#[must_use]
#[allow(unused_assignments, clippy::too_many_lines)] // flush macro; Go run table
pub fn compress_build_output(s: &str, _max_lines: i64) -> String {
    static PROGRESS: OnceLock<Regex> = OnceLock::new();
    static DEPRECATED: OnceLock<Regex> = OnceLock::new();
    static WARN: OnceLock<Regex> = OnceLock::new();
    let progress = regex(
        &PROGRESS,
        r"^(?:Compiling|Downloading|Fetching|Collecting|Using cached|Requirement already satisfied)\b",
    );
    let deprecated = regex(&DEPRECATED, r"npm warn deprecated");
    let warn = regex(&WARN, r"npm warn");
    let mut out: Vec<String> = Vec::new();
    let mut progress_run = 0usize;
    let mut last_label = String::new();
    let mut last_progress_line = String::new();
    let mut deprecated_run = 0usize;
    let mut deprecated_tail: Vec<&str> = Vec::new();
    let mut warn_run = 0usize;
    let mut warn_tail: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    macro_rules! flush {
        () => {{
            if progress_run > 1 {
                out.push(format!("… {} more {} lines", progress_run - 1, last_label));
            } else if progress_run == 1 {
                out.push(last_progress_line.clone());
            }
            progress_run = 0;
            if deprecated_run > 3 {
                out.push(format!(
                    "… {} more npm warn deprecated lines",
                    deprecated_run - 3
                ));
            }
            if deprecated_run <= 3 {
                out.extend(deprecated_tail.iter().map(|l| (*l).to_string()));
            }
            deprecated_run = 0;
            deprecated_tail.clear();
            if warn_run > 5 {
                out.push(format!("… {} more npm warn lines", warn_run - 5));
            }
            if warn_run <= 5 {
                out.extend(warn_tail.iter().map(|l| (*l).to_string()));
            }
            warn_run = 0;
            warn_tail.clear();
            if blank_run > 0 {
                out.push(String::new());
            }
            blank_run = 0;
        }};
    }
    for line in s.split('\n') {
        if line.is_empty() {
            if progress_run > 0 || deprecated_run > 0 || warn_run > 0 {
                flush!();
            }
            blank_run += 1;
            continue;
        }
        if progress.is_match(line) {
            if deprecated_run > 0 || warn_run > 0 {
                flush!();
            }
            let label = match line.find(' ') {
                Some(i) if i > 0 => &line[..i],
                _ => line,
            };
            if progress_run > 0 && label != last_label {
                flush!();
            }
            if progress_run == 0 {
                last_progress_line = line.to_string();
            }
            last_label = label.to_string();
            progress_run += 1;
            continue;
        }
        if progress_run > 0 {
            flush!();
        }
        if deprecated.is_match(line) {
            if warn_run > 0 {
                flush!();
            }
            deprecated_run += 1;
            deprecated_tail.push(line);
            continue;
        }
        if deprecated_run > 0 {
            flush!();
        }
        if warn.is_match(line) {
            warn_run += 1;
            warn_tail.push(line);
            continue;
        }
        if warn_run > 0 {
            flush!();
        }
        out.push(line.to_string());
    }
    flush!();
    out.join("\n")
}

/// Go `CompressTestOutput`.
#[must_use]
pub fn compress_test_output(s: &str, max_lines: i64) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    let has_failures = s.contains("FAIL") || s.contains("failed");
    if !has_failures && lines.len() as i64 > max_lines {
        let summary: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| {
                l.contains("passed")
                    || l.contains("PASS")
                    || l.contains("Tests:")
                    || l.contains("test result:")
            })
            .collect();
        if !summary.is_empty() {
            return format!(
                "{}\n... (all tests passed; {} verbose lines omitted)",
                summary.join("\n"),
                lines.len() - summary.len()
            );
        }
        return smart_truncate_lines(&lines, max_lines, None);
    }
    if has_failures {
        return lines
            .iter()
            .copied()
            .filter(|l| {
                let trimmed = l.trim();
                !trimmed.starts_with("PASS ") && !trimmed.starts_with("--- PASS:")
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    smart_truncate_lines(&lines, max_lines, None)
}

/// Go `CompressPackageOutput`.
#[must_use]
pub fn compress_package_output(s: &str, max_lines: i64) -> String {
    static PIP: OnceLock<Regex> = OnceLock::new();
    static CARGO: OnceLock<Regex> = OnceLock::new();
    let mut s = s.to_string();
    if regex(&PIP, r"(?m)^Requirement already satisfied:.*$").is_match(&s) {
        let (mut non_req, mut req_count) = (Vec::new(), 0usize);
        for line in s.split('\n') {
            if line.trim().starts_with("Requirement already satisfied:") {
                req_count += 1;
            } else {
                non_req.push(line);
            }
        }
        if req_count > 2 {
            s = format!(
                "... ({req_count} packages already satisfied)\n{}",
                non_req.join("\n")
            );
        }
    }
    if regex(&CARGO, r"(?m)^\s*Compiling\s+[\w\-]+.*$").is_match(&s) {
        let (mut non_comp, mut comp_count) = (Vec::new(), 0usize);
        for line in s.split('\n') {
            if line.trim().starts_with("Compiling ") {
                comp_count += 1;
            } else {
                non_comp.push(line);
            }
        }
        if comp_count > 3 {
            s = format!(
                "... ({comp_count} crates compiled)\n{}",
                non_comp.join("\n")
            );
        }
    }
    let filtered: Vec<&str> = s
        .split('\n')
        .filter(|l| {
            let trimmed = l.trim();
            !trimmed.contains("packages are looking for funding")
                && !trimmed.contains("run `npm fund`")
        })
        .collect();
    if filtered.len() as i64 > max_lines {
        return smart_truncate_lines(&filtered, max_lines, None);
    }
    filtered.join("\n")
}

/// Go `CompressContainerOutput`.
#[must_use]
pub fn compress_container_output(s: &str, max_lines: i64) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() as i64 <= max_lines {
        return s.to_string();
    }
    let (header, rows) = (lines[0], &lines[1..]);
    if rows.len() as i64 > max_lines {
        let keep = ((max_lines - 2).max(5)) as usize;
        let mut result = vec![header.to_string()];
        result.extend(rows[..keep].iter().map(|l| (*l).to_string()));
        result.push(format!(
            "... ({} table entries truncated)",
            rows.len() - keep
        ));
        return result.join("\n");
    }
    smart_truncate_lines(&lines, max_lines, None)
}

// ---------- preserve / smart truncation (Go preserve.go) ----------

const MAX_PRESERVED_DIAGNOSTIC_LINES: usize = 20;

fn severity() -> &'static Regex {
    static SLOT: OnceLock<Regex> = OnceLock::new();
    regex(
        &SLOT,
        r"(?i)error|failed|failure|exception|traceback|fail|ts\d{4}|✖|fatal|panic|critical",
    )
}

fn ansi() -> &'static Regex {
    static SLOT: OnceLock<Regex> = OnceLock::new();
    regex(&SLOT, r"\x1b\[[0-9;]*[a-zA-Z]")
}

fn is_diagnostic_line(line: &str, filter: Option<&Filter>) -> bool {
    if let Some(filter) = filter
        && (filter.error_patterns.iter().any(|re| re.is_match(line))
            || filter.summary_patterns.iter().any(|re| re.is_match(line)))
    {
        return true;
    }
    severity().is_match(line)
}

fn split_for_truncation<'a>(
    lines: &[&'a str],
    head_count: usize,
    tail_count: usize,
    filter: Option<&Filter>,
) -> (Vec<&'a str>, Vec<&'a str>, Vec<&'a str>, usize) {
    let head = &lines[..head_count];
    let tail = &lines[lines.len() - tail_count..];
    let middle = &lines[head_count..lines.len() - tail_count];
    let mut seen: HashSet<&str> = head.iter().chain(tail).map(|l| l.trim()).collect();
    let mut preserved = Vec::new();
    for line in middle {
        if preserved.len() >= MAX_PRESERVED_DIAGNOSTIC_LINES {
            break;
        }
        let key = line.trim();
        if key.is_empty() || seen.contains(key) || !is_diagnostic_line(line, filter) {
            continue;
        }
        seen.insert(key);
        preserved.push(*line);
    }
    let dropped = middle.len() - preserved.len();
    (head.to_vec(), preserved, tail.to_vec(), dropped)
}

fn smart_truncate_lines(lines: &[&str], max_lines: i64, filter: Option<&Filter>) -> String {
    if lines.len() as i64 <= max_lines {
        return lines.join("\n");
    }
    let mut head_count = ((max_lines * 6) / 10).max(1) as usize;
    let mut tail_count = (max_lines - (max_lines * 6) / 10).max(1) as usize;
    if head_count + tail_count >= lines.len() {
        head_count = lines.len() / 2;
        tail_count = lines.len() - head_count;
    }
    let (head, preserved, tail, dropped) =
        split_for_truncation(lines, head_count, tail_count, filter);
    let mut result: Vec<String> = head.iter().map(|l| (*l).to_string()).collect();
    result.push(format!("... ({dropped} lines truncated)"));
    result.extend(preserved.iter().map(|l| (*l).to_string()));
    result.extend(tail.iter().map(|l| (*l).to_string()));
    result.join("\n")
}

// ---------- filter catalog (Go filters.go) ----------

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawFilter {
    id: String,
    label: String,
    description: String,
    category: String,
    priority: i64,
    #[serde(rename = "match")]
    match_: RawMatch,
    rules: RawRules,
    preserve: RawPreserve,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawMatch {
    commands: Vec<String>,
    patterns: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawRules {
    strip_ansi: bool,
    match_output: Vec<RawMatchOutput>,
    include_patterns: Vec<String>,
    drop_patterns: Vec<String>,
    collapse_patterns: Vec<String>,
    deduplicate: bool,
    max_lines: i64,
    head_lines: i64,
    tail_lines: i64,
    min_lines: i64,
    on_empty: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawMatchOutput {
    pattern: String,
    message: String,
    unless: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawPreserve {
    error_patterns: Vec<String>,
    summary_patterns: Vec<String>,
}

pub struct Filter {
    id: String,
    label: String,
    description: String,
    category: String,
    priority: i64,
    commands: Vec<Regex>,
    patterns: Vec<Regex>,
    include_patterns: Vec<Regex>,
    drop_patterns: Vec<Regex>,
    collapse_patterns: Vec<Regex>,
    match_outputs: Vec<(Regex, String, Option<Regex>)>,
    error_patterns: Vec<Regex>,
    summary_patterns: Vec<Regex>,
    strip_ansi: bool,
    deduplicate: bool,
    max_lines: i64,
    head_lines: i64,
    tail_lines: i64,
    min_lines: i64,
    on_empty: String,
}

/// Go `NormalizeFilterCategory`.
#[must_use]
pub fn normalize_filter_category(cat: &str) -> &'static str {
    match cat.trim().to_lowercase().as_str() {
        "git" => "git",
        "build" => "build",
        "test" => "test",
        "package" => "package",
        "docker" | "cloud" | "infra" => "docker",
        _ => "system",
    }
}

/// Go `compileRegexSafe`: `(?im)` prefix (upstream `/m`
/// autodetect anchoring), bare-pattern fallback, unusable
/// patterns dropped.
fn compile_regex_safe(pattern: &str) -> Option<Regex> {
    if pattern.is_empty() {
        return None;
    }
    Regex::new(&format!("(?im){pattern}"))
        .or_else(|_| Regex::new(pattern))
        .ok()
}

fn compile_regex_list(patterns: &[String]) -> Vec<Regex> {
    patterns
        .iter()
        .filter_map(|p| compile_regex_safe(p))
        .collect()
}

const FILTER_JSON: &[&str] = &[
    include_str!("rtk_filters/aws.json"),
    include_str!("rtk_filters/biome.json"),
    include_str!("rtk_filters/build-cpp.json"),
    include_str!("rtk_filters/build-eslint.json"),
    include_str!("rtk_filters/build-go.json"),
    include_str!("rtk_filters/build-ninja.json"),
    include_str!("rtk_filters/build-typescript.json"),
    include_str!("rtk_filters/build-vite.json"),
    include_str!("rtk_filters/build-webpack.json"),
    include_str!("rtk_filters/bundle-install.json"),
    include_str!("rtk_filters/cargo-build.json"),
    include_str!("rtk_filters/composer.json"),
    include_str!("rtk_filters/curl.json"),
    include_str!("rtk_filters/devserver-requests.json"),
    include_str!("rtk_filters/df.json"),
    include_str!("rtk_filters/docker-build.json"),
    include_str!("rtk_filters/docker-logs.json"),
    include_str!("rtk_filters/docker-ps.json"),
    include_str!("rtk_filters/dotnet.json"),
    include_str!("rtk_filters/du.json"),
    include_str!("rtk_filters/error-stacktrace.json"),
    include_str!("rtk_filters/gcloud.json"),
    include_str!("rtk_filters/generic-output.json"),
    include_str!("rtk_filters/gh.json"),
    include_str!("rtk_filters/git-branch.json"),
    include_str!("rtk_filters/git-diff.json"),
    include_str!("rtk_filters/git-log.json"),
    include_str!("rtk_filters/git-status.json"),
    include_str!("rtk_filters/golangci-lint.json"),
    include_str!("rtk_filters/gradle.json"),
    include_str!("rtk_filters/hexdump.json"),
    include_str!("rtk_filters/journalctl.json"),
    include_str!("rtk_filters/json-output.json"),
    include_str!("rtk_filters/jvm-build.json"),
    include_str!("rtk_filters/kubectl-logs.json"),
    include_str!("rtk_filters/kubectl.json"),
    include_str!("rtk_filters/make.json"),
    include_str!("rtk_filters/mypy.json"),
    include_str!("rtk_filters/npm-audit.json"),
    include_str!("rtk_filters/npm-install.json"),
    include_str!("rtk_filters/npm-ls.json"),
    include_str!("rtk_filters/nx.json"),
    include_str!("rtk_filters/ping.json"),
    include_str!("rtk_filters/pip.json"),
    include_str!("rtk_filters/playwright.json"),
    include_str!("rtk_filters/poetry-install.json"),
    include_str!("rtk_filters/prettier.json"),
    include_str!("rtk_filters/ps.json"),
    include_str!("rtk_filters/rsync.json"),
    include_str!("rtk_filters/rubocop.json"),
    include_str!("rtk_filters/ruff.json"),
    include_str!("rtk_filters/shell-find.json"),
    include_str!("rtk_filters/shell-grep.json"),
    include_str!("rtk_filters/shell-ls.json"),
    include_str!("rtk_filters/sql-result.json"),
    include_str!("rtk_filters/ssh.json"),
    include_str!("rtk_filters/systemctl-status.json"),
    include_str!("rtk_filters/terraform-plan.json"),
    include_str!("rtk_filters/test-cargo.json"),
    include_str!("rtk_filters/test-coverage.json"),
    include_str!("rtk_filters/test-go.json"),
    include_str!("rtk_filters/test-jest.json"),
    include_str!("rtk_filters/test-pytest.json"),
    include_str!("rtk_filters/test-vitest.json"),
    include_str!("rtk_filters/tofu-plan.json"),
    include_str!("rtk_filters/turbo.json"),
    include_str!("rtk_filters/uv-sync.json"),
    include_str!("rtk_filters/wget.json"),
];

fn load_filters() -> &'static [Filter] {
    static FILTERS: OnceLock<Vec<Filter>> = OnceLock::new();
    FILTERS.get_or_init(|| {
        let mut filters: Vec<Filter> = FILTER_JSON
            .iter()
            .filter_map(|data| serde_json::from_str::<RawFilter>(data).ok())
            .map(|raw| Filter {
                category: normalize_filter_category(&raw.category).to_string(),
                commands: compile_regex_list(&raw.match_.commands),
                patterns: compile_regex_list(&raw.match_.patterns),
                include_patterns: compile_regex_list(&raw.rules.include_patterns),
                drop_patterns: compile_regex_list(&raw.rules.drop_patterns),
                collapse_patterns: compile_regex_list(&raw.rules.collapse_patterns),
                match_outputs: raw
                    .rules
                    .match_output
                    .iter()
                    .filter_map(|mo| {
                        compile_regex_safe(&mo.pattern).map(|pattern| {
                            (
                                pattern,
                                mo.message.clone(),
                                if mo.unless.is_empty() {
                                    None
                                } else {
                                    compile_regex_safe(&mo.unless)
                                },
                            )
                        })
                    })
                    .collect(),
                error_patterns: compile_regex_list(&raw.preserve.error_patterns),
                summary_patterns: compile_regex_list(&raw.preserve.summary_patterns),
                strip_ansi: raw.rules.strip_ansi,
                deduplicate: raw.rules.deduplicate,
                max_lines: raw.rules.max_lines,
                head_lines: raw.rules.head_lines,
                tail_lines: raw.rules.tail_lines,
                min_lines: raw.rules.min_lines,
                on_empty: raw.rules.on_empty,
                id: raw.id,
                label: raw.label,
                description: raw.description,
                priority: raw.priority,
            })
            .collect();
        filters.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.id.cmp(&b.id)));
        filters
    })
}

fn is_filter_enabled(filter: &Filter, cfg: &RtkConfig) -> bool {
    if let Some(filters) = &cfg.filters
        && let Some(enabled) = filters.get(&filter.id)
    {
        return *enabled;
    }
    is_cat_enabled(cfg, &filter.category)
}

/// Go `GetFilterCatalog` as the `{"filters": [...]}` body.
#[must_use]
pub fn filter_catalog(cfg: &RtkConfig) -> Json {
    json!({
        "filters": load_filters().iter().map(|f| json!({
            "id": f.id,
            "label": f.label,
            "category": f.category,
            "description": f.description,
            "priority": f.priority,
            "enabled": is_filter_enabled(f, cfg),
        })).collect::<Vec<_>>(),
    })
}

fn is_structured_output(text: &str) -> bool {
    let trimmed = text.trim();
    // Go: whole-document JSON (duplicate names / invalid
    // UTF-8 tolerated). serde_json rejects duplicates only
    // into structs, not Value, so Value parse is the parity
    // check here.
    (trimmed.starts_with('{') || trimmed.starts_with('['))
        && (trimmed.ends_with('}') || trimmed.ends_with(']'))
        && serde_json::from_str::<Json>(trimmed).is_ok()
}

fn is_http_exchange_json(text: &str) -> bool {
    static STATUS: OnceLock<Regex> = OnceLock::new();
    static SEPARATOR: OnceLock<Regex> = OnceLock::new();
    if !regex(&STATUS, r"(?m)^HTTP/\d(?:\.\d)? \d{3}").is_match(text) {
        return false;
    }
    let Some(sep) = regex(&SEPARATOR, r"\r?\n\r?\n").find(text) else {
        return false;
    };
    let body = text[sep.end()..].trim();
    (body.starts_with('{') || body.starts_with('[')) && serde_json::from_str::<Json>(body).is_ok()
}

/// Go `normalizeCommand`: fold git global options out.
fn normalize_command(cmd: &str) -> String {
    if !cmd.starts_with("git ") {
        return cmd.to_string();
    }
    let fields: Vec<&str> = cmd.split_whitespace().collect();
    let mut i = 1;
    while i < fields.len() {
        let field = fields[i];
        if !field.starts_with('-') {
            break;
        }
        if matches!(
            field,
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--exec-path"
                | "--super-prefix"
        ) {
            i += 2;
            continue;
        }
        i += 1;
    }
    if i >= fields.len() {
        return cmd.to_string();
    }
    format!("git {}", fields[i..].join(" "))
}

fn command_gated_filter<'a>(id: &str, command: &str, cfg: &RtkConfig) -> Option<&'a Filter> {
    if command.trim().is_empty() {
        return None;
    }
    let cmd = normalize_command(command.trim());
    let filter = load_filters().iter().find(|f| f.id == id)?;
    if !is_filter_enabled(filter, cfg) {
        return None;
    }
    filter
        .commands
        .iter()
        .any(|re| re.is_match(&cmd))
        .then_some(filter)
}

/// Go `MatchFilter`: structured-output guard first, then
/// command lane, then content lane (command-known bodies
/// only meet filters that name no commands), generic last.
fn match_filter<'a>(text: &str, command: &str, cfg: &RtkConfig) -> Option<&'a Filter> {
    let filters = load_filters();
    let cmd = normalize_command(command.trim());
    if is_structured_output(text) || is_http_exchange_json(text) {
        return None;
    }
    if !cmd.is_empty() {
        for filter in filters {
            if is_filter_enabled(filter, cfg) && filter.commands.iter().any(|re| re.is_match(&cmd))
            {
                return Some(filter);
            }
        }
    }
    for filter in filters {
        if !is_filter_enabled(filter, cfg) || filter.id == "generic-output" {
            continue;
        }
        if !cmd.is_empty() && !filter.commands.is_empty() {
            continue;
        }
        if filter.patterns.iter().any(|re| re.is_match(text)) {
            return Some(filter);
        }
    }
    filters
        .iter()
        .find(|f| f.id == "generic-output" && is_filter_enabled(f, cfg))
}

/// Go `ApplyRTKFilter`.
fn apply_filter(filter: &Filter, text: &str, max_lines_limit: i64) -> (String, Vec<String>) {
    let mut techniques = vec![filter.id.clone()];
    let mut curr = text.to_string();
    if filter.strip_ansi {
        curr = ansi().replace_all(&curr, "").into_owned();
    }
    for (pattern, message, unless) in &filter.match_outputs {
        if pattern.is_match(&curr) && !unless.as_ref().is_some_and(|re| re.is_match(&curr)) {
            techniques.push(format!("{}:match-output", filter.id));
            return (message.clone(), techniques);
        }
    }
    let raw_lines: Vec<&str> = curr.split('\n').collect();
    let orig_line_count = raw_lines.len();
    let mut lines: Vec<String> = raw_lines.iter().map(|l| (*l).to_string()).collect();
    if !filter.drop_patterns.is_empty() {
        lines.retain(|line| !filter.drop_patterns.iter().any(|re| re.is_match(line)));
    }
    if !filter.include_patterns.is_empty() {
        let kept: Vec<String> = lines
            .iter()
            .filter(|line| {
                filter.include_patterns.iter().any(|re| re.is_match(line))
                    || severity().is_match(line)
            })
            .cloned()
            .collect();
        if !kept.is_empty() {
            lines = kept;
            techniques.push(format!("{}:include", filter.id));
        }
    }
    if !filter.collapse_patterns.is_empty() {
        let mut seen: HashSet<String> = HashSet::new();
        lines.retain(|line| {
            if filter.collapse_patterns.iter().any(|re| re.is_match(line)) {
                seen.insert(line.trim().to_string())
            } else {
                true
            }
        });
    }
    if filter.deduplicate {
        let joined = lines.join("\n");
        let (deduped, did) = deduplicate_lines(&joined);
        if did {
            lines = deduped.split('\n').map(str::to_string).collect();
            techniques.push(format!("{}:deduplicate", filter.id));
        }
    }
    let mut eff_max_lines = filter.max_lines;
    if eff_max_lines <= 0 || (max_lines_limit > 0 && max_lines_limit < eff_max_lines) {
        eff_max_lines = max_lines_limit;
    }
    if eff_max_lines > 0 && lines.len() as i64 > eff_max_lines {
        let mut head_count = if filter.head_lines > 0 {
            filter.head_lines as usize
        } else {
            (eff_max_lines / 2) as usize
        };
        let mut tail_count = if filter.tail_lines > 0 {
            filter.tail_lines as usize
        } else {
            (eff_max_lines / 2) as usize
        };
        if head_count + tail_count >= lines.len() {
            head_count = lines.len() / 2;
            tail_count = lines.len() - head_count;
        }
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let (head, preserved, tail, dropped) =
            split_for_truncation(&refs, head_count, tail_count, Some(filter));
        let mut result: Vec<String> = head.iter().map(|l| (*l).to_string()).collect();
        result.push(format!("... ({dropped} lines truncated by {})", filter.id));
        result.extend(preserved.iter().map(|l| (*l).to_string()));
        result.extend(tail.iter().map(|l| (*l).to_string()));
        lines = result;
        techniques.push(format!("{}:truncate", filter.id));
    }
    let mut out = lines.join("\n");
    if out.trim().is_empty() && !filter.on_empty.is_empty() {
        out.clone_from(&filter.on_empty);
    }
    if lines.len() < orig_line_count {
        techniques.push(format!("{}:filter", filter.id));
    }
    (out, techniques)
}

// ---------- special lanes (Go build_*/hexdump/npm_ls/
// test_coverage/git_diff_lockfile/devserver_requests/
// base64_blob) ----------

const BUILD_LANE_MIN_SAVE_PCT: usize = 30;

fn saves_enough(original: &str, collapsed: &str) -> bool {
    (original.len() - collapsed.len()) * 100 >= BUILD_LANE_MIN_SAVE_PCT * original.len()
}

fn compress_go_build_output(s: &str) -> (String, bool) {
    static PROGRESS: OnceLock<Regex> = OnceLock::new();
    let progress = regex(&PROGRESS, r"^go: (?:downloading|finding module) ");
    let lines: Vec<&str> = s.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut changed = false;
    let mut i = 0;
    while i < lines.len() {
        if !progress.is_match(lines[i]) {
            out.push(lines[i].to_string());
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && progress.is_match(lines[i]) {
            i += 1;
        }
        if i - start > 10 {
            out.push(format!(
                "... ({} modules downloaded; last: {})",
                i - start,
                lines[i - 1]
            ));
            changed = true;
        } else {
            out.extend(lines[start..i].iter().map(|l| (*l).to_string()));
        }
    }
    if !changed {
        return (s.to_string(), false);
    }
    let collapsed = out.join("\n");
    if !saves_enough(s, &collapsed) {
        return (s.to_string(), false);
    }
    (collapsed, true)
}

fn compress_cpp_output(s: &str) -> (String, bool) {
    static WARNING: OnceLock<Regex> = OnceLock::new();
    let warning = regex(&WARNING, r"^(.+?):\d+:\d+:\s+warning:\s+(.+)$");
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.iter().filter(|l| warning.is_match(l)).count() < 20 {
        return (s.to_string(), false);
    }
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut folded: HashMap<String, usize> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut changed = false;
    for line in &lines {
        let Some(caps) = warning.captures(line) else {
            out.push((*line).to_string());
            continue;
        };
        let sig = caps[2].to_string();
        if let Some(count) = folded.get_mut(&sig) {
            *count += 1;
            changed = true;
            continue;
        }
        folded.insert(sig.clone(), 0);
        order.push(sig);
        out.push((*line).to_string());
    }
    if !changed {
        return (s.to_string(), false);
    }
    for sig in &order {
        if folded[sig] > 0 {
            out.push(format!("... (warning ×{}: {sig})", folded[sig]));
        }
    }
    let collapsed = out.join("\n");
    if !saves_enough(s, &collapsed) {
        return (s.to_string(), false);
    }
    (collapsed, true)
}

fn compress_ninja_output(s: &str) -> (String, bool) {
    static PROGRESS: OnceLock<Regex> = OnceLock::new();
    static NUMS: OnceLock<Regex> = OnceLock::new();
    let progress = regex(&PROGRESS, r"^\[\d+/\d+\]\s+\S");
    let nums = regex(&NUMS, r"^\[(\d+)/(\d+)\]");
    let lines: Vec<&str> = s.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut changed = false;
    let mut i = 0;
    while i < lines.len() {
        if !progress.is_match(lines[i]) {
            out.push(lines[i].to_string());
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && progress.is_match(lines[i]) {
            i += 1;
        }
        if i - start > 20 {
            let (first, last) = (lines[start], lines[i - 1]);
            out.push(first.to_string());
            if let (Some(f), Some(l)) = (nums.captures(first), nums.captures(last)) {
                out.push(format!(
                    "... (progress: {} → {} of {} steps)",
                    &f[1], &l[1], &l[2]
                ));
            }
            out.push(last.to_string());
            changed = true;
        } else {
            out.extend(lines[start..i].iter().map(|l| (*l).to_string()));
        }
    }
    if !changed {
        return (s.to_string(), false);
    }
    (out.join("\n"), true)
}

fn build_lane_enabled(cfg: &RtkConfig, id: &str) -> bool {
    if let Some(filters) = &cfg.filters
        && let Some(enabled) = filters.get(id)
    {
        return *enabled;
    }
    is_cat_enabled(cfg, "build")
}

/// Go `compressBuildLane`: (out, id, claimed).
fn compress_build_lane(text: &str, command: &str, cfg: &RtkConfig) -> (String, &'static str, bool) {
    static GO_CMD: OnceLock<Regex> = OnceLock::new();
    static CPP_CMD: OnceLock<Regex> = OnceLock::new();
    static NINJA_CMD: OnceLock<Regex> = OnceLock::new();
    type Lane = fn(&str) -> (String, bool);
    let lanes: [(&Regex, &str, Lane); 3] = [
        (
            regex(
                &GO_CMD,
                r"(?i)^go\s+(?:build|vet|install|generate|mod\s+(?:download|tidy|get|verify))\b",
            ),
            "build-go",
            compress_go_build_output,
        ),
        (
            regex(
                &CPP_CMD,
                r"(?i)^(?:gcc|g\+\+|cc|c(?:89|99|11|17)|clang(?:\+\+)?)\b",
            ),
            "build-cpp",
            compress_cpp_output,
        ),
        (
            regex(&NINJA_CMD, r"(?i)^(?:ninja|cmake\s+--build)\b"),
            "build-ninja",
            compress_ninja_output,
        ),
    ];
    for (pattern, id, collapse) in lanes {
        if pattern.is_match(command) {
            if !build_lane_enabled(cfg, id) {
                return (String::new(), "", false);
            }
            let (collapsed, changed) = collapse(text);
            return if changed {
                (collapsed, id, true)
            } else {
                (String::new(), "", true)
            };
        }
    }
    (String::new(), "", false)
}

fn collapse_hexdump_rows(s: &str) -> (String, bool) {
    static ROW: OnceLock<Regex> = OnceLock::new();
    let row = regex(&ROW, r"^([0-9a-fA-F]{4,16}):?[ \t]+(\S.*)$");
    let lines: Vec<&str> = s.split('\n').collect();
    let n = lines.len();
    if n < 10 {
        return (s.to_string(), false);
    }
    let exempt = |k: usize| k < 4 || k >= n - 4;
    let hex_offset = |tok: &str| {
        let trimmed = tok.trim_start_matches('0');
        if trimmed.is_empty() { "0" } else { trimmed }.to_string()
    };
    let mut out: Vec<String> = Vec::with_capacity(n);
    let mut changed = false;
    let mut i = 0;
    while i < n {
        let caps = row.captures(lines[i]);
        if caps.is_none() || exempt(i) {
            out.push(lines[i].to_string());
            i += 1;
            continue;
        }
        let caps = caps.expect("checked");
        let key = caps[2].to_string();
        let mut j = i + 1;
        while j < n && !exempt(j) {
            match row.captures(lines[j]) {
                Some(next) if next[2] == key => j += 1,
                _ => break,
            }
        }
        out.push(lines[i].to_string());
        if j - i >= 10 {
            let last_offset = row
                .captures(lines[j - 1])
                .map_or(String::new(), |c| c[1].to_string());
            out.push(format!(
                "... (rows 0x{}-0x{} identical to previous)",
                hex_offset(&caps[1]),
                hex_offset(&last_offset)
            ));
            changed = true;
        } else {
            out.extend(lines[i + 1..j].iter().map(|l| (*l).to_string()));
        }
        i = j;
    }
    if !changed {
        return (s.to_string(), false);
    }
    (out.join("\n"), true)
}

fn apply_hexdump_stage(s: &str, command: &str, cfg: &RtkConfig) -> (String, bool) {
    if command_gated_filter("hexdump", command, cfg).is_none() {
        return (s.to_string(), false);
    }
    let (collapsed, ok) = collapse_hexdump_rows(s);
    if !ok || collapsed.len() >= s.len() {
        return (s.to_string(), false);
    }
    (collapsed, true)
}

#[allow(clippy::option_option)] // None=no row, Some(None)=row w/o pct (Go)
fn coverage_row_pct(dialect: u8, line: &str) -> Option<Option<f64>> {
    static PCT: OnceLock<Regex> = OnceLock::new();
    static SEP: OnceLock<Regex> = OnceLock::new();
    if dialect == 1 {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 || fields[0] == "TOTAL" {
            return None;
        }
        for field in fields {
            if let Some(caps) = regex(&PCT, r"^(\d{1,3}(?:\.\d+)?)%$").captures(field) {
                return caps[1].parse::<f64>().ok().map(Some);
            }
        }
        return None;
    }
    if line.trim().is_empty() || regex(&SEP, r"^[\s|:-]+$").is_match(line) || !line.contains('|') {
        return None;
    }
    let cells: Vec<&str> = line.split('|').collect();
    if cells.len() < 5 {
        return None;
    }
    if cells[0].trim().starts_with("All files") {
        return Some(None);
    }
    cells[1]
        .trim()
        .trim_end_matches('%')
        .parse::<f64>()
        .ok()
        .map(Some)
}

fn compress_coverage_tables(s: &str, threshold: i64) -> (String, bool) {
    static PYTEST_HDR: OnceLock<Regex> = OnceLock::new();
    static JEST_HDR: OnceLock<Regex> = OnceLock::new();
    static SEP: OnceLock<Regex> = OnceLock::new();
    let threshold = if threshold <= 0 { 90 } else { threshold };
    let lines: Vec<&str> = s.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut changed = false;
    let mut idx = 0;
    while idx < lines.len() {
        let dialect =
            if regex(&PYTEST_HDR, r"^\s*Name\s+Stmts\s+Miss\s+Cover\b").is_match(lines[idx]) {
                1
            } else if regex(&JEST_HDR, r"^\s*File\s*\|.*% Stmts").is_match(lines[idx]) {
                2
            } else {
                0
            };
        if dialect == 0 {
            out.push(lines[idx].to_string());
            idx += 1;
            continue;
        }
        let mut row_idx = idx + 1;
        if row_idx < lines.len() && regex(&SEP, r"^[\s|:-]+$").is_match(lines[row_idx]) {
            row_idx += 1;
        }
        let row_start = row_idx;
        let mut rows: Vec<(usize, f64)> = Vec::new();
        while row_idx < lines.len() {
            match coverage_row_pct(dialect, lines[row_idx]) {
                Some(Some(pct)) => rows.push((row_idx, pct)),
                Some(None) => {}
                None => break,
            }
            row_idx += 1;
        }
        out.push(lines[idx].to_string());
        out.extend(
            lines[idx + 1..row_start]
                .iter()
                .map(|line| (*line).to_string()),
        );
        if rows.len() < 30 {
            out.extend(
                lines[row_start..row_idx]
                    .iter()
                    .map(|line| (*line).to_string()),
            );
            idx = row_idx;
            continue;
        }
        let mut ri = 0;
        let mut line_idx = row_start;
        while line_idx < row_idx {
            if ri < rows.len() && rows[ri].0 == line_idx {
                out.push(lines[line_idx].to_string());
                if rows[ri].1 >= threshold as f64 {
                    let mut run_end = ri;
                    while run_end + 1 < rows.len() && rows[run_end + 1].1 >= threshold as f64 {
                        run_end += 1;
                    }
                    out.push(format!(
                        "... ({} files ≥ {threshold}% elided)",
                        run_end - ri + 1
                    ));
                    changed = true;
                    line_idx = rows[run_end].0;
                    ri = run_end + 1;
                } else {
                    ri += 1;
                }
            } else {
                out.push(lines[line_idx].to_string());
            }
            line_idx += 1;
        }
        idx = row_idx;
    }
    if !changed {
        return (s.to_string(), false);
    }
    (out.join("\n"), true)
}

fn apply_coverage_stage(s: &str, command: &str, cfg: &RtkConfig) -> (String, bool) {
    if command_gated_filter("test-coverage", command, cfg).is_none() {
        return (s.to_string(), false);
    }
    let (collapsed, ok) = compress_coverage_tables(s, 0);
    if !ok || collapsed.len() >= s.len() {
        return (s.to_string(), false);
    }
    (collapsed, true)
}

#[allow(unused_assignments)] // flush macro resets state
fn collapse_git_diff_lockfile(s: &str) -> (String, bool) {
    static FILE_PATH: OnceLock<Regex> = OnceLock::new();
    const LOCKFILES: &[&str] = &[
        "package-lock.json",
        "npm-shrinkwrap.json",
        "cargo.lock",
        "go.sum",
        "yarn.lock",
        "pnpm-lock.yaml",
        "gemfile.lock",
        "poetry.lock",
        "composer.lock",
        "uv.lock",
    ];
    if !s.contains("diff --git ") {
        return (s.to_string(), false);
    }
    let file_path = regex(&FILE_PATH, r"^diff --git a/(.+?) b/(.+)$");
    let lines: Vec<&str> = s.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut in_lockfile = false;
    let mut hunk = false;
    let mut hunk_start = 0usize;
    let (mut added, mut removed, mut body) = (0usize, 0usize, 0usize);
    let mut changed = false;
    macro_rules! flush_hunk {
        ($end:expr) => {
            if hunk {
                if in_lockfile && body > 20 {
                    out.push(lines[hunk_start].to_string());
                    out.push(format!("... (lockfile: +{added} −{removed} lines elided)"));
                    changed = true;
                } else {
                    out.extend(lines[hunk_start..$end].iter().map(|l| (*l).to_string()));
                }
            }
            hunk = false;
        };
    }
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("diff --git ") {
            flush_hunk!(i);
            out.push((*line).to_string());
            if let Some(caps) = file_path.captures(line) {
                let base = caps[2].rsplit('/').next().unwrap_or("");
                in_lockfile = LOCKFILES.contains(&base.to_lowercase().as_str());
            }
        } else if line.starts_with("@@") {
            flush_hunk!(i);
            hunk = true;
            hunk_start = i;
            added = 0;
            removed = 0;
            body = 0;
        } else if hunk && line.starts_with('\\') {
            // "\ No newline at end of file" rides the hunk span.
        } else if hunk && (line.is_empty() || line.starts_with(['+', '-', ' '])) {
            body += 1;
            if line.starts_with('+') {
                added += 1;
            } else if line.starts_with('-') {
                removed += 1;
            }
        } else {
            flush_hunk!(i);
            out.push((*line).to_string());
        }
    }
    flush_hunk!(lines.len());
    if !changed {
        return (s.to_string(), false);
    }
    let joined = out.join("\n");
    if joined.len() >= s.len() {
        return (s.to_string(), false);
    }
    (joined, true)
}

#[allow(unused_assignments)] // flush macro resets state
fn collapse_devserver_requests(s: &str) -> (String, bool) {
    static REQUEST: OnceLock<Regex> = OnceLock::new();
    static RAILS_STARTED: OnceLock<Regex> = OnceLock::new();
    static RAILS_COMPLETED: OnceLock<Regex> = OnceLock::new();
    let request = regex(
        &REQUEST,
        r#"(?i)\b(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\s+"?(/[^"\s]*|\S+?)"?(?:\s+HTTP/[\d.]+)?"?[^"\d]*(\d{3})\b"#,
    );
    let started = regex(
        &RAILS_STARTED,
        r#"^Started (GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS) "([^"]*)""#,
    );
    let completed = regex(&RAILS_COMPLETED, r"^Completed (\d{3})");
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() < 100 {
        return (s.to_string(), false);
    }
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut run: Vec<&str> = Vec::new();
    let mut changed = false;
    let mut rails: Option<(String, String)> = None;
    macro_rules! flush {
        () => {
            if run.len() > 50 {
                out.push(format!(
                    "... ({} more requests; last: {})",
                    run.len(),
                    run[run.len() - 1]
                ));
                changed = true;
            } else {
                out.extend(run.iter().map(|l| (*l).to_string()));
            }
            run.clear();
        };
    }
    for line in &lines {
        let parsed: Option<((String, String), String)> = if let Some(caps) = started.captures(line)
        {
            rails = Some((caps[1].to_string(), caps[2].to_string()));
            None
        } else if let Some(caps) = completed.captures(line)
            && rails.is_some()
        {
            Some((rails.take().expect("checked"), caps[1].to_string()))
        } else if let Some(caps) = request.captures(line) {
            rails = None;
            Some((
                (caps[1].to_uppercase(), caps[2].to_string()),
                caps[3].to_string(),
            ))
        } else {
            None
        };
        let Some((req, status)) = parsed else {
            flush!();
            out.push((*line).to_string());
            continue;
        };
        if !(status.len() == 3 && matches!(status.as_bytes()[0], b'2' | b'3')) {
            flush!();
            out.push((*line).to_string());
            continue;
        }
        if seen.insert(req) {
            flush!();
            out.push((*line).to_string());
            continue;
        }
        run.push(line);
    }
    flush!();
    if !changed {
        return (s.to_string(), false);
    }
    let joined = out.join("\n");
    if joined.len() >= s.len() {
        return (s.to_string(), false);
    }
    (joined, true)
}

fn npm_ls_depth(line: &str) -> (usize, String) {
    let mut depth = 0usize;
    for (i, ch) in line.char_indices() {
        match ch {
            '│' | '├' | '└' => depth += 1,
            '─' | '┬' | '┆' | '┝' | '━' | ' ' | '\t' => {}
            _ => return (depth, line[i..].trim().to_string()),
        }
    }
    (depth, String::new())
}

#[allow(unused_assignments)] // flush macro resets state
fn collapse_npm_ls(s: &str) -> (String, bool) {
    static PROBLEM: OnceLock<Regex> = OnceLock::new();
    let problem = regex(
        &PROBLEM,
        r"(?i)unmet dependency|\binvalid\b|\bextraneous\b|\bmissing\b|\bdeduped\b",
    );
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() < 200 {
        return (s.to_string(), false);
    }
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut ancestor = String::new();
    let mut pending = 0usize;
    let mut changed = false;
    macro_rules! flush {
        () => {
            if pending > 0 {
                let under = if ancestor.is_empty() {
                    "the tree"
                } else {
                    &ancestor
                };
                out.push(format!(
                    "... ({pending} deeper levels elided under {under})"
                ));
                pending = 0;
                changed = true;
            }
        };
    }
    for line in &lines {
        let (depth, name) = npm_ls_depth(line);
        if depth <= 2 {
            flush!();
            out.push((*line).to_string());
            if depth > 0 && !name.is_empty() {
                ancestor = name;
            }
        } else if name.contains("npm ERR!")
            || name.contains("ERR_")
            || name.starts_with("error ")
            || problem.is_match(&name)
        {
            flush!();
            out.push((*line).to_string());
        } else {
            pending += 1;
        }
    }
    flush!();
    if !changed {
        return (s.to_string(), false);
    }
    let joined = out.join("\n");
    if joined.len() >= s.len() {
        return (s.to_string(), false);
    }
    (joined, true)
}

fn collapse_base64_blobs(s: &str) -> (String, bool) {
    static DATA_URL: OnceLock<Regex> = OnceLock::new();
    static RUN: OnceLock<Regex> = OnceLock::new();
    let data_url = regex(
        &DATA_URL,
        r"data:([a-zA-Z0-9.+-]+);base64,([A-Za-z0-9+/]{512,}={0,2})",
    );
    let run = regex(&RUN, r"[A-Za-z0-9+/]{512,}={0,2}");
    if !run.is_match(s) {
        return (s.to_string(), false);
    }
    let out = data_url.replace_all(s, |caps: &regex::Captures<'_>| {
        format!(
            "data:{};base64,… ({} base64 chars elided)",
            &caps[1],
            caps[2].len()
        )
    });
    let out = run.replace_all(&out, |caps: &regex::Captures<'_>| {
        format!("… ({} base64 chars elided)", caps[0].len())
    });
    if out.len() >= s.len() {
        return (s.to_string(), false);
    }
    (out.into_owned(), true)
}

// ---------- normalize + test-failure verbatim ----------

fn ansi_osc() -> &'static Regex {
    static SLOT: OnceLock<Regex> = OnceLock::new();
    regex(&SLOT, r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
}

fn normalize_tool_result(s: &str) -> String {
    let s = s.strip_prefix('\u{feff}').unwrap_or(s);
    if s.len() < 400 {
        return s.to_string();
    }
    if !s.contains('\x1b') && !s.contains('\r') {
        return s.to_string();
    }
    let orig = s;
    let stripped = ansi_osc().replace_all(s, "");
    let stripped = ansi().replace_all(&stripped, "");
    let lines: Vec<String> = stripped
        .split('\n')
        .map(|line| {
            let mut line = line;
            if line.contains('\r') {
                line = line.strip_suffix('\r').unwrap_or(line);
                if let Some(idx) = line.rfind('\r') {
                    line = &line[idx + 1..];
                }
            }
            line.trim_end_matches([' ', '\t']).to_string()
        })
        .collect();
    let joined = lines.join("\n");
    let trimmed = joined.trim_end_matches('\n');
    if trimmed == orig || trimmed.len() >= orig.len() {
        return orig.to_string();
    }
    trimmed.to_string()
}

fn compress_test_failures_verbatim(s: &str) -> Option<String> {
    static PYTEST_BANNER: OnceLock<Regex> = OnceLock::new();
    static PYTEST_HDR: OnceLock<Regex> = OnceLock::new();
    static GO_FAIL: OnceLock<Regex> = OnceLock::new();
    static GO_JSON: OnceLock<Regex> = OnceLock::new();
    let banner = regex(&PYTEST_BANNER, r"=+\s+test session starts\s+=+");
    let hdr = regex(&PYTEST_HDR, r"(?m)^=+\s+(?:FAILURES|ERRORS)\s+=+\s*$");
    if banner.is_match(s) || hdr.is_match(s) {
        let mut text = s.to_string();
        if text.contains('\x1b') {
            let stripped = ansi_osc().replace_all(&text, "");
            let stripped = ansi().replace_all(&stripped, "").into_owned();
            if stripped.len() < text.len() {
                text = stripped;
            }
        }
        return match hdr.find(&text) {
            Some(found) => Some(text[found.start()..].to_string()),
            None if banner.is_match(&text) => Some(text),
            None => None,
        };
    }
    if regex(&GO_JSON, r#""Action"\s*:\s*"(?:output|fail|pass|skip)""#).is_match(s)
        || regex(&GO_FAIL, r"(?m)^--- FAIL:|^FAIL\t|^panic:").is_match(s)
    {
        return compress_go_test_verbatim(s);
    }
    None
}

fn compress_go_test_verbatim(s: &str) -> Option<String> {
    static GO_FAIL: OnceLock<Regex> = OnceLock::new();
    static GO_JSON: OnceLock<Regex> = OnceLock::new();
    let lines: Vec<&str> = s.split('\n').collect();
    if !regex(&GO_JSON, r#""Action"\s*:\s*"(?:output|fail|pass|skip)""#).is_match(s) {
        if !regex(&GO_FAIL, r"(?m)^--- FAIL:|^FAIL\t|^panic:").is_match(s) {
            return None;
        }
        return Some(compress_test_output(s, lines.len() as i64));
    }
    #[allow(clippy::items_after_statements)]
    struct TestOut {
        buf: Vec<String>,
        failed: bool,
    }
    let mut order: Vec<String> = Vec::new();
    let mut by_name: HashMap<String, TestOut> = HashMap::new();
    let mut pkg_summary: Vec<String> = Vec::new();
    let mut pkgs: HashSet<String> = HashSet::new();
    let (mut passed, mut failed, mut skipped) = (0usize, 0usize, 0usize);
    for line in &lines {
        let Ok(ev) = serde_json::from_str::<Json>(line) else {
            continue;
        };
        let action = ev.get("Action").and_then(Json::as_str).unwrap_or("");
        if action.is_empty() {
            continue;
        }
        let test = ev.get("Test").and_then(Json::as_str).unwrap_or("");
        let package = ev.get("Package").and_then(Json::as_str).unwrap_or("");
        let output = ev.get("Output").and_then(Json::as_str).unwrap_or("");
        pkgs.insert(package.to_string());
        match action {
            "output" => {
                if !test.is_empty() {
                    let key = format!("{package}/{test}");
                    if !by_name.contains_key(&key) {
                        order.push(key.clone());
                        by_name.insert(
                            key.clone(),
                            TestOut {
                                buf: Vec::new(),
                                failed: false,
                            },
                        );
                    }
                    by_name
                        .get_mut(&key)
                        .expect("inserted")
                        .buf
                        .push(output.trim_end_matches('\n').to_string());
                } else if !output.trim().is_empty() {
                    pkg_summary.push(output.trim_end_matches('\n').to_string());
                }
            }
            "pass" if !test.is_empty() => passed += 1,
            "skip" if !test.is_empty() => skipped += 1,
            "fail" if !test.is_empty() => {
                failed += 1;
                if let Some(entry) = by_name.get_mut(&format!("{package}/{test}")) {
                    entry.failed = true;
                    entry.buf.push(format!("--- FAIL: {test}"));
                }
            }
            _ => {}
        }
    }
    if failed == 0 {
        return None;
    }
    let mut out = format!(
        "Go test: {passed} passed, {failed} failed in {} packages",
        pkgs.len()
    );
    if skipped > 0 {
        use std::fmt::Write as _;
        let _ = write!(out, ", {skipped} skipped");
    }
    out.push('\n');
    for key in &order {
        let entry = &by_name[key];
        if entry.failed {
            for line in &entry.buf {
                out += line;
                out.push('\n');
            }
        }
    }
    for line in &pkg_summary {
        if line.starts_with("FAIL") || line.starts_with("ok ") || line.starts_with("---") {
            out += line;
            out.push('\n');
        }
    }
    Some(out.trim_end_matches('\n').to_string())
}

// ---------- detailed pipeline (Go compressTextDetailed) ----------

const DISABLED_CONTENT_FILTERS: &[&str] = &[
    "git-diff",
    "git-log",
    "shell-grep",
    "shell-ls",
    "generic-output",
    "docker-logs",
    "error-stacktrace",
];

/// Go `CompressTextDetailedWithCommand`.
#[must_use]
pub fn compress_text_detailed(text: &str, command: &str, cfg: &RtkConfig) -> CompressResult {
    compress_text_detailed_inner(text, command, !command.is_empty(), cfg)
}

fn compress_text_with_tool(text: &str, tool_name: &str, cfg: &RtkConfig) -> CompressResult {
    compress_text_detailed_inner(text, "", !tool_name.is_empty(), cfg)
}

#[allow(clippy::too_many_lines)] // pipeline mirrors Go stage order
fn compress_text_detailed_inner(
    text: &str,
    command: &str,
    normalize_known: bool,
    cfg: &RtkConfig,
) -> CompressResult {
    let orig_len = text.len();
    let orig_tokens = orig_len.div_ceil(4);
    if orig_len == 0 {
        return CompressResult {
            original_tokens: 0,
            compressed_tokens: 0,
            saved_tokens: 0,
            saved_pct: 0.0,
            text: String::new(),
            detected_category: "general".to_string(),
            matched_filter: String::new(),
            techniques_used: vec!["none".to_string()],
        };
    }
    let (max_lines, max_chars) = resolve_limits(cfg);
    let mut techniques: Vec<String> = Vec::new();
    let mut matched = String::new();
    let mut curr = text.to_string();
    if cfg.deduplicate {
        let (deduped, did) = deduplicate_lines(&curr);
        if did {
            curr = deduped;
            techniques.push("line-deduplication".to_string());
        }
    }
    let base = curr.clone();
    let trimmed = base.trim().to_string();
    let normalized = if normalize_known {
        normalize_tool_result(&trimmed)
    } else {
        trimmed.clone()
    };
    let mut cat = detect_category(&trimmed).to_string();

    if let Some(verbatim) = compress_test_failures_verbatim(&trimmed) {
        curr = verbatim;
        cat = "test".to_string();
        matched = "test".to_string();
        techniques.push("test-failures-verbatim".to_string());
        if curr == base {
            let (collapsed, did) = apply_coverage_stage(&curr, command, cfg);
            if did {
                curr = collapsed;
                matched = "test-coverage".to_string();
                techniques.push("test-coverage".to_string());
            }
        }
    } else {
        let (lane_out, lane_id, claimed) = compress_build_lane(&trimmed, command, cfg);
        if claimed {
            if !lane_id.is_empty() {
                curr = lane_out;
                cat = "build".to_string();
                matched = lane_id.to_string();
                techniques.push(lane_id.to_string());
            }
        } else {
            let (coverage, coverage_did) = apply_coverage_stage(&trimmed, command, cfg);
            let (hexdump, hexdump_did) = if coverage_did {
                (String::new(), false)
            } else {
                apply_hexdump_stage(&trimmed, command, cfg)
            };
            if coverage_did {
                curr = coverage;
                cat = "test".to_string();
                matched = "test-coverage".to_string();
                techniques.push("test-coverage".to_string());
            } else if hexdump_did {
                curr = hexdump;
                matched = "hexdump".to_string();
                techniques.push("hexdump".to_string());
            } else {
                let mut matched_filter = match_filter(&trimmed, command, cfg);
                if command.is_empty()
                    && matched_filter
                        .is_some_and(|f| DISABLED_CONTENT_FILTERS.contains(&f.id.as_str()))
                {
                    matched_filter = None;
                }
                if matched_filter.is_some_and(|f| {
                    f.min_lines > 0 && (text.matches('\n').count() as i64 + 1) < f.min_lines
                }) {
                    matched_filter = None;
                }
                if let Some(filter) = matched_filter {
                    cat.clone_from(&filter.category);
                    let mut body = trimmed.clone();
                    match filter.id.as_str() {
                        "git-diff" if filter_enabled_by_id(cfg, "git-diff-lockfile") => {
                            let (collapsed, did) = collapse_git_diff_lockfile(&body);
                            if did {
                                body = collapsed;
                                techniques.push("git-diff-lockfile".to_string());
                            }
                        }
                        "devserver-requests" => {
                            let (collapsed, did) = collapse_devserver_requests(&body);
                            if did {
                                body = collapsed;
                                techniques.push("devserver-requests".to_string());
                            }
                        }
                        "npm-ls" => {
                            let (collapsed, did) = collapse_npm_ls(&body);
                            if did {
                                body = collapsed;
                                techniques.push("npm-ls".to_string());
                            }
                        }
                        _ => {}
                    }
                    let (filtered, filter_techniques) = apply_filter(filter, &body, max_lines);
                    if filtered != body && filtered.len() < body.len() {
                        matched.clone_from(&filter.id);
                        curr = filtered;
                        techniques.extend(filter_techniques);
                    } else if body != trimmed && body.len() < trimmed.len() {
                        matched.clone_from(&filter.id);
                        curr = body;
                    }
                } else if is_cat_enabled(cfg, &cat) {
                    let (collapsed, name, technique): (Option<String>, &str, &str) =
                        match cat.as_str() {
                            "git"
                                if trimmed.contains("On branch ")
                                    || trimmed.contains("Changes to be committed:") =>
                            {
                                (
                                    Some(compress_git_status(&trimmed)),
                                    "git-status",
                                    "git-status-filter",
                                )
                            }
                            "build" => (
                                Some(compress_build_output(&trimmed, max_lines)),
                                "build",
                                "build-filter",
                            ),
                            "test" => (
                                Some(compress_test_output(&trimmed, max_lines)),
                                "test",
                                "test-filter",
                            ),
                            "package" => (
                                Some(compress_package_output(&trimmed, max_lines)),
                                "package",
                                "package-filter",
                            ),
                            "docker" | "system" if is_table_header(&trimmed) => (
                                Some(compress_container_output(&trimmed, max_lines)),
                                "system-table",
                                "system-table-filter",
                            ),
                            _ => (None, "", ""),
                        };
                    if let Some(collapsed) = collapsed
                        && collapsed != trimmed
                    {
                        curr = collapsed;
                        matched = name.to_string();
                        techniques.push(technique.to_string());
                    }
                }
            }
        }
    }

    if curr == base && normalized != trimmed {
        curr = normalized;
        techniques.push("normalize".to_string());
    }
    if normalize_known && filter_enabled_by_id(cfg, "base64-blob") {
        let (collapsed, did) = collapse_base64_blobs(&curr);
        if did {
            curr = collapsed;
            if matched.is_empty() {
                matched = "base64-blob".to_string();
            }
            techniques.push("base64-blob".to_string());
        }
    }
    if curr.len() as i64 > max_chars {
        let mut cap = max_chars as usize;
        while cap > 0 && !curr.is_char_boundary(cap) {
            cap -= 1;
        }
        let mut cut = cap;
        if let Some(idx) = curr[..cap].rfind('\n')
            && idx as i64 > max_chars / 2
        {
            cut = idx;
        }
        while cut > 0 && !curr.is_char_boundary(cut) {
            cut -= 1;
        }
        curr = format!(
            "{}\n... (output truncated at {max_chars} chars)",
            &curr[..cut]
        );
        techniques.push("char-truncation".to_string());
    }
    if techniques.is_empty() {
        techniques.push("none".to_string());
    }
    let comp_tokens = curr.len().div_ceil(4);
    let saved_tokens = orig_tokens.saturating_sub(comp_tokens);
    #[allow(clippy::cast_precision_loss)] // Go float64 estimator parity
    let saved_pct = if orig_tokens > 0 && saved_tokens > 0 {
        ((saved_tokens as f64 / orig_tokens as f64 * 100.0) * 10.0).round() / 10.0
    } else {
        0.0
    };
    CompressResult {
        original_tokens: orig_tokens,
        compressed_tokens: comp_tokens,
        saved_tokens,
        saved_pct,
        text: curr,
        detected_category: cat,
        matched_filter: matched,
        techniques_used: techniques,
    }
}

fn is_table_header(trimmed: &str) -> bool {
    static DOCKER_PS: OnceLock<Regex> = OnceLock::new();
    static KUBECTL: OnceLock<Regex> = OnceLock::new();
    static PS_AUX: OnceLock<Regex> = OnceLock::new();
    static LS_LINE: OnceLock<Regex> = OnceLock::new();
    regex(&DOCKER_PS, r"(?i)^CONTAINER ID\s+IMAGE").is_match(trimmed)
        || regex(
            &KUBECTL,
            r"(?i)^NAME\s+(?:READY\s+STATUS|TYPE\s+CLUSTER-IP)",
        )
        .is_match(trimmed)
        || regex(&PS_AUX, r"(?i)^USER\s+PID\s+%(?:CPU|MEM)").is_match(trimmed)
        || regex(&LS_LINE, r"^[dcbsp-][rwx-]{9}\s+").is_match(trimmed)
}

/// Go `CompressText`: content-scoped legacy entry point.
#[must_use]
pub fn compress_text(text: &str) -> String {
    if text.len() < MIN_COMPRESS_SIZE {
        return text.to_string();
    }
    compress_text_detailed(text, "", &default_config()).text
}

// ---------- messages walk (Go CompressMessagesWithConfig) ----------

const PROTECTED_TOOLS: &[&str] = &[
    "read",
    "read_file",
    "readfile",
    "read_file_v2",
    "view_file",
    "grep",
    "edit",
    "write",
    "patch",
    "anchor",
    "glob",
    "view",
    "list_dir",
];

fn is_protected_tool(name: &str) -> bool {
    PROTECTED_TOOLS.contains(&name.trim().to_lowercase().as_str())
}

fn has_error_tool_content(content: Option<&Value>) -> bool {
    let Some(Value::String(text)) = content else {
        return false;
    };
    let trimmed = text.trim();
    ["Error:", "Exception:", "Traceback (most recent call last):"]
        .iter()
        .any(|marker| trimmed.starts_with(marker))
}

fn is_error_tool_result(item: &Value) -> bool {
    if item.get("is_error").and_then(Value::as_bool) == Some(true)
        || item.get("isError").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    // Go formats the status with %v and EqualFold-compares:
    // only the string "error" (any case) can match.
    if item
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|status| status.eq_ignore_ascii_case("error"))
    {
        return true;
    }
    ["content", "output", "text"]
        .iter()
        .any(|key| has_error_tool_content(item.get(key)))
}

fn command_from_decoded_args(args: &Value) -> String {
    for key in ["command", "cmd", "CommandLine"] {
        if let Some(text) = args.get(key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn command_from_tool_args(args: Option<&Value>) -> String {
    match args {
        Some(Value::String(text)) => {
            if text.is_empty()
                || !(text.contains("command")
                    || text.contains("Command")
                    || text.contains("cmd")
                    || text.contains("Cmd"))
            {
                return String::new();
            }
            Value::parse(text).map_or_else(|_| String::new(), |v| command_from_decoded_args(&v))
        }
        Some(object @ Value::Object(_)) => command_from_decoded_args(object),
        _ => String::new(),
    }
}

fn build_tool_call_map(items: &[Value]) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut tool_map = HashMap::new();
    let mut cmd_map = HashMap::new();
    for item in items {
        if let Some(Value::Array(calls)) = item.get("tool_calls") {
            for call in calls {
                let id = call.get("id").and_then(Value::as_str).unwrap_or("");
                if let Some(function) = call.get("function") {
                    let name = function.get("name").and_then(Value::as_str).unwrap_or("");
                    if !name.is_empty() && !id.is_empty() {
                        tool_map.insert(id.to_string(), name.to_string());
                    }
                    if !id.is_empty() {
                        let command = command_from_tool_args(function.get("arguments"));
                        if !command.is_empty() {
                            cmd_map.insert(id.to_string(), command);
                        }
                    }
                }
            }
        }
        if item.get("type").and_then(Value::as_str) == Some("function_call") {
            let call_id = item.get("call_id").and_then(Value::as_str).unwrap_or("");
            let name = item.get("name").and_then(Value::as_str).unwrap_or("");
            if !name.is_empty() && !call_id.is_empty() {
                tool_map.insert(call_id.to_string(), name.to_string());
            }
            if !call_id.is_empty() {
                let command = command_from_tool_args(item.get("arguments"));
                if !command.is_empty() {
                    cmd_map.insert(call_id.to_string(), command);
                }
            }
        }
        if let Some(Value::Array(blocks)) = item.get("content") {
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    if !name.is_empty() && !id.is_empty() {
                        tool_map.insert(id.to_string(), name.to_string());
                    }
                    if !id.is_empty() {
                        let command = command_from_tool_args(block.get("input"));
                        if !command.is_empty() {
                            cmd_map.insert(id.to_string(), command);
                        }
                    }
                }
            }
        }
    }
    (tool_map, cmd_map)
}

fn compress_tool_text(
    text: &str,
    command: &str,
    tool_name: &str,
    cfg: &RtkConfig,
) -> CompressResult {
    if !command.is_empty() {
        compress_text_detailed(text, command, cfg)
    } else if !tool_name.is_empty() {
        compress_text_with_tool(text, tool_name, cfg)
    } else {
        compress_text_detailed(text, "", cfg)
    }
}

struct LeafCtx<'a> {
    command: &'a str,
    name: &'a str,
    cfg: &'a RtkConfig,
}

fn compress_leaf(
    container: &Value,
    key: &str,
    ctx: &LeafCtx<'_>,
    changed: &mut bool,
    stats: &mut CategoryCounts,
) -> Value {
    if let Some(Value::String(text)) = container.get(key)
        && text.len() > MIN_COMPRESS_SIZE
    {
        let result = compress_tool_text(text, ctx.command, ctx.name, ctx.cfg);
        if result.text != *text {
            // Go `compressTextIfChanged`: count only a leaf a
            // named filter actually shortened with savings.
            if result.saved_tokens > 0 && !result.matched_filter.is_empty() {
                stats
                    .entry(result.matched_filter.clone())
                    .or_default()
                    .add(result.saved_tokens);
            }
            *changed = true;
            return container.with(key, Value::from(result.text));
        }
    }
    container.clone()
}

fn compress_text_parts(
    container: &Value,
    key: &str,
    accepted: &[&str],
    ctx: &LeafCtx<'_>,
    changed: &mut bool,
    stats: &mut CategoryCounts,
) -> Value {
    let Some(Value::Array(parts)) = container.get(key) else {
        return container.clone();
    };
    let next: Vec<Value> = parts
        .iter()
        .map(|part| {
            let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
            if accepted.contains(&kind) {
                compress_leaf(part, "text", ctx, changed, stats)
            } else {
                part.clone()
            }
        })
        .collect();
    container.with(key, Value::Array(next))
}

/// Go `CompressMessagesWithConfig` over the translator
/// value tree: tool outputs in chat `messages[]` (else
/// Responses `input[]`), protected/error results skipped,
/// member order preserved (Go re-marshals sorted — the
/// upstream parsers do not observe the difference).
#[must_use]
#[allow(clippy::too_many_lines)] // Go messages walk, three shapes
pub fn compress_messages(body: &Value, cfg: &RtkConfig) -> MessagesOutcome {
    let untouched = |body: &Value| MessagesOutcome {
        body: body.clone(),
        changed: false,
        categories: CategoryCounts::new(),
        tokens_saved: 0,
        original_tokens: 0,
    };
    if !matches!(body, Value::Object(_)) {
        return untouched(body);
    }
    let (key, items) = match body.get("messages") {
        Some(Value::Array(items)) => ("messages", items.clone()),
        _ => match body.get("input") {
            Some(Value::Array(items)) => ("input", items.clone()),
            _ => return untouched(body),
        },
    };
    if items.is_empty() || items.iter().any(|item| !matches!(item, Value::Object(_))) {
        // Go unmarshals into []map: a non-object item fails
        // the whole decode and the body passes untouched.
        return untouched(body);
    }
    let (tool_map, cmd_map) = build_tool_call_map(&items);
    let resolve = |item: &Value, id_key: &str| -> (String, String) {
        let mut name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut command = String::new();
        if let Some(id) = item.get(id_key).and_then(Value::as_str) {
            if name.is_empty() {
                name = tool_map.get(id).cloned().unwrap_or_default();
            }
            command = cmd_map.get(id).cloned().unwrap_or_default();
        }
        (name, command)
    };
    let mut changed = false;
    let mut stats = CategoryCounts::new();
    let next_items: Vec<Value> = items
        .iter()
        .map(|msg| {
            if msg.get("type").and_then(Value::as_str) == Some("function_call_output") {
                let (name, command) = resolve(msg, "call_id");
                if is_error_tool_result(msg) || is_protected_tool(&name) {
                    return msg.clone();
                }
                let ctx = LeafCtx {
                    command: &command,
                    name: &name,
                    cfg,
                };
                let next = compress_leaf(msg, "output", &ctx, &mut changed, &mut stats);
                return compress_text_parts(
                    &next,
                    "output",
                    &["input_text", "text"],
                    &ctx,
                    &mut changed,
                    &mut stats,
                );
            }
            if msg.get("role").and_then(Value::as_str) == Some("tool") {
                let (name, command) = resolve(msg, "tool_call_id");
                if is_error_tool_result(msg) || is_protected_tool(&name) {
                    return msg.clone();
                }
                let ctx = LeafCtx {
                    command: &command,
                    name: &name,
                    cfg,
                };
                let next = compress_leaf(msg, "content", &ctx, &mut changed, &mut stats);
                return compress_text_parts(
                    &next,
                    "content",
                    &["text"],
                    &ctx,
                    &mut changed,
                    &mut stats,
                );
            }
            let Some(Value::Array(blocks)) = msg.get("content") else {
                return msg.clone();
            };
            let next_blocks: Vec<Value> = blocks
                .iter()
                .map(|block| {
                    if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                        return block.clone();
                    }
                    let (name, command) = resolve(block, "tool_use_id");
                    if is_error_tool_result(block) || is_protected_tool(&name) {
                        return block.clone();
                    }
                    let ctx = LeafCtx {
                        command: &command,
                        name: &name,
                        cfg,
                    };
                    let next = compress_leaf(block, "text", &ctx, &mut changed, &mut stats);
                    let next = compress_leaf(&next, "content", &ctx, &mut changed, &mut stats);
                    compress_text_parts(&next, "content", &["text"], &ctx, &mut changed, &mut stats)
                })
                .collect();
            msg.with("content", Value::Array(next_blocks))
        })
        .collect();
    if changed {
        let next = body.with(key, Value::Array(next_items));
        // Go `applyTokenSavers` whole-body estimator, floored.
        let original_tokens = i64::try_from(body.to_json_string().len() / 4).unwrap_or(i64::MAX);
        let compressed_tokens = i64::try_from(next.to_json_string().len() / 4).unwrap_or(i64::MAX);
        MessagesOutcome {
            body: next,
            changed: true,
            categories: stats,
            tokens_saved: (original_tokens - compressed_tokens).max(0),
            original_tokens,
        }
    } else {
        untouched(body)
    }
}

// ---------- dashboard handlers + stored settings ----------

fn bool_map(raw: Option<&Json>) -> Option<BTreeMap<String, bool>> {
    let Json::Object(map) = raw? else {
        return None;
    };
    Some(
        map.iter()
            .filter_map(|(k, v)| v.as_bool().map(|b| (k.clone(), b)))
            .collect(),
    )
}

/// Stored-settings RTK config (Go `TokenSaverConfig.
/// RTKConfig` over the settings snapshot): intensity from
/// the plugin level (`lite`/`full`/`ultra` =
/// minimal/standard/aggressive), the rest from raw
/// `rtk*` settings fields with Go's stored defaults.
#[must_use]
pub fn stored_config(raw: &Map<String, Json>, plugin_level: &str) -> RtkConfig {
    let raw_str = |key: &str| raw.get(key).and_then(Json::as_str).map(str::to_string);
    let raw_int = |key: &str| raw.get(key).and_then(Json::as_i64);
    RtkConfig {
        mode: raw_str("rtkMode").unwrap_or_else(|| "simple".to_string()),
        intensity: match plugin_level {
            "lite" => "minimal".to_string(),
            "ultra" => "aggressive".to_string(),
            _ => "standard".to_string(),
        },
        max_lines: raw_int("rtkMaxLines")
            .filter(|v| *v > 0)
            .unwrap_or(SMART_TRUNC_MIN),
        max_chars: raw_int("rtkMaxChars")
            .filter(|v| *v > 0)
            .unwrap_or(RAW_CAP as i64),
        deduplicate: raw
            .get("rtkDeduplicate")
            .and_then(Json::as_bool)
            .unwrap_or(true),
        categories: bool_map(raw.get("rtkCategories")),
        filters: bool_map(raw.get("rtkFilters")),
        raw_retention: raw_str("rtkRawRetention").unwrap_or_else(|| "never".to_string()),
    }
}

fn invalid_json() -> (u16, Json) {
    let outcome = crate::dashboard_writes::error(400, "invalid JSON");
    (outcome.status, outcome.body)
}

/// Go `HandleTestRTK` core: a request `config` replaces
/// the stored config wholesale (zero fields included);
/// otherwise the stored settings overlay the defaults
/// (mode/intensity/deduplicate/rawRetention overwritten,
/// maxLines/maxChars only when positive, categories/
/// filters only when present). The sample is answered,
/// never logged or stored.
#[must_use]
pub fn rtk_test(body: &str, raw: &Map<String, Json>, plugin_level: &str) -> (u16, Json) {
    #[derive(Deserialize)]
    struct Request {
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        config: Option<RtkConfig>,
    }
    if !matches!(serde_json::from_str::<Json>(body), Ok(Json::Object(_))) {
        return invalid_json();
    }
    let Ok(req) = serde_json::from_str::<Request>(body) else {
        return invalid_json();
    };
    let cfg = if let Some(cfg) = req.config {
        cfg
    } else {
        let stored = stored_config(raw, plugin_level);
        let mut cfg = default_config();
        cfg.mode = stored.mode;
        cfg.intensity = stored.intensity;
        cfg.max_lines = stored.max_lines;
        cfg.max_chars = stored.max_chars;
        cfg.deduplicate = stored.deduplicate;
        if stored.categories.is_some() {
            cfg.categories = stored.categories;
        }
        if stored.filters.is_some() {
            cfg.filters = stored.filters;
        }
        cfg.raw_retention = stored.raw_retention;
        cfg
    };
    let result = compress_text_detailed(req.text.as_deref().unwrap_or(""), "", &cfg);
    (200, result.to_json())
}

/// Go `HandleGetRTKFilters` core: catalog with the stored
/// categories/filters over the defaults.
#[must_use]
pub fn rtk_filters(raw: &Map<String, Json>, plugin_level: &str) -> (u16, Json) {
    let stored = stored_config(raw, plugin_level);
    let mut cfg = default_config();
    if stored.categories.is_some() {
        cfg.categories = stored.categories;
    }
    if stored.filters.is_some() {
        cfg.filters = stored.filters;
    }
    (200, filter_catalog(&cfg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_all_filters_sorted() {
        let catalog = filter_catalog(&default_config());
        let filters = catalog["filters"].as_array().expect("filters");
        assert_eq!(filters.len(), 68);
        assert!(filters.iter().all(|f| f["enabled"] == json!(true)));
        let priorities: Vec<i64> = filters
            .iter()
            .map(|f| f["priority"].as_i64().expect("priority"))
            .collect();
        assert!(priorities.windows(2).all(|w| w[0] >= w[1]));
    }

    #[test]
    fn git_status_command_lane_compresses() {
        let text = "On branch main\nChanges not staged for commit:\n  (use \"git add\" to update)\n\tmodified: src/app.ts\nnothing added to commit\n";
        let result = compress_text_detailed(text, "git status", &default_config());
        assert_eq!(result.matched_filter, "git-status");
        assert_eq!(
            result.text,
            "On branch main\nChanges not staged for commit:\n\tmodified: src/app.ts"
        );
    }

    fn tool_body(command: &str, content: &str) -> Value {
        Value::parse(&format!(
            r#"{{"messages":[{{"role":"assistant","tool_calls":[{{"id":"call_1","type":"function","function":{{"name":"bash","arguments":"{{\"command\":\"{command}\"}}"}}}}]}},{{"role":"tool","tool_call_id":"call_1","content":{}}}]}}"#,
            serde_json::to_string(content).unwrap()
        ))
        .expect("body")
    }

    /// Go `TestCompressMessagesWithConfig_PerFilterStats`
    /// recorded case: git-branch entry, one output, positive
    /// savings; whole-body saved estimator positive.
    #[test]
    fn category_stats_per_filter_recorded() {
        let content = format!(
            "  main\n* feature/rtk\n  release\n{}",
            "noise line\n".repeat(200)
        );
        let outcome = compress_messages(&tool_body("git branch", &content), &default_config());
        assert!(outcome.changed);
        let entry = outcome.categories["git-branch"];
        assert_eq!(entry.count, 1);
        assert_eq!(entry.compressed_outputs, 1);
        assert!(entry.tokens_saved > 0);
        assert!(outcome.tokens_saved > 0);
        assert!(outcome.original_tokens > outcome.tokens_saved);
        // Serialized counts shape is Go's.
        let raw = serde_json::to_value(&outcome.categories).unwrap();
        assert_eq!(raw["git-branch"]["count"], json!(1));
        assert!(raw["git-branch"]["tokensSaved"].as_i64().unwrap() > 0);
        assert_eq!(raw["git-branch"]["compressedOutputs"], json!(1));
    }

    #[test]
    fn category_stats_empty_when_unchanged() {
        let body = tool_body("git branch", &"hello world\n".repeat(100));
        let outcome = compress_messages(&body, &default_config());
        if !outcome.changed {
            assert!(outcome.categories.is_empty());
            assert_eq!(outcome.tokens_saved, 0);
            assert_eq!(outcome.body, body);
        }
        // Small leaf never compresses, never counts.
        let small = compress_messages(
            &tool_body("git status", "On branch main\n"),
            &default_config(),
        );
        assert!(!small.changed && small.categories.is_empty() && small.tokens_saved == 0);
    }

    /// Deterministic line-soup fuzz (240 cases): stats only
    /// ever count shortened leaves with savings, saved is
    /// never negative, unchanged body carries no stats.
    #[test]
    fn category_stats_fuzz_invariants() {
        let mut state = 0x2026_1224_u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize
        };
        let fragments = [
            "On branch main",
            "Changes not staged for commit:",
            "\tmodified: src/app.ts",
            "noise line",
            "PASS src/a.test.ts",
            "error TS2304: cannot find name",
            "  main",
            "* feature/x",
            "CONTAINER ID   IMAGE   COMMAND",
            "abc1234 fix thing",
        ];
        let commands = ["git status", "git branch", "npm test", "docker ps", ""];
        for _ in 0..240 {
            let lines = 40 + next() % 200;
            let mut content = String::new();
            for _ in 0..lines {
                content.push_str(fragments[next() % fragments.len()]);
                content.push('\n');
            }
            let body = tool_body(commands[next() % commands.len()], &content);
            let outcome = compress_messages(&body, &default_config());
            assert!(outcome.tokens_saved >= 0);
            if !outcome.changed {
                assert!(outcome.categories.is_empty());
                assert_eq!(outcome.tokens_saved, 0);
                assert_eq!(outcome.body, body);
            }
            for (filter, count) in &outcome.categories {
                assert_ne!(filter, "");
                assert!(count.count >= 1 && count.compressed_outputs == count.count);
                assert!(count.tokens_saved > 0);
            }
        }
    }

    #[test]
    fn defaults_leave_general_text_untouched() {
        let mut text = String::new();
        for i in 0..100 {
            use std::fmt::Write as _;
            let _ = writeln!(text, "hello world {i}");
        }
        let result = compress_text_detailed(&text, "", &default_config());
        assert_eq!(result.text, text); // unchanged keeps trailing newline (Go)
        assert_eq!(result.matched_filter, "");
    }
}
