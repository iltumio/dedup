use super::*;
use regex::Regex;
#[derive(Debug)]
pub(super) struct CompiledScanRule {
    regex: Regex,
    pub(super) action: ScanRuleAction,
}

pub(super) fn compile_scan_rules(options: &ScanOptions) -> Result<Vec<CompiledScanRule>> {
    let mut rules: Vec<ScanRule> = Vec::new();

    if options.bundle_git_dirs {
        rules.push(ScanRule::builtin(BuiltinScanPreset::Git));
    }

    rules.extend(options.rules.clone());

    rules
        .into_iter()
        .map(|rule| {
            let regex = Regex::new(&rule.pattern)
                .with_context(|| format!("invalid scan rule regex: {}", rule.pattern))?;
            Ok(CompiledScanRule {
                regex,
                action: rule.action,
            })
        })
        .collect()
}

pub(super) fn matching_rule<'a>(
    rules: &'a [CompiledScanRule],
    relative_path: &str,
) -> Option<&'a CompiledScanRule> {
    rules.iter().find(|rule| rule.regex.is_match(relative_path))
}

fn archive_collision_source_relative(relative_path: &str) -> Option<String> {
    relative_path
        .strip_suffix(".tar")
        .filter(|source_relative| !source_relative.is_empty() && !source_relative.ends_with('/'))
        .map(|source_relative| source_relative.to_string())
}

pub(super) fn has_sibling_archive_source_for_rule(
    source_root: &Path,
    relative_path: &str,
    rules: &[CompiledScanRule],
) -> bool {
    let Some(source_relative) = archive_collision_source_relative(relative_path) else {
        return false;
    };

    let sibling = source_root.join(&source_relative);
    let Ok(metadata) = fs::symlink_metadata(&sibling) else {
        return false;
    };
    if !metadata.is_dir() {
        return false;
    }

    matching_rule(rules, &source_relative)
        .map(|rule| rule.action == ScanRuleAction::Archive)
        .unwrap_or(false)
}
