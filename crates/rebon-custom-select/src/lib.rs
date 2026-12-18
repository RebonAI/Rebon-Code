//! # rebon-customselect — keyboard-navigable selection logic
//!
//! Pure keyboard-navigation reducer and option map for list pickers and dialogs.
//! Zero dependencies on other `rebon-*` crates.

#![deny(missing_docs)]

mod navigation;
mod option;
mod option_map;

pub use navigation::{
    DEFAULT_VISIBLE_OPTION_COUNT, NavigationAction, NavigationProps, NavigationState, VisibleOption,
};
pub use option::{OptionId, OptionWithDescription};

#[cfg(test)]
mod compatibility {
    fn declared_dependency_names(manifest: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut in_dependency_table = false;
        for raw in manifest.lines() {
            let line = raw.trim();
            if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                let header = header.trim();
                let mut segments = header.rsplit('.');
                let last = segments.next().unwrap_or("");
                let parent = segments.next().unwrap_or("");
                in_dependency_table = is_dependency_table(last);
                if is_dependency_table(parent) {
                    names.push(last.trim_matches('"').to_string());
                    in_dependency_table = false;
                }
                continue;
            }
            if !in_dependency_table || line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((key, _)) = line.split_once('=') {
                names.push(key.trim().trim_matches('"').to_string());
            }
        }
        names
    }

    fn is_dependency_table(header: &str) -> bool {
        matches!(
            header,
            "dependencies" | "dev-dependencies" | "build-dependencies"
        )
    }

    #[test]
    fn compatibility_with_prior_slices_is_disjoint() {
        let manifest = include_str!("../Cargo.toml");
        let rebon_dependencies: Vec<String> = declared_dependency_names(manifest)
            .into_iter()
            .filter(|name| name.starts_with("rebon"))
            .collect();
        assert!(
            rebon_dependencies.is_empty(),
            "this crate must not depend on any rebon-* crate, found: {rebon_dependencies:?}"
        );
    }
}
