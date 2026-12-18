//! Human-readable duration parsing and formatting for time budgets, hold targets, checkpoints
//! and report tables.

use std::time::Duration;

/// Parses a positive human duration such as `30s`, `15m`, `1h30m`, `90` (seconds) or `45m30s`.
///
/// Rejects empty strings, zero-valued durations, malformed tokens, and values that overflow `u64`
/// seconds.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("empty duration".into());
    }
    if let Ok(seconds) = trimmed.parse::<u64>() {
        if seconds == 0 {
            return Err(format!("invalid duration {text:?}: must be greater than zero"));
        }
        return Ok(Duration::from_secs(seconds));
    }

    let mut total_secs: u64 = 0;
    let mut rest = trimmed;
    let mut saw_part = false;
    while !rest.is_empty() {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return Err(format!("invalid duration {text:?}: expected a number"));
        }
        let amount: u64 = rest[..digits]
            .parse()
            .map_err(|_| format!("invalid duration {text:?}: number out of range"))?;
        rest = &rest[digits..];
        let (unit_len, multiplier): (usize, u64) = if rest.starts_with('h') {
            (1, 3600)
        } else if rest.starts_with('m') {
            (1, 60)
        } else if rest.starts_with('s') {
            (1, 1)
        } else {
            return Err(format!("invalid duration {text:?}: expected unit h, m or s"));
        };
        rest = &rest[unit_len..];
        let part = amount
            .checked_mul(multiplier)
            .ok_or_else(|| format!("invalid duration {text:?}: overflow"))?;
        total_secs = total_secs
            .checked_add(part)
            .ok_or_else(|| format!("invalid duration {text:?}: overflow"))?;
        saw_part = true;
    }
    if !saw_part || total_secs == 0 {
        return Err(format!("invalid duration {text:?}: must be greater than zero"));
    }
    Ok(Duration::from_secs(total_secs))
}

/// Parses a comma-separated list of positive checkpoint offsets (e.g. `1m,3m,10m`), sorted and
/// deduplicated. An empty list yields an empty vector.
pub fn parse_checkpoints(text: &str) -> Result<Vec<Duration>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut points = Vec::new();
    for item in trimmed.split(',') {
        points.push(parse_duration(item)?);
    }
    points.sort_unstable();
    points.dedup();
    Ok(points)
}

/// Formats `duration` compactly for reports and file labels (e.g. `45s`, `3m12s`, `1h05m00s`).
pub fn format_duration(duration: Duration) -> String {
    let total = duration.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}h{minutes:02}m{seconds:02}s")
    } else if minutes > 0 {
        format!("{minutes}m{seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

/// Formats a checkpoint offset cleanly for screenshot filenames (e.g. `1m`, `3m`, `90s`).
pub fn format_checkpoint_tag(duration: Duration) -> String {
    let total = duration.as_secs();
    if total > 0 && total.is_multiple_of(3600) {
        format!("{}h", total / 3600)
    } else if total > 0 && total.is_multiple_of(60) {
        format!("{}m", total / 60)
    } else {
        format!("{total}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compound_and_plain_durations() {
        assert_eq!(parse_duration("45"), Ok(Duration::from_secs(45)));
        assert_eq!(parse_duration("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(parse_duration("15m"), Ok(Duration::from_secs(900)));
        assert_eq!(parse_duration("1h30m15s"), Ok(Duration::from_secs(5415)));
        assert_eq!(parse_duration(" 2m "), Ok(Duration::from_secs(120)));
    }

    #[test]
    fn rejects_zero_malformed_and_overflowing_durations() {
        for bad in
            ["", "   ", "0", "0s", "0m0s", "15x", "m", "-5s", "10m5", "99999999999999999999h"]
        {
            assert!(parse_duration(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn checkpoints_are_sorted_and_deduplicated() {
        let parsed = parse_checkpoints("10m, 1m, 3m, 1m").unwrap();
        assert_eq!(
            parsed,
            [Duration::from_secs(60), Duration::from_secs(180), Duration::from_secs(600)]
        );
        assert_eq!(parse_checkpoints(""), Ok(Vec::new()));
        assert!(parse_checkpoints("0s,1m").is_err());
    }

    #[test]
    fn formats_durations_and_checkpoint_tags() {
        assert_eq!(format_duration(Duration::from_secs(0)), "0s");
        assert_eq!(format_duration(Duration::from_secs(42)), "42s");
        assert_eq!(format_duration(Duration::from_secs(185)), "3m05s");
        assert_eq!(format_duration(Duration::from_secs(3665)), "1h01m05s");

        assert_eq!(format_checkpoint_tag(Duration::from_secs(60)), "1m");
        assert_eq!(format_checkpoint_tag(Duration::from_secs(90)), "90s");
        assert_eq!(format_checkpoint_tag(Duration::from_secs(3600)), "1h");
    }
}
