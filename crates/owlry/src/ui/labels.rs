//! The words around the results, shared by every frontend: the mode name,
//! the search placeholder, the hints line and the tab labels. No widgets.

use crate::filter::ProviderFilter;
use crate::ipc::ProviderDesc;
use crate::providers::ProviderType;
use crate::ui::provider_meta::{self, ProviderMeta};
use std::collections::HashMap;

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
