use std::fmt::Write;

use crate::decision::DecisionOption;
use crate::issue_text::single_line;

pub const DECISION_TOKEN_LEN: usize = 6;
pub const MAX_DECISION_COMMENT_CHARS: usize = 4000;

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedReply {
    pub token: String,
    pub option: u32,
    pub note: Option<String>,
}

impl ParsedReply {
    pub fn option_index(&self) -> u32 {
        self.option.saturating_sub(1)
    }
}

pub fn generate_token(entropy: [u8; DECISION_TOKEN_LEN]) -> String {
    let mut out = String::with_capacity(2 + DECISION_TOKEN_LEN);
    out.push_str("D-");
    for byte in entropy {
        out.push(CROCKFORD[(byte & 31) as usize] as char);
    }
    out
}

pub fn normalize_token(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix("D-").or_else(|| raw.strip_prefix("d-"))?;
    if rest.len() != DECISION_TOKEN_LEN || !rest.is_ascii() {
        return None;
    }
    let mut out = String::with_capacity(2 + DECISION_TOKEN_LEN);
    out.push_str("D-");
    for byte in rest.bytes() {
        let upper = byte.to_ascii_uppercase();
        if !CROCKFORD.contains(&upper) {
            return None;
        }
        out.push(upper as char);
    }
    Some(out)
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ').count()
}

fn fence_marker(line: &str) -> Option<(u8, usize)> {
    let spaces = leading_spaces(line);
    if spaces >= 4 {
        return None;
    }
    let trimmed = &line[spaces..];
    let first = *trimmed.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == first).count();
    (count >= 3).then_some((first, count))
}

fn closes_fence(line: &str, ch: u8, min_count: usize) -> bool {
    let spaces = leading_spaces(line);
    if spaces >= 4 {
        return false;
    }
    let trimmed = &line[spaces..];
    let count = trimmed.bytes().take_while(|&b| b == ch).count();
    count >= min_count && trimmed[count..].trim().is_empty()
}

fn split_first_word(text: &str) -> Option<(&str, &str)> {
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(char::is_whitespace) {
        Some(idx) => Some((&trimmed[..idx], &trimmed[idx..])),
        None => Some((trimmed, "")),
    }
}

pub fn parse_decision_reply(body: &str) -> Option<ParsedReply> {
    let mut active_fence: Option<(u8, usize)> = None;
    for raw_line in body.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some((ch, min_count)) = active_fence {
            if closes_fence(line, ch, min_count) {
                active_fence = None;
            }
            continue;
        }
        if let Some((ch, count)) = fence_marker(line) {
            active_fence = Some((ch, count));
            continue;
        }
        if line.starts_with('\t') || leading_spaces(line) >= 4 {
            continue;
        }
        let trimmed = line.trim_start_matches(' ');
        if trimmed.starts_with('>') {
            continue;
        }
        let Some((cmd, rest)) = split_first_word(trimmed) else {
            continue;
        };
        if !cmd.eq_ignore_ascii_case("/saka") {
            continue;
        }
        let Some((sub, rest)) = split_first_word(rest) else {
            continue;
        };
        if !sub.eq_ignore_ascii_case("decide") {
            continue;
        }
        let Some((raw_token, rest)) = split_first_word(rest) else {
            continue;
        };
        let Some(token) = normalize_token(raw_token) else {
            continue;
        };
        let Some((raw_option, rest)) = split_first_word(rest) else {
            continue;
        };
        let option = match raw_option {
            "1" => 1,
            "2" => 2,
            "3" => 3,
            _ => continue,
        };
        let note_str = rest.trim();
        let note = (!note_str.is_empty()).then(|| note_str.to_string());
        return Some(ParsedReply {
            token,
            option,
            note,
        });
    }
    None
}

pub fn format_decision_comment(
    token: &str,
    question: &str,
    options: &[DecisionOption],
    context: Option<&str>,
    public_url: Option<&str>,
) -> String {
    let mut out = format!(
        "Saka needs a decision ({token}):\n\n**{}**\n",
        single_line(question)
    );
    if let Some(ctx) = context.map(str::trim).filter(|c| !c.is_empty()) {
        let _ = writeln!(out, "\n{ctx}");
    }
    out.push('\n');
    for (idx, opt) in options.iter().enumerate() {
        let num = idx + 1;
        let _ = write!(out, "{num}. **{}**", single_line(&opt.label));
        if let Some(detail) = opt
            .detail
            .as_deref()
            .map(single_line)
            .filter(|d| !d.is_empty())
        {
            let _ = write!(out, " — {detail}");
        }
        out.push('\n');
    }
    let choices = match options.len() {
        2 => "<1|2>",
        _ => "<1|2|3>",
    };
    let _ = write!(
        out,
        "\nReply with a line starting with `/saka decide {token} {choices} [optional note]` to answer here."
    );
    if let Some(base) = public_url.filter(|u| !u.trim().is_empty()) {
        let _ = write!(
            out,
            " You can also answer in Saka Inbox: {}/inbox",
            base.trim_end_matches('/')
        );
    }
    crate::issue_text::truncated(&out, MAX_DECISION_COMMENT_CHARS)
}

pub fn format_inbox_confirmation(token: &str, chosen: Option<(u32, &str)>, actor: &str) -> String {
    let who = single_line(actor);
    match chosen {
        Some((index, label)) => format!(
            "Decision {token} was answered in Saka Inbox by {who}: option {}. {}",
            index + 1,
            single_line(label)
        ),
        None => format!("Decision {token} was answered in Saka Inbox by {who}."),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn token_generation_uses_crockford_base32_and_round_trips() {
        let token = generate_token([0, 10, 17, 18, 22, 31]);
        assert_eq!(token, "D-0AHJPZ");
        assert_eq!(normalize_token(&token), Some("D-0AHJPZ".to_string()));
        assert_eq!(normalize_token("d-0ahjpz"), Some("D-0AHJPZ".to_string()));
        for bad in [
            "D-12345",
            "D-1234567",
            "X-123456",
            "D-12345I",
            "D-12345L",
            "D-12345O",
            "D-12345U",
            "D-12345!",
        ] {
            assert_eq!(normalize_token(bad), None, "{bad}");
        }
    }

    #[test]
    fn parses_valid_decision_replies_and_ignores_quotes_code_and_prose() {
        let parsed =
            parse_decision_reply("/saka decide D-7K3M9Q 2 prefer managed storage").unwrap();
        assert_eq!(
            parsed,
            ParsedReply {
                token: "D-7K3M9Q".into(),
                option: 2,
                note: Some("prefer managed storage".into()),
            }
        );
        assert_eq!(parsed.option_index(), 1);

        let lower = parse_decision_reply("  /SAKA Decide d-7k3m9q 1  ").unwrap();
        assert_eq!(lower.token, "D-7K3M9Q");
        assert_eq!(lower.option, 1);
        assert_eq!(lower.note, None);

        let after_fence =
            parse_decision_reply("```\n/saka decide D-AAAAAA 1\n```\n> /saka decide D-BBBBBB 2\n/saka decide D-CCCCCC 3 ok")
                .unwrap();
        assert_eq!(after_fence.token, "D-CCCCCC");
        assert_eq!(after_fence.option, 3);
        assert_eq!(after_fence.note.as_deref(), Some("ok"));

        for ignored in [
            "",
            "sounds good, let's pick option 2",
            "please run /saka decide D-7K3M9Q 2",
            "> /saka decide D-7K3M9Q 2",
            "  > /saka decide D-7K3M9Q 2",
            "```\n/saka decide D-7K3M9Q 2\n```",
            "~~~\n/saka decide D-7K3M9Q 2\n~~~",
            "    /saka decide D-7K3M9Q 2",
            "\t/saka decide D-7K3M9Q 2",
            "/saka decide D-7K3M9Q 0",
            "/saka decide D-7K3M9Q 4",
            "/saka decide D-7K3M9Q two",
            "/saka decide D-UUUUUU 1",
            "/saka intake",
        ] {
            assert_eq!(parse_decision_reply(ignored), None, "{ignored:?}");
        }
    }

    #[test]
    fn formatted_decision_comment_never_triggers_its_own_parser() {
        let options = vec![
            DecisionOption {
                label: "Local disk".into(),
                detail: Some("Fastest setup".into()),
            },
            DecisionOption {
                label: "Object storage".into(),
                detail: None,
            },
        ];
        let comment = format_decision_comment(
            "D-7K3M9Q",
            "Where should uploads live?",
            &options,
            Some("Needs durability across restarts."),
            Some("https://saka.example"),
        );
        assert!(comment.contains("D-7K3M9Q"));
        assert!(comment.contains("1. **Local disk** — Fastest setup"));
        assert!(comment.contains("2. **Object storage**"));
        assert!(comment.contains("/saka decide D-7K3M9Q <1|2> [optional note]"));
        assert!(comment.contains("https://saka.example/inbox"));
        assert_eq!(parse_decision_reply(&comment), None);
    }

    #[test]
    fn inbox_confirmation_mentions_token_option_and_actor() {
        let msg =
            format_inbox_confirmation("D-7K3M9Q", Some((1, "Object storage")), "operator:local");
        assert!(msg.contains("D-7K3M9Q"));
        assert!(msg.contains("option 2. Object storage"));
        assert!(msg.contains("operator:local"));
    }

    proptest! {
        #[test]
        fn generated_tokens_always_round_trip_through_parser(
            entropy in any::<[u8; 6]>(),
            option in 1u32..=3u32,
            note in "[a-zA-Z0-9 _.-]{0,40}"
        ) {
            let token = generate_token(entropy);
            let body = if note.trim().is_empty() {
                format!("/saka decide {token} {option}")
            } else {
                format!("/saka decide {token} {option} {note}")
            };
            let parsed = parse_decision_reply(&body).unwrap();
            prop_assert_eq!(parsed.token, token);
            prop_assert_eq!(parsed.option, option);
            prop_assert_eq!(parsed.note, (!note.trim().is_empty()).then(|| note.trim().to_string()));
        }

        #[test]
        fn quoted_or_fenced_commands_never_parse(
            entropy in any::<[u8; 6]>(),
            option in 1u32..=3u32,
        ) {
            let token = generate_token(entropy);
            let quoted = format!("> /saka decide {token} {option}");
            let fenced = format!("```text\n/saka decide {token} {option}\n```");
            let indented = format!("    /saka decide {token} {option}");
            prop_assert_eq!(parse_decision_reply(&quoted), None);
            prop_assert_eq!(parse_decision_reply(&fenced), None);
            prop_assert_eq!(parse_decision_reply(&indented), None);
        }
    }
}
