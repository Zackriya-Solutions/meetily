//! Parsing of browser window titles that belong to a Google Meet call.

/// Known browsers: (bundle id, display name used in window titles).
pub const BROWSERS: &[(&str, &str)] = &[
    ("com.google.Chrome", "Google Chrome"),
    ("com.apple.Safari", "Safari"),
    ("com.microsoft.edgemac", "Microsoft Edge"),
    ("company.thebrowser.Browser", "Arc"),
    ("com.brave.Browser", "Brave"),
    ("org.chromium.Chromium", "Chromium"),
];

/// Browser names that may appear as a title suffix (superset of display names).
const SUFFIX_NAMES: &[&str] = &[
    "Google Chrome",
    "Chrome",
    "Safari",
    "Microsoft Edge",
    "Edge",
    "Arc",
    "Brave",
    "Chromium",
];

const SEPS: &[&str] = &[" - ", " – ", " — "];
const PREFIXES: &[&str] = &["Meet - ", "Meet – ", "Meet — "];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetWindow {
    /// Bundle id of the browser that owns the window.
    pub bundle_id: String,
    /// Browser display name.
    pub browser: String,
    /// Meeting code `abc-defg-hij`, when present in the title.
    pub code: Option<String>,
    /// Human meeting name taken from the title, when there is one.
    pub name: Option<String>,
}

/// True when `bundle_id` is one of the known browsers' own bundle id or a helper
/// process of it (`<browser id>.<suffix>`).
pub fn browser_owns_bundle(browser_bundle_id: &str, process_bundle_id: &str) -> bool {
    process_bundle_id == browser_bundle_id
        || process_bundle_id
            .strip_prefix(browser_bundle_id)
            .map_or(false, |rest| rest.starts_with('.'))
}

/// Cut the title at the first browser-name suffix (and anything after it, such
/// as a profile name).
fn strip_browser_suffix(title: &str) -> &str {
    let mut cut = title.len();
    for sep in SEPS {
        for name in SUFFIX_NAMES {
            let pat = format!("{sep}{name}");
            let mut from = 0;
            while let Some(pos) = title[from..].find(&pat) {
                let start = from + pos;
                let end = start + pat.len();
                let rest = &title[end..];
                if rest.is_empty() || SEPS.iter().any(|s| rest.starts_with(s)) {
                    cut = cut.min(start);
                    break;
                }
                from = end;
            }
        }
    }
    title[..cut].trim()
}

/// Find the first `[a-z]{3}-[a-z]{4}-[a-z]{3}` not embedded in longer letter runs.
fn find_code(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() < 12 {
        return None;
    }
    for i in 0..=b.len() - 12 {
        let w = &b[i..i + 12];
        let ok = w.iter().enumerate().all(|(k, &c)| match k {
            3 | 8 => c == b'-',
            _ => c.is_ascii_lowercase(),
        });
        if !ok {
            continue;
        }
        let before_ok = i == 0 || !b[i - 1].is_ascii_alphabetic();
        let after_ok = i + 12 == b.len() || !b[i + 12].is_ascii_alphabetic();
        if before_ok && after_ok {
            return Some(s[i..i + 12].to_string());
        }
    }
    None
}

/// Returns `Some` when `title` is the title of a Meet call window of a known browser.
pub fn parse_meet_title(bundle_id: &str, title: &str) -> Option<MeetWindow> {
    let (_, browser) = BROWSERS.iter().find(|(id, _)| *id == bundle_id)?;
    let stripped = strip_browser_suffix(title.trim());
    let code = find_code(stripped);
    let prefix = PREFIXES.iter().find(|p| stripped.starts_with(**p));
    if prefix.is_none() && code.is_none() {
        return None; // landing page ("Google Meet", "Meet") or unrelated page
    }
    let name = prefix
        .map(|p| stripped[p.len()..].trim())
        .filter(|r| !r.is_empty() && Some(*r) != code.as_deref())
        .map(str::to_string);
    if prefix.is_some() && name.is_none() && code.is_none() {
        return None; // "Meet - " with nothing after it
    }
    Some(MeetWindow {
        bundle_id: bundle_id.to_string(),
        browser: browser.to_string(),
        code,
        name,
    })
}

pub fn meeting_display_name(m: &MeetWindow) -> String {
    match (&m.name, &m.code) {
        (Some(n), _) => n.clone(),
        (None, Some(c)) => format!("Google Meet {c}"),
        (None, None) => "Google Meet".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: &str = "com.google.Chrome";

    #[test]
    fn chrome_code_title() {
        let m = parse_meet_title(CHROME, "Meet - abc-defg-hij - Google Chrome").unwrap();
        assert_eq!(m.code.as_deref(), Some("abc-defg-hij"));
        assert_eq!(m.name, None);
        assert_eq!(m.browser, "Google Chrome");
        assert_eq!(meeting_display_name(&m), "Google Meet abc-defg-hij");
    }

    #[test]
    fn en_dash_named_meeting() {
        let m = parse_meet_title(CHROME, "Meet – Weekly sync").unwrap();
        assert_eq!(m.code, None);
        assert_eq!(m.name.as_deref(), Some("Weekly sync"));
        assert_eq!(meeting_display_name(&m), "Weekly sync");
    }

    #[test]
    fn name_with_browser_suffix_and_profile_is_stripped() {
        let m = parse_meet_title(CHROME, "Meet - Weekly sync - Google Chrome - Work").unwrap();
        assert_eq!(m.name.as_deref(), Some("Weekly sync"));
        let m = parse_meet_title("com.microsoft.edgemac", "Meet – Weekly sync – Microsoft Edge")
            .unwrap();
        assert_eq!(m.name.as_deref(), Some("Weekly sync"));
    }

    #[test]
    fn safari_without_suffix() {
        let m = parse_meet_title("com.apple.Safari", "Meet - abc-defg-hij").unwrap();
        assert_eq!(m.code.as_deref(), Some("abc-defg-hij"));
        let m = parse_meet_title("com.apple.Safari", "abc-defg-hij").unwrap();
        assert_eq!(m.code.as_deref(), Some("abc-defg-hij"));
    }

    #[test]
    fn arc_page_title_only() {
        let m = parse_meet_title("company.thebrowser.Browser", "Meet - abc-defg-hij").unwrap();
        assert_eq!(m.code.as_deref(), Some("abc-defg-hij"));
        assert_eq!(m.browser, "Arc");
    }

    #[test]
    fn code_without_meet_prefix() {
        let m = parse_meet_title("com.brave.Browser", "abc-defg-hij - Brave").unwrap();
        assert_eq!(m.code.as_deref(), Some("abc-defg-hij"));
        assert_eq!(m.name, None);
    }

    #[test]
    fn landing_pages_are_not_meetings() {
        for t in [
            "Google Meet",
            "Meet",
            "Google Meet - Google Chrome",
            "Meet - Google Chrome",
            "Meet - ",
            "Inbox (3) - Gmail",
        ] {
            assert_eq!(parse_meet_title(CHROME, t), None, "{t}");
        }
    }

    #[test]
    fn non_browser_bundle_is_ignored() {
        assert_eq!(parse_meet_title("com.apple.Terminal", "Meet - abc-defg-hij"), None);
        assert_eq!(parse_meet_title("us.zoom.xos", "Meet - abc-defg-hij"), None);
    }

    #[test]
    fn code_must_not_be_inside_longer_words() {
        assert_eq!(parse_meet_title(CHROME, "xabc-defg-hijk"), None);
    }

    #[test]
    fn helper_bundle_matching() {
        assert!(browser_owns_bundle(CHROME, "com.google.Chrome"));
        assert!(browser_owns_bundle(CHROME, "com.google.Chrome.helper"));
        assert!(!browser_owns_bundle(CHROME, "com.google.ChromeX"));
        assert!(browser_owns_bundle(CHROME, "com.google.Chrome.canary.x"));
    }
}
