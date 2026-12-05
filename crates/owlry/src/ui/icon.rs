//! What a result's icon value names, read the same way by every client.

use crate::providers::ProviderType;

/// The GTK client's bundled icons live under this GResource path.
const RESOURCE_PREFIX: &str = "/org/owlry/launcher/icons/";

/// What an item's icon value is.
#[derive(Debug, PartialEq, Eq)]
pub enum IconKind<'a> {
    /// Text shown as the icon: a `text:` value (possibly empty, for an
    /// aligned row without one), or a value starting with a non-ASCII
    /// character (an emoji or another glyph).
    Text(&'a str),
    /// One of the GTK client's bundled icons, a GResource path.
    Resource(&'a str),
    /// A file, by absolute path.
    Path(&'a str),
    /// A name in the icon theme.
    Name(&'a str),
}

/// What `icon` names.
pub fn kind(icon: &str) -> IconKind<'_> {
    if let Some(text) = icon.strip_prefix("text:") {
        IconKind::Text(text)
    } else if icon.chars().next().is_some_and(|c| !c.is_ascii()) {
        IconKind::Text(icon)
    } else if icon.starts_with(RESOURCE_PREFIX) {
        IconKind::Resource(icon)
    } else if icon.starts_with('/') {
        IconKind::Path(icon)
    } else {
        IconKind::Name(icon)
    }
}

/// The icon-theme name for an item of `provider` that names no icon.
pub fn default_for(provider: &ProviderType) -> &'static str {
    match provider {
        ProviderType::Application => "application-x-executable-symbolic",
        ProviderType::Command => "utilities-terminal-symbolic",
        ProviderType::Dmenu => "view-list-symbolic",
        // Plugins provide their own icon; a generic add-on icon otherwise.
        ProviderType::Plugin(_) => "application-x-addon-symbolic",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_kind_of_icon_value() {
        assert_eq!(kind("text:"), IconKind::Text(""));
        assert_eq!(kind("text:ab"), IconKind::Text("ab"));
        assert_eq!(kind("🔥"), IconKind::Text("🔥"));
        let res = "/org/owlry/launcher/icons/calc.svg";
        assert_eq!(kind(res), IconKind::Resource(res));
        assert_eq!(
            kind("/usr/share/pixmaps/x.png"),
            IconKind::Path("/usr/share/pixmaps/x.png")
        );
        assert_eq!(kind("firefox"), IconKind::Name("firefox"));
        assert_eq!(kind(""), IconKind::Name(""));
    }
}
