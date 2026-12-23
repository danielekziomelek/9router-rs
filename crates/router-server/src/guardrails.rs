//! Guardrails log-only unit: inbound PII / prompt-injection /
//! secrets detectors with policy CRUD and audit logs/stats.
//!
//! Ported from 9router-go `internal/guardrails`
//! (`types`/`detectors`/`engine`/`resolver`/`middleware`),
//! `internal/handlers/dashboard/guardrails.go` and
//! `internal/db/guardrails.go` @ `82f140b` under rust-anything
//! (projection recording; the bridge refuses the engine/store
//! exports — pointer/interface/`any` shapes). decolua/9router
//! @ `44e0aa4` has no guardrails counterpart, so Go governs.
//!
//! Log-only clamp (the unit brief): a configured
//! `warn`/`mask`/`block` action is stored and reported
//! honestly (`effectiveAction: "log_only"` on policy views, a
//! clamp note in the audit reason) but never mutates or blocks
//! a request; outbound scanning, masking and blocking are
//! named remainders. `guardrailsEnabled` is typed with
//! default `false` (opt-in; Go defaults on — divergence,
//! because a log-only tap must not start recording findings
//! on an install that never asked). Matched text never enters
//! logs: findings carry detector/entity/span/severity and a
//! redaction label only. Every failure is fail-open.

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
/// Inbound resolution honesty: the tap target carries no
/// provider/model/chain, so only global + apikey policies
/// resolve inbound; provider/model/chain rows are stored
/// (Go resolver parity) but never resolved on this path.
pub const SCOPE_NOTE: &str = "inbound resolves global + apikey only; provider/model/chain policies are stored, not resolved inbound";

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

/// Outcome of one scan. `action` is the effective (clamped)
/// action; `configured_action` is what the policy asked for.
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

/// Clamp a configured action to what this unit enforces:
/// `allow` stays, everything else is `log_only`.
pub fn clamp_action(action: &str) -> &'static str {
    if action == "allow" {
        "allow"
    } else {
        "log_only"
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

/// A resolved policy engine (Go `Engine`, log-only clamped).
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

    /// Go `Engine.Scan`, clamped: findings identical, the
    /// action never exceeds `log_only`, nothing is mutated.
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
            action: clamp_action(&self.action).to_string(),
            configured_action: self.action.clone(),
            findings,
        }
    }

    /// Go `Engine.ScanJSON` findings half: walk every string
    /// value (map values scanned with their key in front so
    /// the labelled detector fires), never mutate the payload.
    pub fn scan_json(&self, payload: &Value) -> Decision {
        if !self.enabled() {
            return Decision::allow(&self.action);
        }
        let mut findings = Vec::new();
        self.walk(payload, &mut findings);
        if findings.is_empty() {
            return Decision::allow(&self.action);
        }
        Decision {
            action: clamp_action(&self.action).to_string(),
            configured_action: self.action.clone(),
            findings,
        }
    }

    fn walk(&self, value: &Value, findings: &mut Vec<Finding>) {
        match value {
            Value::String(text) => {
                findings.extend(self.scan(text).findings);
            }
            Value::Object(map) => {
                for (key, val) in map {
                    if let Value::String(text) = val {
                        let prefix = key.len() + 2;
                        let decision = self.scan(&format!("{key}: {text}"));
                        findings.extend(split_map_findings(prefix, decision.findings));
                    } else {
                        self.walk(val, findings);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.walk(item, findings);
                }
            }
            _ => {}
        }
    }
}

/// Go `splitMapFindings` audit half: key-only matches keep
/// key-relative offsets, label-spanning matches rebase to
/// the value with a flat mask, value matches rebase.
fn split_map_findings(prefix: usize, findings: Vec<Finding>) -> Vec<Finding> {
    let mut kept = Vec::new();
    for finding in findings {
        if finding.end <= prefix {
            kept.push(finding);
        } else if finding.start < prefix {
            kept.push(Finding {
                start: 0,
                end: finding.end - prefix,
                redacted: REDACT_MASK.to_string(),
                ..finding
            });
        } else {
            kept.push(Finding {
                start: finding.start - prefix,
                end: finding.end - prefix,
                ..finding
            });
        }
    }
    kept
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
    /// Wire view: Go shape plus the honest clamp report.
    pub fn view(&self) -> Value {
        let configured = parse_policy_config(&self.config)
            .map_or_else(|_| "log_only".to_string(), |cfg| cfg.action);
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
            "effectiveAction": clamp_action(&configured),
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

/// Audit row for one firing decision. The reason names the
/// clamp when the configured action exceeds log-only.
pub fn audit_row(decision: &Decision, api_key_id: &str, model: &str) -> LogRow {
    let reason = if decision.configured_action == "log_only" {
        String::new()
    } else {
        format!(
            "configured action {} clamped to log_only (mask/block deferred)",
            decision.configured_action
        )
    };
    LogRow {
        tenant_id: TENANT.to_string(),
        api_key_id: api_key_id.to_string(),
        model: model.to_string(),
        detector: detector_names(&decision.findings),
        direction: "inbound".to_string(),
        action: "log_only".to_string(),
        severity: highest_severity(&decision.findings).to_string(),
        reason,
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
    let head = format!("guardrails: {state} (log-only; warn/mask/block clamped to log_only)");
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
/// parity, `effectiveAction` added to policy views.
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

/// Inbound log-only tap (Go `guardrails.Inbound`, clamped):
/// scan the JSON object body under the resolved global +
/// apikey policy and audit any firing. Never mutates, never
/// blocks, fail-open on every error; matched text is never
/// logged (the audit row carries spans/labels only).
pub fn inbound_scan(
    store: &Store,
    raw_settings: &Map<String, Value>,
    api_key_id: &str,
    body: &str,
    now_ms: i64,
) {
    if !guardrails_enabled(raw_settings) || body.is_empty() || body.len() > MAX_SCAN_BODY {
        return;
    }
    let Ok(policies) = store.all_enabled_policies() else {
        return;
    };
    let target = Target {
        api_key_id: api_key_id.to_string(),
        ..Target::default()
    };
    let Some(engine) = resolve_engine(&policies, &target) else {
        return;
    };
    if !engine.enabled() {
        return;
    }
    let Ok(payload) = serde_json::from_str::<Value>(body) else {
        return;
    };
    if !payload.is_object() {
        return;
    }
    let decision = engine.scan_json(&payload);
    if decision.findings.is_empty() {
        return;
    }
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut row = audit_row(&decision, api_key_id, &model);
    if let Err(error) = store.insert_log(&mut row, now_ms) {
        // Best-effort audit (Go guardrailAudit): visible in
        // the error log, never fails the request, and the
        // error carries no matched text.
        tracing::warn!(%error, "guardrails audit write failed");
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
    fn clamp_never_mutates_or_blocks() {
        for action in ["warn", "mask", "block"] {
            let engine = Engine::new(&["secrets".to_string()], action, &[]);
            let decision = engine.scan("key sk-abcdefghijklmnopqrstuvwxyz0123");
            assert_eq!(decision.action, "log_only", "{action}");
            assert_eq!(decision.configured_action, action);
            assert_eq!(decision.findings.len(), 1);
            assert_eq!(decision.findings[0].redacted, "[REDACTED]");
        }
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
        assert_eq!(payload, before, "payload byte-identical");
        assert_eq!(decision.action, "log_only");
        assert_eq!(decision.findings.len(), 1);
        assert_eq!(decision.findings[0].detector, "labelled_secret");
        assert_eq!(decision.findings[0].start, 0);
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
    fn dashboard_crud_logs_stats_and_clamp_report() {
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
        assert_eq!(view["effectiveAction"], json!("log_only"));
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
        // Inbound tap audits without matched text.
        let mut raw = Map::new();
        raw.insert("guardrailsEnabled".to_string(), json!(true));
        inbound_scan(
            &store,
            &raw,
            "",
            r#"{"model":"m","messages":[{"content":"mail jane@example.com"}]}"#,
            now,
        );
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
        assert_eq!(logs[0]["action"], json!("log_only"));
        assert!(
            logs[0]["reason"]
                .as_str()
                .is_some_and(|r| r.contains("clamped to log_only"))
        );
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
        // Disabled tap records nothing.
        inbound_scan(
            &store,
            &Map::new(),
            "",
            r#"{"messages":[{"content":"mail jane@example.com"}]}"#,
            now,
        );
        assert_eq!(store.list_logs(10).expect("logs").len(), 1);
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
        assert!(line.contains("guardrails: off (log-only"), "{line}");
        assert!(line.contains("audit logs 2"), "{line}");
        assert!(line.contains("retention 90d, max 10000 rows"), "{line}");
        assert!(line.contains("global + apikey only"), "{line}");
        // Enabled state reads the typed setting.
        std::fs::write(
            router_core::config_store::config_file(&dir),
            br#"{"guardrailsEnabled":true}"#,
        )
        .expect("config");
        assert!(doctor_line(&dir).contains("guardrails: on (log-only"));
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
