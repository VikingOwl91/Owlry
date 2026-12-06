//! Which results both clients mark as a direct answer to the query.

use crate::providers::{LaunchItem, ProviderType};

/// Check if this item should be highlighted based on the query.
/// Highlighted when:
/// - Item is from an auto-detecting plugin (calculator, converter) that parsed
///   the query into a result — these produce direct answers, not search results
/// - Item name exactly matches the query (case-insensitive)
pub fn should_highlight(item: &LaunchItem, query: &str) -> bool {
    if query.is_empty() {
        return false;
    }

    // Exact name match (case-insensitive)
    if item.name.eq_ignore_ascii_case(query) {
        return true;
    }

    // Auto-detect plugins that produce direct answers (not search tools)
    matches!(
        &item.provider,
        ProviderType::Plugin(id) if matches!(id.as_str(), "calc" | "conv")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{ItemActivation, ItemSource};

    fn item(name: &str, provider: ProviderType) -> LaunchItem {
        LaunchItem {
            id: name.into(),
            name: name.into(),
            description: None,
            icon: None,
            provider,
            command: String::new(),
            terminal: false,
            activation: ItemActivation::Launch,
            tags: Vec::new(),
            source: ItemSource::Core,
        }
    }

    #[test]
    fn exact_names_and_direct_answers_are_highlighted() {
        let firefox = item("Firefox", ProviderType::Application);
        assert!(should_highlight(&firefox, "firefox"));
        assert!(!should_highlight(&firefox, "fire"));
        assert!(!should_highlight(&firefox, ""));
        let calc = item("= 4", ProviderType::Plugin("calc".into()));
        assert!(should_highlight(&calc, "2+2"));
        assert!(!should_highlight(&calc, ""));
        let ssh = item("host", ProviderType::Plugin("ssh".into()));
        assert!(!should_highlight(&ssh, "ho"));
    }
}
