// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::path::absolute;
use std::process::Command;

fn markdown_headings_and_links(markdown: &str) -> (Vec<String>, Vec<String>) {
    let mut headings = Vec::new();
    let mut links = Vec::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(title) = (1..=6).find_map(|level| {
            let prefix = "#".repeat(level) + " ";
            trimmed.strip_prefix(&prefix)
        }) {
            headings.push(title.to_owned());
        }
        let mut rest = line;
        while let Some(start) = rest.find("](") {
            let target_start = start + 2;
            let Some(end) = rest[target_start..].find(')') else {
                break;
            };
            links.push(rest[target_start..target_start + end].to_owned());
            rest = &rest[target_start + end + 1..];
        }
    }
    (headings, links)
}

fn heading_slug(title: &str) -> String {
    let mut result = String::new();
    let mut separator = false;
    for ch in title.chars().filter(|ch| *ch != '`' && *ch != '*') {
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            if separator && !result.is_empty() && !result.ends_with('-') {
                result.push('-');
            }
            separator = false;
            result.extend(ch.to_lowercase());
        } else if ch.is_whitespace() {
            separator = true;
        }
    }
    result
}

fn validate_local_markdown_links(root: &Path, document: &str, markdown: &str) -> Result<(), String> {
    let repository_root = root
        .canonicalize()
        .map_err(|error| format!("cannot resolve repository root: {error}"))?;
    let (_, links) = markdown_headings_and_links(markdown);
    for link in links {
        let (path, fragment) = link.split_once('#').unwrap_or((&link, ""));
        if path.starts_with("http:") || path.starts_with("https:") || path.starts_with("mailto:") {
            continue;
        }
        let source_dir = Path::new(document).parent().unwrap_or_else(|| Path::new("."));
        let target_rel = if path.is_empty() {
            PathBuf::from(document)
        } else {
            source_dir.join(path)
        };
        let target = root.join(target_rel);
        let target = target
            .canonicalize()
            .map_err(|error| format!("{document}: {link}: cannot resolve target: {error}"))?;
        if !target.starts_with(&repository_root) {
            return Err(format!("{document}: {link}: local target is outside repository"));
        }
        let contents = fs::read_to_string(&target)
            .map_err(|error| format!("{document}: {link}: cannot read {}: {error}", target.display()))?;
        if !fragment.is_empty() {
            let (target_headings, _) = markdown_headings_and_links(&contents);
            let slugs = target_headings
                .iter()
                .map(|heading| heading_slug(heading))
                .collect::<Vec<_>>();
            if !slugs.iter().any(|slug| slug == fragment) {
                return Err(format!("{document}: {link}: fragment does not match a target heading"));
            }
        }
    }
    Ok(())
}

#[test]
fn test_markdown_link_helper_handles_local_heading_slugs_and_fences() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(
        validate_local_markdown_links(
            root,
            "README.md",
            "[ok](doc/user_guide.md#provider-resource-ceilings)\n"
        )
        .is_ok()
    );
    assert!(
        validate_local_markdown_links(
            root,
            "README.md",
            "[bad](doc/local_file_system_adapter_design.zh_CN.md#metadata-contract)\n"
        )
        .is_err()
    );
    assert!(
        validate_local_markdown_links(
            root,
            "README.md",
            "[ok](doc/local_file_system_adapter_design.zh_CN.md#元数据契约)\n"
        )
        .is_ok()
    );
    let (headings, links) =
        markdown_headings_and_links("# 元数据契约\n\n### Metadata `Contract`!\n\n```md\n[ignored](missing.md)\n```\n");
    assert_eq!(heading_slug(&headings[0]), "元数据契约");
    assert_eq!(heading_slug(&headings[1]), "metadata-contract");
    assert_eq!(heading_slug("Local_resource ceiling"), "local_resource-ceiling");
    assert!(!links.iter().any(|link| link == "missing.md"));
}

#[test]
fn test_local_markdown_links_reject_existing_sibling_file() {
    let fixture = tempfile::tempdir().expect("temporary fixture");
    let root = fixture.path().join("repository");
    fs::create_dir(&root).expect("repository directory");
    fs::write(fixture.path().join("outside.md"), "# Outside\n").expect("existing sibling document");
    let error = validate_local_markdown_links(&root, "README.md", "[outside](../outside.md#outside)")
        .expect_err("existing sibling must not be a repository-local target");
    assert!(error.contains("outside repository"), "{error}");
    assert!(
        validate_local_markdown_links(
            &root,
            "README.md",
            "[guide](https://github.com/qubit-ltd/rs-fs/blob/main/doc/user_guide.md)",
        )
        .is_ok()
    );
}

#[test]
fn test_local_markdown_links_allow_canonical_in_repository_paths_and_validate_fragments() {
    let fixture = tempfile::tempdir().expect("temporary fixture");
    let root = fixture.path().join("repository");
    fs::create_dir_all(root.join("doc")).expect("repository documentation directory");
    fs::write(root.join("README.md"), "# Inside\n").expect("repository readme");

    assert!(validate_local_markdown_links(&root, "README.md", "[inside](doc/../README.md#inside)",).is_ok());
    assert!(validate_local_markdown_links(&root, "README.md", "[same](#inside)").is_ok());
    assert!(validate_local_markdown_links(&root, "README.md", "[missing](#absent)").is_err());
}

#[test]
fn test_published_local_markdown_links_resolve() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for document in [
        "README.md",
        "README.zh_CN.md",
        "doc/user_guide.md",
        "doc/user_guide.zh_CN.md",
        "doc/local_file_system_adapter_design.md",
        "doc/local_file_system_adapter_design.zh_CN.md",
    ] {
        let source = fs::read_to_string(root.join(document)).expect("published document should be readable");
        validate_local_markdown_links(root, document, &source).unwrap_or_else(|error| panic!("{error}"));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExampleProfile {
    Direct,
    DirectCleanup,
    Registry,
    Selection,
}

impl ExampleProfile {
    /// Returns whether this profile uses the isolated, non-registry dependency
    /// graph.
    fn is_direct(self) -> bool {
        matches!(self, Self::Direct | Self::DirectCleanup)
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "direct" => Some(Self::Direct),
            "direct-cleanup" => Some(Self::DirectCleanup),
            "registry" => Some(Self::Registry),
            "selection" => Some(Self::Selection),
            _ => None,
        }
    }
}

fn example_profiles(markdown: &str) -> Result<Vec<ExampleProfile>, String> {
    let mut pending = None;
    let mut result = Vec::new();
    for line in markdown.lines() {
        if let Some(value) = line
            .strip_prefix("<!-- fs-local-example: ")
            .and_then(|line| line.strip_suffix(" -->"))
        {
            pending = Some(value.to_owned());
        } else if line.trim() == "```rust" {
            let value = pending
                .take()
                .ok_or_else(|| "Rust fence has no profile marker".to_owned())?;
            result.push(ExampleProfile::parse(&value).ok_or_else(|| format!("unknown profile {value}"))?);
        } else if !line.trim().is_empty() {
            pending = None;
        }
    }
    Ok(result)
}

fn profile_dependencies(profile: ExampleProfile) -> Vec<&'static str> {
    match profile {
        ExampleProfile::Direct => vec!["qubit-fs", "qubit-fs-local", "tempfile"],
        ExampleProfile::DirectCleanup => vec!["qubit-fs", "qubit-fs-local", "tempfile"],
        ExampleProfile::Registry => vec!["qubit-fs", "qubit-fs-local", "qubit-fs-registry", "tempfile"],
        ExampleProfile::Selection => vec![
            "qubit-fs",
            "qubit-fs-local",
            "qubit-fs-registry",
            "qubit-spi",
            "tempfile",
        ],
    }
}

fn should_run_example(document: &str, _block_index: usize, profile: ExampleProfile) -> bool {
    match profile {
        ExampleProfile::Direct => {
            ["README.md", "README.zh_CN.md"].contains(&document)
                || ["doc/user_guide.md", "doc/user_guide.zh_CN.md"].contains(&document)
        }
        ExampleProfile::DirectCleanup => document == "doc/user_guide.md" || document == "doc/user_guide.zh_CN.md",
        ExampleProfile::Registry | ExampleProfile::Selection => {
            document == "doc/user_guide.md" || document == "doc/user_guide.zh_CN.md"
        }
    }
}

#[test]
fn test_cleanup_profile_is_explicit_and_runnable() {
    assert_eq!(
        ExampleProfile::parse("direct-cleanup"),
        Some(ExampleProfile::DirectCleanup)
    );
    for document in ["doc/user_guide.md", "doc/user_guide.zh_CN.md"] {
        assert!(should_run_example(document, 99, ExampleProfile::DirectCleanup));
    }
    assert_eq!(
        profile_dependencies(ExampleProfile::DirectCleanup),
        ["qubit-fs", "qubit-fs-local", "tempfile"]
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for document in ["doc/user_guide.md", "doc/user_guide.zh_CN.md"] {
        let source = fs::read_to_string(root.join(document)).unwrap();
        let blocks = profiled_rust_blocks(&source).unwrap();
        let cleanup = blocks
            .iter()
            .filter(|(profile, _)| *profile == ExampleProfile::DirectCleanup)
            .collect::<Vec<_>>();
        assert_eq!(cleanup.len(), 1, "{document}");
        assert!(cleanup[0].1.contains("tempfile::tempdir()"), "{document}");
        assert!(cleanup[0].1.contains("CleanupRequired"), "{document}");
        assert!(cleanup[0].1.contains("control.set_limits"), "{document}");
        assert!(should_run_example(document, 99, cleanup[0].0), "{document}");
    }
}

#[test]
fn test_published_rust_fences_are_visible_source() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for document in [
        "README.md",
        "README.zh_CN.md",
        "doc/user_guide.md",
        "doc/user_guide.zh_CN.md",
        "doc/local_file_system_adapter_design.md",
        "doc/local_file_system_adapter_design.zh_CN.md",
    ] {
        let source = fs::read_to_string(root.join(document)).expect("document should be readable");
        let mut in_rust_fence = false;
        for line in source.lines() {
            if line.trim() == "```rust" {
                in_rust_fence = true;
            } else if line.trim() == "```" {
                in_rust_fence = false;
            } else if in_rust_fence {
                assert!(
                    !line.starts_with("# "),
                    "{document} must compile the visible fence without hidden rustdoc lines"
                );
            }
        }
        assert!(!in_rust_fence, "{document} has a closed Rust fence");
    }
}

#[test]
fn test_runnable_example_selection_covers_guide_registry() {
    for document in ["doc/user_guide.md", "doc/user_guide.zh_CN.md"] {
        let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(document)).unwrap();
        let blocks = profiled_rust_blocks(&source).unwrap();
        for (block_index, (profile, _)) in blocks.iter().enumerate() {
            if matches!(profile, ExampleProfile::Registry | ExampleProfile::Selection) {
                assert!(
                    should_run_example(document, block_index, *profile),
                    "{document} {profile:?}"
                );
            }
        }
    }
    assert!(!should_run_example(
        "doc/local_file_system_adapter_design.md",
        0,
        ExampleProfile::Direct
    ));
    assert!(!should_run_example(
        "doc/local_file_system_adapter_design.md",
        0,
        ExampleProfile::Registry
    ));
}

fn manifest_dependency_names(manifest: &toml::Value) -> Vec<String> {
    let mut names = manifest["dependencies"]
        .as_table()
        .expect("generated dependencies table")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn dependency_requirement(manifest: &str, name: &str) -> String {
    let parsed: toml::Value = toml::from_str(manifest).unwrap();
    parsed["dependencies"][name]["version"].as_str().unwrap().to_owned()
}

fn validate_selection_install(command: &str, requirement: &str) -> Result<(), String> {
    let expected = format!("cargo add qubit-spi@{}", requirement.trim_start_matches('^'));
    if command.trim() == expected {
        Ok(())
    } else {
        Err(format!("expected {expected}"))
    }
}

fn profiled_rust_blocks(markdown: &str) -> Result<Vec<(ExampleProfile, String)>, String> {
    let mut result = Vec::new();
    let mut pending = None;
    let mut current: Option<String> = None;
    for line in markdown.lines() {
        if let Some(value) = line
            .strip_prefix("<!-- fs-local-example: ")
            .and_then(|line| line.strip_suffix(" -->"))
        {
            pending = Some(ExampleProfile::parse(value).ok_or_else(|| format!("unknown profile {value}"))?);
        } else if line.trim() == "```rust" {
            let profile = pending
                .take()
                .ok_or_else(|| "Rust fence has no profile marker".to_owned())?;
            current = Some(String::new());
            pending = Some(profile);
        } else if line.trim() == "```" {
            if let Some(block) = current.take() {
                result.push((
                    pending.take().ok_or_else(|| "Rust fence lost profile".to_owned())?,
                    block,
                ));
            }
        } else if let Some(block) = current.as_mut() {
            block.push_str(line.strip_prefix("# ").unwrap_or(line));
            block.push('\n');
        } else if !line.trim().is_empty() {
            pending = None;
        }
    }
    if current.is_some() {
        return Err("unterminated Rust fence".to_owned());
    }
    Ok(result)
}

fn marked_design_blocks(markdown: &str) -> Vec<(ExampleProfile, String)> {
    let mut result = Vec::new();
    let mut pending = None;
    let mut current: Option<(Option<ExampleProfile>, String)> = None;
    for line in markdown.lines() {
        if let Some(value) = line
            .strip_prefix("<!-- fs-local-example: ")
            .and_then(|line| line.strip_suffix(" -->"))
        {
            pending = Some(ExampleProfile::parse(value).unwrap_or_else(|| panic!("unknown profile {value}")));
        } else if line.trim() == "```rust" {
            current = Some((pending.take(), String::new()));
        } else if line.trim() == "```" {
            if let Some((Some(profile), block)) = current.take() {
                result.push((profile, block));
            } else {
                current = None;
            }
        } else if let Some((_, block)) = current.as_mut() {
            block.push_str(line.strip_prefix("# ").unwrap_or(line));
            block.push('\n');
        } else if !line.trim().is_empty() {
            pending = None;
        }
    }
    result
}

#[test]
fn test_example_profiles_require_known_adjacent_markers() {
    assert!(example_profiles("<!-- fs-local-example: direct -->\n```rust\nlet _ = 1;\n```").is_ok());
    assert!(example_profiles("```rust\nlet _ = 1;\n```").is_err());
    assert!(example_profiles("<!-- fs-local-example: mystery -->\n```rust\nlet _ = 1;\n```").is_err());
}

#[test]
fn test_all_published_rust_examples_have_supported_profiles() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for document in [
        "README.md",
        "README.zh_CN.md",
        "doc/user_guide.md",
        "doc/user_guide.zh_CN.md",
    ] {
        let source = fs::read_to_string(root.join(document)).unwrap();
        assert!(example_profiles(&source).is_ok(), "{document}");
        for (_, block) in profiled_rust_blocks(&source).unwrap() {
            assert!(
                block.trim_start().starts_with("fn main()"),
                "{document} examples must be complete main functions"
            );
            assert!(
                !block.lines().any(|line| line.starts_with("# ")),
                "{document} must not use hidden rustdoc lines"
            );
        }
    }
    for document in [
        "doc/local_file_system_adapter_design.md",
        "doc/local_file_system_adapter_design.zh_CN.md",
    ] {
        let source = fs::read_to_string(root.join(document)).unwrap();
        assert_eq!(
            source.matches("<!-- fs-local-example: direct -->").count(),
            1,
            "{document}"
        );
        assert!(!source.contains("<!-- fs-local-example: registry -->"), "{document}");
        assert!(!source.contains("<!-- fs-local-example: selection -->"), "{document}");
    }
}

#[test]
fn test_direct_profile_does_not_inject_registry_or_spi() {
    let deps = profile_dependencies(ExampleProfile::Direct);
    assert_eq!(deps, ["qubit-fs", "qubit-fs-local", "tempfile"]);
}

#[test]
fn test_selection_profile_requires_spi_install_command() {
    let manifest = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    let requirement = dependency_requirement(&manifest, "qubit-spi");
    assert!(validate_selection_install("cargo add qubit-spi@0.15", &requirement).is_ok());
    assert!(validate_selection_install("cargo add qubit-fs-local@0.11", &requirement).is_err());
    for document in ["doc/user_guide.md", "doc/user_guide.zh_CN.md"] {
        let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(document)).unwrap();
        let marker = source.rfind("<!-- fs-local-example: selection -->").unwrap();
        let preceding = &source[..marker];
        let command = preceding
            .lines()
            .rev()
            .find(|line| line.trim().starts_with("cargo add qubit-spi@"));
        assert!(
            command.is_some_and(|line| validate_selection_install(line, &requirement).is_ok()),
            "{document}"
        );
    }
}

fn toml_path(path: &Path) -> String {
    path.to_str()
        .expect("Cargo manifest path must be UTF-8")
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn candidate_lock_package(root: &Path, package: &str) -> serde_json::Value {
    let source = fs::read_to_string(root.join("Cargo.lock")).expect("read checked-in lockfile");
    let lock: toml::Value = toml::from_str(&source).expect("parse checked-in lockfile");
    let lock: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&lock).expect("serialize candidate lockfile"))
            .expect("parse candidate lockfile identity");
    lock["package"]
        .as_array()
        .expect("lockfile package list")
        .iter()
        .find(|entry| {
            entry["name"].as_str() == Some(package)
                && entry["source"]
                    .as_str()
                    .is_some_and(|source| source.starts_with("registry+"))
        })
        .cloned()
        .unwrap_or_else(|| panic!("Cargo.lock has no registry package {package}"))
}

fn copy_candidate_lockfile(root: &Path, workspace: &Path, manifest: &toml::Value) {
    fs::copy(root.join("Cargo.lock"), workspace.join("Cargo.lock")).expect("seed profile with candidate lockfile");
    let lock_path = workspace.join("Cargo.lock");
    let source = fs::read_to_string(&lock_path).expect("read seeded candidate lockfile");
    let mut lock: toml::Value = toml::from_str(&source).expect("parse seeded candidate lockfile");
    let dependencies = manifest["dependencies"]
        .as_table()
        .expect("profile dependency table")
        .keys()
        .map(|name| toml::Value::String(name.replace('_', "-")))
        .collect();
    let packages = lock["package"].as_array_mut().expect("lock package list");
    packages.push(toml::Value::Table(toml::map::Map::from_iter([
        ("name".into(), manifest["package"]["name"].clone()),
        ("version".into(), manifest["package"]["version"].clone()),
        ("dependencies".into(), toml::Value::Array(dependencies)),
    ])));
    packages.sort_by(|left, right| {
        left["name"]
            .as_str()
            .cmp(&right["name"].as_str())
            .then_with(|| left["version"].as_str().cmp(&right["version"].as_str()))
    });
    fs::write(lock_path, toml::to_string(&lock).expect("serialize profile lockfile"))
        .expect("write candidate lock with profile root edges");
}

fn candidate_lock_identities(root: &Path) -> HashSet<(String, String, Option<String>)> {
    let source = fs::read_to_string(root.join("Cargo.lock")).expect("read checked-in lockfile");
    let lock: toml::Value = toml::from_str(&source).expect("parse checked-in lockfile");
    lock["package"]
        .as_array()
        .expect("lockfile package list")
        .iter()
        .map(|package| {
            (
                package["name"].as_str().expect("locked package name").to_owned(),
                package["version"].as_str().expect("locked package version").to_owned(),
                package.get("source").and_then(toml::Value::as_str).map(str::to_owned),
            )
        })
        .collect()
}

fn validate_candidate_lock_graph(
    root: &Path,
    graph: &serde_json::Value,
    profile: ExampleProfile,
    io_candidate_root: Option<&Path>,
    spi_candidate_root: Option<&Path>,
) {
    let expected = candidate_lock_identities(root);
    let packages = graph["packages"].as_array().expect("metadata package list");
    let normalized_count = packages.len();
    for package in packages {
        let name = package["name"].as_str().expect("resolved package name");
        if name.starts_with("local-documentation-")
            || (name == "qubit-io" && io_candidate_root.is_some())
            || (name == "qubit-spi" && spi_candidate_root.is_some())
        {
            continue;
        }
        let identity = (
            package["name"].as_str().expect("resolved package name").to_owned(),
            package["version"]
                .as_str()
                .expect("resolved package version")
                .to_owned(),
            package
                .get("source")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
        );
        assert!(
            expected.contains(&identity),
            "{profile:?} normalized graph package identity {identity:?} is absent from candidate Cargo.lock"
        );
    }
    let seed_count = expected.len() + 1;
    eprintln!(
        "documentation lock {profile:?}: seed_packages={seed_count} normalized_packages={normalized_count} identities=verified"
    );
}

fn candidate_source_root(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable).map(|manifest| {
        PathBuf::from(manifest)
            .parent()
            .expect("candidate manifest has a parent")
            .to_path_buf()
    })
}

fn candidate_sha(repository: &Path) -> String {
    let output = Command::new("git")
        .args([
            "-C",
            repository.to_str().expect("UTF-8 candidate path"),
            "rev-parse",
            "HEAD",
        ])
        .output()
        .expect("read candidate source revision");
    assert!(
        output.status.success(),
        "could not read candidate SHA for {}: {}",
        repository.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("candidate SHA is UTF-8")
        .trim()
        .to_owned()
}

fn example_workspace_sentinels() -> [(&'static str, &'static [u8]); 4] {
    [
        (
            "target/local-fs-guide/reports/summary.csv",
            b"owned quick-start sentinel",
        ),
        (
            "target/local-fs-registry-guide/reports/summary.csv",
            b"owned registry sentinel",
        ),
        (
            "target/local-fs-selection-guide/tenant-a/reports/summary.csv",
            b"owned tenant-a sentinel",
        ),
        (
            "target/local-fs-selection-guide/tenant-b/reports/summary.csv",
            b"owned tenant-b sentinel",
        ),
    ]
}

fn assert_example_workspace_sentinels(workspace: &Path, temp_root: &Path) {
    for (relative, expected) in example_workspace_sentinels() {
        assert_eq!(
            fs::read(workspace.join(relative)).expect("pre-existing demo sentinel remains readable"),
            expected,
            "documentation example must leave owned path {relative} untouched"
        );
    }
    let remaining = fs::read_dir(temp_root)
        .expect("isolated temporary parent remains readable")
        .map(|entry| entry.expect("temporary parent entry").file_name())
        .collect::<Vec<_>>();
    assert_eq!(remaining, [std::ffi::OsStr::new("owned-sentinel")]);
    assert_eq!(
        fs::read(temp_root.join("owned-sentinel")).expect("temporary-parent sentinel remains readable"),
        b"temporary parent is caller-owned"
    );
}

fn dependency_package_id(graph: &serde_json::Value, consumer_id: &str, name: &str) -> Result<String, String> {
    graph["resolve"]["nodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|node| node["id"].as_str() == Some(consumer_id)))
        .and_then(|node| node["deps"].as_array())
        .and_then(|deps| {
            deps.iter().find(|dep| {
                dep["name"]
                    .as_str()
                    .is_some_and(|dep_name| dep_name.replace('_', "-") == name)
            })
        })
        .and_then(|dep| dep["pkg"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| format!("{consumer_id} has no {name} dependency edge"))
}

fn validate_candidate_local_files_edge(
    graph: &serde_json::Value,
    consumer_id: &str,
    candidate_manifest: &Path,
) -> Result<(), String> {
    let packages = graph["packages"].as_array().ok_or("metadata packages missing")?;
    let package_id = dependency_package_id(graph, consumer_id, "qubit-local-files")?;
    let package = packages
        .iter()
        .find(|package| package["id"].as_str() == Some(package_id.as_str()))
        .ok_or_else(|| format!("package for edge {package_id} missing"))?;
    let actual_manifest = PathBuf::from(
        package["manifest_path"]
            .as_str()
            .ok_or("package manifest path missing")?,
    )
    .canonicalize()
    .map_err(|error| format!("cannot resolve dependency manifest: {error}"))?;
    let expected_manifest = candidate_manifest
        .canonicalize()
        .map_err(|error| format!("cannot resolve candidate manifest: {error}"))?;
    if actual_manifest != expected_manifest {
        return Err(format!(
            "dependency resolved to {} instead of {}",
            actual_manifest.display(),
            expected_manifest.display()
        ));
    }
    let manifest_source =
        fs::read_to_string(&expected_manifest).map_err(|error| format!("cannot read candidate manifest: {error}"))?;
    let manifest: toml::Value =
        toml::from_str(&manifest_source).map_err(|error| format!("cannot parse candidate manifest: {error}"))?;
    let expected_version = manifest["package"]["version"]
        .as_str()
        .ok_or("candidate package version missing")?;
    if package["version"].as_str() != Some(expected_version) {
        return Err(format!(
            "candidate version is {}, expected {expected_version}",
            package["version"]
        ));
    }
    if !package["source"].is_null() {
        return Err(format!(
            "candidate source must be a path package, got {}",
            package["source"]
        ));
    }
    Ok(())
}

#[test]
fn test_candidate_local_files_identity_requires_candidate_path_version_and_source() {
    let fixture = tempfile::tempdir().expect("candidate identity fixture");
    let candidate_root = fixture.path().join("rs-local-files");
    fs::create_dir(&candidate_root).expect("candidate root");
    let manifest = candidate_root.join("Cargo.toml");
    fs::write(&manifest, "[package]\nname='qubit-local-files'\nversion='0.6.1'\n").unwrap();
    let graph = serde_json::json!({
        "packages": [{"id":"path+file:///candidate/rs-local-files#qubit-local-files@0.6.1", "name":"qubit-local-files", "version":"0.6.1", "manifest_path":manifest.to_str().unwrap(), "source":null}],
        "resolve": {"nodes": [{"id":"consumer 1.0.0", "deps":[{"name":"qubit-local-files", "pkg":"path+file:///candidate/rs-local-files#qubit-local-files@0.6.1"}]}]}
    });
    assert!(validate_candidate_local_files_edge(&graph, "consumer 1.0.0", &manifest).is_ok());

    let registry_graph = serde_json::json!({
        "packages": [{"id":"registry+https://github.com/rust-lang/crates.io-index#qubit-local-files@0.5.3", "name":"qubit-local-files", "version":"0.5.3", "manifest_path":manifest.to_str().unwrap(), "source":"registry+https://github.com/rust-lang/crates.io-index"}],
        "resolve": {"nodes": [{"id":"consumer 1.0.0", "deps":[{"name":"qubit-local-files", "pkg":"registry+https://github.com/rust-lang/crates.io-index#qubit-local-files@0.5.3"}]}]}
    });
    let version_error = validate_candidate_local_files_edge(&registry_graph, "consumer 1.0.0", &manifest)
        .expect_err("old registry version must be rejected");
    assert!(
        version_error.contains("0.5.3") && version_error.contains("expected 0.6.1"),
        "{version_error}"
    );

    let registry_source_graph = serde_json::json!({
        "packages": [{"id":"registry+https://github.com/rust-lang/crates.io-index#qubit-local-files@0.6.1", "name":"qubit-local-files", "version":"0.6.1", "manifest_path":manifest.to_str().unwrap(), "source":"registry+https://github.com/rust-lang/crates.io-index"}],
        "resolve": {"nodes": [{"id":"consumer 1.0.0", "deps":[{"name":"qubit-local-files", "pkg":"registry+https://github.com/rust-lang/crates.io-index#qubit-local-files@0.6.1"}]}]}
    });
    let source_error = validate_candidate_local_files_edge(&registry_source_graph, "consumer 1.0.0", &manifest)
        .expect_err("registry source must be rejected");
    assert!(
        source_error.contains("candidate source must be a path package"),
        "{source_error}"
    );
}

#[test]
fn test_readme_and_user_guide_examples_compile() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(root.join("Cargo.toml")).expect("read manifest");
    let package: toml::Value = toml::from_str(&source).expect("parse manifest");
    let filesystem = dependency_spec(root, &package["dependencies"]["qubit-fs"]);
    let registry = dependency_spec(root, &package["dependencies"]["qubit-fs-registry"]);
    let registry_candidate_root = resolve_dependency_path(
        root,
        Path::new(
            package["dependencies"]["qubit-fs-registry"]["path"]
                .as_str()
                .expect("registry path dependency"),
        ),
    );
    let tempfile_requirement = package["dev-dependencies"]["tempfile"]
        .as_str()
        .expect("tempfile development dependency requirement");
    let sibling_root = root.parent().expect("candidate checkout has a parent");
    let candidate_manifest = std::env::var_os("QUBIT_LOCAL_FILES_CANDIDATE_MANIFEST")
        .map(PathBuf::from)
        .unwrap_or_else(|| sibling_root.join("rs-local-files/Cargo.toml"));
    let candidate_root = candidate_manifest
        .parent()
        .expect("candidate manifest parent")
        .to_path_buf();
    // IO and SPI are candidates only when their manifests are explicitly
    // selected; otherwise keep the versions from the checked-in lockfile.
    let io_candidate_root = candidate_source_root("QUBIT_IO_CANDIDATE_MANIFEST");
    let spi_candidate_root = candidate_source_root("QUBIT_SPI_CANDIDATE_MANIFEST");
    let spi = if spi_candidate_root.is_some() {
        dependency_spec(root, &package["dependencies"]["qubit-spi"])
    } else {
        format!(
            "{{ version = \"{}\" }}",
            package["dependencies"]["qubit-spi"]["version"].as_str().unwrap()
        )
    };
    let documents = [
        "README.md",
        "README.zh_CN.md",
        "doc/user_guide.md",
        "doc/user_guide.zh_CN.md",
        "doc/local_file_system_adapter_design.md",
        "doc/local_file_system_adapter_design.zh_CN.md",
    ];
    let mut examples: Vec<(usize, usize, &str, ExampleProfile, String)> = Vec::new();
    for (document_index, document) in documents.iter().enumerate() {
        let source = fs::read_to_string(root.join(document)).expect("document should be readable");
        let blocks = if document.starts_with("doc/local_file_system_adapter_design") {
            // Design documents contain API sketches; compile only explicitly
            // marked complete examples.
            marked_design_blocks(&source)
        } else {
            profiled_rust_blocks(&source).expect("published Rust fences require a supported adjacent profile")
        };
        assert!(!blocks.is_empty(), "{document} must have Rust examples");
        for (block_index, (profile, block)) in blocks.into_iter().enumerate() {
            examples.push((document_index, block_index, document, profile, block));
        }
    }
    for profile in [
        ExampleProfile::Direct,
        ExampleProfile::DirectCleanup,
        ExampleProfile::Registry,
        ExampleProfile::Selection,
    ] {
        let mut patches = Vec::new();
        let mut candidate_sources = vec![
            ("qubit-fs", sibling_root.join("rs-fs")),
            ("qubit-local-files", candidate_root.clone()),
        ];
        if !profile.is_direct() {
            candidate_sources.push(("qubit-fs-registry", registry_candidate_root.clone()));
        }
        if let Some(path) = &io_candidate_root {
            candidate_sources.push(("qubit-io", path.clone()));
        }
        if !profile.is_direct()
            && let Some(path) = &spi_candidate_root
        {
            candidate_sources.push(("qubit-spi", path.clone()));
        }
        for (package, path) in candidate_sources {
            patches.push(format!("{package} = {{ path = \"{}\" }}", toml_path(&path)));
        }
        let workspace = tempfile::tempdir().expect("isolated profile example crate");
        for (relative, contents) in example_workspace_sentinels() {
            let path = workspace.path().join(relative);
            fs::create_dir_all(path.parent().expect("sentinel path parent")).expect("same-name sentinel parent");
            fs::write(path, contents).expect("same-name caller-owned sentinel");
        }
        let temporary_root = workspace.path().join("temporary-products");
        fs::create_dir(&temporary_root).expect("isolated temporary parent");
        fs::write(
            temporary_root.join("owned-sentinel"),
            b"temporary parent is caller-owned",
        )
        .expect("caller-owned temporary-parent sentinel");
        let bin = workspace.path().join("src/bin");
        fs::create_dir_all(&bin).expect("bin directory");
        for (document_index, block_index, _, example_profile, block) in &examples {
            if *example_profile != profile {
                continue;
            }
            let code = if block.trim_start().starts_with("fn main()") {
                format!("{block}\n")
            } else {
                format!("fn main() -> Result<(), Box<dyn std::error::Error>> {{\n{block}\n}}\n")
            };
            fs::write(bin.join(format!("doc_{document_index}_{block_index}.rs")), code)
                .expect("example source should be written");
        }
        let mut manifest = format!(
            "[package]\nname = \"local-documentation-{}\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\nqubit-fs = {filesystem}\nqubit-fs-local = {{ version = \"{}\", path = \"{}\"{} }}\n",
            match profile {
                ExampleProfile::Direct => "direct",
                ExampleProfile::DirectCleanup => "direct-cleanup",
                ExampleProfile::Registry => "registry",
                ExampleProfile::Selection => "selection",
            },
            package["package"]["version"].as_str().expect("local version"),
            toml_path(root),
            if profile.is_direct() {
                String::new()
            } else {
                ", features = [\"registry\"]".to_owned()
            },
        );
        if !profile.is_direct() {
            manifest.push_str(&format!("qubit-fs-registry = {registry}\n"));
        }
        if profile == ExampleProfile::Selection {
            manifest.push_str(&format!("qubit-spi = {spi}\n"));
        }
        manifest.push_str(&format!("tempfile = \"{tempfile_requirement}\"\n"));
        if !patches.is_empty() {
            manifest.push_str("\n[patch.crates-io]\n");
            manifest.push_str(&patches.join("\n"));
            manifest.push('\n');
        }
        fs::write(workspace.path().join("Cargo.toml"), &manifest).expect("manifest should be written");
        let expected = profile_dependencies(profile);
        let parsed_manifest: toml::Value = toml::from_str(&manifest).expect("generated manifest is valid TOML");
        let mut expected_dependencies = expected.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        expected_dependencies.sort();
        assert_eq!(
            manifest_dependency_names(&parsed_manifest),
            expected_dependencies,
            "direct dependencies for {profile:?}"
        );

        copy_candidate_lockfile(root, workspace.path(), &parsed_manifest);
        let normalized = Command::new(env!("CARGO"))
            .args(["metadata", "--format-version", "1"])
            .current_dir(workspace.path())
            .output()
            .expect("normalize profile lock using Cargo's configured network policy");
        assert!(
            normalized.status.success(),
            "{profile:?} profile lock normalization failed while obtaining candidate-locked packages: {}",
            String::from_utf8_lossy(&normalized.stderr)
        );
        let normalized_graph: serde_json::Value =
            serde_json::from_slice(&normalized.stdout).expect("parse normalized dependency graph");
        validate_candidate_lock_graph(
            root,
            &normalized_graph,
            profile,
            io_candidate_root.as_deref(),
            spi_candidate_root.as_deref(),
        );
        let metadata = Command::new(env!("CARGO"))
            .args(["metadata", "--locked", "--format-version", "1"])
            .current_dir(workspace.path())
            .output()
            .expect("resolve locked example dependency graph");
        assert!(
            metadata.status.success(),
            "{profile:?} profile locked metadata failed: {}",
            String::from_utf8_lossy(&metadata.stderr)
        );
        let graph: serde_json::Value = serde_json::from_slice(&metadata.stdout).expect("parse dependency graph");
        let resolve = &graph["resolve"]["nodes"];
        {
            let consumer_id = graph["packages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|package| {
                    package["name"]
                        == format!(
                            "local-documentation-{}",
                            match profile {
                                ExampleProfile::Direct => "direct",
                                ExampleProfile::DirectCleanup => "direct-cleanup",
                                ExampleProfile::Registry => "registry",
                                ExampleProfile::Selection => "selection",
                            }
                        )
                })
                .unwrap()["id"]
                .as_str()
                .unwrap();
            let local_id = dependency_package_id(&graph, consumer_id, "qubit-fs-local").unwrap();
            validate_candidate_local_files_edge(&graph, &local_id, &candidate_manifest)
                .unwrap_or_else(|error| panic!("candidate identity for {profile:?}: {error}"));
        }
        let mut expected_graph = expected.clone();
        expected_graph.extend(["qubit-fs-local", "qubit-local-files", "qubit-io"]);
        if !profile.is_direct() {
            expected_graph.extend(["qubit-fs-registry", "qubit-spi"]);
        }
        expected_graph.sort_unstable();
        expected_graph.dedup();
        for name in expected_graph {
            assert_eq!(
                graph["packages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|p| p["name"].as_str() == Some(name))
                    .count(),
                1,
                "unique package identity for {name} in {profile:?}"
            );
        }
        for (name, expected_path) in [
            ("qubit-fs", sibling_root.join("rs-fs/Cargo.toml")),
            ("qubit-fs-local", root.join("Cargo.toml")),
            ("qubit-local-files", candidate_manifest.clone()),
        ] {
            let resolved = graph["packages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == name)
                .unwrap();
            assert_eq!(resolved["source"], serde_json::Value::Null, "{name} source");
            assert_eq!(
                PathBuf::from(resolved["manifest_path"].as_str().unwrap())
                    .canonicalize()
                    .unwrap(),
                expected_path.canonicalize().unwrap(),
                "{name} candidate manifest"
            );
        }
        if !profile.is_direct() {
            let registry_manifest = registry_candidate_root.join("Cargo.toml");
            let registry = graph["packages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == "qubit-fs-registry")
                .unwrap();
            assert_eq!(registry["source"], serde_json::Value::Null, "registry source");
            assert_eq!(
                PathBuf::from(registry["manifest_path"].as_str().unwrap())
                    .canonicalize()
                    .unwrap(),
                registry_manifest.canonicalize().unwrap(),
                "registry candidate manifest"
            );
            let registry_node = resolve
                .as_array()
                .unwrap()
                .iter()
                .find(|node| node["id"] == registry["id"])
                .unwrap();
            let features = registry_node["features"].as_array().unwrap();
            assert!(
                features.iter().any(|feature| feature == "inventory"),
                "Registry profile must enable the candidate inventory feature"
            );
            assert!(
                !features.iter().any(|feature| feature == "async"),
                "synchronous Registry examples must not enable async"
            );
            let spi_id = graph["packages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == "qubit-spi")
                .unwrap()["id"]
                .as_str()
                .unwrap();
            let spi_node = resolve
                .as_array()
                .unwrap()
                .iter()
                .find(|node| node["id"].as_str() == Some(spi_id))
                .unwrap();
            assert!(
                spi_node["features"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|feature| feature == "inventory"),
                "Registry profile must enable candidate SPI inventory"
            );
        }
        for (name, candidate_root, locked_version) in [
            (
                "qubit-io",
                io_candidate_root.as_ref(),
                candidate_lock_package(root, "qubit-io"),
            ),
            (
                "qubit-spi",
                spi_candidate_root.as_ref(),
                candidate_lock_package(root, "qubit-spi"),
            ),
        ] {
            if name == "qubit-spi" && profile.is_direct() {
                continue;
            }
            let resolved = graph["packages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["name"] == name)
                .unwrap();
            if let Some(candidate_root) = candidate_root {
                assert_eq!(resolved["source"], serde_json::Value::Null, "{name} candidate source");
                assert_eq!(
                    PathBuf::from(resolved["manifest_path"].as_str().unwrap())
                        .canonicalize()
                        .unwrap(),
                    candidate_root.join("Cargo.toml").canonicalize().unwrap(),
                    "{name} candidate manifest"
                );
            } else {
                assert!(
                    resolved["source"].as_str().unwrap().starts_with("registry+"),
                    "{name} registry source"
                );
                assert_eq!(
                    resolved["version"], locked_version["version"],
                    "{name} candidate lock identity version"
                );
                assert_eq!(
                    resolved["source"], locked_version["source"],
                    "{name} candidate lock identity source"
                );
            }
        }
        let package_id = graph["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|package| {
                package["name"]
                    == format!(
                        "local-documentation-{}",
                        match profile {
                            ExampleProfile::Direct => "direct",
                            ExampleProfile::DirectCleanup => "direct-cleanup",
                            ExampleProfile::Registry => "registry",
                            ExampleProfile::Selection => "selection",
                        }
                    )
            })
            .unwrap()["id"]
            .as_str()
            .unwrap();
        let root_node = resolve
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"].as_str() == Some(package_id))
            .unwrap();
        let mut resolved_direct_dependencies = root_node["deps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|dependency| dependency["name"].as_str().unwrap().replace('_', "-"))
            .collect::<Vec<_>>();
        resolved_direct_dependencies.sort();
        assert_eq!(
            resolved_direct_dependencies, expected_dependencies,
            "resolved direct dependencies for {profile:?}"
        );
        if profile.is_direct() {
            for forbidden in ["qubit-fs-registry", "qubit-spi"] {
                assert!(
                    !graph["packages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|package| package["name"] == forbidden),
                    "{forbidden} package must be absent from direct metadata graph"
                );
                assert!(
                    !resolved_direct_dependencies.iter().any(|name| name == forbidden),
                    "{forbidden} must not be a direct dependency in direct graph"
                );
            }
        }
        let local_id = graph["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|package| package["name"] == "qubit-fs-local")
            .unwrap()["id"]
            .as_str()
            .unwrap();
        let local_node = resolve
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"].as_str() == Some(local_id))
            .unwrap();
        let local_features = local_node["features"].as_array().unwrap();
        assert_eq!(
            local_features
                .iter()
                .any(|feature| feature.as_str() == Some("registry")),
            !profile.is_direct(),
            "local feature isolation for {profile:?}"
        );
        let mut source_revisions = vec![
            ("qubit-fs-local", root.to_path_buf()),
            ("qubit-fs", sibling_root.join("rs-fs")),
            ("qubit-local-files", candidate_root.clone()),
        ];
        if !profile.is_direct() {
            source_revisions.push(("qubit-fs-registry", registry_candidate_root.clone()));
        }
        if let Some(path) = &io_candidate_root {
            source_revisions.push(("qubit-io", path.clone()));
        }
        if let Some(path) = &spi_candidate_root {
            source_revisions.push(("qubit-spi", path.clone()));
        }
        let revisions = source_revisions
            .into_iter()
            .map(|(name, path)| format!("{name}={}", candidate_sha(&path)))
            .collect::<Vec<_>>()
            .join(",");
        let identities = graph["packages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| {
                [
                    "qubit-fs-local",
                    "qubit-fs",
                    "qubit-local-files",
                    "qubit-fs-registry",
                    "qubit-io",
                    "qubit-spi",
                ]
                .contains(&entry["name"].as_str().unwrap())
            })
            .map(|entry| {
                let id = entry["id"].as_str().unwrap();
                let node = resolve
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|node| node["id"].as_str() == Some(id))
                    .unwrap();
                let source = entry["source"].as_str().map_or_else(
                    || format!("path:{}", entry["manifest_path"].as_str().unwrap()),
                    str::to_owned,
                );
                format!(
                    "{}@{} source={} features={}",
                    entry["name"], entry["version"], source, node["features"]
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        eprintln!("documentation graph {profile:?}: candidates=[{revisions}] identities=[{identities}]");
        let status = Command::new(env!("CARGO"))
            .args(["check", "--locked", "--quiet", "--bins"])
            .current_dir(workspace.path())
            .status()
            .expect("compile document examples");
        assert!(status.success(), "{profile:?} document examples must compile");
        for (document_index, block_index, document, example_profile, _) in &examples {
            if *example_profile != profile || !should_run_example(document, *block_index, profile) {
                continue;
            }
            let binary = format!("doc_{document_index}_{block_index}");
            let status = Command::new(env!("CARGO"))
                .args(["run", "--locked", "--quiet", "--bin", &binary])
                .current_dir(workspace.path())
                .env("TMPDIR", &temporary_root)
                .env("TEMP", &temporary_root)
                .env("TMP", &temporary_root)
                .status()
                .expect("run selected document example");
            assert!(
                status.success(),
                "{document} example {block_index} for {profile:?} must run"
            );
            assert_example_workspace_sentinels(workspace.path(), &temporary_root);
        }
        if profile == ExampleProfile::Direct {
            let (_, _, _, _, readme_example) = examples
                .iter()
                .find(|(_, block_index, document, example_profile, _)| {
                    *document == "README.md" && *block_index == 0 && *example_profile == profile
                })
                .expect("English README rooted example");
            let source = if readme_example.trim_start().starts_with("fn main()") {
                format!("{readme_example}\n")
            } else {
                format!("fn main() -> Result<(), Box<dyn std::error::Error>> {{\n{readme_example}\n}}\n")
            };
            let injected = source.replace(
                "drop(file_system);\nroot.close()?;",
                "return Err(\"injected owned-example failure\".into());",
            );
            assert_ne!(source, injected, "failure probe must run before explicit cleanup");
            fs::write(bin.join("doc_ownership_failure.rs"), injected).expect("failure probe source");
            let compiled = Command::new(env!("CARGO"))
                .args(["check", "--locked", "--quiet", "--bin", "doc_ownership_failure"])
                .current_dir(workspace.path())
                .status()
                .expect("compile the failure-path ownership probe");
            assert!(compiled.success(), "ownership failure probe must compile");
            let failed = Command::new(env!("CARGO"))
                .args(["run", "--locked", "--quiet", "--bin", "doc_ownership_failure"])
                .current_dir(workspace.path())
                .env("TMPDIR", &temporary_root)
                .env("TEMP", &temporary_root)
                .env("TMP", &temporary_root)
                .output()
                .expect("run the injected failure-path ownership probe");
            assert!(!failed.status.success(), "injected example failure must be observed");
            assert!(
                String::from_utf8_lossy(&failed.stderr).contains("injected owned-example failure"),
                "failure probe must reach the injected error: {}",
                String::from_utf8_lossy(&failed.stderr)
            );
            assert_example_workspace_sentinels(workspace.path(), &temporary_root);
        }
    }
    {
        let metadata = Command::new(env!("CARGO"))
            .args(["metadata", "--locked", "--all-features", "--format-version", "1"])
            .current_dir(root)
            .output()
            .expect("resolve outer documentation test consumer graph");
        assert!(
            metadata.status.success(),
            "{}",
            String::from_utf8_lossy(&metadata.stderr)
        );
        let graph: serde_json::Value = serde_json::from_slice(&metadata.stdout).expect("parse outer dependency graph");
        let fs_local_id = graph["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|package| package["name"] == "qubit-fs-local")
            .unwrap()["id"]
            .as_str()
            .unwrap();
        validate_candidate_local_files_edge(&graph, fs_local_id, &candidate_manifest)
            .unwrap_or_else(|error| panic!("outer candidate identity: {error}"));
    }
}

/// Renders a dependency from its declaration or sibling package version while
/// retaining the sibling's path identity when available.
fn dependency_spec(root: &Path, value: &toml::Value) -> String {
    let mut table = value.as_table().expect("versioned dependency table").clone();
    if table.get("version").and_then(toml::Value::as_str).is_none() {
        let declared_path = table
            .get("path")
            .and_then(toml::Value::as_str)
            .expect("dependency requires a path or version");
        let sibling = resolve_dependency_path(root, Path::new(declared_path));
        let source = fs::read_to_string(sibling.join("Cargo.toml"))
            .expect("path-only dependency requires an available sibling manifest");
        let manifest: toml::Value = toml::from_str(&source).expect("parse sibling manifest");
        let version = manifest["package"]["version"]
            .as_str()
            .expect("sibling package version");
        table.insert("version".into(), toml::Value::String(version.to_owned()));
    }
    table.remove("optional");
    if let Some(path) = table.remove("path") {
        if !root.join("Cargo.toml").is_file() {
            return toml::Value::Table(table).to_string();
        }
        let declared_path = Path::new(path.as_str().expect("dependency path"));
        let path = resolve_dependency_path(root, declared_path);
        if path.join("Cargo.toml").is_file() {
            let path = absolute(path).expect("dependency path must be absolute");
            table.insert(
                "path".into(),
                toml::Value::String(path.to_str().expect("UTF-8 path").to_owned()),
            );
        }
    }
    toml::Value::Table(table).to_string()
}

/// Path-only development dependencies inherit the sibling package release.
#[test]
fn test_dependency_spec_resolves_path_only_sibling_version() {
    let workspace = tempfile::tempdir().expect("isolated path dependency fixture");
    let root = workspace.path().join("consumer");
    let sibling = workspace.path().join("path-only-fixture");
    fs::create_dir_all(&root).expect("consumer directory");
    fs::create_dir_all(&sibling).expect("sibling directory");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = 'consumer'\nversion = '0.1.0'\n",
    )
    .expect("consumer manifest");
    fs::write(
        sibling.join("Cargo.toml"),
        "[package]\nname = 'qubit-fs'\nversion = '0.2.0'\n",
    )
    .expect("sibling manifest");
    let input: toml::Value =
        toml::from_str("dependency = { path = '../path-only-fixture' }").expect("path-only dependency");
    let spec = dependency_spec(&root, &input["dependency"]);
    let rendered: toml::Value = toml::from_str(&format!("dependency = {spec}")).expect("parse dependency");

    assert_eq!(rendered["dependency"]["version"].as_str(), Some("0.2.0"));
    let resolved = Path::new(rendered["dependency"]["path"].as_str().expect("resolved path"));
    assert!(resolved.join("Cargo.toml").is_file());
}

/// Cargo must see the same symlink spelling in direct and transitive
/// dependencies.
#[cfg(unix)]
#[test]
fn test_dependency_spec_preserves_sibling_symlink_identity() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().expect("isolated sibling fixture");
    let root = workspace.path().join("consumer");
    let target = workspace.path().join("source");
    let alias = root.join("linked-dependency");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&target).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = 'consumer'\nversion = '0.1.0'\n",
    )
    .unwrap();
    fs::write(
        target.join("Cargo.toml"),
        "[package]\nname = 'dependency'\nversion = '0.1.0'\n",
    )
    .unwrap();
    symlink(&target, &alias).unwrap();
    let input: toml::Value = toml::from_str("dependency = { version = '0.1', path = 'linked-dependency' }").unwrap();
    let spec = dependency_spec(&root, &input["dependency"]);
    let output: toml::Value = toml::from_str(&format!("dependency = {spec}")).unwrap();
    assert_eq!(output["dependency"]["path"].as_str(), alias.to_str());
    assert_ne!(alias, alias.canonicalize().unwrap());
}

/// Resolves a dependency against the isolated sibling view when Cargo has
/// temporarily rewritten its manifest path to an absolute checkout path.
fn resolve_dependency_path(root: &Path, declared_path: &Path) -> PathBuf {
    let Some(sibling_root) = std::env::var_os("QUBIT_FS_SIBLING_ROOT") else {
        return root.join(declared_path);
    };
    let sibling_root = PathBuf::from(sibling_root);
    let direct = sibling_root.join(
        declared_path
            .file_name()
            .expect("dependency path must name a sibling crate"),
    );
    if direct.join("Cargo.toml").is_file() {
        return direct;
    }
    let package = fs::read_to_string(declared_path.join("Cargo.toml"))
        .ok()
        .and_then(|source| toml::from_str::<toml::Value>(&source).ok())
        .and_then(|value| value["package"]["name"].as_str().map(str::to_owned));
    if let Some(package) = package
        && let Some(suffix) = package.strip_prefix("qubit-")
    {
        let mapped = sibling_root.join(format!("rs-{suffix}"));
        if mapped.join("Cargo.toml").is_file() {
            return mapped;
        }
    }
    root.join(declared_path)
}

/// A versioned dependency remains usable when its checkout is unavailable.
#[test]
fn test_versioned_documentation_dependency_without_sibling() {
    let input: toml::Value =
        toml::from_str("dependency = { version = '0.7', path = '../missing' }").expect("synthetic dependency");
    let spec = dependency_spec(Path::new("/nonexistent/local-documentation"), &input["dependency"]);
    let parsed: toml::Value = toml::from_str(&format!("dependency = {spec}")).expect("valid generated dependency");

    assert_eq!(parsed["dependency"]["version"].as_str(), Some("0.7"));
    assert!(parsed["dependency"].get("path").is_none());
}

/// A path-only dependency must not invent a publishable requirement.
#[test]
#[should_panic(expected = "path-only dependency requires an available sibling manifest")]
fn test_path_only_documentation_dependency_without_sibling_is_rejected() {
    let input: toml::Value = toml::from_str("dependency = { path = '../missing' }").expect("synthetic dependency");
    let _ = dependency_spec(Path::new("/nonexistent/local-documentation"), &input["dependency"]);
}

#[test]
fn test_current_documentation_versions_and_signatures_follow_manifest() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(root.join("Cargo.toml")).expect("read manifest");
    let manifest: toml::Value = toml::from_str(&source).expect("parse manifest");
    let version = manifest["package"]["version"]
        .as_str()
        .expect("package version")
        .to_owned();
    let mut version_parts = version.split('.');
    let major = version_parts.next().expect("package major version");
    let minor = version_parts.next().expect("package minor version");
    let version_marker = format!("`{major}.{minor}");
    for document in [
        "README.md",
        "README.zh_CN.md",
        "doc/user_guide.md",
        "doc/user_guide.zh_CN.md",
    ] {
        let text = fs::read_to_string(root.join(document)).expect("document should be readable");
        assert!(
            text.contains(&version_marker),
            "{document} must identify the manifest's current major/minor version"
        );
        let stale_local_versions = [
            "qubit-fs-local@0.1.",
            "qubit-fs-local@0.2",
            "qubit-fs-local@0.3",
            "qubit-fs-local 0.1.",
            "qubit-fs-local 0.2",
            "qubit-fs-local 0.3",
            "qubit-fs-local = \"0.1",
            "qubit-fs-local = \"0.2",
            "qubit-fs-local = \"0.3",
            "`qubit-fs-local` = \"0.1",
            "`qubit-fs-local` = \"0.2",
            "`qubit-fs-local` = \"0.3",
            "`qubit-fs-local` 0.1.",
            "`qubit-fs-local` 0.2",
            "`qubit-fs-local` 0.3",
        ];
        assert!(
            stale_local_versions.iter().all(|token| !text.contains(token)),
            "{document} must not describe an obsolete API version"
        );
    }
    let core_version = manifest["dependencies"]["qubit-fs"]["version"]
        .as_str()
        .expect("core dependency version")
        .trim_start_matches('^');
    let local_version = manifest["package"]["version"]
        .as_str()
        .expect("local package version")
        .split('.')
        .take(2)
        .collect::<Vec<_>>()
        .join(".");
    let registry_version = manifest["dependencies"]["qubit-fs-registry"]["version"]
        .as_str()
        .expect("registry dependency version")
        .trim_start_matches('^');
    for document in [
        "README.md",
        "README.zh_CN.md",
        "doc/user_guide.md",
        "doc/user_guide.zh_CN.md",
    ] {
        let text = fs::read_to_string(root.join(document)).expect("installation docs should be readable");
        assert!(
            text.contains(&format!(
                "cargo add qubit-fs@{core_version} qubit-fs-local@{local_version}"
            )),
            "{document} core and adapter install command must use matching candidate versions"
        );
        assert!(
            text.contains(&format!("cargo add qubit-fs-local@{local_version} --features registry")),
            "{document} registry command must use the current adapter version"
        );
        assert!(
            text.contains(&format!("cargo add qubit-fs-registry@{registry_version}")),
            "{document} must declare the current registry requirement"
        );
        assert!(
            text.contains("candidate") || text.contains("候选"),
            "{document} must distinguish candidate validation from a published install"
        );
    }
    for document in ["README.md", "README.zh_CN.md"] {
        let text = fs::read_to_string(root.join(document)).expect("README should be readable");
        assert!(
            text.contains("rooted_with_id(")
                && text.contains("LocalResourcePolicy")
                && text.contains("LocalResourcePolicy::standard()")
                && text.contains("bounded(list, copy, delete)")
                && text.contains("rooted_with_id(id, root, policy)"),
            "{document} must explain the three-argument rooted_with_id API"
        );
        assert!(
            !text.contains("rooted_with_id(id, root)`"),
            "{document} must not retain the old two-argument rooted_with_id signature"
        );
    }
    let native_dependency = &manifest["dependencies"]["qubit-local-files"];
    let native_version = native_dependency
        .as_str()
        .or_else(|| native_dependency.get("version").and_then(toml::Value::as_str))
        .expect("native dependency version");
    let native_version = native_version.strip_prefix('^').unwrap_or(native_version);
    let marker = format!("`qubit-local-files` {native_version}");
    for document in [
        "README.md",
        "README.zh_CN.md",
        "doc/user_guide.md",
        "doc/user_guide.zh_CN.md",
        "doc/local_file_system_adapter_design.md",
        "doc/local_file_system_adapter_design.zh_CN.md",
    ] {
        let text = fs::read_to_string(root.join(document)).expect("document should be readable");
        assert!(text.contains(&marker), "{document} must name current native version");
        assert!(
            !text.contains("core 0.8") && !text.contains("核心 0.8") && !text.contains("Version 0.8"),
            "{document} retains obsolete version"
        );
    }
}
