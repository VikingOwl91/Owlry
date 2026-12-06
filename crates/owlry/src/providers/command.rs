use super::{
    ItemActivation, ItemSource, LaunchItem, Provider, ProviderType, is_executable_file, on_path,
};
use log::debug;
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Default)]
pub struct CommandProvider {
    items: Vec<LaunchItem>,
}

impl CommandProvider {
    pub fn new() -> Self {
        Self::default()
    }

    fn get_path_dirs() -> Vec<PathBuf> {
        std::env::var_os("PATH")
            .map(|path| {
                std::env::split_paths(&path)
                    .filter(|p| p.exists())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Validate an already-tokenized direct command. The launcher passes
    /// `program args`; the regular provider cache intentionally remains a list
    /// of bare PATH commands.
    pub(crate) fn is_direct_argv(argv: &[String]) -> bool {
        let Some(program) = argv.first() else {
            return false;
        };
        if argv.len() < 2 || program.starts_with('-') {
            return false;
        }
        Self::is_executable_word(program)
    }

    fn is_executable_word(program: &str) -> bool {
        if program.contains('/') {
            return is_executable_file(std::path::Path::new(program));
        }
        on_path(program)
    }
}

impl Provider for CommandProvider {
    fn name(&self) -> &str {
        "Commands"
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::Command
    }

    fn refresh(&mut self) {
        self.items.clear();

        let dirs = Self::get_path_dirs();
        let mut seen_names: HashSet<String> = HashSet::new();

        debug!("Scanning PATH directories for commands");

        for dir in dirs {
            let entries = match std::fs::read_dir(&dir) {
                Ok(e) => e,
                Err(_) => continue,
            };

            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();

                // Skip directories and non-executable files
                if !is_executable_file(&path) {
                    continue;
                }

                let name = match path.file_name() {
                    Some(n) => n.to_string_lossy().to_string(),
                    None => continue,
                };

                // Skip duplicates (first one in PATH wins)
                if seen_names.contains(&name) {
                    continue;
                }
                seen_names.insert(name.clone());

                // Skip hidden files
                if name.starts_with('.') {
                    continue;
                }

                let item = LaunchItem {
                    id: path.to_string_lossy().to_string(),
                    name: name.clone(),
                    description: Some(format!("Run {}", path.display())),
                    icon: Some("utilities-terminal".to_string()),
                    provider: ProviderType::Command,
                    command: name.clone(),
                    terminal: false,
                    activation: ItemActivation::Argv {
                        program: name,
                        args: Vec::new(),
                    },
                    tags: Vec::new(),
                    source: ItemSource::Core,
                };

                self.items.push(item);
            }
        }

        debug!("Found {} commands in PATH", self.items.len());

        // Sort alphabetically
        self.items.sort_by_key(|i| i.name.to_lowercase());
    }

    fn items(&self) -> &[LaunchItem] {
        &self.items
    }
}

#[cfg(test)]
mod tests {
    use super::CommandProvider;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn direct_command_requires_arguments() {
        assert!(!CommandProvider::is_direct_argv(&argv(&["printf"])));
    }

    #[test]
    fn direct_command_accepts_executable_with_arguments() {
        assert!(CommandProvider::is_direct_argv(&argv(&["printf", "hello"])));
    }

    #[test]
    fn direct_command_rejects_unknown_executable() {
        assert!(!CommandProvider::is_direct_argv(&argv(&[
            "owlry-command-that-does-not-exist",
            "hello"
        ])));
    }

    #[test]
    fn direct_command_accepts_executable_path_with_arguments() {
        assert!(CommandProvider::is_direct_argv(&argv(&[
            "/bin/printf",
            "hello"
        ])));
    }

    #[test]
    fn executable_means_a_file_with_an_exec_bit() {
        use super::is_executable_file;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let chmod = |path: &std::path::Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod")
        };
        let exe = dir.path().join("exe");
        let plain = dir.path().join("plain");
        let subdir = dir.path().join("subdir");
        std::fs::write(&exe, b"#!/bin/sh\n").expect("write");
        std::fs::write(&plain, b"").expect("write");
        std::fs::create_dir(&subdir).expect("mkdir");
        chmod(&exe, 0o755);
        chmod(&plain, 0o644);
        chmod(&subdir, 0o755);

        assert!(is_executable_file(&exe));
        assert!(!is_executable_file(&plain));
        assert!(!is_executable_file(&subdir), "a directory is not a command");
        assert!(!is_executable_file(&dir.path().join("missing")));

        let subdir = subdir.to_str().expect("utf-8 tempdir");
        assert!(!CommandProvider::is_direct_argv(&argv(&[subdir, "hello"])));
    }
}
