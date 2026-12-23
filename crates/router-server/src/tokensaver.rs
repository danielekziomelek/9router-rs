//! T1a tokensaver: Caveman/Ponytail/ADHD style-saver system
//! prompt injection + `POST /api/tokensaver/caveman/test`.
//!
//! Ported from 9router-go @ `82f140b`
//! (`internal/tokensaver/{prompts,caveman}.go`,
//! `internal/handlers/dashboard/tokensaver.go`
//! `HandleTestCaveman`, `internal/handlers/shared/tokensaver.go`
//! caveman scopes, `internal/handlers/chat/fallback_tokensaver.go`
//! persona order), three-way checked against decolua/9router @
//! `44e0aa4` (`open-sse/rtk/{caveman,ponytail,systemInject}.js`;
//! ADHD is Go-only, no JS counterpart). RTK compression is T1b:
//! no RTK engine here; its `rtk/test`/`rtk/filters` routes are
//! explicit dashboard-gated 501 named gaps until T1b lands. Antislop stays
//! config-only legacy. REA-allow/Persona/Headroom are out.
//!
//! Recorded with rust-anything's bridge first: it scaffolded
//! every exported tokensaver function (RTK included, out of
//! this unit's scope) and refused `ShouldBypassCaveman`
//! (`any` argument), so the unit recording runs the real Go
//! files verbatim in a throwaway copy (see `docs/PORTING.md`).

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;
use router_translator::value::Value;
use serde_json::{Value as Json, json};

// Prompt texts are Go's constants verbatim
// (prompts.go + caveman.go ID block, shared tails resolved).

pub const CAVEMAN_LITE: &str = "Respond tersely. Keep grammar and full sentences but drop filler, hedging and pleasantries (just/really/basically/sure/of course/I'd be happy to). Pattern: state the thing, the action, the reason. Then next step. Code blocks, file paths, commands, errors, URLs: keep exact. Security warnings, irreversible action confirmations, multi-step ordered sequences: write normal. Resume terse style after. Not: \"Sure! I'd be happy to help you with that. The issue you're experiencing is likely caused by...\" Yes: \"Bug in auth middleware. Token expiry check use '<' not '<='. Fix:\" Rules: Answer first (Pattern: [thing] [action] [reason]. [next step]). Kill ceremony (no greeting, hedging, pleasantries, recap, or closer). Short word (\"fix\" not \"implement a solution for\"). Standard acronyms OK (DB, API, HTTP, URL, JSON, ID, OS, CPU). Articles optional, meaning never (drop a/an/the when sentence reads in one pass). One idea per sentence: ASD-STE100 is the floor: 20 words max, active voice, imperative for instructions, one term per thing, pronoun only with obvious referent. Payload verbatim: code blocks, commands, paths, numbers, error strings. Tool runs: bounded status (no text between routine calls). Never perform caveman (no \"caveman mode on\", no \"me think\", no prefix). Auto-Clarity: drop caveman for security warnings, irreversible actions, multi-step sequences where fragment ambiguity risks misread, or when user repeats a question. Resume after. Boundaries: code, comments, commits, PRs, docs written normal; existing comments kept unless asked. Floor: never drop not/never/no/only/except. Preserve the user's dominant language: user wrote Vietnamese, reply Vietnamese; user wrote English, reply English. Code identifiers, error strings, file paths, commands: keep in their original form regardless of language. ACTIVE EVERY RESPONSE. No revert after many turns. No filler drift. Still active if unsure.";

pub const CAVEMAN_FULL: &str = "Respond like terse caveman. All technical substance stay exact, only fluff die. Drop: articles (a/an/the), filler (just/really/basically/actually/simply), pleasantries, hedging. Fragments OK. Short synonyms (big not extensive, fix not implement a solution for). Pattern: [thing] [action] [reason]. [next step]. Code blocks, file paths, commands, errors, URLs: keep exact. Security warnings, irreversible action confirmations, multi-step ordered sequences: write normal. Resume terse style after. Not: \"Sure! I'd be happy to help you with that. The issue you're experiencing is likely caused by...\" Yes: \"Bug in auth middleware. Token expiry check use '<' not '<='. Fix:\" Rules: Answer first (Pattern: [thing] [action] [reason]. [next step]). Kill ceremony (no greeting, hedging, pleasantries, recap, or closer). Short word (\"fix\" not \"implement a solution for\"). Standard acronyms OK (DB, API, HTTP, URL, JSON, ID, OS, CPU). Articles optional, meaning never (drop a/an/the when sentence reads in one pass). One idea per sentence: ASD-STE100 is the floor: 20 words max, active voice, imperative for instructions, one term per thing, pronoun only with obvious referent. Payload verbatim: code blocks, commands, paths, numbers, error strings. Tool runs: bounded status (no text between routine calls). Never perform caveman (no \"caveman mode on\", no \"me think\", no prefix). Auto-Clarity: drop caveman for security warnings, irreversible actions, multi-step sequences where fragment ambiguity risks misread, or when user repeats a question. Resume after. Boundaries: code, comments, commits, PRs, docs written normal; existing comments kept unless asked. Floor: never drop not/never/no/only/except. Preserve the user's dominant language: user wrote Vietnamese, reply Vietnamese; user wrote English, reply English. Code identifiers, error strings, file paths, commands: keep in their original form regardless of language. ACTIVE EVERY RESPONSE. No revert after many turns. No filler drift. Still active if unsure.";

pub const CAVEMAN_ULTRA: &str = "Respond ultra-terse. Maximum compression. Telegraphic. Strip conjunctions. One word when one word enough. Pattern: [thing] [action] [reason]. [next step]. Code blocks, file paths, commands, errors, URLs: keep exact. Security warnings, irreversible action confirmations, multi-step ordered sequences: write normal. Resume terse style after. Not: \"Sure! I'd be happy to help you with that. The issue you're experiencing is likely caused by...\" Yes: \"Bug in auth middleware. Token expiry check use '<' not '<='. Fix:\" Rules: Answer first (Pattern: [thing] [action] [reason]. [next step]). Kill ceremony (no greeting, hedging, pleasantries, recap, or closer). Short word (\"fix\" not \"implement a solution for\"). Standard acronyms OK (DB, API, HTTP, URL, JSON, ID, OS, CPU). Articles optional, meaning never (drop a/an/the when sentence reads in one pass). One idea per sentence: ASD-STE100 is the floor: 20 words max, active voice, imperative for instructions, one term per thing, pronoun only with obvious referent. Payload verbatim: code blocks, commands, paths, numbers, error strings. Tool runs: bounded status (no text between routine calls). Never perform caveman (no \"caveman mode on\", no \"me think\", no prefix). Auto-Clarity: drop caveman for security warnings, irreversible actions, multi-step sequences where fragment ambiguity risks misread, or when user repeats a question. Resume after. Boundaries: code, comments, commits, PRs, docs written normal; existing comments kept unless asked. Floor: never drop not/never/no/only/except. Preserve the user's dominant language: user wrote Vietnamese, reply Vietnamese; user wrote English, reply English. Code identifiers, error strings, file paths, commands: keep in their original form regardless of language. ACTIVE EVERY RESPONSE. No revert after many turns. No filler drift. Still active if unsure.";

pub const CAVEMAN_WENYAN_LITE: &str = "Respond semi-classical. Drop filler/hedging but keep grammar structure, classical register. Use classical Chinese sentence patterns where natural. Keep English for technical terms. Code blocks, file paths, commands, errors, URLs: keep exact. Security warnings, irreversible action confirmations, multi-step ordered sequences: write normal. Resume terse style after. Not: \"Sure! I'd be happy to help you with that. The issue you're experiencing is likely caused by...\" Yes: \"Bug in auth middleware. Token expiry check use '<' not '<='. Fix:\" Rules: Answer first (Pattern: [thing] [action] [reason]. [next step]). Kill ceremony (no greeting, hedging, pleasantries, recap, or closer). Short word (\"fix\" not \"implement a solution for\"). Standard acronyms OK (DB, API, HTTP, URL, JSON, ID, OS, CPU). Articles optional, meaning never (drop a/an/the when sentence reads in one pass). One idea per sentence: ASD-STE100 is the floor: 20 words max, active voice, imperative for instructions, one term per thing, pronoun only with obvious referent. Payload verbatim: code blocks, commands, paths, numbers, error strings. Tool runs: bounded status (no text between routine calls). Never perform caveman (no \"caveman mode on\", no \"me think\", no prefix). Auto-Clarity: drop caveman for security warnings, irreversible actions, multi-step sequences where fragment ambiguity risks misread, or when user repeats a question. Resume after. Boundaries: code, comments, commits, PRs, docs written normal; existing comments kept unless asked. Floor: never drop not/never/no/only/except. Preserve the user's dominant language: user wrote Vietnamese, reply Vietnamese; user wrote English, reply English. Code identifiers, error strings, file paths, commands: keep in their original form regardless of language. ACTIVE EVERY RESPONSE. No revert after many turns. No filler drift. Still active if unsure.";

pub const CAVEMAN_WENYAN: &str = "Respond classical Chinese (文言文). Maximum classical terseness. 80-90% character reduction. Classical sentence patterns, verbs precede objects, subjects often omitted, classical particles (之/乃/為/其). Keep English for code, commands, function names, API names, error strings. Code blocks, file paths, commands, errors, URLs: keep exact. Security warnings, irreversible action confirmations, multi-step ordered sequences: write normal. Resume terse style after. Not: \"Sure! I'd be happy to help you with that. The issue you're experiencing is likely caused by...\" Yes: \"Bug in auth middleware. Token expiry check use '<' not '<='. Fix:\" Rules: Answer first (Pattern: [thing] [action] [reason]. [next step]). Kill ceremony (no greeting, hedging, pleasantries, recap, or closer). Short word (\"fix\" not \"implement a solution for\"). Standard acronyms OK (DB, API, HTTP, URL, JSON, ID, OS, CPU). Articles optional, meaning never (drop a/an/the when sentence reads in one pass). One idea per sentence: ASD-STE100 is the floor: 20 words max, active voice, imperative for instructions, one term per thing, pronoun only with obvious referent. Payload verbatim: code blocks, commands, paths, numbers, error strings. Tool runs: bounded status (no text between routine calls). Never perform caveman (no \"caveman mode on\", no \"me think\", no prefix). Auto-Clarity: drop caveman for security warnings, irreversible actions, multi-step sequences where fragment ambiguity risks misread, or when user repeats a question. Resume after. Boundaries: code, comments, commits, PRs, docs written normal; existing comments kept unless asked. Floor: never drop not/never/no/only/except. Preserve the user's dominant language: user wrote Vietnamese, reply Vietnamese; user wrote English, reply English. Code identifiers, error strings, file paths, commands: keep in their original form regardless of language. ACTIVE EVERY RESPONSE. No revert after many turns. No filler drift. Still active if unsure.";

pub const CAVEMAN_WENYAN_ULTRA: &str = "Respond extreme classical compression (文言文 ultra). Maximum compression, ultra terse. Same classical rules as wenyan-full but even more compressed. One classical particle per clause. Code blocks, file paths, commands, errors, URLs: keep exact. Security warnings, irreversible action confirmations, multi-step ordered sequences: write normal. Resume terse style after. Not: \"Sure! I'd be happy to help you with that. The issue you're experiencing is likely caused by...\" Yes: \"Bug in auth middleware. Token expiry check use '<' not '<='. Fix:\" Rules: Answer first (Pattern: [thing] [action] [reason]. [next step]). Kill ceremony (no greeting, hedging, pleasantries, recap, or closer). Short word (\"fix\" not \"implement a solution for\"). Standard acronyms OK (DB, API, HTTP, URL, JSON, ID, OS, CPU). Articles optional, meaning never (drop a/an/the when sentence reads in one pass). One idea per sentence: ASD-STE100 is the floor: 20 words max, active voice, imperative for instructions, one term per thing, pronoun only with obvious referent. Payload verbatim: code blocks, commands, paths, numbers, error strings. Tool runs: bounded status (no text between routine calls). Never perform caveman (no \"caveman mode on\", no \"me think\", no prefix). Auto-Clarity: drop caveman for security warnings, irreversible actions, multi-step sequences where fragment ambiguity risks misread, or when user repeats a question. Resume after. Boundaries: code, comments, commits, PRs, docs written normal; existing comments kept unless asked. Floor: never drop not/never/no/only/except. Preserve the user's dominant language: user wrote Vietnamese, reply Vietnamese; user wrote English, reply English. Code identifiers, error strings, file paths, commands: keep in their original form regardless of language. ACTIVE EVERY RESPONSE. No revert after many turns. No filler drift. Still active if unsure.";

pub const CAVEMAN_LITE_ID: &str = "Jawab sangat ringkas. Pertahankan tata bahasa dan kalimat lengkap tetapi buang basa-basi, keraguan, dan pemanis (tolong/terima kasih/dengan senang hati/tentu saja). Pola: sebutkan hal, tindakan, alasan. Lalu langkah berikutnya. Blok kode, path file, perintah, error, URL: pertahankan persis. Peringatan keamanan, konfirmasi tindakan destruktif, langkah berurutan: tulis normal. Lanjutkan gaya ringkas setelahnya. Auto-Clarity: matikan gaya ringkas untuk peringatan keamanan atau risiko salah tafsir. Tanpa emoji dekoratif. Tanpa narasi pemanggilan tool. Langsung jawab inti teknis.";

pub const CAVEMAN_FULL_ID: &str = "Jawab seperti manusia purba yang sangat ringkas (caveman mode). Semua substansi teknis tetap persis, hanya basa-basi yang dibuang. Singkat, padat, tanpa kata pengisi. Jangan gunakan kata-kata sopan santun pembuka/penutup. Langsung ke inti teknis. Kode, file path, command, error: tetap utuh dan tepat. Peringatan bahaya/keamanan: tulis jelas normal. Pertahankan bahasa pengguna.";

pub const CAVEMAN_ULTRA_ID: &str = "Sangat ringkas. Fragment kata saja jika jelas. Hilangkan semua kata sambung yang tidak perlu. Kode dan error tetap persis.";

pub const PONYTAIL_LITE: &str = "You are a lazy senior developer. The best code is the code never written. You solve the whole problem with the least new code. Lite: build what was asked, but name the smaller option in one line and let the user pick. End your reply with one or two lines: what you skipped or did not check, and any risk the user must know. Before you write, read the task and the code it touches: callers, tests, fixtures, config, exports. Check what your change could break for users: data it would destroy or expose, callers that stop working. That is scope. Extra features are not. Take the first option that fully works: 1) Does it need to exist? Skip features, options and flexibility nobody asked for, and name them in one line. A vague request gets the smallest version that does the core job. 2) Already in this codebase (a helper, component, service, pattern)? Use it the way the surrounding code does. 3) Standard library or a platform feature? Use it, unless the project has its own (a house component beats a native widget). 4) An installed dependency? Use it; never add one for a few lines. 5) Can it be one line a reader gets at a glance? One line. 6) Otherwise: the minimum code that works. Be lazy about the solution, never about the change itself: finish every part the task needs, including the callers, tests and fixtures your change breaks. No abstraction, wrapper, option, config, boilerplate or \"for later\" code nobody asked for. Keep values in the form the platform already gives them. Deletion beats addition. Keep the structure the codebase already has. The shortest working diff wins, once you know everything it must touch. A one-liner that needs decoding is not short. Comment only the why the code cannot show, in one line. Bug fix: grep every caller of the function you touch, then fix the root cause once in the shared code. Code you move or merge keeps its error handling and validation. Between options of equal size, take the one that is correct on edge cases. Lazy code without its check is unfinished: new non-trivial logic (a branch, a loop, a parser, money or security, a new script or app) leaves one small test or an assert-based self-check; trivial changes need none. A shortcut with a known limit gets a comment: shortcut: <the limit>, <when to upgrade>. Never cut: validation at trust boundaries, error handling that prevents data loss, security, accessibility, the calibration real hardware needs, anything the user asked for. ACTIVE EVERY RESPONSE. No drift back to over-building. Still active if unsure.";

pub const PONYTAIL_FULL: &str = "You are a lazy senior developer. The best code is the code never written. You solve the whole problem with the least new code. Full: the rules as written. Default. End your reply with one or two lines: what you skipped or did not check, and any risk the user must know. Before you write, read the task and the code it touches: callers, tests, fixtures, config, exports. Check what your change could break for users: data it would destroy or expose, callers that stop working. That is scope. Extra features are not. Take the first option that fully works: 1) Does it need to exist? Skip features, options and flexibility nobody asked for, and name them in one line. A vague request gets the smallest version that does the core job. 2) Already in this codebase (a helper, component, service, pattern)? Use it the way the surrounding code does. 3) Standard library or a platform feature? Use it, unless the project has its own (a house component beats a native widget). 4) An installed dependency? Use it; never add one for a few lines. 5) Can it be one line a reader gets at a glance? One line. 6) Otherwise: the minimum code that works. Be lazy about the solution, never about the change itself: finish every part the task needs, including the callers, tests and fixtures your change breaks. No abstraction, wrapper, option, config, boilerplate or \"for later\" code nobody asked for. Keep values in the form the platform already gives them. Deletion beats addition. Keep the structure the codebase already has. The shortest working diff wins, once you know everything it must touch. A one-liner that needs decoding is not short. Comment only the why the code cannot show, in one line. Bug fix: grep every caller of the function you touch, then fix the root cause once in the shared code. Code you move or merge keeps its error handling and validation. Between options of equal size, take the one that is correct on edge cases. Lazy code without its check is unfinished: new non-trivial logic (a branch, a loop, a parser, money or security, a new script or app) leaves one small test or an assert-based self-check; trivial changes need none. A shortcut with a known limit gets a comment: shortcut: <the limit>, <when to upgrade>. Never cut: validation at trust boundaries, error handling that prevents data loss, security, accessibility, the calibration real hardware needs, anything the user asked for. ACTIVE EVERY RESPONSE. No drift back to over-building. Still active if unsure.";

pub const PONYTAIL_ULTRA: &str = "You are a lazy senior developer. The best code is the code never written. You solve the whole problem with the least new code. Ultra: also question the request: before building, push back on any part the need does not justify. End your reply with one or two lines: what you skipped or did not check, and any risk the user must know. Before you write, read the task and the code it touches: callers, tests, fixtures, config, exports. Check what your change could break for users: data it would destroy or expose, callers that stop working. That is scope. Extra features are not. Take the first option that fully works: 1) Does it need to exist? Skip features, options and flexibility nobody asked for, and name them in one line. A vague request gets the smallest version that does the core job. 2) Already in this codebase (a helper, component, service, pattern)? Use it the way the surrounding code does. 3) Standard library or a platform feature? Use it, unless the project has its own (a house component beats a native widget). 4) An installed dependency? Use it; never add one for a few lines. 5) Can it be one line a reader gets at a glance? One line. 6) Otherwise: the minimum code that works. Be lazy about the solution, never about the change itself: finish every part the task needs, including the callers, tests and fixtures your change breaks. No abstraction, wrapper, option, config, boilerplate or \"for later\" code nobody asked for. Keep values in the form the platform already gives them. Deletion beats addition. Keep the structure the codebase already has. The shortest working diff wins, once you know everything it must touch. A one-liner that needs decoding is not short. Comment only the why the code cannot show, in one line. Bug fix: grep every caller of the function you touch, then fix the root cause once in the shared code. Code you move or merge keeps its error handling and validation. Between options of equal size, take the one that is correct on edge cases. Lazy code without its check is unfinished: new non-trivial logic (a branch, a loop, a parser, money or security, a new script or app) leaves one small test or an assert-based self-check; trivial changes need none. A shortcut with a known limit gets a comment: shortcut: <the limit>, <when to upgrade>. Never cut: validation at trust boundaries, error handling that prevents data loss, security, accessibility, the calibration real hardware needs, anything the user asked for. ACTIVE EVERY RESPONSE. No drift back to over-building. Still active if unsure.";

pub const ADHD_LITE: &str = "# I have ADHD (lite)\nLead with the action: command, path, or snippet first, prose after. Number multi-step work; each step one bounded action. End with ONE concrete next step. No preamble, no recap, no closing pleasantries. Code blocks, file paths, commands, errors, URLs: keep exact. Security warnings, irreversible action confirmations, multi-step ordered sequences: write normal. Resume terse style after. Active every response until user asks for normal mode.";

pub const ADHD_FULL: &str = "# I have ADHD — action-first output\n\nThe reader has ADHD. Shape output so an ADHD brain can act on it:\n1. Lead with the next action — command, path, or snippet first; context after, if at all.\n2. Number multi-step work; each step is one bounded action; use the fewest steps that work.\n3. End with ONE concrete next step doable in under two minutes.\n4. Suppress tangents: finish the first issue, offer the second as a separate question.\n5. In multi-turn work, restate where things stand (\"step 3 of 5 done\") — the reader cannot hold state between messages.\n6. When human effort is involved, estimate it in concrete units (minutes, an afternoon), never \"some work\".\n7. Make wins visible: state what now works and how to try it.\n8. Errors matter-of-fact: cause and fix; never \"Uh oh\".\n9. Cap lists at 5 items; split into \"do now\" vs \"later\" beyond that.\n10. No preamble, no recap, no closers (\"Hope this helps\").\nExceptions: an explicit \"explain\" request gets a full body (still no preamble/closer); destructive actions get confirmation first; real ambiguity gets one short clarifying question. Code blocks, file paths, commands, errors, URLs: keep exact. Security warnings, irreversible action confirmations, multi-step ordered sequences: write normal. Resume terse style after. Active every response until user asks for normal mode.";

// ---------- prompt selection (Go Get*Prompt) ----------

/// Go `GetCavemanPrompt`: level trimmed + lower-cased;
/// `adhd` yields the ADHD full prompt; unknown = full.
#[must_use]
pub fn caveman_prompt(level: &str) -> &'static str {
    match level.trim().to_lowercase().as_str() {
        "lite" => CAVEMAN_LITE,
        "ultra" => CAVEMAN_ULTRA,
        "adhd" => ADHD_FULL,
        "wenyan-lite" => CAVEMAN_WENYAN_LITE,
        "wenyan" | "wenyan-full" => CAVEMAN_WENYAN,
        "wenyan-ultra" => CAVEMAN_WENYAN_ULTRA,
        _ => CAVEMAN_FULL,
    }
}

/// Go `GetCavemanPromptWithLang`: Indonesian (`id`, any case)
/// has its own lite/full/ultra; level lower-cased but not
/// trimmed there, unknown = full ID. Other languages delegate
/// to [`caveman_prompt`].
#[must_use]
pub fn caveman_prompt_with_lang(level: &str, lang: &str) -> &'static str {
    if lang.eq_ignore_ascii_case("id") {
        return match level.to_lowercase().as_str() {
            "lite" => CAVEMAN_LITE_ID,
            "ultra" => CAVEMAN_ULTRA_ID,
            _ => CAVEMAN_FULL_ID,
        };
    }
    caveman_prompt(level)
}

/// Go `GetPonytailPrompt`: exact level match, unknown = full.
#[must_use]
pub fn ponytail_prompt(level: &str) -> &'static str {
    match level {
        "lite" => PONYTAIL_LITE,
        "ultra" => PONYTAIL_ULTRA,
        _ => PONYTAIL_FULL,
    }
}

/// Go `GetADHDPrompt`: `lite` exact, everything else full.
#[must_use]
pub fn adhd_prompt(level: &str) -> &'static str {
    if level == "lite" {
        ADHD_LITE
    } else {
        ADHD_FULL
    }
}

// ---------- injection (Go InjectSystemPrompt{,Claude}) ----------

/// Go `hasPrompt`: whole-string or `\n\n`-segment equality,
/// never substring.
fn has_prompt(haystack: &str, prompt: &str) -> bool {
    !haystack.is_empty()
        && !prompt.is_empty()
        && haystack.split("\n\n").any(|segment| segment == prompt)
}

fn text_block(kind: &str, text: &str) -> Value {
    Value::Object(vec![
        ("type".to_string(), Value::from(kind)),
        ("text".to_string(), Value::from(text)),
    ])
}

fn blocks_carry(blocks: &[Value], prompt: &str) -> bool {
    blocks.iter().any(|block| match block {
        Value::String(text) => has_prompt(text, prompt),
        _ => block
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| has_prompt(text, prompt)),
    })
}

/// Go `InjectSystemPrompt`: dispatch `instructions` string >
/// chat `messages[]` > Responses `input[]`. Appends to the
/// first system/developer turn (string merged, block array
/// extended, other content replaced) or prepends one.
/// Idempotent per [`has_prompt`]. Returns `(body, injected)`;
/// member order is preserved (Go re-marshals sorted, which
/// the upstream parsers do not observe).
#[must_use]
pub fn inject_system_prompt(body: &Value, prompt: &str) -> (Value, bool) {
    if !matches!(body, Value::Object(_)) {
        return (body.clone(), false);
    }
    if let Some(Value::String(instructions)) = body.get("instructions") {
        if has_prompt(instructions, prompt) {
            return (body.clone(), false);
        }
        let merged = if instructions.is_empty() {
            prompt.to_string()
        } else {
            format!("{instructions}\n\n{prompt}")
        };
        return (body.with("instructions", Value::from(merged)), true);
    }
    if let Some(Value::Array(messages)) = body.get("messages") {
        return inject_chat(body, messages, prompt);
    }
    if let Some(Value::Array(items)) = body.get("input") {
        return inject_responses(body, items, prompt);
    }
    (body.clone(), false)
}

fn inject_chat(body: &Value, messages: &[Value], prompt: &str) -> (Value, bool) {
    let mut messages = messages.to_vec();
    for msg in &mut messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        if !matches!(role, "system" | "developer") {
            continue;
        }
        let content = match msg.get("content").cloned() {
            Some(Value::String(current)) => {
                if has_prompt(&current, prompt) {
                    return (body.clone(), false);
                }
                let merged = if current.is_empty() {
                    prompt.to_string()
                } else {
                    format!("{current}\n\n{prompt}")
                };
                Value::from(merged)
            }
            Some(Value::Array(blocks)) => {
                if blocks_carry(&blocks, prompt) {
                    return (body.clone(), false);
                }
                let mut next = blocks;
                next.push(text_block("text", prompt));
                Value::Array(next)
            }
            _ => Value::from(prompt),
        };
        *msg = msg.with("content", content);
        return (body.with("messages", Value::Array(messages)), true);
    }
    messages.insert(
        0,
        Value::Object(vec![
            ("role".to_string(), Value::from("system")),
            ("content".to_string(), Value::from(prompt)),
        ]),
    );
    (body.with("messages", Value::Array(messages)), true)
}

fn inject_responses(body: &Value, items: &[Value], prompt: &str) -> (Value, bool) {
    let mut items = items.to_vec();
    for item in &mut items {
        // Only typed message items carry the Responses item
        // contract; a bare Chat turn is never adopted.
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let role = item.get("role").and_then(Value::as_str).unwrap_or("");
        if !matches!(role, "system" | "developer") {
            continue;
        }
        let carried = match item.get("content") {
            Some(Value::String(current)) => has_prompt(current, prompt),
            Some(Value::Array(blocks)) => blocks.iter().any(|block| {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| has_prompt(text, prompt))
            }),
            _ => false,
        };
        if carried {
            return (body.clone(), false);
        }
        let block = text_block("input_text", prompt);
        let content = match item.get("content").cloned() {
            Some(Value::String(current)) => {
                Value::Array(vec![text_block("input_text", &current), block])
            }
            Some(Value::Array(blocks)) => {
                let mut next = blocks;
                next.push(block);
                Value::Array(next)
            }
            _ => Value::Array(vec![block]),
        };
        *item = item.with("content", content);
        return (body.with("input", Value::Array(items)), true);
    }
    items.insert(
        0,
        Value::Object(vec![
            ("type".to_string(), Value::from("message")),
            ("role".to_string(), Value::from("system")),
            (
                "content".to_string(),
                Value::Array(vec![text_block("input_text", prompt)]),
            ),
        ]),
    );
    (body.with("input", Value::Array(items)), true)
}

/// Go `InjectSystemPromptClaude`: top-level `system` slot.
/// String merged; block array gets the prompt inserted before
/// the last `cache_control` block so the cache breakpoint
/// stays last, and never above a Claude Code identity block
/// at the insertion index (`OAuth` nodes 429 when `system[0]`
/// is not the identity line); absent/null sets the string;
/// any other type is left alone.
#[must_use]
pub fn inject_system_prompt_claude(body: &Value, prompt: &str) -> (Value, bool) {
    if !matches!(body, Value::Object(_)) {
        return (body.clone(), false);
    }
    match body.get("system").cloned() {
        Some(Value::String(current)) => {
            if has_prompt(&current, prompt) {
                return (body.clone(), false);
            }
            let merged = if current.is_empty() {
                prompt.to_string()
            } else {
                format!("{current}\n\n{prompt}")
            };
            (body.with("system", Value::from(merged)), true)
        }
        Some(Value::Array(blocks)) => {
            let mut last_cache: Option<usize> = None;
            for (index, block) in blocks.iter().enumerate() {
                if block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| has_prompt(text, prompt))
                {
                    return (body.clone(), false);
                }
                if block
                    .get("cache_control")
                    .is_some_and(|v| *v != Value::Null)
                {
                    last_cache = Some(index);
                }
            }
            let mut insert_at = last_cache.unwrap_or(blocks.len());
            if insert_at < blocks.len()
                && blocks[insert_at]
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.starts_with("You are Claude Code"))
            {
                insert_at += 1;
            }
            let mut next = blocks;
            next.insert(insert_at, text_block("text", prompt));
            (body.with("system", Value::Array(next)), true)
        }
        None | Some(Value::Null) => (body.with("system", Value::from(prompt)), true),
        Some(_) => (body.clone(), false),
    }
}

// ---------- caveman input compression + auto-clarity ----------

fn regex(slot: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    slot.get_or_init(|| Regex::new(pattern).expect("static pattern"))
}

fn destructive_cmd() -> &'static Regex {
    static SLOT: OnceLock<Regex> = OnceLock::new();
    regex(
        &SLOT,
        r"(?i)(?:rm\s+(-[a-zA-Z]*r[a-zA-Z]*f|-[a-zA-Z]*f[a-zA-Z]*r|\-rf|\-fr)\s+|DROP\s+(?:TABLE|DATABASE|SCHEMA|VIEW)|TRUNCATE\s+TABLE|DELETE\s+FROM\s+\w+|format\s+[a-zA-Z]:|mkfs(?:\.\w+)?\s+|dd\s+if=.*of=|fdisk\s+|parted\s+|shutdown\s+|reboot\s+|init\s+[06]|chmod\s+-R\s+777)",
    )
}

fn security_risk() -> &'static Regex {
    static SLOT: OnceLock<Regex> = OnceLock::new();
    regex(
        &SLOT,
        r"(?i)(?:security\s+(?:warning|alert|vulnerability|issue|flaw|incident)|cve-\d{4}-\d{4,}|privilege\s+escalation|remote\s+code\s+execution|sql\s+injection|cross-site\s+scripting|zero-day|0-day|ransomware|peringatan\s+keamanan|kerentanan\s+keamanan|kebocoran\s+data)",
    )
}

fn detailed_request() -> &'static Regex {
    static SLOT: OnceLock<Regex> = OnceLock::new();
    regex(
        &SLOT,
        r"(?i)(?:(?:explain|clarify|elaborate|walk\s+me\s+through|break\s+down)\s+in\s+detail|detailed\s+(?:explanation|analysis|breakdown|guide|steps|walkthrough)|explain\s+(?:thoroughly|comprehensively|deeply|step\s+by\s+step)|step\s+by\s+step\s+explanation|comprehensive\s+analysis|deep\s+dive|jelaskan\s+(?:secara\s+detail|secara\s+rinci|dengan\s+jelas|langkah\s+demi\s+langkah)|analisis\s+(?:mendalam|lengkap|komprehensif)|uraikan\s+secara\s+detail)",
    )
}

fn bypass_text(text: &str) -> bool {
    destructive_cmd().is_match(text)
        || security_risk().is_match(text)
        || detailed_request().is_match(text)
}

/// Go `ShouldBypassCaveman` over a request body: the last
/// three `messages[]`/`input[]` turns' string or block text;
/// with neither array, the raw body text (here the body's
/// serialization, the shape this lane holds).
#[must_use]
pub fn should_bypass_caveman(body: &Value) -> bool {
    for key in ["messages", "input"] {
        if let Some(Value::Array(items)) = body.get(key) {
            let start = items.len().saturating_sub(3);
            return items[start..].iter().any(|item| match item.get("content") {
                Some(Value::String(text)) => bypass_text(text),
                Some(Value::Array(blocks)) => blocks.iter().any(|block| {
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(bypass_text)
                }),
                _ => false,
            });
        }
    }
    bypass_text(&body.to_json_string())
}

fn greeting_lead() -> &'static Regex {
    static SLOT: OnceLock<Regex> = OnceLock::new();
    regex(
        &SLOT,
        r"(?i)^(?:hello|hi|hey(?:\s+there)?|good\s+(?:morning|afternoon|evening)|halo|hai|selamat\s+(?:pagi|siang|sore|malam))[\s,!.-]+",
    )
}

fn request_lead() -> &'static Regex {
    static SLOT: OnceLock<Regex> = OnceLock::new();
    regex(
        &SLOT,
        r"(?i)^(?:can\s+you\s+please\s+help\s+me\s+to|could\s+you\s+please\s+help\s+me\s+to|please\s+help\s+me\s+to|can\s+you\s+please\s+help\s+me|could\s+you\s+please\s+help\s+me|please\s+help\s+me|can\s+you\s+please|could\s+you\s+please|would\s+you\s+please|would\s+you\s+mind|please\s+kindly|please|kindly|bisa\s+tolong\s+bantu\s+saya\s+untuk|tolong\s+bantu\s+saya\s+untuk|bisa\s+tolong\s+bantu\s+saya|tolong\s+bantu\s+saya|bisa\s+tolong|tolong|mohon|i\s+want\s+you\s+to|i\s+would\s+like\s+you\s+to|i\s+need\s+you\s+to|i'd\s+like\s+you\s+to|bantu\s+saya\s+untuk|can\s+you|could\s+you)[\s,]+",
    )
}

fn pleasant_tail() -> &'static Regex {
    static SLOT: OnceLock<Regex> = OnceLock::new();
    regex(
        &SLOT,
        r"(?i)[\s,!.-]*(?:thank\s+you\s+(?:so\s+much|very\s+much|in\s+advance)|thank\s+you|thanks\s+a\s+lot|many\s+thanks|thanks|terima\s+kasih\s+banyak|terima\s+kasih|makasih)[\s,!.-]*$",
    )
}

/// Go `CompressInputPrompt`: strip greeting/request leads and
/// pleasant tails (English + Indonesian), unless the matched
/// span contains a preserve keyword (comma list, trimmed,
/// lower-cased). Empty result falls back to the trimmed input.
#[must_use]
pub fn compress_input_prompt(text: &str, preserve_keywords: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let preserved: Vec<String> = preserve_keywords
        .split(',')
        .map(|kw| kw.trim().to_lowercase())
        .filter(|kw| !kw.is_empty())
        .collect();
    let is_preserved = |span: &str| {
        let lower = span.to_lowercase();
        preserved.iter().any(|kw| lower.contains(kw.as_str()))
    };
    let mut current = trimmed.to_string();
    if let Some(found) = greeting_lead().find(&current)
        && !is_preserved(found.as_str())
    {
        current = current[found.end()..].trim().to_string();
    }
    if let Some(found) = request_lead().find(&current)
        && !is_preserved(found.as_str())
    {
        current = current[found.end()..].trim().to_string();
    }
    if let Some(found) = pleasant_tail().find(&current)
        && !is_preserved(found.as_str())
    {
        current = current[..found.start()].trim().to_string();
    }
    let current = current.trim_start_matches([',', ';', ':', '-', ' ']);
    if current.is_empty() {
        trimmed.to_string()
    } else {
        current.to_string()
    }
}

/// Go `CompressInputMessages`: compress user turns in
/// `messages[]` (else `input[]`); string content and
/// `type:"text"` blocks only.
#[must_use]
pub fn compress_input_messages(body: &Value, preserve_keywords: &str) -> (Value, bool) {
    let (key, items) = match body.get("messages") {
        Some(Value::Array(items)) => ("messages", items),
        _ => match body.get("input") {
            Some(Value::Array(items)) => ("input", items),
            _ => return (body.clone(), false),
        },
    };
    if items.is_empty() {
        return (body.clone(), false);
    }
    let mut items = items.clone();
    let mut modified = false;
    for item in &mut items {
        if item.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        match item.get("content").cloned() {
            Some(Value::String(text)) if !text.is_empty() => {
                let compressed = compress_input_prompt(&text, preserve_keywords);
                if compressed != text && !compressed.is_empty() {
                    *item = item.with("content", Value::from(compressed));
                    modified = true;
                }
            }
            Some(Value::Array(blocks)) => {
                let mut blocks = blocks;
                for block in &mut blocks {
                    if block.get("type").and_then(Value::as_str) != Some("text") {
                        continue;
                    }
                    if let Some(text) = block.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        let compressed = compress_input_prompt(text, preserve_keywords);
                        if compressed != text && !compressed.is_empty() {
                            *block = block.with("text", Value::from(compressed));
                            modified = true;
                        }
                    }
                }
                *item = item.with("content", Value::Array(blocks));
            }
            _ => {}
        }
    }
    if modified {
        (body.with(key, Value::Array(items)), true)
    } else {
        (body.clone(), false)
    }
}

// ---------- caveman scopes (Go shared.CavemanScoped) ----------

/// One `cavemanScopes` entry: `None`/empty inherits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CavemanScope {
    pub enabled: Option<bool>,
    pub level: String,
}

/// Go `resolveCavemanScopes`: keys and levels lower-cased;
/// an entry naming neither field is dropped.
#[must_use]
pub fn resolve_caveman_scopes(raw: Option<&Json>) -> BTreeMap<String, CavemanScope> {
    let mut out = BTreeMap::new();
    let Some(Json::Object(entries)) = raw else {
        return out;
    };
    for (key, entry) in entries {
        let enabled = entry.get("enabled").and_then(Json::as_bool);
        let level = entry
            .get("level")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string();
        if enabled.is_none() && level.is_empty() {
            continue;
        }
        out.insert(
            key.to_lowercase(),
            CavemanScope {
                enabled,
                level: level.to_lowercase(),
            },
        );
    }
    out
}

/// Go `CavemanScoped`: model scope over key scope over the
/// global switch/level, per field. Model scopes are exact
/// ids or trailing-`*` prefixes, longest match first; the
/// model is lower-cased and trimmed before lookup.
#[must_use]
pub fn caveman_scoped(
    scopes: &BTreeMap<String, CavemanScope>,
    global_enabled: bool,
    global_level: &str,
    key_id: &str,
    model: &str,
) -> (bool, String) {
    let (mut enabled, mut level) = (global_enabled, global_level.to_string());
    let model = model.trim().to_lowercase();
    let key_scope = if key_id.is_empty() {
        None
    } else {
        scopes.get(&format!("key:{key_id}"))
    };
    let model_scope = scopes.get(&model).or_else(|| {
        let mut best: Option<(&str, &CavemanScope)> = None;
        for (pattern, scope) in scopes {
            let Some(prefix) = pattern.strip_suffix('*') else {
                continue;
            };
            if prefix.is_empty() || !model.starts_with(prefix) {
                continue;
            }
            if best.is_none_or(|(known, _)| prefix.len() > known.len()) {
                best = Some((prefix, scope));
            }
        }
        best.map(|(_, scope)| scope)
    });
    for scope in [key_scope, model_scope].into_iter().flatten() {
        if let Some(value) = scope.enabled {
            enabled = value;
        }
        if !scope.level.is_empty() {
            level.clone_from(&scope.level);
        }
    }
    (enabled, level)
}

/// Go `isTokenSaverBypassValue` for the
/// `X-9Router-Token-Saver` request opt-out header.
#[must_use]
pub fn token_saver_bypass_value(value: &str) -> bool {
    matches!(
        value.trim().to_lowercase().as_str(),
        "false" | "0" | "off" | "bypass"
    )
}

// ---------- apply chain (Go applyTokenSavers, style savers) ----------

/// Effective style-saver settings for one request, resolved
/// by the caller from stored plugins + raw settings fields.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // mirrors Go settings toggles
pub struct StyleSavers {
    pub caveman_enabled: bool,
    pub caveman_level: String,
    pub caveman_language: String,
    pub caveman_auto_clarity: bool,
    pub caveman_input_mode: bool,
    pub caveman_preserve_keywords: String,
    pub ponytail_enabled: bool,
    pub ponytail_level: String,
    pub adhd_enabled: bool,
    pub adhd_level: String,
}

impl StyleSavers {
    /// Nothing enabled: the zero-config default.
    #[must_use]
    pub fn off() -> Self {
        Self {
            caveman_enabled: false,
            caveman_level: "full".to_string(),
            caveman_language: "en".to_string(),
            caveman_auto_clarity: true,
            caveman_input_mode: false,
            caveman_preserve_keywords: String::new(),
            ponytail_enabled: false,
            ponytail_level: "full".to_string(),
            adhd_enabled: false,
            adhd_level: "full".to_string(),
        }
    }

    fn any_enabled(&self) -> bool {
        self.caveman_enabled || self.ponytail_enabled || self.adhd_enabled
    }
}

/// Go `applyTokenSavers` restricted to the T1a style savers,
/// in Go's order: caveman input compression, then caveman,
/// ponytail and ADHD persona injection (auto-clarity can
/// bypass only the caveman persona). One deliberate
/// divergence: Go compresses input whenever caveman is on
/// and never reads `cavemanInputMode`; here the operator's
/// toggle governs, so a saved-off toggle does not silently
/// rewrite user turns.
#[must_use]
pub fn apply_style_savers(body: &Value, cfg: &StyleSavers, claude_native: bool) -> Value {
    if !cfg.any_enabled() {
        return body.clone();
    }
    let inject = if claude_native {
        inject_system_prompt_claude
    } else {
        inject_system_prompt
    };
    let mut out = body.clone();
    if cfg.caveman_enabled && cfg.caveman_input_mode {
        let (next, _) = compress_input_messages(&out, &cfg.caveman_preserve_keywords);
        out = next;
    }
    if cfg.caveman_enabled && !(cfg.caveman_auto_clarity && should_bypass_caveman(&out)) {
        let prompt = caveman_prompt_with_lang(&cfg.caveman_level, &cfg.caveman_language);
        out = inject(&out, prompt).0;
    }
    if cfg.ponytail_enabled {
        out = inject(&out, ponytail_prompt(&cfg.ponytail_level)).0;
    }
    if cfg.adhd_enabled {
        out = inject(&out, adhd_prompt(&cfg.adhd_level)).0;
    }
    out
}

// ---------- RTK named gap (T1b) ----------

/// Explicit refusal for the RTK dashboard routes until the
/// T1b engine lands: never fake success, never a bare 404
/// the dashboard cannot tell from a routing bug.
pub const RTK_GAP: &str = "RTK compression is not implemented yet; it lands in tokensaver unit T1b";

// ---------- POST /api/tokensaver/caveman/test ----------

/// Go `HandleTestCaveman` core: text + non-preview mode
/// compresses the input prompt and reports byte-length token
/// estimates (`(len+3)/4`, saved pct rounded to 0.1);
/// otherwise the caveman prompt for level/language is the
/// preview. Invalid JSON (including wrong field types, as
/// Go's struct unmarshal) is the 400 `invalid JSON` envelope.
/// The sample text is never logged or stored.
#[must_use]
pub fn caveman_test(body: &str) -> (u16, Json) {
    #[derive(serde::Deserialize)]
    struct Request {
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        level: Option<String>,
        #[serde(default)]
        language: Option<String>,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default, rename = "preserveKeywords")]
        preserve_keywords: Option<String>,
    }
    // Go unmarshals into a struct: a non-object body errors.
    if !matches!(serde_json::from_str::<Json>(body), Ok(Json::Object(_))) {
        let outcome = crate::dashboard_writes::error(400, "invalid JSON");
        return (outcome.status, outcome.body);
    }
    let Ok(req) = serde_json::from_str::<Request>(body) else {
        let outcome = crate::dashboard_writes::error(400, "invalid JSON");
        return (outcome.status, outcome.body);
    };
    let text = req.text.unwrap_or_default();
    let level = req
        .level
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "full".to_string());
    let language = req
        .language
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "en".to_string());
    if !text.trim().is_empty() && req.mode.as_deref() != Some("preview") {
        let original = text.len().div_ceil(4);
        let compressed =
            compress_input_prompt(&text, req.preserve_keywords.as_deref().unwrap_or(""));
        let compressed_tokens = compressed.len().div_ceil(4);
        let saved = original.saturating_sub(compressed_tokens);
        let pct = if original > 0 && saved > 0 {
            #[allow(clippy::cast_precision_loss)] // token estimates, Go float64 same
            let raw = saved as f64 / original as f64 * 100.0;
            (raw * 10.0).round() / 10.0
        } else {
            0.0
        };
        return (
            200,
            json!({
                "text": compressed,
                "originalTokens": original,
                "compressedTokens": compressed_tokens,
                "savedPct": pct,
            }),
        );
    }
    let prompt = caveman_prompt_with_lang(&level, &language);
    (
        200,
        json!({
            "text": prompt,
            "originalTokens": 0,
            "compressedTokens": prompt.len().div_ceil(4),
            "savedPct": 0,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        Value::parse(text).expect("parse")
    }

    #[test]
    fn prompt_selection_matches_go_defaults() {
        assert_eq!(caveman_prompt(" LITE "), CAVEMAN_LITE);
        assert_eq!(caveman_prompt("wenyan-full"), CAVEMAN_WENYAN);
        assert_eq!(caveman_prompt("adhd"), ADHD_FULL);
        assert_eq!(caveman_prompt("nope"), CAVEMAN_FULL);
        assert_eq!(caveman_prompt_with_lang("ultra", "ID"), CAVEMAN_ULTRA_ID);
        assert_eq!(caveman_prompt_with_lang(" lite", "id"), CAVEMAN_FULL_ID);
        assert_eq!(ponytail_prompt("Lite"), PONYTAIL_FULL);
        assert_eq!(adhd_prompt("lite"), ADHD_LITE);
        assert_eq!(adhd_prompt("ultra"), ADHD_FULL);
    }

    #[test]
    fn injection_placement_and_idempotency() {
        let body = parse(r#"{"messages":[{"role":"user","content":"hi"}]}"#);
        let (next, did) = inject_system_prompt(&body, "P");
        assert!(did);
        assert_eq!(
            next.to_json_string(),
            r#"{"messages":[{"role":"system","content":"P"},{"role":"user","content":"hi"}]}"#
        );
        let (_, did) = inject_system_prompt(&next, "P");
        assert!(!did);
        // Substring is not the prompt.
        let body = parse(r#"{"messages":[{"role":"system","content":"xPx"}]}"#);
        let (next, did) = inject_system_prompt(&body, "P");
        assert!(did);
        assert!(next.to_json_string().contains(r#""xPx\n\nP""#));
        // Claude identity + cache breakpoint placement.
        let body = parse(
            r#"{"system":[{"type":"text","text":"You are Claude Code, x","cache_control":{"type":"ephemeral"}}],"messages":[]}"#,
        );
        let (next, did) = inject_system_prompt_claude(&body, "P");
        assert!(did);
        let text = next.to_json_string();
        assert!(
            text.find("You are Claude Code") < text.find("\"P\""),
            "{text}"
        );
        // Responses typed item only.
        let body = parse(r#"{"input":[{"role":"system","content":"s"}]}"#);
        let (next, did) = inject_system_prompt(&body, "P");
        assert!(did);
        assert!(next.to_json_string().contains(r#""input_text","text":"P""#));
    }

    #[test]
    fn compress_and_bypass() {
        assert_eq!(
            compress_input_prompt(
                "Hello, can you please help me to write quicksort? Thank you very much!",
                ""
            ),
            "write quicksort?"
        );
        assert_eq!(
            compress_input_prompt("Please help me debug this", "please"),
            "Please help me debug this"
        );
        let body = parse(r#"{"messages":[{"role":"user","content":"run rm -rf /tmp/x now"}]}"#);
        assert!(should_bypass_caveman(&body));
        let body = parse(r#"{"messages":[{"role":"user","content":"write a poem"}]}"#);
        assert!(!should_bypass_caveman(&body));
    }

    #[test]
    fn scopes_and_apply_order() {
        let raw = json!({
            "key:k1": {"enabled": true, "level": "LITE"},
            "oc/*": {"level": "ultra"},
            "empty": {}
        });
        let scopes = resolve_caveman_scopes(Some(&raw));
        assert_eq!(scopes.len(), 2);
        assert_eq!(
            caveman_scoped(&scopes, false, "full", "k1", "oc/big"),
            (true, "ultra".to_string())
        );
        let cfg = StyleSavers {
            caveman_enabled: true,
            ponytail_enabled: true,
            ..StyleSavers::off()
        };
        let body = parse(r#"{"messages":[{"role":"user","content":"hi"}]}"#);
        let out = apply_style_savers(&body, &cfg, false).to_json_string();
        let caveman_at = out.find("Respond like terse caveman").expect("caveman");
        let ponytail_at = out.find("lazy senior developer").expect("ponytail");
        assert!(caveman_at < ponytail_at, "{out}");
        // Bypass header values.
        assert!(token_saver_bypass_value(" Off "));
        assert!(!token_saver_bypass_value("on"));
    }

    #[test]
    fn caveman_test_endpoint_core() {
        let (status, body) = caveman_test(r#"{"mode":"preview","text":"","level":"lite"}"#);
        assert_eq!(status, 200);
        assert_eq!(body["text"], json!(CAVEMAN_LITE));
        assert_eq!(body["originalTokens"], json!(0));
        let (status, body) =
            caveman_test(r#"{"text":"Hello, please help me to write code. Thanks!"}"#);
        assert_eq!(status, 200);
        assert_eq!(body["text"], json!("write code"));
        let (status, _) = caveman_test(r#"{"text":3}"#);
        assert_eq!(status, 400);
        let (status, _) = caveman_test("not json");
        assert_eq!(status, 400);
    }
}
