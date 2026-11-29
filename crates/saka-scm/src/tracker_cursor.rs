use saka_core::time::Timestamp;
use saka_ports::{PortError, PortResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageCursor {
    pub since: Timestamp,
    pub page: Option<u32>,
}

pub(crate) fn encode_since(since: Timestamp) -> String {
    format!("since:{}", since.0)
}

pub(crate) fn encode_page(since: Timestamp, page: u32) -> String {
    format!("since:{}:page:{page}", since.0)
}

pub(crate) fn parse_cursor(raw: &str) -> PortResult<PageCursor> {
    let Some(rest) = raw.strip_prefix("since:") else {
        return Err(PortError::tracker_cursor_invalid(raw));
    };
    if let Some((ms, page)) = rest.split_once(":page:") {
        let since = ms
            .parse::<i64>()
            .map(Timestamp)
            .map_err(|_| PortError::tracker_cursor_invalid(raw))?;
        let page = page
            .parse::<u32>()
            .ok()
            .filter(|p| *p >= 1)
            .ok_or_else(|| PortError::tracker_cursor_invalid(raw))?;
        return Ok(PageCursor {
            since,
            page: Some(page),
        });
    }
    let since = rest
        .parse::<i64>()
        .map(Timestamp)
        .map_err(|_| PortError::tracker_cursor_invalid(raw))?;
    Ok(PageCursor { since, page: None })
}

pub(crate) fn parse_issue_number(external_id: &str) -> PortResult<u64> {
    external_id
        .parse::<u64>()
        .ok()
        .filter(|n| *n >= 1)
        .ok_or_else(|| PortError::tracker_item_invalid(external_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip_with_their_effective_since() {
        let since_only = encode_since(Timestamp(1_700_000_000_000));
        assert_eq!(
            parse_cursor(&since_only).unwrap(),
            PageCursor {
                since: Timestamp(1_700_000_000_000),
                page: None,
            }
        );
        let with_page = encode_page(Timestamp(1_700_000_000_000), 3);
        assert_eq!(
            parse_cursor(&with_page).unwrap(),
            PageCursor {
                since: Timestamp(1_700_000_000_000),
                page: Some(3),
            }
        );
    }

    #[test]
    fn malformed_cursors_and_zero_pages_are_refused() {
        for bad in [
            "",
            "page:2",
            "since:",
            "since:abc",
            "since:1:page:0",
            "since:1:page:x",
        ] {
            assert_eq!(
                parse_cursor(bad).unwrap_err().code,
                saka_ports::ERR_TRACKER_CURSOR_INVALID,
                "{bad}"
            );
        }
    }
}
