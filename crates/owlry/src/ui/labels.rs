//! The words around the results, shared by every frontend: the mode name,
//! the search placeholder, the hints line and the tab labels. No widgets.

use crate::filter::ProviderFilter;
use crate::ipc::ProviderDesc;
use crate::providers::ProviderType;
use crate::ui::provider_meta::{self, ProviderMeta};
use std::collections::HashMap;

/// The hints line of a result's actions submenu.
pub const ACTIONS_HINTS: &str = "Enter: execute  Esc/Backspace: back  ↑↓: navigate";

/// The search placeholder of the actions submenu titled `title`.
pub fn actions_placeholder(title: &str) -> String {
    format!("Filter {title} actions...")
}

/// The "Open with…" picker's title, search placeholder and hints line.
pub const OPEN_WITH_TITLE: &str = "Open with…";
pub const OPEN_WITH_PLACEHOLDER: &str = "Filter applications...";
pub const OPEN_WITH_HINTS: &str = "Enter: open once  Shift+Enter: set as default  Esc: back";

/// Get the mode display name, resolving plugin names via IPC metadata.
pub fn mode_name(filter: &ProviderFilter, descs: &HashMap<String, ProviderDesc>) -> String {
    let base = filter.mode_display_name();
    // "Plugin" is the generic fallback — resolve it to the actual name
    if base == "Plugin" {
        let enabled = filter.enabled_providers();
        if enabled.len() == 1
            && let ProviderType::Plugin(_) = &enabled[0]
        {
            return meta(&enabled[0], descs).tab_label;
        }
    }
    base.to_string()
}

/// Resolve display metadata for a provider, checking IPC data first.
pub fn meta(provider: &ProviderType, descs: &HashMap<String, ProviderDesc>) -> ProviderMeta {
    let type_id = provider.to_string();
    let desc = descs.get(&type_id);
    provider_meta::resolve(provider, desc)
}

/// The search placeholder while a typed prefix (`:ssh`, `=`, …) narrows the
/// search to `prefix`.
pub fn prefix_placeholder(prefix: &ProviderType, descs: &HashMap<String, ProviderDesc>) -> String {
    format!("Search {}...", meta(prefix, descs).search_noun)
}

pub fn placeholder(filter: &ProviderFilter, descs: &HashMap<String, ProviderDesc>) -> String {
    let active: Vec<String> = filter
        .enabled_providers()
        .iter()
        .map(|p| meta(p, descs).search_noun)
        .collect();

    format!("Search {}...", active.join(", "))
}

/// Build hints string for the status bar based on enabled built-in providers.
/// Plugin trigger hints (? web, / files, etc.) are not included here since
/// plugin availability is not tracked in ProvidersConfig.
pub fn hints(config: &crate::config::ProvidersConfig) -> String {
    let mut parts: Vec<String> = vec![
        "Tab: cycle".to_string(),
        "↑↓: nav".to_string(),
        "Enter: launch".to_string(),
        "→: actions".to_string(),
        "Esc: close".to_string(),
    ];

    if config.calculator {
        parts.push("= calc".to_string());
    }
    if config.converter {
        parts.push("> conv".to_string());
    }
    if config.power {
        parts.push(":power".to_string());
    }

    parts.join("  ")
}

/// A tab's label: the provider's, with its Ctrl+digit as a superscript for
/// the first nine tabs.
pub fn tab_label(idx: usize, meta: &ProviderMeta) -> String {
    // Show number hint in the label for first 9 tabs (using superscript)
    if idx < 9 {
        let superscript = match idx + 1 {
            1 => "¹",
            2 => "²",
            3 => "³",
            4 => "⁴",
            5 => "⁵",
            6 => "⁶",
            7 => "⁷",
            8 => "⁸",
            9 => "⁹",
            _ => "",
        };
        format!("{}{}", meta.tab_label, superscript)
    } else {
        meta.tab_label.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_placeholder_prefers_the_daemons_noun() {
        let mut descs = HashMap::new();
        assert_eq!(
            prefix_placeholder(&ProviderType::Plugin("ssh".into()), &descs),
            "Search SSH hosts..."
        );
        // An unknown plugin falls back to its id.
        assert_eq!(
            prefix_placeholder(&ProviderType::Plugin("notes".into()), &descs),
            "Search notes..."
        );

        descs.insert(
            "notes".to_string(),
            ProviderDesc {
                id: "notes".to_string(),
                name: "Notes".to_string(),
                prefix: Some(":notes".to_string()),
                icon: "notes".to_string(),
                position: "normal".to_string(),
                tab_label: None,
                search_noun: Some("my notes".to_string()),
                kind: "static".to_string(),
                item_count: None,
                backing_program: None,
            },
        );
        assert_eq!(
            prefix_placeholder(&ProviderType::Plugin("notes".into()), &descs),
            "Search my notes..."
        );
    }
}
