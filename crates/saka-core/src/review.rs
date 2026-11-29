use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::redact::Redactor;
use crate::vocab::{ReviewBasis, ReviewOutcome, Severity};

pub const MAX_REVIEW_BODY_CHARS: usize = 60_000;
pub const MAX_INLINE_COMMENTS: usize = 30;
pub const MAX_INLINE_COMMENT_CHARS: usize = 4_000;
pub const MAX_VERDICT_BYTES: usize = 256 * 1024;
pub const MAX_SUMMARY_CHARS: usize = 4_000;
pub const MAX_FINDINGS: usize = 50;
pub const MAX_FINDING_CHARS: usize = 2_000;
pub const MAX_QUESTIONS: usize = 10;
pub const MAX_QUESTION_CHARS: usize = 500;
pub const MAX_PATH_CHARS: usize = 300;
pub const FORMAT_RETRIES: u32 = 1;

const FENCE: &str = "```";
const TRUNCATED_NOTE: &str = "\n\n_The review was cut at the size limit._\n";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub path: Option<String>,
    pub line: Option<u32>,
    pub severity: Severity,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub outcome: ReviewOutcome,
    pub summary: String,
    pub findings: Vec<Finding>,
    pub questions: Vec<String>,
}

impl Verdict {
    pub fn blocking_findings(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| matches!(f.severity, Severity::Blocker | Severity::Major))
            .count()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VerdictError {
    #[error("the reply is empty")]
    Empty,
    #[error("the reply is not JSON")]
    NotJson,
    #[error("the reply has text outside the verdict")]
    TextOutsideVerdict,
    #[error("the verdict does not have the required shape")]
    Shape,
    #[error("the verdict value is not one of approve, request_changes, spec_unclear")]
    UnknownVerdict,
    #[error("the verdict contradicts its findings or questions")]
    Inconsistent,
    #[error("the verdict is larger than the limits allow")]
    TooLarge,
    #[error("a finding path is not a relative path in the checkout")]
    PathInvalid,
    #[error("spec_unclear needs a spec to be unclear about")]
    SpecUnclearWithoutSpec,
}

impl VerdictError {
    pub fn code(self) -> &'static str {
        match self {
            VerdictError::Empty => "empty",
            VerdictError::NotJson => "not_json",
            VerdictError::TextOutsideVerdict => "text_outside_verdict",
            VerdictError::Shape => "shape",
            VerdictError::UnknownVerdict => "unknown_verdict",
            VerdictError::Inconsistent => "inconsistent",
            VerdictError::TooLarge => "too_large",
            VerdictError::PathInvalid => "path_invalid",
            VerdictError::SpecUnclearWithoutSpec => "spec_unclear_without_spec",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    verdict: String,
    summary: String,
    #[serde(default)]
    findings: Vec<WireFinding>,
    #[serde(default)]
    questions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireFinding {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    line: Option<u32>,
    severity: String,
    body: String,
}

fn unfenced(text: &str) -> Result<&str, VerdictError> {
    let Some(rest) = text.strip_prefix(FENCE) else {
        return Ok(text);
    };
    let rest = rest.strip_prefix("json").ok_or(VerdictError::Shape)?;
    let rest = rest
        .strip_prefix('\n')
        .or_else(|| rest.strip_prefix("\r\n"))
        .ok_or(VerdictError::Shape)?;
    let end = rest.rfind(FENCE).ok_or(VerdictError::TextOutsideVerdict)?;
    if !rest[end + FENCE.len()..].trim().is_empty() || rest[..end].contains(FENCE) {
        return Err(VerdictError::TextOutsideVerdict);
    }
    Ok(rest[..end].trim())
}

fn object(text: &str) -> Result<Wire, VerdictError> {
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<serde_json::Value>();
    let value = match stream.next() {
        Some(Ok(value)) => value,
        Some(Err(_)) | None => {
            return Err(if text.contains('{') {
                VerdictError::TextOutsideVerdict
            } else {
                VerdictError::NotJson
            });
        }
    };
    if !text[stream.byte_offset()..].trim().is_empty() {
        return Err(VerdictError::TextOutsideVerdict);
    }
    if !value.is_object() {
        return Err(VerdictError::Shape);
    }
    serde_json::from_value(value).map_err(|_| VerdictError::Shape)
}

#[must_use]
pub fn path_ok(path: &str) -> bool {
    !path.is_empty()
        && path.chars().count() <= MAX_PATH_CHARS
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| part == "..")
}

fn finding(raw: WireFinding) -> Result<Finding, VerdictError> {
    let severity: Severity = raw.severity.parse().map_err(|_| VerdictError::Shape)?;
    if raw.body.trim().is_empty() {
        return Err(VerdictError::Shape);
    }
    if raw.body.chars().count() > MAX_FINDING_CHARS {
        return Err(VerdictError::TooLarge);
    }
    let path_valid = raw.path.as_deref().is_none_or(path_ok);
    let line_valid = raw.line.is_none_or(|l| l >= 1) && (raw.line.is_none() || raw.path.is_some());
    if !path_valid || !line_valid {
        return Err(VerdictError::PathInvalid);
    }
    Ok(Finding {
        path: raw.path,
        line: raw.line,
        severity,
        body: raw.body,
    })
}

pub fn parse(text: &str, has_spec: bool) -> Result<Verdict, VerdictError> {
    if text.len() > MAX_VERDICT_BYTES {
        return Err(VerdictError::TooLarge);
    }
    let text = text.trim();
    if text.is_empty() {
        return Err(VerdictError::Empty);
    }
    let wire = object(unfenced(text)?)?;
    let outcome = match wire.verdict.as_str() {
        "approve" => ReviewOutcome::Approved,
        "request_changes" => ReviewOutcome::ChangesRequested,
        "spec_unclear" => ReviewOutcome::SpecUnclear,
        _ => return Err(VerdictError::UnknownVerdict),
    };
    if outcome == ReviewOutcome::SpecUnclear && !has_spec {
        return Err(VerdictError::SpecUnclearWithoutSpec);
    }
    if wire.summary.trim().is_empty() {
        return Err(VerdictError::Shape);
    }
    if wire.summary.chars().count() > MAX_SUMMARY_CHARS
        || wire.findings.len() > MAX_FINDINGS
        || wire.questions.len() > MAX_QUESTIONS
    {
        return Err(VerdictError::TooLarge);
    }
    for question in &wire.questions {
        if question.trim().is_empty() {
            return Err(VerdictError::Shape);
        }
        if question.chars().count() > MAX_QUESTION_CHARS {
            return Err(VerdictError::TooLarge);
        }
    }
    let findings = wire
        .findings
        .into_iter()
        .map(finding)
        .collect::<Result<Vec<_>, _>>()?;
    let verdict = Verdict {
        outcome,
        summary: wire.summary,
        findings,
        questions: wire.questions,
    };
    let consistent = match outcome {
        ReviewOutcome::Approved => verdict.blocking_findings() == 0 && verdict.questions.is_empty(),
        ReviewOutcome::ChangesRequested => {
            verdict.blocking_findings() > 0 && verdict.questions.is_empty()
        }
        ReviewOutcome::SpecUnclear => !verdict.questions.is_empty() && verdict.findings.is_empty(),
    };
    if consistent {
        Ok(verdict)
    } else {
        Err(VerdictError::Inconsistent)
    }
}

#[must_use]
pub fn neutralise_mentions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '@'
            && chars
                .peek()
                .is_some_and(|n| n.is_alphanumeric() || *n == '_')
        {
            out.push('\u{200b}');
        }
    }
    out
}

fn headline(outcome: ReviewOutcome) -> &'static str {
    match outcome {
        ReviewOutcome::Approved => "approved",
        ReviewOutcome::ChangesRequested => "changes requested",
        ReviewOutcome::SpecUnclear => "spec unclear",
    }
}

fn cut(text: &mut String, max_chars: usize) {
    if let Some((index, _)) = text.char_indices().nth(max_chars) {
        text.truncate(index);
    }
}

#[must_use]
pub fn cap_review_body(mut out: String) -> String {
    if out.chars().count() > MAX_REVIEW_BODY_CHARS {
        cut(
            &mut out,
            MAX_REVIEW_BODY_CHARS - TRUNCATED_NOTE.chars().count(),
        );
        out.push_str(TRUNCATED_NOTE);
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineFinding {
    pub path: String,
    pub line: u32,
    pub old_line: Option<u32>,
    pub finding: Finding,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionedFindings {
    pub inline: Vec<InlineFinding>,
    pub summary_only: Vec<Finding>,
}

fn unescape_git_quoted(quoted: &str) -> Option<String> {
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'\\' => out.push(b'\\'),
                b'"' => out.push(b'"'),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'0'..=b'7' => {
                    let mut val = u16::from(bytes[i] - b'0');
                    for _ in 0..2 {
                        if let Some(&next) = bytes.get(i + 1)
                            && (b'0'..=b'7').contains(&next)
                        {
                            val = val * 8 + u16::from(next - b'0');
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    out.push(u8::try_from(val).ok()?);
                }
                other => out.push(other),
            }
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn parse_plus_path(line: &str) -> Option<String> {
    let rest = line.strip_prefix("+++ ")?;
    if rest == "/dev/null" {
        return None;
    }
    let unescaped = if rest.starts_with('"') {
        unescape_git_quoted(rest)?
    } else {
        rest.split('\t').next().unwrap_or(rest).to_string()
    };
    let path = unescaped.strip_prefix("b/")?;
    path_ok(path).then(|| path.to_string())
}

fn parse_hunk_range(token: &str, prefix: char) -> Option<(u32, u32)> {
    let rest = token.strip_prefix(prefix)?;
    match rest.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((rest.parse().ok()?, 1)),
    }
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = line.strip_prefix("@@ ")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let mut parts = ranges.split_whitespace();
    let old = parts.next()?;
    let new = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let (old_start, old_count) = parse_hunk_range(old, '-')?;
    let (new_start, new_count) = parse_hunk_range(new, '+')?;
    Some((old_start, old_count, new_start, new_count))
}

#[must_use]
pub fn diff_right_lines(diff: &str) -> BTreeMap<String, BTreeMap<u32, Option<u32>>> {
    let mut files: BTreeMap<String, BTreeMap<u32, Option<u32>>> = BTreeMap::new();
    let mut current_file: Option<String> = None;
    let mut old_line: u32 = 0;
    let mut new_line: u32 = 0;
    let mut old_rem: u32 = 0;
    let mut new_rem: u32 = 0;

    for line in diff.lines() {
        let in_hunk = old_rem > 0 || new_rem > 0;
        if line.starts_with("diff --git ") {
            current_file = None;
            old_rem = 0;
            new_rem = 0;
            continue;
        }
        if line.starts_with("@@ ")
            && let Some((os, oc, ns, nc)) = parse_hunk_header(line)
        {
            old_line = os;
            old_rem = oc;
            new_line = ns;
            new_rem = nc;
            continue;
        }
        if !in_hunk {
            if line.starts_with("+++ ") {
                current_file = parse_plus_path(line);
            }
            continue;
        }
        if line.starts_with('+') {
            if new_rem > 0
                && new_line >= 1
                && let Some(path) = &current_file
            {
                files
                    .entry(path.clone())
                    .or_default()
                    .insert(new_line, None);
            }
            new_line = new_line.saturating_add(1);
            new_rem = new_rem.saturating_sub(1);
        } else if line.starts_with('-') {
            old_line = old_line.saturating_add(1);
            old_rem = old_rem.saturating_sub(1);
        } else if line.starts_with(' ') || (line.is_empty() && old_rem > 0 && new_rem > 0) {
            if new_rem > 0
                && new_line >= 1
                && let Some(path) = &current_file
            {
                let mapped_old = (old_rem > 0 && old_line >= 1).then_some(old_line);
                files
                    .entry(path.clone())
                    .or_default()
                    .insert(new_line, mapped_old);
            }
            old_line = old_line.saturating_add(1);
            new_line = new_line.saturating_add(1);
            old_rem = old_rem.saturating_sub(1);
            new_rem = new_rem.saturating_sub(1);
        } else if line.starts_with('\\') {
        } else {
            old_rem = 0;
            new_rem = 0;
        }
    }

    files
}

#[must_use]
pub fn partition_findings(
    diff: &str,
    findings: &[Finding],
    max_inline: usize,
) -> PartitionedFindings {
    let right_lines = diff_right_lines(diff);
    let mut candidates: Vec<(usize, InlineFinding)> = Vec::new();
    let mut summary_indexed: Vec<(usize, Finding)> = Vec::new();

    for (idx, item) in findings.iter().enumerate() {
        let matched = item
            .path
            .as_deref()
            .filter(|p| path_ok(p))
            .zip(item.line.filter(|&l| l >= 1))
            .and_then(|(path, line)| {
                right_lines
                    .get(path)
                    .and_then(|lines| lines.get(&line))
                    .map(|&old_line| InlineFinding {
                        path: path.to_string(),
                        line,
                        old_line,
                        finding: item.clone(),
                    })
            });
        match matched {
            Some(inline) => candidates.push((idx, inline)),
            None => summary_indexed.push((idx, item.clone())),
        }
    }

    candidates.sort_by_key(|(idx, item)| (item.finding.severity, *idx));
    if candidates.len() > max_inline {
        for (idx, item) in candidates.drain(max_inline..) {
            summary_indexed.push((idx, item.finding));
        }
    }
    summary_indexed.sort_by_key(|(idx, _)| *idx);

    PartitionedFindings {
        inline: candidates.into_iter().map(|(_, item)| item).collect(),
        summary_only: summary_indexed.into_iter().map(|(_, item)| item).collect(),
    }
}

#[must_use]
pub fn render_inline_body(finding: &Finding, redactor: &Redactor) -> String {
    let redacted = redactor.text(&finding.body);
    let mut out = format!(
        "**{}** - {}",
        finding.severity,
        neutralise_mentions(&redacted)
    );
    if out.chars().count() > MAX_INLINE_COMMENT_CHARS {
        cut(&mut out, MAX_INLINE_COMMENT_CHARS - 1);
        out.push('…');
    }
    out
}

#[must_use]
pub fn render_body(head_sha: &str, verdict: &Verdict, basis: ReviewBasis) -> String {
    render_body_with_inline_summary(head_sha, verdict, basis, &verdict.findings, 0)
}

#[must_use]
pub fn render_body_with_inline_summary(
    head_sha: &str,
    verdict: &Verdict,
    basis: ReviewBasis,
    summary_findings: &[Finding],
    inline_count: usize,
) -> String {
    let short: String = head_sha.chars().take(7).collect();
    let mut out = format!(
        "**Saka review @{short}: {}**\n\n{}\n",
        headline(verdict.outcome),
        neutralise_mentions(&verdict.summary)
    );
    if !summary_findings.is_empty() {
        out.push_str("\n**Findings**\n\n");
        for f in summary_findings {
            let place = match (&f.path, f.line) {
                (Some(path), Some(line)) => format!("`{}:{line}` - ", neutralise_mentions(path)),
                (Some(path), None) => format!("`{}` - ", neutralise_mentions(path)),
                _ => String::new(),
            };
            let _ = writeln!(
                out,
                "- {place}{} - {}",
                f.severity,
                neutralise_mentions(&f.body)
            );
        }
    }
    if inline_count > 0 {
        let noun = if inline_count == 1 {
            "finding"
        } else {
            "findings"
        };
        let _ = writeln!(out, "\n_{inline_count} {noun} posted inline on the diff._");
    }
    if !verdict.questions.is_empty() {
        out.push_str("\n**Questions about the spec**\n\n");
        for q in &verdict.questions {
            let _ = writeln!(out, "- {}", neutralise_mentions(q));
        }
    }
    if basis == ReviewBasis::None {
        out.push_str("\nNo spec: reviewed against the repository conventions.\n");
    }
    let _ = write!(
        out,
        "\n_Reviewed by an independent Saka reviewer session. The verdict applies to commit {head_sha}._\n"
    );
    cap_review_body(out)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    fn approve() -> String {
        json!({"verdict": "approve", "summary": "Looks right.", "findings": [
            {"path": "src/a.rs", "line": 3, "severity": "nit", "body": "rename"}], "questions": []})
        .to_string()
    }

    fn changes() -> String {
        json!({"verdict": "request_changes", "summary": "No backoff.", "findings": [
            {"path": "src/poller.rs", "line": 42, "severity": "major", "body": "loops hot"}]})
        .to_string()
    }

    fn unclear() -> String {
        json!({"verdict": "spec_unclear", "summary": "AC-2 is ambiguous.", "questions": ["Which unit?"]})
            .to_string()
    }

    fn code(text: &str, has_spec: bool) -> &'static str {
        parse(text, has_spec).unwrap_err().code()
    }

    #[test]
    fn the_three_outcomes_parse_bare_and_in_one_json_fence() {
        for (text, outcome) in [
            (approve(), ReviewOutcome::Approved),
            (changes(), ReviewOutcome::ChangesRequested),
            (unclear(), ReviewOutcome::SpecUnclear),
        ] {
            assert_eq!(parse(&text, true).unwrap().outcome, outcome);
            let fenced = format!("```json\n{text}\n```\n");
            assert_eq!(parse(&fenced, true).unwrap().outcome, outcome);
            assert_eq!(
                parse(&format!("  \n{text}\n "), true).unwrap().outcome,
                outcome
            );
        }
    }

    #[test]
    fn text_around_the_verdict_is_refused() {
        let ok = approve();
        for text in [
            format!("Here you go: {ok}"),
            format!("{ok}\nThanks!"),
            format!("{ok}{ok}"),
            format!("```json\n{ok}\n```\nbye"),
            format!("hi\n```json\n{ok}\n```"),
            format!("```json\n{ok}\n```\n```json\n{ok}\n```"),
        ] {
            assert_eq!(code(&text, true), "text_outside_verdict", "{text}");
        }
    }

    #[test]
    fn malformed_replies_get_their_own_codes() {
        assert_eq!(code("  \n", true), "empty");
        assert_eq!(code("I approve.", true), "not_json");
        assert_eq!(code("[1]", true), "shape");
        assert_eq!(code("\"approve\"", true), "shape");
        assert_eq!(code("```python\nx\n```", true), "shape");
        let unknown = json!({"verdict": "lgtm", "summary": "s"}).to_string();
        assert_eq!(code(&unknown, true), "unknown_verdict");
        let extra = json!({"verdict": "approve", "summary": "s", "head_sha": "x"}).to_string();
        assert_eq!(code(&extra, true), "shape");
        let missing = json!({"verdict": "approve"}).to_string();
        assert_eq!(code(&missing, true), "shape");
        let severity = json!({"verdict": "approve", "summary": "s", "findings": [
            {"severity": "huge", "body": "x"}]})
        .to_string();
        assert_eq!(code(&severity, true), "shape");
    }

    #[test]
    fn a_verdict_must_agree_with_its_findings_and_questions() {
        let approve_blocker = json!({"verdict": "approve", "summary": "s", "findings": [
            {"severity": "blocker", "body": "x"}]})
        .to_string();
        let approve_question =
            json!({"verdict": "approve", "summary": "s", "questions": ["q"]}).to_string();
        let changes_nit = json!({"verdict": "request_changes", "summary": "s", "findings": [
            {"severity": "nit", "body": "x"}]})
        .to_string();
        let changes_none = json!({"verdict": "request_changes", "summary": "s"}).to_string();
        let unclear_none = json!({"verdict": "spec_unclear", "summary": "s"}).to_string();
        let unclear_findings = json!({"verdict": "spec_unclear", "summary": "s",
            "questions": ["q"], "findings": [{"severity": "nit", "body": "x"}]})
        .to_string();
        for text in [
            approve_blocker,
            approve_question,
            changes_nit,
            changes_none,
            unclear_none,
            unclear_findings,
        ] {
            assert_eq!(code(&text, true), "inconsistent", "{text}");
        }
    }

    #[test]
    fn spec_unclear_is_refused_when_there_is_no_spec() {
        assert_eq!(code(&unclear(), false), "spec_unclear_without_spec");
        assert!(parse(&approve(), false).is_ok());
    }

    #[test]
    fn limits_and_paths_are_enforced() {
        let wrap = |finding: serde_json::Value| {
            json!({"verdict": "approve", "summary": "s", "findings": [finding]}).to_string()
        };
        for path in ["/etc/passwd", "../x", "a/../b", "a\\b", ""] {
            let text = wrap(json!({"path": path, "severity": "nit", "body": "x"}));
            assert_eq!(code(&text, true), "path_invalid", "{path:?}");
        }
        assert_eq!(
            code(
                &wrap(json!({"line": 3, "severity": "nit", "body": "x"})),
                true
            ),
            "path_invalid"
        );
        assert_eq!(
            code(
                &wrap(json!({"path": "a", "line": 0, "severity": "nit", "body": "x"})),
                true
            ),
            "path_invalid"
        );
        let long = "x".repeat(MAX_SUMMARY_CHARS + 1);
        let text = json!({"verdict": "approve", "summary": long}).to_string();
        assert_eq!(code(&text, true), "too_large");
        let many: Vec<_> = (0..=MAX_FINDINGS)
            .map(|_| json!({"severity": "nit", "body": "x"}))
            .collect();
        let text = json!({"verdict": "approve", "summary": "s", "findings": many}).to_string();
        assert_eq!(code(&text, true), "too_large");
        assert_eq!(code(&" ".repeat(MAX_VERDICT_BYTES + 1), true), "too_large");
    }

    #[test]
    fn the_body_names_the_head_the_findings_and_a_missing_spec() {
        let verdict = parse(&changes(), true).unwrap();
        let body = render_body(&"ab".repeat(20), &verdict, ReviewBasis::None);
        assert!(body.starts_with("**Saka review @abababa: changes requested**"));
        assert!(body.contains("- `src/poller.rs:42` - major - loops hot"));
        assert!(body.contains("No spec: reviewed against the repository conventions."));
        let with_spec = render_body(&"ab".repeat(20), &verdict, ReviewBasis::Step);
        assert!(!with_spec.contains("No spec"));
    }

    #[test]
    fn mentions_in_model_text_are_neutralised() {
        let text = json!({"verdict": "approve", "summary": "ping @alice and a@b.c, @ alone",
            "findings": [{"path": "@x/y", "severity": "nit", "body": "cc @team/core"}]})
        .to_string();
        let body = render_body(
            &"a".repeat(40),
            &parse(&text, true).unwrap(),
            ReviewBasis::Spec,
        );
        assert!(body.contains("@\u{200b}alice"));
        assert!(body.contains("@\u{200b}team/core"));
        assert!(body.contains("`@\u{200b}x/y`"));
        assert!(body.contains("@ alone"));
        assert!(!body.contains("@alice"));
    }

    #[test]
    fn an_oversized_body_is_cut_with_a_note() {
        let findings: Vec<_> = (0..MAX_FINDINGS)
            .map(|i| json!({"path": format!("f{i}.rs"), "severity": "nit", "body": "é".repeat(MAX_FINDING_CHARS)}))
            .collect();
        let text = json!({"verdict": "approve", "summary": "s", "findings": findings}).to_string();
        let body = render_body(
            &"a".repeat(40),
            &parse(&text, true).unwrap(),
            ReviewBasis::Spec,
        );
        assert!(body.chars().count() <= MAX_REVIEW_BODY_CHARS);
        assert!(body.ends_with(TRUNCATED_NOTE));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn any_text_parses_or_fails_without_panicking(text in "\\PC{0,200}") {
            let _ = parse(&text, true);
            let _ = parse(&format!("```json\n{text}\n```"), false);
        }

        #[test]
        fn a_valid_verdict_with_any_stray_text_around_it_is_refused(
            before in "[a-zA-Z0-9,.!]{1,20}",
            after in "[a-zA-Z0-9,.!]{1,20}",
        ) {
            let ok = approve();
            let leading = format!("{before}{ok}");
            let trailing = format!("{ok}{after}");
            let fenced = format!("```json\n{ok}\n```\n{after}");
            prop_assert!(parse(&leading, true).is_err());
            prop_assert!(parse(&trailing, true).is_err());
            prop_assert!(parse(&fenced, true).is_err());
        }
    }
}

#[cfg(test)]
mod inline_tests {
    use proptest::prelude::*;

    use super::*;

    fn mk_finding(
        path: Option<&str>,
        line: Option<u32>,
        severity: Severity,
        body: &str,
    ) -> Finding {
        Finding {
            path: path.map(String::from),
            line,
            severity,
            body: body.to_string(),
        }
    }

    #[test]
    fn parser_handles_new_modified_multi_hunk_deleted_and_spaced_paths() {
        let diff = "\
diff --git a/src/new file.rs b/src/new file.rs
new file mode 100644
--- /dev/null
+++ b/src/new file.rs
@@ -0,0 +1,2 @@
+fn first() {}
+fn second() {}
diff --git a/src/one line.rs b/src/one line.rs
new file mode 100644
--- /dev/null
+++ b/src/one line.rs
@@ -0,0 +1 @@
+only
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,4 +10,5 @@ fn demo() {
 context_before
-removed_line
+added_one
+added_two
 context_after
@@ -40 +41 @@ fn tail() {
-old_tail
+new_tail
diff --git a/src/gone.rs b/src/gone.rs
deleted file mode 100644
--- a/src/gone.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-gone1
-gone2
";
        let right = diff_right_lines(diff);

        let new_file = &right["src/new file.rs"];
        assert_eq!(new_file.get(&1), Some(&None));
        assert_eq!(new_file.get(&2), Some(&None));
        assert_eq!(new_file.len(), 2);

        let one_line = &right["src/one line.rs"];
        assert_eq!(one_line.get(&1), Some(&None));
        assert_eq!(one_line.len(), 1);

        let lib = &right["src/lib.rs"];
        assert_eq!(lib.get(&10), Some(&Some(10)));
        assert_eq!(lib.get(&11), Some(&None));
        assert_eq!(lib.get(&12), Some(&None));
        assert_eq!(lib.get(&13), Some(&Some(12)));
        assert_eq!(lib.get(&41), Some(&None));
        assert!(!lib.contains_key(&14));
        assert!(!lib.contains_key(&40));

        assert!(!right.contains_key("src/gone.rs"));
    }

    #[test]
    fn parser_handles_quoted_paths_and_added_lines_looking_like_headers() {
        let diff = "\
diff --git \"a/dir/with \\\"quote\\\".rs\" \"b/dir/with \\\"quote\\\".rs\"
--- \"a/dir/with \\\"quote\\\".rs\"
+++ \"b/dir/with \\\"quote\\\".rs\"
@@ -1,2 +1,3 @@
 ctx
+++ b/fake.rs
 end
\\ No newline at end of file
";
        let right = diff_right_lines(diff);
        let quoted = &right["dir/with \"quote\".rs"];
        assert_eq!(quoted.get(&1), Some(&Some(1)));
        assert_eq!(quoted.get(&2), Some(&None));
        assert_eq!(quoted.get(&3), Some(&Some(2)));
        assert!(!right.contains_key("fake.rs"));
    }

    #[test]
    fn partition_splits_in_diff_and_out_of_diff_and_caps_by_severity() {
        let mut diff = String::from(
            "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -0,0 +1,40 @@\n",
        );
        for i in 1..=40 {
            let _ = writeln!(diff, "+line {i}");
        }
        let mut findings = Vec::new();
        for i in 1..=35 {
            let sev = match i {
                34 => Severity::Blocker,
                32 | 33 => Severity::Major,
                31 => Severity::Minor,
                _ => Severity::Nit,
            };
            findings.push(mk_finding(
                Some("src/a.rs"),
                Some(i),
                sev,
                &format!("in-{i}"),
            ));
        }
        findings.push(mk_finding(
            Some("src/a.rs"),
            None,
            Severity::Major,
            "no-line",
        ));
        findings.push(mk_finding(
            Some("src/a.rs"),
            Some(99),
            Severity::Blocker,
            "outside-hunk",
        ));
        findings.push(mk_finding(None, None, Severity::Minor, "general"));

        let partitioned = partition_findings(&diff, &findings, MAX_INLINE_COMMENTS);
        assert_eq!(partitioned.inline.len(), MAX_INLINE_COMMENTS);
        assert_eq!(partitioned.summary_only.len(), 8);
        assert_eq!(
            partitioned.inline.len() + partitioned.summary_only.len(),
            findings.len()
        );
        assert_eq!(partitioned.inline[0].finding.severity, Severity::Blocker);
        assert_eq!(partitioned.inline[0].finding.body, "in-34");
        assert_eq!(partitioned.inline[1].finding.severity, Severity::Major);
        assert_eq!(partitioned.inline[2].finding.severity, Severity::Major);
        assert_eq!(partitioned.inline[3].finding.severity, Severity::Minor);
        let summary_bodies: Vec<&str> = partitioned
            .summary_only
            .iter()
            .map(|f| f.body.as_str())
            .collect();
        assert!(summary_bodies.contains(&"no-line"));
        assert!(summary_bodies.contains(&"outside-hunk"));
        assert!(summary_bodies.contains(&"general"));
        assert!(summary_bodies.contains(&"in-35"));
    }

    #[test]
    fn inline_body_redacts_secrets_neutralises_mentions_and_caps_length() {
        let redactor = Redactor::named(&[], &[("API_KEY".into(), "super-secret-value-123".into())]);
        let finding = mk_finding(
            Some("src/a.rs"),
            Some(5),
            Severity::Major,
            "ping @alice with super-secret-value-123 and ghp_0123456789abcdef0123456789abcdef0123",
        );
        let rendered = render_inline_body(&finding, &redactor);
        assert!(rendered.starts_with("**major** - "));
        assert!(rendered.contains("@\u{200b}alice"));
        assert!(!rendered.contains("super-secret-value-123"));
        assert!(!rendered.contains("ghp_0123456789"));
        assert!(rendered.contains("«secret:API_KEY»"));
        assert!(rendered.contains("«secret:github_token»"));

        let huge = mk_finding(Some("src/a.rs"), Some(5), Severity::Nit, &"é".repeat(5_000));
        let capped = render_inline_body(&huge, &redactor);
        assert_eq!(capped.chars().count(), MAX_INLINE_COMMENT_CHARS);
        assert!(capped.ends_with('…'));
    }

    #[test]
    fn body_with_inline_summary_lists_only_summary_findings_and_notes_inline_count() {
        let verdict = Verdict {
            outcome: ReviewOutcome::ChangesRequested,
            summary: "Fix the race.".into(),
            findings: vec![
                mk_finding(Some("src/a.rs"), Some(10), Severity::Blocker, "inline-bug"),
                mk_finding(Some("src/b.rs"), None, Severity::Minor, "summary-bug"),
            ],
            questions: Vec::new(),
        };
        let body = render_body_with_inline_summary(
            &"a".repeat(40),
            &verdict,
            ReviewBasis::Step,
            &verdict.findings[1..],
            1,
        );
        assert!(body.contains("summary-bug"));
        assert!(!body.contains("inline-bug"));
        assert!(body.contains("_1 finding posted inline on the diff._"));

        let all_inline =
            render_body_with_inline_summary(&"a".repeat(40), &verdict, ReviewBasis::Step, &[], 2);
        assert!(!all_inline.contains("**Findings**"));
        assert!(all_inline.contains("_2 findings posted inline on the diff._"));
    }

    fn arb_severity() -> impl Strategy<Value = Severity> {
        prop_oneof![
            Just(Severity::Blocker),
            Just(Severity::Major),
            Just(Severity::Minor),
            Just(Severity::Nit),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn diff_parser_never_panics_on_arbitrary_input(text in "\\PC{0,300}") {
            let _ = diff_right_lines(&text);
        }

        #[test]
        fn partition_preserves_every_finding_exactly_once_and_orders_inline_by_severity(
            raw_findings in prop::collection::vec(
                (prop::option::of(prop_oneof![Just("src/a.rs"), Just("src/b.rs"), Just("dir with space/c.rs")]),
                 prop::option::of(1_u32..15),
                 arb_severity(),
                 "[a-z0-9]{1,12}"),
                0..45
            ),
            cap in 0_usize..35,
        ) {
            let diff = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,4 +1,6 @@
 line1
-old2
+new2
+new3
+new4
 line5
 line6
diff --git a/dir with space/c.rs b/dir with space/c.rs
new file mode 100644
--- /dev/null
+++ b/dir with space/c.rs
@@ -0,0 +1,3 @@
+a
+b
+c
";
            let findings: Vec<Finding> = raw_findings
                .into_iter()
                .enumerate()
                .map(|(idx, (path, line, severity, body))| Finding {
                    path: path.map(String::from),
                    line: path.and(line),
                    severity,
                    body: format!("{idx}:{body}"),
                })
                .collect();
            let partitioned = partition_findings(diff, &findings, cap);
            prop_assert!(partitioned.inline.len() <= cap);
            prop_assert_eq!(
                partitioned.inline.len() + partitioned.summary_only.len(),
                findings.len()
            );
            for pair in partitioned.inline.windows(2) {
                prop_assert!(pair[0].finding.severity <= pair[1].finding.severity);
            }
            let right = diff_right_lines(diff);
            for item in &partitioned.inline {
                prop_assert!(item.line >= 1);
                prop_assert!(path_ok(&item.path));
                prop_assert!(right.get(&item.path).and_then(|m| m.get(&item.line)).is_some());
            }
            let mut expected: Vec<String> = findings.iter().map(|f| f.body.clone()).collect();
            let mut actual: Vec<String> = partitioned
                .inline
                .iter()
                .map(|i| i.finding.body.clone())
                .chain(partitioned.summary_only.iter().map(|f| f.body.clone()))
                .collect();
            expected.sort();
            actual.sort();
            prop_assert_eq!(actual, expected);
        }
    }
}
