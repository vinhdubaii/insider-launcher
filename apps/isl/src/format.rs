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

/// Short count for big numbers: 950 stays "950", 12_300 becomes "12.3K".
pub fn compact_count(count: i64) -> String {
    fn trim(value: f64, suffix: &str) -> String {
        let text = format!("{value:.1}");
        format!("{}{suffix}", text.strip_suffix(".0").unwrap_or(&text))
    }

    let count = count.max(0);
    if count < 1_000 {
        count.to_string()
    } else if count < 1_000_000 {
        trim(count as f64 / 1_000.0, "K")
    } else if count < 1_000_000_000 {
        trim(count as f64 / 1_000_000.0, "M")
    } else {
        trim(count as f64 / 1_000_000_000.0, "B")
    }
}

/// The last `max_bytes` bytes of `text`, cut at a character boundary.
pub fn tail(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Makes text safe to use in a file name: characters that Windows or Linux
/// do not allow become `_`.
pub fn file_name_part(text: &str) -> String {
    const FORBIDDEN: &str = "/\\:*?\"<>|";

    let cleaned: String = text
        .trim()
        .chars()
        .map(|c| {
            if FORBIDDEN.contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches(|c| c == '.' || c == ' ');

    if cleaned.is_empty() {
        "modpack".to_string()
    } else {
        cleaned.to_string()
    }
}

/// The project type name Modrinth uses for each tab of the Browse page:
/// 0 = mods, 1 = modpacks, 2 = resource packs, 3 = shaders.
pub fn project_type(kind: i32) -> &'static str {
    match kind {
        1 => "modpack",
        2 => "resourcepack",
        3 => "shader",
        _ => "mod",
    }
}

/// How many results one page of the Browse tab shows.
pub const SEARCH_PAGE_SIZE: u32 = 20;

/// Builds the query string of a Modrinth v3 search, the same way the
/// Modrinth app does. An empty search lists the most downloaded projects.
/// `page` starts at 1, the first page has no `offset`.
pub fn search_key(query: &str, kind: i32, page: u32) -> String {
    let query = query.trim();
    let mut params = url::form_urlencoded::Serializer::new(String::new());
    params.append_pair("limit", &SEARCH_PAGE_SIZE.to_string());
    let offset = page.saturating_sub(1).saturating_mul(SEARCH_PAGE_SIZE);
    if offset > 0 {
        params.append_pair("offset", &offset.to_string());
    }
    params.append_pair(
        "index",
        if query.is_empty() { "downloads" } else { "relevance" },
    );
    if !query.is_empty() {
        params.append_pair("query", query);
    }
    params.append_pair(
        "new_filters",
        &format!("project_types = `{}`", project_type(kind)),
    );
    format!("?{}", params.finish())
}

/// Reads environment variables typed as `NAME=value NAME2=value2`. Words
/// without a name in front of the `=` are ignored, like the Modrinth app does.
pub fn parse_env_vars(input: &str) -> Vec<(String, String)> {
    input
        .split_whitespace()
        .filter_map(|entry| {
            let (name, value) = entry.split_once('=')?;
            (!name.is_empty()).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

/// The text box version of [`parse_env_vars`].
pub fn join_env_vars(vars: &[(String, String)]) -> String {
    vars.iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A text box value for an optional setting: empty means not set.
pub fn optional_text(input: &str) -> Option<String> {
    let input = input.trim();
    (!input.is_empty()).then(|| input.to_string())
}

/// Number of pages for `total_hits` results, never less than one.
pub fn page_count(total_hits: u32, per_page: u32) -> u32 {
    let per_page = per_page.max(1);
    total_hits.div_ceil(per_page).max(1)
}

/// What the page bar shows: page numbers, with `PAGER_GAP` where pages were
/// skipped. It looks like the Modrinth website: the first page, the pages
/// around the current one, then the last page (`1 2 ... 970`).
pub const PAGER_GAP: i32 = -1;

pub fn pager_items(current: u32, total: u32) -> Vec<i32> {
    if total <= 1 {
        return Vec::new();
    }
    let current = current.clamp(1, total);

    // Show everything while it fits.
    if total <= 7 {
        return (1..=total).map(|page| page as i32).collect();
    }

    let mut items = vec![1];
    let from = current.saturating_sub(1).max(2);
    let to = (current + 1).min(total - 1);
    if from > 2 {
        items.push(PAGER_GAP);
    }
    items.extend((from..=to).map(|page| page as i32));
    if to < total - 1 {
        items.push(PAGER_GAP);
    }
    items.push(total as i32);
    items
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
    fn compact_count_shortens_big_numbers() {
        assert_eq!(compact_count(-5), "0");
        assert_eq!(compact_count(950), "950");
        assert_eq!(compact_count(1_000), "1K");
        assert_eq!(compact_count(12_340), "12.3K");
        assert_eq!(compact_count(1_260_000), "1.3M");
        assert_eq!(compact_count(3_000_000_000), "3B");
    }

    #[test]
    fn search_key_matches_the_modrinth_app() {
        assert_eq!(
            search_key("", 0, 1),
            "?limit=20&index=downloads&new_filters=project_types+%3D+%60mod%60"
        );
        assert_eq!(
            search_key("  sodium extra ", 3, 1),
            "?limit=20&index=relevance&query=sodium+extra&new_filters=project_types+%3D+%60shader%60"
        );
    }

    #[test]
    fn search_key_adds_an_offset_after_the_first_page() {
        assert_eq!(
            search_key("", 0, 3),
            "?limit=20&offset=40&index=downloads&new_filters=project_types+%3D+%60mod%60"
        );
        // Page 0 is treated like page 1.
        assert_eq!(search_key("", 0, 0), search_key("", 0, 1));
    }

    #[test]
    fn env_vars_round_trip() {
        let vars = parse_env_vars("  A=1  B=two=2 =bad plain C= ");
        assert_eq!(
            vars,
            vec![
                ("A".to_string(), "1".to_string()),
                ("B".to_string(), "two=2".to_string()),
                ("C".to_string(), String::new()),
            ]
        );
        assert_eq!(join_env_vars(&vars), "A=1 B=two=2 C=");
        assert!(parse_env_vars("   ").is_empty());
    }

    #[test]
    fn optional_text_trims_and_drops_empty() {
        assert_eq!(optional_text("  wrapper --x "), Some("wrapper --x".to_string()));
        assert_eq!(optional_text("   "), None);
    }

    #[test]
    fn page_count_rounds_up() {
        assert_eq!(page_count(0, 20), 1);
        assert_eq!(page_count(20, 20), 1);
        assert_eq!(page_count(21, 20), 2);
        assert_eq!(page_count(19_400, 20), 970);
        assert_eq!(page_count(5, 0), 5);
    }

    #[test]
    fn pager_items_follow_the_modrinth_layout() {
        assert!(pager_items(1, 1).is_empty());
        assert_eq!(pager_items(2, 5), vec![1, 2, 3, 4, 5]);
        assert_eq!(pager_items(1, 970), vec![1, 2, PAGER_GAP, 970]);
        assert_eq!(pager_items(2, 970), vec![1, 2, 3, PAGER_GAP, 970]);
        assert_eq!(
            pager_items(50, 970),
            vec![1, PAGER_GAP, 49, 50, 51, PAGER_GAP, 970]
        );
        assert_eq!(pager_items(969, 970), vec![1, PAGER_GAP, 968, 969, 970]);
        assert_eq!(pager_items(970, 970), vec![1, PAGER_GAP, 969, 970]);
        // A page past the end is clamped.
        assert_eq!(pager_items(5000, 970), pager_items(970, 970));
    }

    #[test]
    fn tail_keeps_the_end_on_a_character_boundary() {
        assert_eq!(tail("hello", 10), "hello");
        assert_eq!(tail("hello world", 5), "world");
        // "é" takes two bytes, cutting inside it must move forward.
        assert_eq!(tail("aéb", 2), "b");
    }

    #[test]
    fn file_name_part_removes_forbidden_characters() {
        assert_eq!(file_name_part("My: pack?"), "My_ pack_");
        assert_eq!(file_name_part("a/b\\c"), "a_b_c");
        assert_eq!(file_name_part("  .. "), "modpack");
        assert_eq!(file_name_part("Plain name"), "Plain name");
    }

    #[test]
    fn capitalize_and_initial() {
        assert_eq!(capitalize("fabric"), "Fabric");
        assert_eq!(capitalize(""), "");
        assert_eq!(initial("  my pack"), "M");
        assert_eq!(initial(""), "?");
    }
}
