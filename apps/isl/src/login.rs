//! Helpers for the Microsoft sign-in flow.

use url::Url;

const REDIRECT_HOST: &str = "login.live.com";
const REDIRECT_PATH: &str = "/oauth20_desktop.srf";

/// Pulls the authorization code out of whatever the user pasted.
///
/// Accepts the full redirect address
/// (`https://login.live.com/oauth20_desktop.srf?code=...`) or the bare code.
/// Any other address is rejected so a wrong page cannot be sent to Microsoft.
pub fn extract_code(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }

    if let Ok(address) = Url::parse(input) {
        if address.host_str() != Some(REDIRECT_HOST)
            || address.path() != REDIRECT_PATH
        {
            return None;
        }

        return address
            .query_pairs()
            .find(|(key, value)| key == "code" && !value.is_empty())
            .map(|(_, value)| value.into_owned());
    }

    let looks_like_bare_code =
        !input.contains(|c: char| c.is_whitespace() || "/?=&:".contains(c));
    looks_like_bare_code.then(|| input.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_code_from_redirect_address() {
        let pasted = " https://login.live.com/oauth20_desktop.srf?code=M.C123-abc&lc=1066 ";
        assert_eq!(extract_code(pasted), Some("M.C123-abc".to_string()));
    }

    #[test]
    fn accepts_a_bare_code() {
        assert_eq!(extract_code("M.C123-abc"), Some("M.C123-abc".to_string()));
    }

    #[test]
    fn rejects_other_pages_and_junk() {
        assert_eq!(extract_code(""), None);
        assert_eq!(extract_code("https://evil.example/oauth20_desktop.srf?code=x"), None);
        assert_eq!(extract_code("https://login.live.com/other?code=x"), None);
        assert_eq!(extract_code("https://login.live.com/oauth20_desktop.srf"), None);
        assert_eq!(extract_code("two words"), None);
    }
}
