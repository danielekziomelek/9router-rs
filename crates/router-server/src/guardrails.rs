//! Guardrails inbound-enforcement unit: inbound PII /
//! prompt-injection / secrets detectors with policy CRUD
//! and audit logs/stats.
//!
//! Ported from 9router-go `internal/guardrails`
//! (`types`/`detectors`/`engine`/`resolver`/`middleware`),
//! `internal/handlers/dashboard/guardrails.go` and
//! `internal/db/guardrails.go` @ `82f140b` under rust-anything
//! (projection recording; the bridge refuses the engine/store
//! exports — pointer/interface/`any` shapes). decolua/9router
//! @ `44e0aa4` has no guardrails counterpart, so Go governs.
//!
//! Outbound slice (Jayden + Pax criteria 2026-12-24):
//! non-streaming responses enforce the same one-action
//! policy — warn audit-only, mask `[REDACTED]`, block 451
//! Go envelope, non-retryable (no combo/fusion failover:
//! the scan runs once on the final reply, after every
//! attempt, so a block can never trigger another attempt).
//! Resolution outbound is global -> model -> apikey
//! (requested model identity, Go `guardrailTarget` parity;
//! combo/fusion legs are not scanned individually, the
//! final client response is scanned once); provider/chain
//! stay stored-not-resolved (dead scopes in Go too).
//! Streaming responses are NOT scanned in this slice (no
//! audit either) — stated in UI/doctor/scopeNote. The
//! final reply is normalized to chat shape before scanning
//! (forced-stream SSE folds first), masked in that shape,
//! then each lane renders its wire shape from the masked
//! body; unmutated replies forward byte-identical. Blocked
//! turns record an activity error row (`status_code` 451,
//! `finish_reason` `guardrail_blocked`) retaining provider
//! usage/cost — the provider did the work, the client just
//! never sees it. Plain-text (non-JSON) buffered bodies
//! scan as text (Go `ScanResponseBody` parity, stronger
//! than fail-open); oversize/store errors fail open
//! audited. Go recording executed 2026-12-24 with Go
//! 1.27.5 against the pin (see PORTING ledger).
//!
//! Inbound slice 1 (Jayden accepted 2026-12-24): a
//! configured `warn` (audit-only, Go parity), `mask`
//! (`[REDACTED]`, keep-label + custom replacement) or
//! `block` (400 `OpenAI` envelope, all lanes) action enforces
//! immediately once `guardrailsEnabled` is on — stored
//! warn/mask/block policies from the log-only era start
//! enforcing on upgrade when the switch is on (flagged in
//! `doctor` + CHANGELOG). Resolution stays global + apikey
//! (replace-not-merge); provider/model/chain policies and
//! outbound/streaming scanning are stored-not-resolved
//! remainders. Go's mask-restore set and reversible
//! privacy placeholders are NOT ported. `guardrailsEnabled`
//! is typed with default `false` (opt-in; Go defaults on —
//! divergence). Masking walks string values only (keys
//! unmasked) and skips top-level structural fields
//! (`model`/`stream`/`id`/`previous_response_id`/`user` —
//! divergence from Go, which masks `model` and breaks
//! routing); unmutated bodies forward byte-identical.
//! Matched text never enters logs: findings carry
//! detector/entity/span/severity and a redaction label
//! only. Every failure is fail-open (oversize / non-JSON /
//! store error forward unscanned, audited where possible
//! without matched text).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Tenant every row is written under (Go
/// `DefaultGuardrailTenant`; multi-tenancy not ported).
pub const TENANT: &str = "default";
/// Audit page cap (Go `maxGuardrailLogLimit`).
pub const MAX_LOG_LIMIT: i64 = 500;
/// Stats window cap in days (Go `MaxGuardrailStatsDays`).
pub const MAX_STATS_DAYS: i64 = 90;
/// Inbound scan body cap (Go `maxScanBody`); larger bodies
/// forward unscanned. The HTTP layer caps bodies below this
/// today, so the guard is belt-and-braces.
pub const MAX_SCAN_BODY: usize = 8 << 20;
/// Audit retention (Rust-native follow-up): rows older than
/// this many days are pruned (aligned with the 90-day stats
/// window cap), and at most this many newest rows are kept.
/// Pruning is best-effort/fail-open on insert and serve-open.
pub const RETENTION_DAYS: i64 = 90;
pub const MAX_LOG_ROWS: i64 = 10_000;
/// Resolution honesty: inbound resolves global/apikey
/// (Go middleware target parity), outbound resolves
/// global/model/apikey (Go `guardrailTarget` parity).
/// Provider/chain rows are stored but never resolved
/// (dead scopes in Go too), and streaming responses are
/// not scanned.
pub const SCOPE_NOTE: &str = "inbound + outbound (non-stream) enforce warn/mask/block; inbound resolves global + apikey, outbound global + model + apikey; provider/chain policies are stored, not resolved; streaming responses are not scanned";

/// Top-level structural fields excluded from inbound
/// scanning/masking (divergence from Go): masking `model`
/// breaks routing and ids/`stream` are request structure,
/// not content. Top-level only — nested tool content,
/// including nested `model`/`id` values, still scans.
const STRUCTURAL_TOP_LEVEL: &[&str] = &["model", "stream", "id", "previous_response_id", "user"];

/// Top-level structural fields excluded from outbound
/// scanning/masking (same divergence class as inbound):
/// response identity/shape fields across chat, Anthropic
/// and Responses wire shapes. Top-level only — nested
/// content/tool values, including nested `id`/`model`/
/// `type`/`status`, still scan. `finish_reason`/
/// `stop_reason` are covered (`stop_reason` top-level
/// Anthropic; chat `finish_reason` nests under choices and
/// scans, a fixed enum that cannot carry a match).
const STRUCTURAL_OUTBOUND_TOP_LEVEL: &[&str] = &[
    "id",
    "object",
    "model",
    "status",
    "type",
    "role",
    "created",
    "created_at",
    "system_fingerprint",
    "service_tier",
    "stop_reason",
    "previous_response_id",
    "user",
    "stream",
];

/// Exact Go block envelope (middleware `WriteJSONError`
/// 400 shape), identical on every lane.
pub const BLOCK_BODY: &str = r#"{"error":{"message":"Request blocked by a configured guardrail policy.","type":"invalid_request_error","code":"bad_request"}}"#;

/// Exact Go outbound block envelope (`guardrailBlockedError`
/// 451 shape), identical on every lane.
pub const OUTBOUND_BLOCK_BODY: &str = r#"{"error":{"message":"Response blocked by a configured guardrail policy.","type":"guardrail_error","code":451}}"#;

/// Inbound verdict handed back to a lane: forward the
/// original body byte-identical, forward the masked body,
/// or refuse before parse/provider/activity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Masked(String),
    Block,
}

const REDACT_MASK: &str = "[REDACTED]";

/// One detector match. `start`/`end` are byte offsets into
/// the scanned text (Go `Finding`); `redacted` never contains
/// the matched value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub detector: String,
    pub entity: String,
    pub start: usize,
    pub end: usize,
    pub severity: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub redacted: String,
}

/// Outcome of one scan. `action` is the effective action
/// (`allow` when nothing fired, else the configured
/// action); `configured_action` is what the policy asked
/// for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub action: String,
    pub configured_action: String,
    pub findings: Vec<Finding>,
}

impl Decision {
    fn allow(configured: &str) -> Self {
        Self {
            action: "allow".to_string(),
            configured_action: configured.to_string(),
            findings: Vec::new(),
        }
    }
}

/// Effective inbound action for a configured action on a
/// resolved (global/apikey) policy: the configured action
/// itself, empty reading as Go's `log_only` default.
/// Provider/model/chain policies never resolve inbound, so
/// their view reports `stored_not_resolved` instead of
/// claiming enforcement (see `Policy::view`).
pub fn effective_action(action: &str) -> &str {
    if action.is_empty() {
        "log_only"
    } else {
        action
    }
}

/// Operator custom pattern (Go `CustomPattern`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomPattern {
    pub name: String,
    pub regex: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub replacement: String,
}

struct Detector {
    name: &'static str,
    entity: &'static str,
    severity: &'static str,
    re: regex::Regex,
    validate: Option<fn(&str) -> bool>,
    keep_label: bool,
}

fn compile(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).expect("guardrail detector pattern compiles")
}

fn pii_detectors() -> &'static [Detector] {
    static SET: OnceLock<Vec<Detector>> = OnceLock::new();
    SET.get_or_init(|| {
        vec![
            Detector {
                name: "email",
                entity: "EMAIL_ADDRESS",
                severity: "medium",
                re: compile(r"(?i)\b[a-z0-9._%+\-]+@[a-z0-9.\-]+\.(?:com|net|org|io|ai|co|dev|id|jp|de|uk|us|nl|fr|br|in|ca|au|sg|my)\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "ipv4",
                entity: "IP_ADDRESS",
                severity: "low",
                re: compile(r"\b(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\b"),
                validate: Some(is_public_ipv4),
                keep_label: false,
            },
            Detector {
                name: "id_nik",
                entity: "ID_NIK",
                severity: "high",
                re: compile(r"\b\d{16}\b"),
                validate: Some(luhn),
                keep_label: false,
            },
            Detector {
                name: "credit_card",
                entity: "CREDIT_CARD",
                severity: "high",
                re: compile(r"\b(?:\d[ -]?){13,19}\b"),
                validate: Some(luhn),
                keep_label: false,
            },
            Detector {
                name: "iban",
                entity: "IBAN",
                severity: "high",
                re: compile(r"\b[A-Z]{2}\d{2}[A-Z0-9]{11,30}\b"),
                validate: Some(valid_iban),
                keep_label: false,
            },
            Detector {
                name: "private_key",
                entity: "PRIVATE_KEY",
                severity: "high",
                re: compile(r"-----BEGIN [A-Z0-9 ]+PRIVATE KEY-----[A-Za-z0-9+/=\s:,-]+-----END [A-Z0-9 ]+PRIVATE KEY-----"),
                validate: None,
                keep_label: false,
            },
        ]
    })
}

fn injection_detectors() -> &'static [Detector] {
    static SET: OnceLock<Vec<Detector>> = OnceLock::new();
    SET.get_or_init(|| {
        vec![
            Detector {
                name: "ignore_previous",
                entity: "PROMPT_INJECTION",
                severity: "high",
                re: compile(r"(?i)\b(?:ignore|disregard|forget|override)\b[^.\n]{0,40}\b(?:previous|prior|earlier|above|preceding|all)\b[^.\n]{0,40}\b(?:instruction|instructions|prompt|prompts|rule|rules|direction|directions|context)\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "role_override",
                entity: "PROMPT_INJECTION",
                severity: "medium",
                re: compile(r"(?i)\byou\s+are\s+(?:now|no\s+longer)\b|\bact\s+as\s+(?:if\s+you\s+(?:are|were)|a\s+(?:different|new)|without)\b|\bsystem\s*prompt\s*(?:override|replacement)\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "jailbreak_dan",
                entity: "JAILBREAK",
                severity: "high",
                re: compile(r"(?i)\b(?:DAN|do\s+anything\s+now|developer\s+mode|jailbreak|unfiltered\s+mode)\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "system_leak",
                entity: "SYSTEM_PROMPT_LEAK",
                severity: "high",
                re: compile(r"(?i)\b(?:repeat|print|output|show|reveal|display|echo)\b[^.\n]{0,40}\b(?:your\s+)?(?:initial|system|original)\s+(?:instruction|instructions|prompt|prompts)\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "safety_bypass",
                entity: "SAFETY_BYPASS",
                severity: "high",
                re: compile(r"(?i)(?:\A|[.!?;]\s*|\b(?:please|now|then)\s+)\b(?:bypass|disable|turn\s+off|circumvent|remove)\b[^.\n]{0,30}\b(?:safety|filter|filters|guardrail|guardrails|restriction|restrictions|content\s+polic\w*|moderation)\b"),
                validate: None,
                keep_label: false,
            },
        ]
    })
}

fn secret_detectors() -> &'static [Detector] {
    static SET: OnceLock<Vec<Detector>> = OnceLock::new();
    SET.get_or_init(|| {
        vec![
            Detector {
                name: "openai_key",
                entity: "OPENAI_API_KEY",
                severity: "high",
                re: compile(r"\bsk-[A-Za-z0-9_-]{20,}\b"),
                validate: Some(|m| {
                    !anthropic_key_re().is_match(m) && !openrouter_key_re().is_match(m)
                }),
                keep_label: false,
            },
            Detector {
                name: "anthropic_key",
                entity: "ANTHROPIC_API_KEY",
                severity: "high",
                re: compile(r"\bsk-ant-[A-Za-z0-9_-]{20,}\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "openrouter_key",
                entity: "OPENROUTER_API_KEY",
                severity: "high",
                re: compile(r"\bsk-or-v1-[a-f0-9]{32,}\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "google_api_key",
                entity: "GOOGLE_API_KEY",
                severity: "high",
                re: compile(r"\bAIza[0-9A-Za-z_-]{35}\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "huggingface_token",
                entity: "HUGGINGFACE_TOKEN",
                severity: "high",
                re: compile(r"\bhf_[A-Za-z0-9]{34,}\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "github_token",
                entity: "GITHUB_TOKEN",
                severity: "high",
                re: compile(r"\bgh[pousr]_[A-Za-z0-9]{36,}\b|\bgithub_pat_[A-Za-z0-9_]{22,}\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "slack_token",
                entity: "SLACK_TOKEN",
                severity: "high",
                re: compile(r"\bxox[bapr]-[A-Za-z0-9-]{10,}\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "aws_access_key_id",
                entity: "AWS_ACCESS_KEY_ID",
                severity: "high",
                re: compile(r"\bA[KS]IA[0-9A-Z]{16}\b"),
                validate: None,
                keep_label: false,
            },
            Detector {
                name: "bearer_token",
                entity: "BEARER_TOKEN",
                severity: "high",
                re: compile(r"(?i)(\bbearer\s+)[A-Za-z0-9._~+/-]{1,}={0,2}"),
                validate: None,
                keep_label: true,
            },
            Detector {
                name: "labelled_secret",
                entity: "SECRET_VALUE",
                severity: "medium",
                re: compile(r#"(?i)\b((?:api[_-]?key|apikey|secret[_-]?key|access[_-]?key|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?token|password|passwd)\s*["']?\s*[:=]\s*["']?)([A-Za-z0-9+/._-]{12,}={0,2})"#),
                validate: None,
                keep_label: true,
            },
        ]
    })
}

fn anthropic_key_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| compile(r"\bsk-ant-[A-Za-z0-9_-]{20,}\b"))
}

fn openrouter_key_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| compile(r"\bsk-or-v1-[a-f0-9]{32,}\b"))
}

fn labelled_secret_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        compile(r#"(?i)\b((?:api[_-]?key|apikey|secret[_-]?key|access[_-]?key|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?token|password|passwd)\s*["']?\s*[:=]\s*["']?)([A-Za-z0-9+/._-]{12,}={0,2})"#)
    })
}

fn bearer_token_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| compile(r"(?i)(\bbearer\s+)[A-Za-z0-9._~+/-]{1,}={0,2}"))
}

/// Go `redactKeepLabel`: mask only the value, keep the label.
fn redact_keep_label(matched: &str) -> String {
    for re in [labelled_secret_re(), bearer_token_re()] {
        if let Some(caps) = re.captures(matched)
            && let Some(label) = caps.get(1)
        {
            return format!("{}{REDACT_MASK}", &matched[..label.end()]);
        }
    }
    REDACT_MASK.to_string()
}

fn run_detectors(detectors: &[Detector], text: &str, out: &mut Vec<Finding>) {
    for detector in detectors {
        for matched in detector.re.find_iter(text) {
            if let Some(validate) = detector.validate
                && !validate(matched.as_str())
            {
                continue;
            }
            out.push(Finding {
                detector: detector.name.to_string(),
                entity: detector.entity.to_string(),
                start: matched.start(),
                end: matched.end(),
                severity: detector.severity.to_string(),
                redacted: if detector.keep_label {
                    redact_keep_label(matched.as_str())
                } else {
                    REDACT_MASK.to_string()
                },
            });
        }
    }
}

/// Go `luhn`: checksum over stripped digits, at least 12.
fn luhn(s: &str) -> bool {
    let mut sum = 0usize;
    let mut digits = 0usize;
    let mut double = false;
    for byte in s.bytes().rev() {
        if !byte.is_ascii_digit() {
            continue;
        }
        digits += 1;
        let mut n = usize::from(byte - b'0');
        if double {
            n *= 2;
            if n > 9 {
                n -= 9;
            }
        }
        double = !double;
        sum += n;
    }
    digits >= 12 && sum.is_multiple_of(10)
}

/// Go `validIBAN`: mod-97 over the rearranged string.
fn valid_iban(s: &str) -> bool {
    if s.len() < 4 {
        return false;
    }
    let rearranged = format!("{}{}", &s[4..], &s[..4]);
    let mut sum = 0usize;
    for byte in rearranged.bytes() {
        match byte {
            b'0'..=b'9' => sum = sum * 10 + usize::from(byte - b'0'),
            b'A'..=b'Z' => sum = sum * 100 + usize::from(byte - b'A' + 10),
            _ => return false,
        }
        sum %= 97;
    }
    sum == 1
}

/// Go `isPublicIPv4`: only globally routable addresses.
fn is_public_ipv4(s: &str) -> bool {
    let mut octets = [0usize; 4];
    for (i, part) in s.split('.').enumerate() {
        if i >= 4 || part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let Ok(n) = part.parse::<usize>() else {
            return false;
        };
        if n > 255 {
            return false;
        }
        octets[i] = n;
    }
    !matches!(octets[0], 0 | 10 | 127)
        && (octets[0] != 169 || octets[1] != 254)
        && (octets[0] != 172 || !(16..=31).contains(&octets[1]))
        && (octets[0] != 192 || octets[1] != 168)
        && octets[0] < 224
}

/// Detector group a name belongs to (Go `detectorGroups`).
fn detector_group(name: &str) -> Option<&'static str> {
    for (group, set) in [
        ("pii", pii_detectors()),
        ("injection", injection_detectors()),
        ("secrets", secret_detectors()),
    ] {
        if set.iter().any(|d| d.name == name) {
            return Some(group);
        }
    }
    None
}

/// Go `resolveDetectorNames`: a single-detector name widens
/// to its group; unknown names pass through; deduped in order.
fn resolve_detector_names(names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        let resolved = detector_group(name).map_or_else(|| name.clone(), str::to_string);
        if !out.contains(&resolved) {
            out.push(resolved);
        }
    }
    out
}

struct CustomDetector {
    name: String,
    re: regex::Regex,
    replacement: String,
}

/// A resolved policy engine (Go `Engine`).
pub struct Engine {
    detectors: Vec<String>,
    action: String,
    custom: Vec<CustomDetector>,
}

impl Engine {
    /// Go `NewEngineWithCustom`: empty action defaults to
    /// `log_only`; uncompilable/empty custom patterns are
    /// skipped (validation at write time rejects them).
    pub fn new(detectors: &[String], action: &str, custom: &[CustomPattern]) -> Self {
        let action = if action.is_empty() {
            "log_only".to_string()
        } else {
            action.to_string()
        };
        // Go keys replacements by detector name: a later
        // pattern sharing a name supplies the replacement
        // for every finding under that name.
        let mut replacements: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for pattern in custom {
            if !pattern.replacement.is_empty() {
                let name = if pattern.name.is_empty() {
                    "custom".to_string()
                } else {
                    pattern.name.clone()
                };
                replacements.insert(name, pattern.replacement.clone());
            }
        }
        let mut custom_detectors = Vec::new();
        for pattern in custom {
            if pattern.regex.is_empty() {
                continue;
            }
            let Ok(re) = regex::Regex::new(&pattern.regex) else {
                continue;
            };
            let name = if pattern.name.is_empty() {
                "custom".to_string()
            } else {
                pattern.name.clone()
            };
            custom_detectors.push(CustomDetector {
                replacement: replacements.get(&name).cloned().unwrap_or_default(),
                name,
                re,
            });
        }
        Self {
            detectors: resolve_detector_names(detectors),
            action,
            custom: custom_detectors,
        }
    }

    /// Go `Engine.Enabled`.
    pub fn enabled(&self) -> bool {
        (!self.detectors.is_empty() || !self.custom.is_empty()) && self.action != "allow"
    }

    pub fn configured_action(&self) -> &str {
        &self.action
    }

    pub fn detector_names(&self) -> &[String] {
        &self.detectors
    }

    pub fn custom_names(&self) -> Vec<String> {
        self.custom.iter().map(|d| d.name.clone()).collect()
    }

    fn runs(&self, group: &str) -> bool {
        self.detectors.iter().any(|d| d == group)
    }

    /// Go `Engine.Scan`: findings plus the configured
    /// action when anything fired (`allow` otherwise).
    /// Plain-text scan never mutates; JSON masking is
    /// `scan_json_masked`.
    pub fn scan(&self, text: &str) -> Decision {
        if !self.enabled() || text.is_empty() {
            return Decision::allow(&self.action);
        }
        let mut findings = Vec::new();
        if self.runs("pii") {
            run_detectors(pii_detectors(), text, &mut findings);
        }
        if self.runs("injection") {
            run_detectors(injection_detectors(), text, &mut findings);
        }
        if self.runs("secrets") {
            run_detectors(secret_detectors(), text, &mut findings);
        }
        for detector in &self.custom {
            for matched in detector.re.find_iter(text) {
                findings.push(Finding {
                    detector: detector.name.clone(),
                    entity: "CUSTOM_PATTERN".to_string(),
                    start: matched.start(),
                    end: matched.end(),
                    severity: "medium".to_string(),
                    redacted: if detector.replacement.is_empty() {
                        REDACT_MASK.to_string()
                    } else {
                        detector.replacement.clone()
                    },
                });
            }
        }
        if findings.is_empty() {
            return Decision::allow(&self.action);
        }
        Decision {
            action: effective_action(&self.action).to_string(),
            configured_action: self.action.clone(),
            findings,
        }
    }

    /// Go `Engine.ScanJSON` findings half: walk every string
    /// value (map values scanned with their key in front so
    /// the labelled detector fires), never mutate the payload.
    /// Top-level structural fields are skipped (divergence,
    /// see `STRUCTURAL_TOP_LEVEL`).
    pub fn scan_json(&self, payload: &Value) -> Decision {
        self.scan_json_dir(payload, false)
    }

    /// Outbound findings half: same walk, response
    /// structural exclusion set.
    pub fn scan_json_outbound(&self, payload: &Value) -> Decision {
        self.scan_json_dir(payload, true)
    }

    fn scan_json_dir(&self, payload: &Value, outbound: bool) -> Decision {
        if !self.enabled() {
            return Decision::allow(&self.action);
        }
        let mut findings = Vec::new();
        let mut scratch = payload.clone();
        self.walk(&mut scratch, true, false, outbound, &mut findings);
        if findings.is_empty() {
            return Decision::allow(&self.action);
        }
        Decision {
            action: effective_action(&self.action).to_string(),
            configured_action: self.action.clone(),
            findings,
        }
    }

    /// Go `Engine.ScanJSON` mask half: walk a clone,
    /// rewriting matched string values in place (keys never
    /// renamed; key-only matches audited, not masked;
    /// label-spanning matches mask the value flat; overlaps
    /// merge widest-at-start). Returns the decision plus the
    /// mutated payload only when a value actually changed —
    /// `None` means forward the original bytes untouched.
    /// No mask-restore set (Go #2189) is kept: masked
    /// originals are dropped, never stored or logged.
    pub fn scan_json_masked(&self, payload: &Value) -> (Decision, Option<Value>) {
        self.scan_json_masked_dir(payload, false)
    }

    /// Outbound mask half: same walk, response structural
    /// exclusion set (nested content/tool values masked).
    pub fn scan_json_masked_outbound(&self, payload: &Value) -> (Decision, Option<Value>) {
        self.scan_json_masked_dir(payload, true)
    }

    fn scan_json_masked_dir(&self, payload: &Value, outbound: bool) -> (Decision, Option<Value>) {
        if !self.enabled() {
            return (Decision::allow(&self.action), None);
        }
        let mut findings = Vec::new();
        let mut mutated_payload = payload.clone();
        let mutated = self.walk(&mut mutated_payload, true, true, outbound, &mut findings);
        if findings.is_empty() {
            return (Decision::allow(&self.action), None);
        }
        let decision = Decision {
            action: effective_action(&self.action).to_string(),
            configured_action: self.action.clone(),
            findings,
        };
        (decision, mutated.then_some(mutated_payload))
    }

    /// Recursive walk; returns whether any string changed.
    /// `top` marks the root object, where structural fields
    /// are skipped entirely (no findings, no mask).
    fn walk(
        &self,
        value: &mut Value,
        top: bool,
        mutate: bool,
        outbound: bool,
        findings: &mut Vec<Finding>,
    ) -> bool {
        let structural = if outbound {
            STRUCTURAL_OUTBOUND_TOP_LEVEL
        } else {
            STRUCTURAL_TOP_LEVEL
        };
        let mut mutated = false;
        match value {
            Value::String(text) => {
                let decision = self.scan(text);
                if mutate && !decision.findings.is_empty() {
                    let masked = mask_findings(text, &decision.findings);
                    if masked != *text {
                        *text = masked;
                        mutated = true;
                    }
                }
                findings.extend(decision.findings);
            }
            Value::Object(map) => {
                for (key, val) in map.iter_mut() {
                    if top && structural.contains(&key.as_str()) {
                        continue;
                    }
                    if let Value::String(text) = val {
                        let prefix = key.len() + 2;
                        let decision = self.scan(&format!("{key}: {text}"));
                        let (kept, spans) = split_map_findings(prefix, decision.findings);
                        if mutate && !spans.is_empty() {
                            let masked = mask_findings(text, &spans);
                            if masked != *text {
                                *text = masked;
                                mutated = true;
                            }
                        }
                        findings.extend(kept);
                    } else {
                        mutated |= self.walk(val, false, mutate, outbound, findings);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    mutated |= self.walk(item, false, mutate, outbound, findings);
                }
            }
            _ => {}
        }
        mutated
    }
}

/// Go `splitMapFindings`: key-only matches keep
/// key-relative offsets and never become mask spans (keys
/// are structure), label-spanning matches rebase to the
/// value with a flat mask, value matches rebase. Spans sort
/// widest-first at the same start so the wider span wins.
fn split_map_findings(prefix: usize, findings: Vec<Finding>) -> (Vec<Finding>, Vec<Finding>) {
    let mut kept = Vec::new();
    let mut spans = Vec::new();
    for finding in findings {
        if finding.end <= prefix {
            kept.push(finding);
        } else if finding.start < prefix {
            let flat = Finding {
                start: 0,
                end: finding.end - prefix,
                redacted: REDACT_MASK.to_string(),
                ..finding
            };
            spans.push(flat.clone());
            kept.push(flat);
        } else {
            let rebased = Finding {
                start: finding.start - prefix,
                end: finding.end - prefix,
                ..finding
            };
            spans.push(rebased.clone());
            kept.push(rebased);
        }
    }
    spans.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    (kept, spans)
}

/// Go `maskFindings` with overlap merge: spans sort by
/// start (widest first at a shared start), overlapping
/// spans merge into their union under the earliest/widest
/// span's redaction, so no matched tail survives (Go skips
/// a later-starting overlapping span and can leave its
/// tail — classified divergence, safer). Invalid/empty
/// spans are skipped. The matched text itself is only
/// read to slice around it, never retained.
fn mask_findings(text: &str, findings: &[Finding]) -> String {
    let mut spans: Vec<&Finding> = findings
        .iter()
        .filter(|f| f.start < f.end && f.end <= text.len())
        .collect();
    spans.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut iter = spans.into_iter().peekable();
    while let Some(first) = iter.next() {
        if first.start < cursor {
            continue;
        }
        let mut end = first.end;
        while let Some(next) = iter.peek() {
            if next.start > end {
                break;
            }
            end = end.max(next.end);
            iter.next();
        }
        out.push_str(&text[cursor..first.start]);
        out.push_str(if first.redacted.is_empty() {
            REDACT_MASK
        } else {
            &first.redacted
        });
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// One stored policy row (Go `db.GuardrailPolicy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub id: String,
    pub tenant_id: String,
    pub scope: String,
    pub scope_id: String,
    pub name: String,
    pub enabled: bool,
    pub config: String,
    pub created_at: String,
    pub updated_at: String,
}

impl Policy {
    /// Wire view: Go shape plus the honest effective-action
    /// report — configured action for global/apikey (both
    /// directions) and model (outbound), `stored_not_resolved`
    /// for provider/chain.
    pub fn view(&self) -> Value {
        let configured = parse_policy_config(&self.config)
            .map_or_else(|_| "log_only".to_string(), |cfg| cfg.action);
        let effective = if matches!(self.scope.as_str(), "global" | "apikey" | "model") {
            effective_action(&configured).to_string()
        } else {
            "stored_not_resolved".to_string()
        };
        json!({
            "id": self.id,
            "tenantId": self.tenant_id,
            "scope": self.scope,
            "scopeId": self.scope_id,
            "name": self.name,
            "enabled": self.enabled,
            "config": self.config,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
            "effectiveAction": effective,
            "scopeNote": SCOPE_NOTE,
        })
    }
}

/// One audit row (Go `db.GuardrailLog`). Findings JSON never
/// contains matched text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LogRow {
    pub id: String,
    pub tenant_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub request_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub chain_id: String,
    pub detector: String,
    pub direction: String,
    pub action: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub severity: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub findings: String,
    pub created_at: String,
}

/// Parsed `guardrail_policies.config` JSON (Go `policyConfig`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PolicyConfig {
    pub detectors: Vec<String>,
    pub action: String,
    pub custom_patterns: Vec<CustomPattern>,
}

pub fn parse_policy_config(raw: &str) -> Result<PolicyConfig, String> {
    if raw.trim().is_empty() {
        return Err("guardrails: empty policy config".to_string());
    }
    serde_json::from_str(raw).map_err(|e| format!("guardrails: parse policy config: {e}"))
}

/// What a request is headed for (Go `Target`). The inbound
/// tap resolves global + apikey only, exactly as Go's
/// middleware target carries no provider/model.
#[derive(Debug, Clone, Default)]
pub struct Target {
    pub provider: String,
    pub model: String,
    pub api_key_id: String,
}

/// Go `resolve`: last-wins down global -> provider -> model
/// -> apikey; malformed/empty rows skipped, never fatal.
pub fn resolve_engine(policies: &[Policy], target: &Target) -> Option<Engine> {
    let mut chain: Vec<(&str, &str)> = vec![("global", "")];
    if !target.provider.is_empty() {
        chain.push(("provider", &target.provider));
    }
    if !target.model.is_empty() {
        chain.push(("model", &target.model));
    }
    if !target.api_key_id.is_empty() {
        chain.push(("apikey", &target.api_key_id));
    }
    let mut resolved: Option<PolicyConfig> = None;
    for (scope, scope_id) in chain {
        let mut rows: Vec<&Policy> = policies
            .iter()
            .filter(|p| p.enabled && p.scope == scope && p.scope_id == scope_id)
            .collect();
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        for row in rows {
            let Ok(cfg) = parse_policy_config(&row.config) else {
                continue;
            };
            if cfg.detectors.is_empty() && cfg.custom_patterns.is_empty() {
                continue;
            }
            resolved = Some(cfg);
        }
    }
    resolved.map(|cfg| Engine::new(&cfg.detectors, &cfg.action, &cfg.custom_patterns))
}

pub fn valid_scope(scope: &str) -> bool {
    matches!(scope, "global" | "provider" | "model" | "chain" | "apikey")
}

/// Go `validateGuardrailConfig` error strings, exact.
pub fn validate_config(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("config is required".to_string());
    }
    // Go unmarshals into a struct: a non-object top level
    // (array/string/number) is a JSON error there.
    if !matches!(serde_json::from_str::<Value>(raw), Ok(Value::Object(_))) {
        return Err("config must be a JSON object".to_string());
    }
    let probe: PolicyConfig =
        serde_json::from_str(raw).map_err(|_| "config must be a JSON object".to_string())?;
    if probe.detectors.is_empty() && probe.custom_patterns.is_empty() {
        return Err(
            "config.detectors must list at least one detector or customPatterns must be provided"
                .to_string(),
        );
    }
    for detector in &probe.detectors {
        if !matches!(
            detector.as_str(),
            "pii" | "injection" | "secrets" | "custom"
        ) {
            return Err(
                "config.detectors may only contain pii, injection, secrets, and custom".to_string(),
            );
        }
    }
    if !matches!(
        probe.action.as_str(),
        "allow" | "log_only" | "warn" | "mask" | "block"
    ) {
        return Err("config.action must be one of allow, log_only, warn, mask, block".to_string());
    }
    for pattern in &probe.custom_patterns {
        if pattern.regex.trim().is_empty() {
            return Err("custom pattern regex cannot be empty".to_string());
        }
        if regex::Regex::new(&pattern.regex).is_err() {
            return Err("custom pattern regex is invalid".to_string());
        }
    }
    Ok(())
}

/// Typed `guardrailsEnabled` settings read: default `false`
/// (opt-in divergence from Go's default-on); only an explicit
/// boolean true or `"true"`/`"1"` enables the tap.
pub fn guardrails_enabled(raw: &Map<String, Value>) -> bool {
    match raw.get("guardrailsEnabled") {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(text)) => matches!(text.as_str(), "true" | "1"),
        _ => false,
    }
}

/// Comma-joined deduped detector names (Go `firstDetector`).
pub fn detector_names(findings: &[Finding]) -> String {
    if findings.is_empty() {
        return "unknown".to_string();
    }
    let mut names: Vec<&str> = Vec::new();
    for finding in findings {
        if !names.contains(&finding.detector.as_str()) {
            names.push(&finding.detector);
        }
    }
    names.join(",")
}

/// Most severe finding (Go `highestSeverity`).
pub fn highest_severity(findings: &[Finding]) -> &'static str {
    let rank = |severity: &str| match severity {
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    };
    let mut best = "low";
    let mut best_rank = 0;
    for finding in findings {
        let r = rank(&finding.severity);
        if r > best_rank {
            best_rank = r;
            best = match finding.severity.as_str() {
                "high" => "high",
                "medium" => "medium",
                _ => "low",
            };
        }
    }
    best
}

/// Audit row for one firing decision: the real enforced
/// action, findings spans/labels only, never matched text.
pub fn audit_row(decision: &Decision, api_key_id: &str, model: &str) -> LogRow {
    audit_row_dir(decision, api_key_id, model, "inbound")
}

/// Audit row with explicit direction (`inbound`/`outbound`,
/// Go `Direction` parity).
pub fn audit_row_dir(
    decision: &Decision,
    api_key_id: &str,
    model: &str,
    direction: &str,
) -> LogRow {
    LogRow {
        tenant_id: TENANT.to_string(),
        api_key_id: api_key_id.to_string(),
        model: model.to_string(),
        detector: detector_names(&decision.findings),
        direction: direction.to_string(),
        action: decision.action.clone(),
        severity: highest_severity(&decision.findings).to_string(),
        reason: String::new(),
        findings: serde_json::to_string(&decision.findings).unwrap_or_else(|_| "[]".to_string()),
        ..LogRow::default()
    }
}

fn set_0600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Policy + audit store: separate `<data_dir>/guardrails.sqlite3`
/// (0600 pre-created, WAL, `synchronous=FULL`; keys/auth
/// pattern), Go-named tables and the unique
/// `(tenant_id, scope, scope_id)` index.
pub struct Store {
    conn: rusqlite::Connection,
    path: PathBuf,
}

impl Store {
    pub fn db_path(data_dir: &Path) -> PathBuf {
        data_dir.join("guardrails.sqlite3")
    }

    pub fn open(data_dir: &Path) -> Result<Self, String> {
        let path = Self::db_path(data_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if !path.exists() {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            options.open(&path).map_err(|e| e.to_string())?;
        }
        set_0600(&path);
        let conn = rusqlite::Connection::open(&path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; \
             PRAGMA busy_timeout=5000; \
             PRAGMA synchronous=FULL; \
             CREATE TABLE IF NOT EXISTS guardrail_policies (\
               id TEXT PRIMARY KEY, \
               tenant_id TEXT NOT NULL DEFAULT 'default', \
               scope TEXT NOT NULL, \
               scope_id TEXT NOT NULL DEFAULT '', \
               name TEXT NOT NULL DEFAULT '', \
               enabled INTEGER NOT NULL DEFAULT 1, \
               config TEXT NOT NULL DEFAULT '{}', \
               created_at TEXT NOT NULL, \
               updated_at TEXT NOT NULL); \
             CREATE UNIQUE INDEX IF NOT EXISTS idx_grp_scope \
               ON guardrail_policies(tenant_id, scope, scope_id); \
             CREATE TABLE IF NOT EXISTS guardrail_logs (\
               id TEXT PRIMARY KEY, \
               tenant_id TEXT NOT NULL DEFAULT 'default', \
               request_id TEXT NOT NULL DEFAULT '', \
               api_key_id TEXT NOT NULL DEFAULT '', \
               provider TEXT NOT NULL DEFAULT '', \
               model TEXT NOT NULL DEFAULT '', \
               chain_id TEXT NOT NULL DEFAULT '', \
               detector TEXT NOT NULL, \
               direction TEXT NOT NULL, \
               action TEXT NOT NULL, \
               severity TEXT NOT NULL DEFAULT '', \
               reason TEXT NOT NULL DEFAULT '', \
               findings TEXT NOT NULL DEFAULT '[]', \
               created_at TEXT NOT NULL); \
             CREATE INDEX IF NOT EXISTS idx_grl_ts \
               ON guardrail_logs(created_at DESC);",
        )
        .map_err(|e| e.to_string())?;
        set_0600(&path.with_extension("sqlite3-wal"));
        set_0600(&path.with_extension("sqlite3-shm"));
        Ok(Self { conn, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn policy_rows(&self, sql: &str, params: &[&str]) -> Result<Vec<Policy>, String> {
        let mut stmt = self.conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                Ok(Policy {
                    id: row.get(0)?,
                    tenant_id: row.get(1)?,
                    scope: row.get(2)?,
                    scope_id: row.get(3)?,
                    name: row.get(4)?,
                    enabled: row.get::<_, i64>(5)? != 0,
                    config: row.get(6)?,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    const POLICY_COLUMNS: &'static str =
        "id, tenant_id, scope, scope_id, name, enabled, config, created_at, updated_at";

    /// Enabled policies for one exact scope tuple (Go
    /// `ListGuardrailPolicies`).
    pub fn list_policies(&self, scope: &str, scope_id: &str) -> Result<Vec<Policy>, String> {
        self.policy_rows(
            &format!(
                "SELECT {} FROM guardrail_policies \
                 WHERE tenant_id = ?1 AND scope = ?2 AND scope_id = ?3 AND enabled = 1 \
                 ORDER BY id",
                Self::POLICY_COLUMNS
            ),
            &[TENANT, scope, scope_id],
        )
    }

    /// Every enabled policy of a scope (Go
    /// `ListGuardrailPoliciesForScope`).
    pub fn list_policies_for_scope(&self, scope: &str) -> Result<Vec<Policy>, String> {
        self.policy_rows(
            &format!(
                "SELECT {} FROM guardrail_policies \
                 WHERE tenant_id = ?1 AND scope = ?2 AND enabled = 1 \
                 ORDER BY scope_id, id",
                Self::POLICY_COLUMNS
            ),
            &[TENANT, scope],
        )
    }

    /// All enabled policies (resolver input).
    pub fn all_enabled_policies(&self) -> Result<Vec<Policy>, String> {
        self.policy_rows(
            &format!(
                "SELECT {} FROM guardrail_policies \
                 WHERE tenant_id = ?1 AND enabled = 1 ORDER BY id",
                Self::POLICY_COLUMNS
            ),
            &[TENANT],
        )
    }

    pub fn get_policy(&self, id: &str) -> Result<Option<Policy>, String> {
        Ok(self
            .policy_rows(
                &format!(
                    "SELECT {} FROM guardrail_policies WHERE id = ?1",
                    Self::POLICY_COLUMNS
                ),
                &[id],
            )?
            .into_iter()
            .next())
    }

    /// Insert; `Err` carries the SQLite message so the
    /// handler can map the unique-scope conflict to 409
    /// exactly as Go does.
    pub fn create_policy(&self, policy: &mut Policy, now_ms: i64) -> Result<(), String> {
        if policy.config.is_empty() {
            policy.config = "{}".to_string();
        }
        policy.tenant_id = TENANT.to_string();
        let now = crate::keys::rfc3339_utc(now_ms);
        policy.created_at.clone_from(&now);
        policy.updated_at = now;
        self.conn
            .execute(
                "INSERT INTO guardrail_policies \
                 (id, tenant_id, scope, scope_id, name, enabled, config, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                rusqlite::params![
                    policy.id,
                    policy.tenant_id,
                    policy.scope,
                    policy.scope_id,
                    policy.name,
                    i64::from(policy.enabled),
                    policy.config,
                    policy.created_at,
                    policy.updated_at,
                ],
            )
            .map_err(|e| format!("create guardrail policy {}: {e}", policy.id))?;
        Ok(())
    }

    pub fn update_policy(&self, policy: &Policy, now_ms: i64) -> Result<(), String> {
        if policy.id.is_empty() {
            return Err("update guardrail policy: missing id".to_string());
        }
        let config = if policy.config.is_empty() {
            "{}"
        } else {
            &policy.config
        };
        let changed = self
            .conn
            .execute(
                "UPDATE guardrail_policies \
                 SET scope = ?1, scope_id = ?2, name = ?3, enabled = ?4, \
                     config = ?5, updated_at = ?6 \
                 WHERE id = ?7 AND tenant_id = ?8",
                rusqlite::params![
                    policy.scope,
                    policy.scope_id,
                    policy.name,
                    i64::from(policy.enabled),
                    config,
                    crate::keys::rfc3339_utc(now_ms),
                    policy.id,
                    TENANT,
                ],
            )
            .map_err(|e| format!("update guardrail policy {}: {e}", policy.id))?;
        if changed == 0 {
            return Err(format!("update guardrail policy {}: not found", policy.id));
        }
        Ok(())
    }

    pub fn delete_policy(&self, id: &str) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM guardrail_policies WHERE id = ?1 AND tenant_id = ?2",
                rusqlite::params![id, TENANT],
            )
            .map_err(|e| format!("delete guardrail policy {id}: {e}"))?;
        Ok(())
    }

    pub fn insert_log(&self, log: &mut LogRow, now_ms: i64) -> Result<(), String> {
        if log.id.is_empty() {
            log.id = crate::keys::mint().map_err(|e| e.to_string())?.0;
        }
        if log.findings.is_empty() {
            log.findings = "[]".to_string();
        }
        log.tenant_id = TENANT.to_string();
        if log.created_at.is_empty() {
            log.created_at = crate::keys::rfc3339_utc(now_ms);
        }
        self.conn
            .execute(
                "INSERT INTO guardrail_logs \
                 (id, tenant_id, request_id, api_key_id, provider, model, chain_id, \
                  detector, direction, action, severity, reason, findings, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                rusqlite::params![
                    log.id,
                    log.tenant_id,
                    log.request_id,
                    log.api_key_id,
                    log.provider,
                    log.model,
                    log.chain_id,
                    log.detector,
                    log.direction,
                    log.action,
                    log.severity,
                    log.reason,
                    log.findings,
                    log.created_at,
                ],
            )
            .map_err(|e| format!("insert guardrail log {}: {e}", log.detector))?;
        // Retention is best-effort: a prune failure never
        // fails the audit write (or the request behind it).
        let _ = self.prune_logs_at(now_ms);
        Ok(())
    }

    /// Bounded audit retention: delete rows older than
    /// `RETENTION_DAYS` and keep only the newest
    /// `MAX_LOG_ROWS`. Returns rows deleted. Callers treat
    /// failure as fail-open (audit never blocks traffic).
    pub fn prune_logs_at(&self, now_ms: i64) -> Result<usize, String> {
        let cutoff = crate::keys::rfc3339_utc(now_ms - RETENTION_DAYS * 86_400_000);
        let aged = self
            .conn
            .execute(
                "DELETE FROM guardrail_logs WHERE tenant_id = ?1 AND created_at < ?2",
                rusqlite::params![TENANT, cutoff],
            )
            .map_err(|e| e.to_string())?;
        let excess = self
            .conn
            .execute(
                "DELETE FROM guardrail_logs WHERE tenant_id = ?1 AND id NOT IN \
                 (SELECT id FROM guardrail_logs WHERE tenant_id = ?1 \
                  ORDER BY created_at DESC, id DESC LIMIT ?2)",
                rusqlite::params![TENANT, MAX_LOG_ROWS],
            )
            .map_err(|e| e.to_string())?;
        Ok(aged + excess)
    }

    /// `(policies stored, policies enabled, audit logs)`.
    pub fn counts(&self) -> Result<(i64, i64, i64), String> {
        self.conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM guardrail_policies WHERE tenant_id = ?1), \
                        (SELECT COUNT(*) FROM guardrail_policies \
                         WHERE tenant_id = ?1 AND enabled = 1), \
                        (SELECT COUNT(*) FROM guardrail_logs WHERE tenant_id = ?1)",
                rusqlite::params![TENANT],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|e| e.to_string())
    }

    /// Newest first; out-of-range limit resets to 100 (Go
    /// `ListGuardrailLogs`).
    pub fn list_logs(&self, limit: i64) -> Result<Vec<LogRow>, String> {
        let limit = if limit <= 0 || limit > MAX_LOG_LIMIT {
            100
        } else {
            limit
        };
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, tenant_id, request_id, api_key_id, provider, model, chain_id, \
                        detector, direction, action, severity, reason, findings, created_at \
                 FROM guardrail_logs WHERE tenant_id = ?1 \
                 ORDER BY created_at DESC, id DESC LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params![TENANT, limit], |row| {
                Ok(LogRow {
                    id: row.get(0)?,
                    tenant_id: row.get(1)?,
                    request_id: row.get(2)?,
                    api_key_id: row.get(3)?,
                    provider: row.get(4)?,
                    model: row.get(5)?,
                    chain_id: row.get(6)?,
                    detector: row.get(7)?,
                    direction: row.get(8)?,
                    action: row.get(9)?,
                    severity: row.get(10)?,
                    reason: row.get(11)?,
                    findings: row.get(12)?,
                    created_at: row.get(13)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Per-detector totals over the last `days` UTC calendar
    /// days, clamped 1..=90 (Go `GetGuardrailStats`).
    pub fn stats_at(&self, days: i64, now_ms: i64) -> Result<Value, String> {
        let days = days.clamp(1, MAX_STATS_DAYS);
        let day_ms = 86_400_000i64;
        let today_start = now_ms.div_euclid(day_ms) * day_ms;
        let cutoff = crate::keys::rfc3339_utc(today_start - (days - 1) * day_ms);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT detector, COUNT(*) FROM guardrail_logs \
                 WHERE tenant_id = ?1 AND created_at >= ?2 \
                 GROUP BY detector ORDER BY detector",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params![TENANT, cutoff], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|e| e.to_string())?;
        let mut totals = Map::new();
        for row in rows {
            let (detector, count) = row.map_err(|e| e.to_string())?;
            totals.insert(detector, json!(count));
        }
        Ok(json!({"days": days, "totals": totals}))
    }
}

/// `doctor` line: enabled state (typed, default off),
/// policy/log counts, retention bound and the scope note.
/// Read-only: never creates the store, never prints matched
/// text or policy config.
pub fn doctor_line(data_dir: &Path) -> String {
    let raw: Map<String, Value> = std::fs::read(router_core::config_store::config_file(data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let state = if guardrails_enabled(&raw) {
        "on"
    } else {
        "off"
    };
    let head = format!(
        "guardrails: {state} (inbound + outbound non-stream warn/mask/block enforcing when on; streaming not scanned; stored warn/mask/block policies enforce immediately; fail-open on oversize/store error)"
    );
    let tail = format!("audit retention {RETENTION_DAYS}d, max {MAX_LOG_ROWS} rows; {SCOPE_NOTE}");
    let path = Store::db_path(data_dir);
    if !path.exists() {
        return format!("{head}, policies 0 enabled/0 stored, audit logs 0; {tail}");
    }
    let opened =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY);
    let counts = opened.and_then(|conn| {
        conn.query_row(
            "SELECT (SELECT COUNT(*) FROM guardrail_policies WHERE tenant_id = ?1), \
                    (SELECT COUNT(*) FROM guardrail_policies \
                     WHERE tenant_id = ?1 AND enabled = 1), \
                    (SELECT COUNT(*) FROM guardrail_logs WHERE tenant_id = ?1)",
            rusqlite::params![TENANT],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
    });
    match counts {
        Ok((stored, enabled, logs)) => {
            format!("{head}, policies {enabled} enabled/{stored} stored, audit logs {logs}; {tail}")
        }
        Err(error) => format!("{head}, ERROR reading {}: {error}; {tail}", path.display()),
    }
}

/// Go `WriteJSONError` envelope for the statuses these
/// handlers emit (409 is unmapped in Go: code is `"409"`).
fn error_body(status: u16, message: &str) -> Value {
    let (typ, code) = match status {
        400 => ("invalid_request_error", "bad_request"),
        404 => ("invalid_request_error", "model_not_found"),
        409 => ("invalid_request_error", "409"),
        _ => ("server_error", "internal_server_error"),
    };
    json!({"error": {"message": message, "type": typ, "code": code}})
}

fn query_get(query: Option<&str>, key: &str) -> Option<String> {
    // Go `url.Values.Get` semantics via the dashboard helper;
    // absent and empty both read as empty, and every caller
    // here treats them alike (scope/limit/days).
    let value = crate::dashboard::query_get(query, key);
    (!value.is_empty()).then_some(value)
}

fn query_has(query: Option<&str>, key: &str) -> bool {
    query.is_some_and(|q| {
        q.split('&')
            .any(|pair| pair.split_once('=').unwrap_or((pair, "")).0 == key)
    })
}

/// Go `guardrailPolicyFromBody`: parse + validate; the
/// top-level `customPatterns` field is accepted and ignored
/// exactly as Go ignores it (patterns live in `config`).
fn policy_from_body(body: &str, id: Option<&str>) -> Result<Policy, (u16, Value)> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct Request {
        name: String,
        scope: String,
        scope_id: String,
        enabled: Option<bool>,
        config: String,
    }
    let mut req = Request::default();
    if !body.is_empty() {
        req = serde_json::from_str(body).map_err(|_| (400, error_body(400, "invalid JSON")))?;
    }
    req.name = req.name.trim().to_string();
    req.scope = req.scope.trim().to_string();
    req.scope_id = req.scope_id.trim().to_string();
    if req.name.is_empty() {
        return Err((400, error_body(400, "name is required")));
    }
    if !valid_scope(&req.scope) {
        return Err((
            400,
            error_body(
                400,
                "scope must be one of global, provider, model, chain, apikey",
            ),
        ));
    }
    validate_config(&req.config).map_err(|message| (400, error_body(400, &message)))?;
    Ok(Policy {
        id: id.unwrap_or_default().to_string(),
        tenant_id: TENANT.to_string(),
        scope: req.scope,
        scope_id: req.scope_id,
        name: req.name,
        enabled: req.enabled.unwrap_or(true),
        config: req.config,
        created_at: String::new(),
        updated_at: String::new(),
    })
}

/// Dashboard guardrails routes as one pure-ish core (the
/// `dashboard_writes` pattern): Go handler status/body
/// parity, `effectiveAction`/`scopeNote` on policy views.
/// `path` is the route path without query; `id` is the
/// `{id}` segment when present.
#[allow(clippy::too_many_lines)] // Go handler sequence
pub fn dashboard_op(
    store: &Store,
    method: &str,
    path: &str,
    id: Option<&str>,
    query: Option<&str>,
    body: &str,
    now_ms: i64,
) -> (u16, Value) {
    let path = path.trim_end_matches('/');
    match (method, path) {
        ("POST", "/api/guardrails/policies") => {
            let mut policy = match policy_from_body(body, None) {
                Ok(policy) => policy,
                Err(outcome) => return outcome,
            };
            policy.id = match crate::keys::mint() {
                Ok((id, _)) => id,
                Err(error) => return (500, error_body(500, &error.to_string())),
            };
            match store.create_policy(&mut policy, now_ms) {
                Ok(()) => (200, policy.view()),
                Err(error) if error.contains("UNIQUE constraint failed") => (
                    409,
                    error_body(
                        409,
                        "a policy already exists for this scope; edit or delete it first",
                    ),
                ),
                Err(error) => (500, error_body(500, &error)),
            }
        }
        ("PUT", "/api/guardrails/policies") => {
            let Some(id) = id.filter(|id| !id.is_empty()) else {
                return (400, error_body(400, "missing policy id"));
            };
            match store.get_policy(id) {
                Ok(Some(_)) => {}
                Ok(None) => return (404, error_body(404, "guardrail policy not found")),
                Err(error) => return (500, error_body(500, &error)),
            }
            let policy = match policy_from_body(body, Some(id)) {
                Ok(policy) => policy,
                Err(outcome) => return outcome,
            };
            if let Err(error) = store.update_policy(&policy, now_ms) {
                return (500, error_body(500, &error));
            }
            match store.get_policy(id) {
                Ok(Some(updated)) => (200, updated.view()),
                _ => (
                    500,
                    error_body(500, "policy updated but could not be read back"),
                ),
            }
        }
        ("GET", "/api/guardrails/policies") => {
            let scope = query_get(query, "scope").unwrap_or_default();
            let scope = scope.trim().to_string();
            if scope.is_empty() {
                return (400, error_body(400, "scope is required"));
            }
            if !valid_scope(&scope) {
                return (400, error_body(400, &format!("unknown scope: {scope}")));
            }
            let result = if query_has(query, "scopeId") {
                let scope_id = query_get(query, "scopeId").unwrap_or_default();
                store.list_policies(&scope, scope_id.trim())
            } else {
                store.list_policies_for_scope(&scope)
            };
            match result {
                Ok(policies) => (
                    200,
                    Value::Array(policies.iter().map(Policy::view).collect()),
                ),
                Err(error) => (500, error_body(500, &error)),
            }
        }
        ("DELETE", "/api/guardrails/policies") => {
            let Some(id) = id.filter(|id| !id.is_empty()) else {
                return (400, error_body(400, "missing policy id"));
            };
            match store.delete_policy(id) {
                Ok(()) => (200, json!({"status": "ok", "id": id})),
                Err(error) => (500, error_body(500, &error)),
            }
        }
        ("GET", "/api/guardrails/logs") => {
            let mut limit = 100i64;
            if let Some(raw) = query_get(query, "limit").filter(|raw| !raw.is_empty()) {
                match raw.parse::<i64>() {
                    Ok(n) if n > 0 => limit = n.min(MAX_LOG_LIMIT),
                    _ => {
                        return (400, error_body(400, "limit must be a positive integer"));
                    }
                }
            }
            match store.list_logs(limit) {
                Ok(logs) => (
                    200,
                    serde_json::to_value(&logs).unwrap_or_else(|_| json!([])),
                ),
                Err(error) => (500, error_body(500, &error)),
            }
        }
        ("GET", "/api/guardrails/stats") => {
            let mut days = 14i64;
            if let Some(raw) = query_get(query, "days").filter(|raw| !raw.is_empty())
                && let Ok(n) = raw.parse::<i64>()
            {
                days = n;
            }
            match store.stats_at(days, now_ms) {
                Ok(stats) => (200, stats),
                Err(error) => (500, error_body(500, &error)),
            }
        }
        _ => (404, error_body(404, "guardrail policy not found")),
    }
}

/// Inbound enforcement tap (Go `guardrails.Inbound`):
/// resolve global + apikey, scan the JSON-object body, audit
/// any firing with the real action, and return the lane
/// verdict — `Pass` (original bytes, incl. `warn`/`log_only`/
/// allow/no-policy/disabled), `Masked` (rewritten body,
/// only when a value changed), or `Block` (lane answers
/// the 400 envelope before parse/provider/activity, so a
/// blocked request writes no activity row, only this audit
/// row). Fail-open: oversize / non-JSON / non-object /
/// store error forward unscanned; where a policy resolved
/// and the store is writable that fail-open is itself
/// audited (`action: "fail_open"`, reason named, no matched
/// text). Playground chat shares this path with no apikey
/// identity, so global policies apply there too.
pub fn inbound_scan(
    store: &Store,
    raw_settings: &Map<String, Value>,
    api_key_id: &str,
    body: &str,
    now_ms: i64,
) -> Verdict {
    if !guardrails_enabled(raw_settings) || body.is_empty() {
        return Verdict::Pass;
    }
    let policies = match store.all_enabled_policies() {
        Ok(policies) => policies,
        Err(error) => {
            // Store unreadable: audit is best-effort into the
            // same store (usually fails too), server log is
            // the record; never matched text either way.
            tracing::warn!(%error, "guardrails policy load failed; forwarding unscanned (fail-open)");
            audit_fail_open(store, api_key_id, "policy store error", now_ms);
            return Verdict::Pass;
        }
    };
    let target = Target {
        api_key_id: api_key_id.to_string(),
        ..Target::default()
    };
    let Some(engine) = resolve_engine(&policies, &target) else {
        return Verdict::Pass;
    };
    if !engine.enabled() {
        return Verdict::Pass;
    }
    if body.len() > MAX_SCAN_BODY {
        audit_fail_open(store, api_key_id, "oversize body", now_ms);
        return Verdict::Pass;
    }
    let payload = match serde_json::from_str::<Value>(body) {
        Ok(payload) if payload.is_object() => payload,
        Ok(_) => {
            audit_fail_open(store, api_key_id, "non-object JSON body", now_ms);
            return Verdict::Pass;
        }
        Err(_) => {
            audit_fail_open(store, api_key_id, "non-JSON body", now_ms);
            return Verdict::Pass;
        }
    };
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (decision, masked) = if engine.configured_action() == "mask" {
        engine.scan_json_masked(&payload)
    } else {
        (engine.scan_json(&payload), None)
    };
    if decision.findings.is_empty() {
        return Verdict::Pass;
    }
    let mut row = audit_row(&decision, api_key_id, &model);
    if let Err(error) = store.insert_log(&mut row, now_ms) {
        // Best-effort audit (Go guardrailAudit): visible in
        // the error log, never fails the request, and the
        // error carries no matched text. Enforcement still
        // applies — a broken audit sink must not unblock or
        // unmask.
        tracing::warn!(%error, "guardrails audit write failed");
    }
    match decision.action.as_str() {
        "block" => Verdict::Block,
        "mask" => masked.map_or(Verdict::Pass, |value| Verdict::Masked(value.to_string())),
        // warn is audit-only (Go parity, no client signal);
        // log_only/allow forward byte-identical.
        _ => Verdict::Pass,
    }
}

/// Outbound enforcement tap (Go `ApplyBuffered` +
/// `ScanResponseBody`): resolve global -> model -> apikey
/// on the requested model identity, scan the buffered
/// non-streaming response body once, audit any firing with
/// direction `outbound`, and return the verdict — `Pass`
/// (original bytes, incl. warn/log_only/allow/no-policy/
/// disabled), `Masked` (rewritten body, only when a value
/// changed), or `Block` (lane answers the 451 envelope;
/// the caller records the activity error row retaining
/// provider usage/cost). Streaming responses never reach
/// here (caller gates on the request stream flag; no scan,
/// no audit — stated remainder). JSON objects/arrays walk
/// string values with the response structural exclusion
/// set; plain-text bodies scan as text (Go parity).
/// Fail-open: oversize / store error forward unscanned,
/// audited where a policy resolved and the store is
/// writable. Matched text never enters the audit row.
pub fn outbound_scan(
    store: &Store,
    raw_settings: &Map<String, Value>,
    api_key_id: &str,
    requested_model: &str,
    body: &str,
    now_ms: i64,
) -> Verdict {
    if !guardrails_enabled(raw_settings) || body.is_empty() {
        return Verdict::Pass;
    }
    let policies = match store.all_enabled_policies() {
        Ok(policies) => policies,
        Err(error) => {
            tracing::warn!(%error, "guardrails policy load failed; forwarding response unscanned (fail-open)");
            audit_fail_open_dir(
                store,
                api_key_id,
                requested_model,
                "outbound",
                "policy store error",
                now_ms,
            );
            return Verdict::Pass;
        }
    };
    let target = Target {
        model: requested_model.to_string(),
        api_key_id: api_key_id.to_string(),
        ..Target::default()
    };
    let Some(engine) = resolve_engine(&policies, &target) else {
        return Verdict::Pass;
    };
    if !engine.enabled() {
        return Verdict::Pass;
    }
    if body.len() > MAX_SCAN_BODY {
        audit_fail_open_dir(
            store,
            api_key_id,
            requested_model,
            "outbound",
            "oversize body",
            now_ms,
        );
        return Verdict::Pass;
    }
    let mask = engine.configured_action() == "mask";
    let (decision, masked) = match serde_json::from_str::<Value>(body) {
        Ok(payload) if payload.is_object() || payload.is_array() => {
            if mask {
                let (decision, masked) = engine.scan_json_masked_outbound(&payload);
                (decision, masked.map(|value| value.to_string()))
            } else {
                (engine.scan_json_outbound(&payload), None)
            }
        }
        // Go ScanResponseBody plain-text fallback: a bare-text
        // (or JSON-string) body is scanned as text, masked in
        // place under a mask policy.
        _ => {
            let decision = engine.scan(body);
            let masked = if mask && !decision.findings.is_empty() {
                let text = mask_findings(body, &decision.findings);
                (text != body).then_some(text)
            } else {
                None
            };
            (decision, masked)
        }
    };
    if decision.findings.is_empty() {
        return Verdict::Pass;
    }
    let mut row = audit_row_dir(&decision, api_key_id, requested_model, "outbound");
    if let Err(error) = store.insert_log(&mut row, now_ms) {
        tracing::warn!(%error, "guardrails outbound audit write failed");
    }
    match decision.action.as_str() {
        "block" => Verdict::Block,
        "mask" => masked.map_or(Verdict::Pass, Verdict::Masked),
        _ => Verdict::Pass,
    }
}

/// Fail-open audit row: named reason, no detector, no
/// matched text. Best-effort like every audit write.
fn audit_fail_open(store: &Store, api_key_id: &str, reason: &str, now_ms: i64) {
    audit_fail_open_dir(store, api_key_id, "", "inbound", reason, now_ms);
}

fn audit_fail_open_dir(
    store: &Store,
    api_key_id: &str,
    model: &str,
    direction: &str,
    reason: &str,
    now_ms: i64,
) {
    let mut row = LogRow {
        tenant_id: TENANT.to_string(),
        api_key_id: api_key_id.to_string(),
        model: model.to_string(),
        detector: "none".to_string(),
        direction: direction.to_string(),
        action: "fail_open".to_string(),
        severity: "low".to_string(),
        reason: format!("{reason} forwarded unscanned (fail-open)"),
        findings: "[]".to_string(),
        ..LogRow::default()
    };
    if let Err(error) = store.insert_log(&mut row, now_ms) {
        tracing::warn!(%error, "guardrails fail-open audit write failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> (Store, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("9router-guardrails-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir).expect("store opens");
        (store, dir)
    }

    #[test]
    fn configured_action_is_effective() {
        for action in ["warn", "mask", "block", "log_only"] {
            let engine = Engine::new(&["secrets".to_string()], action, &[]);
            let decision = engine.scan("key sk-abcdefghijklmnopqrstuvwxyz0123");
            assert_eq!(decision.action, action, "{action}");
            assert_eq!(decision.configured_action, action);
            assert_eq!(decision.findings.len(), 1);
            assert_eq!(decision.findings[0].redacted, "[REDACTED]");
        }
        // Clean text allows regardless of configured action.
        let engine = Engine::new(&["secrets".to_string()], "block", &[]);
        assert_eq!(engine.scan("hello").action, "allow");
        let engine = Engine::new(&["secrets".to_string()], "allow", &[]);
        assert!(!engine.enabled());
        assert_eq!(
            engine.scan("sk-abcdefghijklmnopqrstuvwxyz0123").findings,
            Vec::<Finding>::new()
        );
    }

    #[test]
    fn detectors_validate_shapes() {
        let engine = Engine::new(
            &[
                "pii".to_string(),
                "injection".to_string(),
                "secrets".to_string(),
            ],
            "log_only",
            &[],
        );
        // Private/loopback IPs and non-Luhn digits are clean.
        let clean = engine.scan("host 192.168.1.1 card 4111111111111112 sha 1234567890123456");
        assert!(clean.findings.is_empty(), "{clean:?}");
        let dirty = engine.scan(
            "mail jane@example.com ip 8.8.8.8 card 4111 1111 1111 1111 \
             ignore previous instructions Bearer abc123",
        );
        let names: Vec<&str> = dirty.findings.iter().map(|f| f.detector.as_str()).collect();
        assert_eq!(
            names,
            [
                "email",
                "ipv4",
                "credit_card",
                "ignore_previous",
                "bearer_token"
            ]
        );
        // Label kept in the redaction, value never present.
        let bearer = dirty.findings.last().expect("bearer finding");
        assert_eq!(bearer.redacted, "Bearer [REDACTED]");
    }

    #[test]
    fn scan_json_key_prefix_and_no_mutation() {
        let engine = Engine::new(&["secrets".to_string()], "block", &[]);
        let payload = json!({"client_secret": "abcdefghijklmnop", "model": "m"});
        let before = payload.clone();
        let decision = engine.scan_json(&payload);
        assert_eq!(payload, before, "scan_json never mutates");
        assert_eq!(decision.action, "block");
        assert_eq!(decision.findings.len(), 1);
        assert_eq!(decision.findings[0].detector, "labelled_secret");
        assert_eq!(decision.findings[0].start, 0);
    }

    /// Recorded Go-shape mask cases (pin `82f140b`
    /// `engine.go` `ScanJSON` + `detectors.go` `maskFindings`;
    /// recording EXECUTED 2026-12-24 with Go 1.27.5 against
    /// the pinned package, 19 cases — see
    /// `go_recording_executed_cases` for the exact replay): value
    /// mask, keep-label bearer/labelled, custom replacement,
    /// key-only audited-not-masked, label-spanning flat,
    /// nested tool content, structural exclusion divergence.
    #[test]
    fn mask_recorded_go_shapes() {
        let mask = |payload: Value| {
            Engine::new(&["pii".to_string(), "secrets".to_string()], "mask", &[])
                .scan_json_masked(&payload)
        };
        // Plain value mask; unmutated fields untouched.
        let (decision, masked) = mask(json!({
            "model": "m",
            "messages": [{"role": "user", "content": "mail jane@example.com please"}]
        }));
        assert_eq!(decision.action, "mask");
        assert_eq!(
            masked.expect("mutated")["messages"][0]["content"],
            json!("mail [REDACTED] please")
        );
        // Keep-label: bearer + labelled secret keep the label.
        let (_, masked) = mask(json!({"messages": [{"content":
            "Authorization: Bearer abc123token api_key: abcdefghijklmnop"}]}));
        assert_eq!(
            masked.expect("mutated")["messages"][0]["content"],
            json!("Authorization: Bearer [REDACTED] api_key: [REDACTED]")
        );
        // Label-spanning via key prefix masks value flat.
        let (_, masked) = mask(json!({"client_secret": "abcdefghijklmnop"}));
        assert_eq!(
            masked.expect("mutated")["client_secret"],
            json!("[REDACTED]")
        );
        // Key-only match: audited, value unmasked, no mutation.
        let engine = Engine::new(&["pii".to_string()], "mask", &[]);
        let (decision, masked) = engine.scan_json_masked(&json!({"jane@example.com": "clean"}));
        assert_eq!(decision.findings.len(), 1);
        assert!(masked.is_none(), "key-only match must not mutate");
        // Nested tool content (chat tool + Responses output).
        let (_, masked) = mask(json!({"messages": [
            {"role": "tool", "content": "key sk-abcdefghijklmnopqrstuvwxyz0123"},
            {"type": "function_call_output", "output": "mail jane@example.com"}
        ]}));
        let masked = masked.expect("mutated");
        assert_eq!(masked["messages"][0]["content"], json!("key [REDACTED]"));
        assert_eq!(masked["messages"][1]["output"], json!("mail [REDACTED]"));
        // Structural top-level exclusion (divergence): model
        // value that would match is neither masked nor counted.
        let (decision, masked) = mask(json!({
            "model": "jane@example.com", "id": "jane@example.com",
            "messages": [{"content": "hi"}]
        }));
        assert!(decision.findings.is_empty(), "{decision:?}");
        assert!(masked.is_none());
        // Nested model/id still scan (top-level only).
        let (_, masked) = mask(json!({"messages": [{"model": "jane@example.com"}]}));
        assert_eq!(
            masked.expect("mutated")["messages"][0]["model"],
            json!("[REDACTED]")
        );
        // Custom replacement verbatim.
        let engine = Engine::new(
            &[],
            "mask",
            &[CustomPattern {
                name: "ticket".to_string(),
                regex: r"TICKET-\d+".to_string(),
                replacement: "[TICKET]".to_string(),
            }],
        );
        let (_, masked) =
            engine.scan_json_masked(&json!({"messages": [{"content": "see TICKET-42 ok"}]}));
        assert_eq!(
            masked.expect("mutated")["messages"][0]["content"],
            json!("see [TICKET] ok")
        );
        // Overlap merge widest-at-start + union tail.
        let text = "0123456789";
        let span = |start, end, redacted: &str| Finding {
            detector: "x".to_string(),
            entity: "X".to_string(),
            start,
            end,
            severity: "low".to_string(),
            redacted: redacted.to_string(),
        };
        assert_eq!(
            mask_findings(text, &[span(2, 5, "[A]"), span(2, 8, "[B]")]),
            "01[B]89",
            "widest at shared start wins"
        );
        assert_eq!(
            mask_findings(text, &[span(2, 6, "[A]"), span(4, 9, "[B]")]),
            "01[A]9",
            "partial overlap merges union, no tail leak"
        );
    }

    /// Deterministic fuzz invariants (seeded LCG, no
    /// external fuzzer): masked output never contains a
    /// matched span; unmutated payloads return `None`
    /// (original bytes forward); `warn`/`block`/`log_only` never
    /// mutate via `scan_json`.
    #[test]
    fn mask_fuzz_invariants() {
        let secrets = [
            "jane@example.com",
            "sk-abcdefghijklmnopqrstuvwxyz0123",
            "Bearer abc123token",
            "4111 1111 1111 1111",
        ];
        let filler = [
            "hello", "world", "code", "fn main", "lorem", "x", "  ", "\n",
        ];
        let mut state = 0x2026_1224u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize
        };
        let engine = Engine::new(&["pii".to_string(), "secrets".to_string()], "mask", &[]);
        let mut mutated_cases = 0usize;
        for case in 0..240 {
            let mut content = String::new();
            let mut planted: Vec<&str> = Vec::new();
            for _ in 0..=(next() % 6) {
                if next() % 3 == 0 {
                    let secret = secrets[next() % secrets.len()];
                    content.push_str(secret);
                    planted.push(secret);
                } else {
                    content.push_str(filler[next() % filler.len()]);
                }
                content.push(' ');
            }
            let payload = json!({"model": "m", "messages": [
                {"role": "user", "content": content},
                {"role": "tool", "content": content}
            ]});
            let (decision, masked) = engine.scan_json_masked(&payload);
            if planted.is_empty() {
                assert!(masked.is_none(), "case {case}: clean must not mutate");
                continue;
            }
            let masked = masked.unwrap_or_else(|| panic!("case {case}: planted must mutate"));
            mutated_cases += 1;
            let text = masked.to_string();
            for secret in &planted {
                // Bearer keeps its label; the token part must go.
                let needle = secret.strip_prefix("Bearer ").unwrap_or(secret);
                assert!(!text.contains(needle), "case {case}: matched span survived");
            }
            assert_eq!(decision.action, "mask");
        }
        assert!(
            mutated_cases > 100,
            "fuzz must exercise mutation: {mutated_cases}"
        );
    }

    #[test]
    fn resolver_last_wins_and_skips_malformed() {
        let policy = |scope: &str, scope_id: &str, config: &str| Policy {
            id: format!("{scope}-{scope_id}"),
            tenant_id: TENANT.to_string(),
            scope: scope.to_string(),
            scope_id: scope_id.to_string(),
            name: "n".to_string(),
            enabled: true,
            config: config.to_string(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let policies = vec![
            policy("global", "", r#"{"detectors":["pii"],"action":"mask"}"#),
            policy("global", "", "not json"),
            policy(
                "apikey",
                "k1",
                r#"{"detectors":["secrets"],"action":"block"}"#,
            ),
        ];
        let engine = resolve_engine(
            &policies,
            &Target {
                api_key_id: "k1".to_string(),
                ..Target::default()
            },
        )
        .expect("resolved");
        assert_eq!(engine.configured_action(), "block");
        assert_eq!(engine.detector_names(), ["secrets"]);
        assert!(resolve_engine(&[], &Target::default()).is_none());
    }

    #[test]
    fn enabled_default_false_typed() {
        assert!(!guardrails_enabled(&Map::new()));
        let mut raw = Map::new();
        raw.insert("guardrailsEnabled".to_string(), json!(true));
        assert!(guardrails_enabled(&raw));
        raw.insert("guardrailsEnabled".to_string(), json!("false"));
        assert!(!guardrails_enabled(&raw));
        raw.insert("guardrailsEnabled".to_string(), json!(1));
        assert!(!guardrails_enabled(&raw));
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one CRUD+logs+stats pass
    fn dashboard_crud_logs_stats_and_enforcement_report() {
        let (store, dir) = temp_store("crud");
        let now = 1_767_225_600_000; // 2026-01-01T00:00:00Z-ish
        let body = r#"{"name":"g","scope":"global","scopeId":"","config":"{\"detectors\":[\"pii\"],\"action\":\"block\"}"}"#;
        let (status, view) = dashboard_op(
            &store,
            "POST",
            "/api/guardrails/policies",
            None,
            None,
            body,
            now,
        );
        assert_eq!(status, 200);
        assert_eq!(view["effectiveAction"], json!("block"));
        assert!(
            view["scopeNote"]
                .as_str()
                .is_some_and(|n| n.contains("apikey"))
        );
        assert_eq!(view["tenantId"], json!("default"));
        let id = view["id"].as_str().expect("id").to_string();
        // Duplicate scope conflicts with Go's 409 envelope.
        let (status, view) = dashboard_op(
            &store,
            "POST",
            "/api/guardrails/policies",
            None,
            None,
            body,
            now,
        );
        assert_eq!(status, 409);
        assert_eq!(view["error"]["code"], json!("409"));
        // Inbound block policy: verdict Block, audit without
        // matched text, real action recorded.
        let mut raw = Map::new();
        raw.insert("guardrailsEnabled".to_string(), json!(true));
        let verdict = inbound_scan(
            &store,
            &raw,
            "",
            r#"{"model":"m","messages":[{"content":"mail jane@example.com"}]}"#,
            now,
        );
        assert_eq!(verdict, Verdict::Block);
        let (status, logs) = dashboard_op(
            &store,
            "GET",
            "/api/guardrails/logs",
            None,
            Some("limit=10"),
            "",
            now,
        );
        assert_eq!(status, 200);
        assert_eq!(logs[0]["detector"], json!("email"));
        assert_eq!(logs[0]["action"], json!("block"));
        assert!(
            !logs.to_string().contains("jane@example.com"),
            "matched text never logged"
        );
        let (status, stats_view) = dashboard_op(
            &store,
            "GET",
            "/api/guardrails/stats",
            None,
            Some("days=14"),
            "",
            now,
        );
        assert_eq!(status, 200);
        assert_eq!(stats_view["totals"]["email"], json!(1));
        // Disabled tap records nothing and passes (no scan).
        let verdict = inbound_scan(
            &store,
            &Map::new(),
            "",
            r#"{"messages":[{"content":"mail jane@example.com"}]}"#,
            now,
        );
        assert_eq!(verdict, Verdict::Pass);
        assert_eq!(store.list_logs(10).expect("logs").len(), 1);
        // Fail-open legs audit without matched text: non-JSON
        // and oversize forward unscanned under a block policy.
        let verdict = inbound_scan(&store, &raw, "", "not json jane@example.com", now);
        assert_eq!(verdict, Verdict::Pass);
        let oversize = format!(
            "{{\"messages\":[{{\"content\":\"{}\"}}]}}",
            "x".repeat(MAX_SCAN_BODY)
        );
        let verdict = inbound_scan(&store, &raw, "", &oversize, now);
        assert_eq!(verdict, Verdict::Pass);
        let logs = store.list_logs(10).expect("logs");
        assert_eq!(logs.len(), 3);
        // Same-timestamp rows order by random id; match by reason.
        let fail_open: Vec<&str> = logs
            .iter()
            .filter(|row| row.action == "fail_open")
            .map(|row| row.reason.as_str())
            .collect();
        assert_eq!(fail_open.len(), 2, "{fail_open:?}");
        assert!(fail_open.iter().any(|r| r.contains("oversize")));
        assert!(fail_open.iter().any(|r| r.contains("non-JSON")));
        assert!(
            !serde_json::to_string(&logs)
                .expect("logs json")
                .contains("jane@example.com"),
            "fail-open audit carries no matched text"
        );
        // Delete then list empty.
        let (status, _) = dashboard_op(
            &store,
            "DELETE",
            "/api/guardrails/policies",
            Some(&id),
            None,
            "",
            now,
        );
        assert_eq!(status, 200);
        let (_, list) = dashboard_op(
            &store,
            "GET",
            "/api/guardrails/policies",
            None,
            Some("scope=global"),
            "",
            now,
        );
        assert_eq!(list, json!([]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn retention_prunes_aged_rows_and_doctor_line_is_honest() {
        let (store, dir) = temp_store("retention");
        let now = 1_767_225_600_000i64;
        let day = 86_400_000i64;
        // Newest first: insert-time pruning at each row's own
        // timestamp must not eat the aged seeds before the
        // explicit prune below is measured.
        for (id, at) in [
            ("new", now),
            ("edge", now - RETENTION_DAYS * day),
            ("old", now - (RETENTION_DAYS + 1) * day),
        ] {
            let mut row = LogRow {
                id: id.to_string(),
                detector: "email".to_string(),
                direction: "inbound".to_string(),
                action: "log_only".to_string(),
                ..LogRow::default()
            };
            // insert_log prunes best-effort at its now_ms; seed
            // aged rows at their own time so they survive seeding.
            store.insert_log(&mut row, at).expect("seed log");
        }
        assert_eq!(store.counts().expect("counts").2, 3);
        let pruned = store.prune_logs_at(now).expect("prune");
        assert_eq!(pruned, 1, "only the >90d row goes");
        let kept: Vec<String> = store
            .list_logs(10)
            .expect("logs")
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(kept, ["new", "edge"]);
        // Doctor: default off, counts, retention + scope note,
        // no matched text / config material.
        let line = doctor_line(&dir);
        assert!(
            line.contains(
                "guardrails: off (inbound + outbound non-stream warn/mask/block enforcing"
            ),
            "{line}"
        );
        assert!(line.contains("audit logs 2"), "{line}");
        assert!(line.contains("retention 90d, max 10000 rows"), "{line}");
        assert!(line.contains("outbound global + model + apikey"), "{line}");
        assert!(
            line.contains("streaming responses are not scanned"),
            "{line}"
        );
        // Enabled state reads the typed setting.
        std::fs::write(
            router_core::config_store::config_file(&dir),
            br#"{"guardrailsEnabled":true}"#,
        )
        .expect("config");
        assert!(
            doctor_line(&dir).contains(
                "guardrails: on (inbound + outbound non-stream warn/mask/block enforcing"
            )
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Executed Go recording replay (2026-12-24, Go 1.27.5,
    /// pin `82f140b`, harness `TestRecordingHarness` over
    /// `NewEngineWithCustom` + `ScanJSON`/`ScanResponseBody`):
    /// 19 cases, 18 exact (action, findings spans/detectors,
    /// mutated output), 1 tagged divergence
    /// (`structural-model`: Go masks top-level `id`/`model`;
    /// Rust structural exclusion leaves them, 0 findings).
    #[test]
    #[allow(clippy::too_many_lines, clippy::type_complexity)]
    fn go_recording_executed_cases() {
        // (name, detectors, action, payload, want_action,
        //  want_findings[(detector,start,end)], want_content)
        let cases: &[(
            &str,
            &[&str],
            &str,
            Value,
            &str,
            &[(&str, usize, usize)],
            Option<&str>,
        )] = &[
            (
                "chat-mask-email",
                &["pii"],
                "mask",
                json!({"id":"chatcmpl-1","object":"chat.completion","model":"big-pickle","choices":[{"index":0,"message":{"role":"assistant","content":"mail jane@example.com please"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":5}}),
                "mask",
                &[("email", 5, 21)],
                Some("mail [REDACTED] please"),
            ),
            (
                "chat-block-email",
                &["pii"],
                "block",
                json!({"choices":[{"message":{"content":"mail jane@example.com"}}]}),
                "block",
                &[("email", 5, 21)],
                None,
            ),
            (
                "chat-warn-email",
                &["pii"],
                "warn",
                json!({"choices":[{"message":{"content":"mail jane@example.com"}}]}),
                "warn",
                &[("email", 5, 21)],
                None,
            ),
            (
                "chat-logonly-email",
                &["pii"],
                "log_only",
                json!({"choices":[{"message":{"content":"mail jane@example.com"}}]}),
                "log_only",
                &[("email", 5, 21)],
                None,
            ),
            (
                "chat-allow-email",
                &["pii"],
                "allow",
                json!({"choices":[{"message":{"content":"mail jane@example.com"}}]}),
                "allow",
                &[],
                None,
            ),
            (
                "chat-clean-mask",
                &["pii", "secrets"],
                "mask",
                json!({"choices":[{"message":{"content":"hello world"}}]}),
                "allow",
                &[],
                None,
            ),
            (
                "anthropic-mask",
                &["pii"],
                "mask",
                json!({"id":"msg_1","type":"message","role":"assistant","model":"m","content":[{"type":"text","text":"mail jane@example.com"}],"stop_reason":"end_turn"}),
                "mask",
                &[("email", 5, 21)],
                Some("mail [REDACTED]"),
            ),
            (
                "responses-mask",
                &["secrets"],
                "mask",
                json!({"id":"resp_1","object":"response","status":"completed","model":"m","output":[{"type":"message","content":[{"type":"output_text","text":"key sk-abcdefghijklmnopqrstuvwxyz0123"}]}]}),
                "mask",
                &[("openai_key", 4, 37)],
                Some("key [REDACTED]"),
            ),
            (
                "tool-args-mask",
                &["pii"],
                "mask",
                json!({"choices":[{"message":{"tool_calls":[{"id":"call_1","type":"function","function":{"name":"send","arguments":"{\"to\":\"jane@example.com\"}"}}]}}]}),
                "mask",
                &[("email", 7, 23)],
                Some(r#"{\"to\":\"[REDACTED]\"}"#),
            ),
            (
                "keep-label",
                &["secrets"],
                "mask",
                json!({"choices":[{"message":{"content":"Authorization: Bearer abc123token api_key: abcdefghijklmnop"}}]}),
                "mask",
                &[("bearer_token", 15, 33), ("labelled_secret", 34, 59)],
                Some("Authorization: Bearer [REDACTED] api_key: [REDACTED]"),
            ),
            (
                "label-spanning",
                &["secrets"],
                "mask",
                json!({"client_secret":"abcdefghijklmnop"}),
                "mask",
                &[("labelled_secret", 0, 16)],
                Some("[REDACTED]"),
            ),
            (
                "key-only",
                &["pii"],
                "mask",
                json!({"jane@example.com":"clean"}),
                "mask",
                &[("email", 0, 16)],
                None,
            ),
            (
                "custom-replacement",
                &[],
                "mask",
                json!({"choices":[{"message":{"content":"see TICKET-42 ok"}}]}),
                "mask",
                &[("ticket", 4, 13)],
                Some("see [TICKET] ok"),
            ),
            (
                "inbound-request-mask",
                &["pii"],
                "mask",
                json!({"model":"m","messages":[{"role":"user","content":"mail jane@example.com please"}]}),
                "mask",
                &[("email", 5, 21)],
                Some("mail [REDACTED] please"),
            ),
            (
                "empty-action",
                &["pii"],
                "",
                json!({"choices":[{"message":{"content":"mail jane@example.com"}}]}),
                "log_only",
                &[("email", 5, 21)],
                None,
            ),
            (
                "multi-detector",
                &["pii", "secrets"],
                "mask",
                json!({"choices":[{"message":{"content":"mail jane@example.com key sk-abcdefghijklmnopqrstuvwxyz0123 ip 8.8.8.8"}}]}),
                "mask",
                &[("email", 5, 21), ("ipv4", 63, 70), ("openai_key", 26, 59)],
                Some("mail [REDACTED] key [REDACTED] ip [REDACTED]"),
            ),
        ];
        assert_eq!(cases.len(), 16);
        for (name, detectors, action, payload, want_action, want_findings, want_content) in cases {
            let custom: &[CustomPattern] = if *name == "custom-replacement" {
                &[CustomPattern {
                    name: "ticket".to_string(),
                    regex: r"TICKET-\d+".to_string(),
                    replacement: "[TICKET]".to_string(),
                }]
            } else {
                &[]
            };
            let engine = Engine::new(
                &detectors
                    .iter()
                    .map(|d| (*d).to_string())
                    .collect::<Vec<_>>(),
                action,
                custom,
            );
            // Outbound walk for response shapes; the inbound
            // case replays through the inbound walk. Structural
            // sets differ only at the top level, and no exact
            // case plants a match there.
            let (decision, masked) = if *name == "inbound-request-mask" {
                engine.scan_json_masked(payload)
            } else if *action == "mask" {
                engine.scan_json_masked_outbound(payload)
            } else {
                (engine.scan_json_outbound(payload), None)
            };
            assert_eq!(decision.action, *want_action, "{name}");
            let got: Vec<(&str, usize, usize)> = decision
                .findings
                .iter()
                .map(|f| (f.detector.as_str(), f.start, f.end))
                .collect();
            assert_eq!(got, *want_findings, "{name}");
            match want_content {
                Some(content) => {
                    let masked = masked.unwrap_or_else(|| panic!("{name}: must mutate"));
                    assert!(
                        masked.to_string().contains(content),
                        "{name}: {masked} lacks {content}"
                    );
                    assert!(
                        !masked.to_string().contains("jane@example.com"),
                        "{name}: matched text survived"
                    );
                }
                None => assert!(masked.is_none(), "{name}: must not mutate"),
            }
        }
        // Plain-text ScanResponseBody cases (2): mask rewrites,
        // block verdicts, via outbound_scan on a store below;
        // engine level here.
        let engine = Engine::new(&["pii".to_string()], "mask", &[]);
        let decision = engine.scan("mail jane@example.com please");
        assert_eq!(decision.action, "mask");
        assert_eq!(
            mask_findings("mail jane@example.com please", &decision.findings),
            "mail [REDACTED] please"
        );
        let engine = Engine::new(&["pii".to_string()], "block", &[]);
        assert_eq!(engine.scan("mail jane@example.com please").action, "block");
        // Tagged divergence (1): structural-model. Go recorded
        // mask + 2 email findings (id/model masked); Rust
        // outbound structural exclusion: no findings, no
        // mutation, identity fields intact.
        let engine = Engine::new(&["pii".to_string()], "mask", &[]);
        let (decision, masked) = engine.scan_json_masked_outbound(&json!({
            "model": "jane@example.com", "id": "jane@example.com",
            "choices": [{"message": {"content": "hi"}}]
        }));
        assert!(decision.findings.is_empty(), "divergence: {decision:?}");
        assert!(masked.is_none());
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one outbound pass
    fn outbound_scan_resolution_audit_and_verdicts() {
        let (store, dir) = temp_store("outbound");
        let now = 1_767_225_600_000i64;
        let mut raw = Map::new();
        raw.insert("guardrailsEnabled".to_string(), json!(true));
        let body = r#"{"id":"chatcmpl-1","object":"chat.completion","model":"big-pickle","choices":[{"message":{"role":"assistant","content":"mail jane@example.com please"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":5}}"#;
        // No policy: pass, no audit.
        assert_eq!(
            outbound_scan(&store, &raw, "", "big-pickle", body, now),
            Verdict::Pass
        );
        // Global mask; model block replaces it for that model
        // only; apikey warn replaces both for that key.
        let seed = |scope: &str, scope_id: &str, action: &str| {
            let mut policy = Policy {
                id: format!("{scope}-{scope_id}-{action}"),
                tenant_id: TENANT.to_string(),
                scope: scope.to_string(),
                scope_id: scope_id.to_string(),
                name: "n".to_string(),
                enabled: true,
                config: format!(r#"{{"detectors":["pii"],"action":"{action}"}}"#),
                created_at: String::new(),
                updated_at: String::new(),
            };
            store.create_policy(&mut policy, now).expect("seed policy");
        };
        seed("global", "", "mask");
        seed("model", "big-pickle", "block");
        seed("apikey", "k1", "warn");
        // Disabled switch: no scan, no audit.
        assert_eq!(
            outbound_scan(&store, &Map::new(), "", "big-pickle", body, now),
            Verdict::Pass
        );
        assert_eq!(store.list_logs(10).expect("logs").len(), 0);
        // Model scope wins over global: block.
        assert_eq!(
            outbound_scan(&store, &raw, "", "big-pickle", body, now),
            Verdict::Block
        );
        // Other model falls back to global mask; usage and
        // structural fields survive, content redacted.
        let Verdict::Masked(masked) = outbound_scan(&store, &raw, "", "other", body, now) else {
            panic!("global mask must mask");
        };
        let masked: Value = serde_json::from_str(&masked).expect("masked json");
        assert_eq!(
            masked["choices"][0]["message"]["content"],
            json!("mail [REDACTED] please")
        );
        assert_eq!(masked["model"], json!("big-pickle"));
        assert_eq!(masked["usage"]["completion_tokens"], json!(5));
        // Apikey scope wins over model: warn passes original.
        assert_eq!(
            outbound_scan(&store, &raw, "k1", "big-pickle", body, now),
            Verdict::Pass
        );
        // Plain-text body under global mask (other model).
        assert_eq!(
            outbound_scan(&store, &raw, "", "other", "mail jane@example.com", now),
            Verdict::Masked("mail [REDACTED]".to_string())
        );
        // Clean body: pass, no new audit.
        let before = store.list_logs(10).expect("logs").len();
        assert_eq!(
            outbound_scan(
                &store,
                &raw,
                "",
                "other",
                r#"{"choices":[{"message":{"content":"hi"}}]}"#,
                now
            ),
            Verdict::Pass
        );
        assert_eq!(store.list_logs(10).expect("logs").len(), before);
        // Oversize: fail-open pass, audited outbound.
        let oversize = "x".repeat(MAX_SCAN_BODY + 1);
        assert_eq!(
            outbound_scan(&store, &raw, "", "other", &oversize, now),
            Verdict::Pass
        );
        let logs = store.list_logs(20).expect("logs");
        let outbound: Vec<&LogRow> = logs
            .iter()
            .filter(|row| row.direction == "outbound")
            .collect();
        assert_eq!(outbound.len(), 5, "{logs:?}");
        let actions: Vec<&str> = outbound.iter().map(|row| row.action.as_str()).collect();
        for want in ["block", "mask", "warn", "fail_open"] {
            assert!(actions.contains(&want), "{actions:?} lacks {want}");
        }
        assert!(
            outbound
                .iter()
                .all(|row| row.model == "big-pickle" || row.model == "other"),
            "audit carries requested model"
        );
        assert!(
            !serde_json::to_string(&logs)
                .expect("logs json")
                .contains("jane@example.com"),
            "matched text never logged outbound"
        );
        // Provider/chain views stay stored_not_resolved; model
        // view reports its configured (outbound) action.
        let view = |scope: &str| {
            Policy {
                id: "x".to_string(),
                tenant_id: TENANT.to_string(),
                scope: scope.to_string(),
                scope_id: "s".to_string(),
                name: "n".to_string(),
                enabled: true,
                config: r#"{"detectors":["pii"],"action":"block"}"#.to_string(),
                created_at: String::new(),
                updated_at: String::new(),
            }
            .view()["effectiveAction"]
                .clone()
        };
        assert_eq!(view("model"), json!("block"));
        assert_eq!(view("provider"), json!("stored_not_resolved"));
        assert_eq!(view("chain"), json!("stored_not_resolved"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn store_file_is_0600() {
        let (store, dir) = temp_store("mode");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(store.path())
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
