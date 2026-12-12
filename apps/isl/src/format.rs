//! Small text helpers for the UI.

use chrono::{DateTime, Utc};

/// Turns a play time in seconds into text like "12h 30m played".
pub fn played_label(
    total_secs: u64,
    last_played: Option<DateTime<Utc>>,
) -> String {
    if total_secs == 0 && last_played.is_none() {
        return "Never played".to_string();
    }

    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;

    if hours > 0 {
        format!("{hours}h {minutes}m played")
    } else if minutes > 0 {
        format!("{minutes}m played")
    } else {
        "Less than a minute played".to_string()
    }
}

/// Upper-cases the first character: "fabric" becomes "Fabric".
pub fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The letter shown on an instance that has no icon.
pub fn initial(name: &str) -> String {
    name.chars()
        .find(|c| !c.is_whitespace())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn played_label_covers_all_ranges() {
        assert_eq!(played_label(0, None), "Never played");
        assert_eq!(played_label(30, Some(Utc::now())), "Less than a minute played");
        assert_eq!(played_label(300, None), "5m played");
        assert_eq!(played_label(3600 * 12 + 60 * 30, None), "12h 30m played");
    }

    #[test]
    fn capitalize_and_initial() {
        assert_eq!(capitalize("fabric"), "Fabric");
        assert_eq!(capitalize(""), "");
        assert_eq!(initial("  my pack"), "M");
        assert_eq!(initial(""), "?");
    }
}
