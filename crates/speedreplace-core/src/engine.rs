use crate::encoding::{decode, encode, line_endings};
use crate::{
    DiffHunk, Error, FilePreview, OperationProgress, ProgressStage, ReplacementRule, Result,
    RuleMode, RuleValidation, ScanRequest, ScanResult, ScanSummary, ValidationLevel, io_error,
};
use chrono::Utc;
use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::{Regex, RegexBuilder};
use similar::{DiffTag, TextDiff};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;
use walkdir::WalkDir;

pub(crate) struct CompiledRule {
    mode: RuleMode,
    replacement: String,
    regex: Regex,
}

pub fn validate_rules(rules: &[ReplacementRule]) -> Vec<RuleValidation> {
    let mut result = Vec::new();
    for (index, rule) in rules.iter().enumerate() {
        if !rule.enabled {
            continue;
        }
        if rule.search.is_empty() {
            result.push(validation(
                rule,
                ValidationLevel::Error,
                "Search text cannot be empty",
            ));
            continue;
        }
        if rule.mode == RuleMode::Regex && compile_rule(rule).is_err() {
            result.push(validation(
                rule,
                ValidationLevel::Error,
                "Invalid regular expression",
            ));
        }
        if rule.search == rule.replacement {
            result.push(validation(
                rule,
                ValidationLevel::Warning,
                "This rule does not change text",
            ));
        }
        for later in rules
            .iter()
            .skip(index + 1)
            .filter(|candidate| candidate.enabled)
        {
            if later.mode == RuleMode::Literal
                && !later.search.is_empty()
                && rule.replacement.contains(&later.search)
            {
                result.push(validation(
                    rule,
                    ValidationLevel::Warning,
                    &format!("Replacement may feed into later rule {}", later.id),
                ));
            }
        }
    }
    result
}

fn validation(rule: &ReplacementRule, level: ValidationLevel, message: &str) -> RuleValidation {
    RuleValidation {
        rule_id: rule.id.clone(),
        level,
        message: message.to_owned(),
    }
}

fn compile_rule(rule: &ReplacementRule) -> std::result::Result<Regex, regex::Error> {
    let mut expression = match rule.mode {
        RuleMode::Literal => regex::escape(&rule.search),
        RuleMode::Regex => rule.search.clone(),
    };
    if rule.whole_word && rule.mode == RuleMode::Literal {
        expression = format!(r"\b(?:{expression})\b");
    }
    RegexBuilder::new(&expression)
        .case_insensitive(!rule.case_sensitive)
        .multi_line(rule.multiline)
        .dot_matches_new_line(rule.dot_matches_new_line)
        .build()
}

pub(crate) fn compile_rules(rules: &[ReplacementRule]) -> Result<Vec<CompiledRule>> {
    rules
        .iter()
        .filter(|rule| rule.enabled)
        .map(|rule| {
            let regex = compile_rule(rule)
                .map_err(|error| Error::InvalidRule(format!("{}: {error}", rule.id)))?;
            Ok(CompiledRule {
                mode: rule.mode.clone(),
                replacement: rule.replacement.clone(),
                regex,
            })
        })
        .collect()
}

pub(crate) fn max_transformed_bytes(max_file_size: u64) -> usize {
    usize::try_from(max_file_size.saturating_mul(2)).unwrap_or(usize::MAX)
}

#[cfg(test)]
pub(crate) fn transform(text: &str, rules: &[ReplacementRule]) -> Result<(String, usize)> {
    let compiled = compile_rules(rules)?;
    transform_compiled(text, &compiled, max_transformed_bytes(100 * 1024 * 1024))
}

pub(crate) fn transform_compiled(
    text: &str,
    rules: &[CompiledRule],
    max_output_bytes: usize,
) -> Result<(String, usize)> {
    let limit = max_output_bytes.max(text.len());
    let mut current = text.to_owned();
    let mut total = 0;
    for rule in rules {
        let expand_captures = rule.mode == RuleMode::Regex && rule.replacement.contains('$');
        let mut out = String::new();
        let mut last_end = 0;
        let mut count = 0;

        if expand_captures {
            for caps in rule.regex.captures_iter(&current) {
                let mat = caps.get(0).expect("capture group 0 always exists");
                if count == 0 {
                    out.reserve(current.len());
                }
                count += 1;
                let prefix = &current[last_end..mat.start()];
                if out.len().saturating_add(prefix.len()) > limit {
                    return Err(Error::OutputTooLarge(limit as u64));
                }
                out.push_str(prefix);
                caps.expand(&rule.replacement, &mut out);
                if out.len() > limit {
                    return Err(Error::OutputTooLarge(limit as u64));
                }
                last_end = mat.end();
            }
        } else {
            for mat in rule.regex.find_iter(&current) {
                if count == 0 {
                    out.reserve(current.len());
                }
                count += 1;
                let prefix = &current[last_end..mat.start()];
                if out
                    .len()
                    .saturating_add(prefix.len())
                    .saturating_add(rule.replacement.len())
                    > limit
                {
                    return Err(Error::OutputTooLarge(limit as u64));
                }
                out.push_str(prefix);
                out.push_str(&rule.replacement);
                last_end = mat.end();
            }
        }

        if count == 0 {
            continue;
        }
        let suffix = &current[last_end..];
        if out.len().saturating_add(suffix.len()) > limit {
            return Err(Error::OutputTooLarge(limit as u64));
        }
        out.push_str(suffix);
        current = out;
        total += count;
    }
    Ok((current, total))
}

pub fn scan(request: ScanRequest) -> Result<ScanResult> {
    scan_with_progress(request, &AtomicBool::new(false), |_| {})
}

pub fn scan_with_progress(
    request: ScanRequest,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(OperationProgress),
) -> Result<ScanResult> {
    let errors = validate_rules(&request.rules)
        .into_iter()
        .filter(|item| matches!(item.level, ValidationLevel::Error))
        .map(|item| item.message)
        .collect::<Vec<_>>();
    if !errors.is_empty() {
        return Err(Error::InvalidRule(errors.join("; ")));
    }

    let compiled_rules = compile_rules(&request.rules)?;
    let include = build_globs(&request.filters.includes)?;
    let exclude = build_globs(&request.filters.excludes)?;
    let (files, skipped) = discover(
        &request,
        include.as_ref(),
        exclude.as_ref(),
        cancelled,
        &mut progress,
    )?;
    let mut summary = ScanSummary {
        discovered: files.len(),
        skipped,
        ..Default::default()
    };
    let mut previews = Vec::with_capacity(files.len());

    let total = files.len();
    for (index, path) in files.into_iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        progress(OperationProgress {
            stage: ProgressStage::Scanning,
            completed: index,
            total,
            current_path: Some(path.to_string_lossy().into_owned()),
        });
        let encoding_override = request
            .encoding_overrides
            .get(path.to_string_lossy().as_ref())
            .or(request.default_encoding_override.as_ref())
            .map(String::as_str);
        match preview_file(
            &path,
            &compiled_rules,
            request.filters.max_file_size,
            encoding_override,
        ) {
            Ok(preview) => {
                summary.scanned += 1;
                if preview.changed {
                    summary.changed += 1;
                    summary.matches += preview.match_count;
                }
                previews.push(preview);
            }
            Err(error) => {
                summary.failed += 1;
                previews.push(FilePreview {
                    path: path.to_string_lossy().into_owned(),
                    source_hash: String::new(),
                    result_hash: String::new(),
                    encoding: None,
                    line_endings: "unknown".to_owned(),
                    match_count: 0,
                    diff: String::new(),
                    hunks: vec![],
                    changed: false,
                    selected: false,
                    warnings: vec![],
                    error: Some(error.to_string()),
                    canonical_parent: None,
                });
            }
        }
    }
    progress(OperationProgress {
        stage: ProgressStage::Scanning,
        completed: total,
        total,
        current_path: None,
    });

    previews.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(ScanResult {
        id: Uuid::new_v4().to_string(),
        request,
        files: previews,
        summary,
        created_at: Utc::now().to_rfc3339(),
    })
}

fn build_globs(patterns: &[String]) -> Result<Option<GlobSet>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = Glob::new(pattern)
            .map_err(|err| Error::InvalidRule(format!("invalid glob {pattern}: {err}")))?;
        builder.add(glob);
    }
    builder
        .build()
        .map(Some)
        .map_err(|error| Error::InvalidRule(format!("invalid filters: {error}")))
}

pub(crate) fn has_disallowed_symlink(path: &Path) -> bool {
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return true;
    }
    let min_components = if path.is_absolute() { 3 } else { 1 };
    for ancestor in path.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() || ancestor == Path::new(".") {
            break;
        }
        if ancestor.components().count() < min_components {
            break;
        }
        if fs::symlink_metadata(ancestor).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return true;
        }
    }
    false
}

pub(crate) fn canonicalize_parent(path: &Path) -> Result<PathBuf> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::canonicalize(parent).map_err(|error| io_error(parent, error))
}

fn discover(
    request: &ScanRequest,
    include: Option<&GlobSet>,
    exclude: Option<&GlobSet>,
    cancelled: &AtomicBool,
    progress: &mut impl FnMut(OperationProgress),
) -> Result<(Vec<PathBuf>, usize)> {
    let mut found = BTreeSet::new();
    let mut skipped = 0usize;
    for target in &request.targets {
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let target = PathBuf::from(target);
        if has_disallowed_symlink(&target) {
            skipped += 1;
            continue;
        }
        let target_type = fs::symlink_metadata(&target)
            .ok()
            .map(|metadata| metadata.file_type());
        if target_type.is_some_and(|file_type| file_type.is_file()) {
            let relative = target.file_name().map_or(target.as_path(), Path::new);
            if accepted_relative(relative, include, exclude) {
                found.insert(target);
            } else {
                skipped += 1;
            }
            continue;
        }
        if !target_type.is_some_and(|file_type| file_type.is_dir()) {
            continue;
        }
        let mut walker = WalkDir::new(&target).follow_links(false);
        if !request.filters.recursive {
            walker = walker.max_depth(1);
        }
        for entry in walker.into_iter().filter_map(std::result::Result::ok) {
            if cancelled.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if entry.depth() == 0 {
                continue;
            }
            if entry.file_type().is_symlink() {
                skipped += 1;
                continue;
            }
            if entry.file_type().is_file() {
                let relative = entry.path().strip_prefix(&target).unwrap_or(entry.path());
                if accepted_relative(relative, include, exclude) {
                    if found.insert(entry.into_path()) {
                        progress(OperationProgress {
                            stage: ProgressStage::Scanning,
                            completed: found.len(),
                            total: 0,
                            current_path: None,
                        });
                    }
                } else {
                    skipped += 1;
                }
            }
        }
    }
    Ok((found.into_iter().collect(), skipped))
}

fn matches_relative_glob(patterns: &GlobSet, normalized: &str, rooted: &str) -> bool {
    patterns.is_match(normalized) || patterns.is_match(rooted)
}

fn accepted_relative(
    rel_path: &Path,
    include: Option<&GlobSet>,
    exclude: Option<&GlobSet>,
) -> bool {
    let raw = rel_path.to_string_lossy().replace('\\', "/");
    let normalized = raw.trim_start_matches("./").trim_start_matches('/');
    let rooted = format!("/{normalized}");
    if exclude.is_some_and(|patterns| matches_relative_glob(patterns, normalized, &rooted)) {
        return false;
    }
    include.is_none_or(|patterns| matches_relative_glob(patterns, normalized, &rooted))
}

fn preview_file(
    path: &Path,
    rules: &[CompiledRule],
    max_size: u64,
    encoding_override: Option<&str>,
) -> Result<FilePreview> {
    let metadata = fs::symlink_metadata(path).map_err(|error| io_error(path, error))?;
    if metadata.file_type().is_symlink() || has_disallowed_symlink(path) {
        return Err(Error::Conflict(format!(
            "symbolic links are not scanned: {}",
            path.display()
        )));
    }
    if metadata.len() > max_size {
        return Err(Error::Encoding(format!(
            "file exceeds {} byte limit",
            max_size
        )));
    }
    let canonical_parent = canonicalize_parent(path)?.to_string_lossy().into_owned();
    let bytes = fs::read(path).map_err(|error| io_error(path, error))?;
    if looks_binary(&bytes) {
        return Err(Error::Encoding("binary file skipped".to_owned()));
    }
    let source_hash = blake3::hash(&bytes).to_hex().to_string();
    let decoded = decode(&bytes, encoding_override)?;
    let endings = line_endings(&decoded.text);
    let (after, matches) =
        transform_compiled(&decoded.text, rules, max_transformed_bytes(max_size))?;
    let output = encode(&after, &decoded)?;
    let changed = output != bytes;
    let text_diff = TextDiff::from_lines(&decoded.text, &after);
    let diff = if changed {
        text_diff
            .unified_diff()
            .header("before", "after")
            .context_radius(3)
            .to_string()
    } else {
        String::new()
    };
    let hunks = if changed {
        build_hunks(&text_diff)
    } else {
        vec![]
    };
    Ok(FilePreview {
        path: path.to_string_lossy().into_owned(),
        source_hash,
        result_hash: blake3::hash(&output).to_hex().to_string(),
        encoding: Some(decoded.info),
        line_endings: endings.clone(),
        match_count: matches,
        diff,
        hunks,
        changed,
        selected: changed,
        warnings: if endings == "mixed" {
            vec!["Mixed line endings are preserved where untouched".to_owned()]
        } else {
            vec![]
        },
        error: None,
        canonical_parent: Some(canonical_parent),
    })
}

pub(crate) fn apply_selected_hunks_for_text(
    source: &str,
    full_result: &str,
    selected_ids: &[String],
) -> Result<String> {
    let diff = TextDiff::from_lines(source, full_result);
    let hunks = build_hunks(&diff);
    let selected = selected_ids
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    if selected.is_empty()
        || selected
            .iter()
            .any(|id| !hunks.iter().any(|hunk| hunk.id == *id))
    {
        return Err(Error::Manifest("invalid or empty hunk selection".into()));
    }
    if selected.len() == hunks.len() {
        return Ok(full_result.to_owned());
    }
    let old_slices = diff.old_slices();
    let mut output = String::with_capacity(source.len().max(full_result.len()));
    let mut cursor = 0;
    for hunk in &hunks {
        let start = hunk.old_start;
        let end = hunk.old_start + hunk.old_len;
        if start < cursor || end > old_slices.len() {
            return Err(Error::Manifest("hunk range out of bounds".into()));
        }
        output.extend(old_slices[cursor..start].iter().copied());
        if selected.contains(hunk.id.as_str()) {
            output.push_str(&hunk.replacement);
        } else {
            output.extend(old_slices[start..end].iter().copied());
        }
        cursor = end;
    }
    output.extend(old_slices[cursor..].iter().copied());
    Ok(output)
}

fn build_hunks(diff: &TextDiff<'_, '_, '_, str>) -> Vec<DiffHunk> {
    diff.ops()
        .iter()
        .filter(|op| op.tag() != DiffTag::Equal)
        .enumerate()
        .map(|(index, op)| {
            let old = op.old_range();
            let new = op.new_range();
            let replacement = diff.new_slices()[new.clone()].concat();
            let mut display = format!(
                "@@ -{},{} +{},{} @@\n",
                old.start + 1,
                old.len(),
                new.start + 1,
                new.len()
            );
            for line in &diff.old_slices()[old.clone()] {
                display.push('-');
                display.push_str(line);
                if !line.ends_with('\n') {
                    display.push('\n');
                }
            }
            for line in &diff.new_slices()[new] {
                display.push('+');
                display.push_str(line);
                if !line.ends_with('\n') {
                    display.push('\n');
                }
            }
            DiffHunk {
                id: format!("hunk-{index}"),
                old_start: old.start,
                old_len: old.len(),
                replacement,
                diff: display,
            }
        })
        .collect()
}

fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    bytes.iter().take(8192).any(|byte| *byte == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(search: &str, replacement: &str) -> ReplacementRule {
        ReplacementRule {
            id: "one".into(),
            enabled: true,
            search: search.into(),
            replacement: replacement.into(),
            mode: RuleMode::Literal,
            case_sensitive: true,
            whole_word: false,
            multiline: true,
            dot_matches_new_line: false,
            description: String::new(),
        }
    }

    #[test]
    fn literal_replacement_does_not_expand_dollar_signs() {
        let (output, count) = transform("hello hello", &[rule("hello", "$1")]).unwrap();
        assert_eq!(output, "$1 $1");
        assert_eq!(count, 2);
    }

    #[test]
    fn ordered_rules_feed_forward() {
        let rules = [rule("a", "b"), rule("b", "c")];
        let (output, count) = transform("a", &rules).unwrap();
        assert_eq!(output, "c");
        assert_eq!(count, 2);
    }

    #[test]
    fn regex_supports_named_captures_and_multiline() {
        let regex_rule = ReplacementRule {
            id: "regex".into(),
            enabled: true,
            search: r"^(?<key>\w+)=(?<value>.+)$".into(),
            replacement: "${key}: ${value}".into(),
            mode: RuleMode::Regex,
            case_sensitive: true,
            whole_word: false,
            multiline: true,
            dot_matches_new_line: false,
            description: String::new(),
        };
        let (output, count) = transform("one=1\ntwo=2", &[regex_rule]).unwrap();
        assert_eq!(output, "one: 1\ntwo: 2");
        assert_eq!(count, 2);
    }

    #[test]
    fn regex_dot_does_not_cross_newlines_unless_enabled() {
        let mut regex_rule = ReplacementRule {
            id: "dotall".into(),
            enabled: true,
            search: "foo.*bar".into(),
            replacement: "replaced".into(),
            mode: RuleMode::Regex,
            case_sensitive: true,
            whole_word: false,
            multiline: true,
            dot_matches_new_line: false,
            description: String::new(),
        };
        let (output, count) = transform("foo 1\nbar 2", &[regex_rule.clone()]).unwrap();
        assert_eq!(output, "foo 1\nbar 2");
        assert_eq!(count, 0);

        regex_rule.dot_matches_new_line = true;
        let (output, count) = transform("foo 1\nbar 2", &[regex_rule]).unwrap();
        assert_eq!(output, "replaced 2");
        assert_eq!(count, 1);
    }

    #[test]
    fn chained_rules_abort_when_output_exceeds_limit() {
        let rules = [rule("a", &"b".repeat(64)), rule("b", &"c".repeat(64))];
        let compiled = compile_rules(&rules).unwrap();
        let result = transform_compiled("a", &compiled, 512);
        assert!(matches!(result, Err(Error::OutputTooLarge(512))));
    }

    #[test]
    fn scan_respects_include_and_exclude_patterns() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("keep.txt"), "old").unwrap();
        fs::write(directory.path().join("skip.md"), "old").unwrap();
        let ignored = directory.path().join("node_modules");
        fs::create_dir(&ignored).unwrap();
        fs::write(ignored.join("hidden.txt"), "old").unwrap();
        let result = scan(ScanRequest {
            targets: vec![directory.path().to_string_lossy().into_owned()],
            filters: crate::FilterSpec {
                includes: vec!["**/*.txt".into()],
                ..Default::default()
            },
            rules: vec![rule("old", "new")],
            encoding_overrides: Default::default(),
            default_encoding_override: None,
        })
        .unwrap();
        assert_eq!(result.summary.discovered, 1);
        assert_eq!(result.summary.changed, 1);
        assert_eq!(result.summary.skipped, 2);
        assert!(result.files[0].path.ends_with("keep.txt"));
    }

    #[test]
    fn ancestor_folder_named_build_does_not_exclude_targets() {
        let directory = tempfile::tempdir().unwrap();
        let build_ancestor = directory.path().join("build").join("workspace");
        fs::create_dir_all(&build_ancestor).unwrap();
        let file = build_ancestor.join("memo.txt");
        fs::write(&file, "old").unwrap();

        let dir_scan = scan(ScanRequest {
            targets: vec![build_ancestor.to_string_lossy().into_owned()],
            filters: crate::FilterSpec::default(),
            rules: vec![rule("old", "new")],
            encoding_overrides: Default::default(),
            default_encoding_override: None,
        })
        .unwrap();
        assert_eq!(dir_scan.summary.discovered, 1);
        assert_eq!(dir_scan.summary.changed, 1);

        let file_scan = scan(ScanRequest {
            targets: vec![file.to_string_lossy().into_owned()],
            filters: crate::FilterSpec::default(),
            rules: vec![rule("old", "new")],
            encoding_overrides: Default::default(),
            default_encoding_override: None,
        })
        .unwrap();
        assert_eq!(file_scan.summary.discovered, 1);
        assert_eq!(file_scan.summary.changed, 1);
    }

    #[test]
    fn binary_files_are_never_previewed_as_changes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("data.bin");
        fs::write(&path, b"old\0value").unwrap();
        let result = scan(ScanRequest {
            targets: vec![path.to_string_lossy().into_owned()],
            filters: crate::FilterSpec::default(),
            rules: vec![rule("old", "new")],
            encoding_overrides: Default::default(),
            default_encoding_override: None,
        })
        .unwrap();
        assert!(!result.files[0].changed);
        assert!(result.files[0].error.as_deref().unwrap().contains("binary"));
    }

    #[test]
    fn cancelled_scan_stops_before_reading_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sample.txt");
        fs::write(&path, "old").unwrap();
        let cancelled = AtomicBool::new(true);
        let result = scan_with_progress(
            ScanRequest {
                targets: vec![path.to_string_lossy().into_owned()],
                filters: crate::FilterSpec::default(),
                rules: vec![rule("old", "new")],
                encoding_overrides: Default::default(),
                default_encoding_override: None,
            },
            &cancelled,
            |_| {},
        );
        assert!(matches!(result, Err(Error::Cancelled)));
    }

    #[cfg(unix)]
    #[test]
    fn direct_symlink_targets_and_symlinked_parents_are_skipped() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let original = outside.path().join("original.txt");
        let link = directory.path().join("link.txt");
        let dir_link = directory.path().join("linked_dir");
        fs::write(&original, "old").unwrap();
        symlink(&original, &link).unwrap();
        symlink(outside.path(), &dir_link).unwrap();

        let result = scan(ScanRequest {
            targets: vec![
                link.to_string_lossy().into_owned(),
                dir_link.join("original.txt").to_string_lossy().into_owned(),
            ],
            filters: crate::FilterSpec::default(),
            rules: vec![rule("old", "new")],
            encoding_overrides: Default::default(),
            default_encoding_override: None,
        })
        .unwrap();

        assert_eq!(result.summary.discovered, 0);
        assert_eq!(result.summary.skipped, 2);
        assert!(result.files.is_empty());
        assert_eq!(fs::read_to_string(original).unwrap(), "old");
    }
}
