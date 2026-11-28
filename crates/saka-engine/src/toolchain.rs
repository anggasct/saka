use std::collections::BTreeMap;

use saka_core::vocab::Tool;
use serde_json::{Value, json};

pub const FILES: [&str; 8] = [
    "go.mod",
    "package.json",
    ".node-version",
    ".nvmrc",
    "rust-toolchain.toml",
    "rust-toolchain",
    ".python-version",
    "pyproject.toml",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Files {
    pub go_mod: Option<String>,
    pub package_json: Option<String>,
    pub node_version: Option<String>,
    pub nvmrc: Option<String>,
    pub rust_toolchain_toml: Option<String>,
    pub rust_toolchain: Option<String>,
    pub python_version: Option<String>,
    pub pyproject_toml: Option<String>,
}

impl Files {
    pub fn set(&mut self, path: &str, text: Option<String>) {
        match path {
            "go.mod" => self.go_mod = text,
            "package.json" => self.package_json = text,
            ".node-version" => self.node_version = text,
            ".nvmrc" => self.nvmrc = text,
            "rust-toolchain.toml" => self.rust_toolchain_toml = text,
            "rust-toolchain" => self.rust_toolchain = text,
            ".python-version" => self.python_version = text,
            "pyproject.toml" => self.pyproject_toml = text,
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unpinned {
    pub tool: Tool,
    pub source: &'static str,
    pub value: Option<String>,
}

impl Unpinned {
    pub fn to_json(&self) -> Value {
        json!({ "tool": self.tool, "source": self.source, "value": self.value })
    }
}

pub fn exact(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 6 && p.bytes().all(|b| b.is_ascii_digit()))
}

fn go_version(raw: &str) -> Option<String> {
    if exact(raw) {
        return Some(raw.to_string());
    }
    let (major, minor) = raw.split_once('.')?;
    let numeric = |s: &str| !s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit());
    if !numeric(major) || !numeric(minor) {
        return None;
    }
    // From Go 1.21 on, `go 1.N` names release 1.N.0; older releases are named `go1.N`.
    let modern = major != "1" || minor.parse::<u32>().is_ok_and(|m| m >= 21);
    Some(if modern {
        format!("{major}.{minor}.0")
    } else {
        format!("{major}.{minor}")
    })
}

pub fn exact_version(tool: Tool, raw: &str) -> Option<String> {
    let value = raw.trim();
    match tool {
        Tool::Go => go_version(value.strip_prefix("go").unwrap_or(value)),
        Tool::Node => {
            Some(value.strip_prefix('v').unwrap_or(value).to_string()).filter(|v| exact(v))
        }
        Tool::Pnpm | Tool::Rust => Some(value.to_string()).filter(|v| exact(v)),
        Tool::Python | Tool::Uv => {
            let stripped = value.strip_prefix("==").unwrap_or(value).trim();
            Some(stripped.to_string()).filter(|v| exact(v))
        }
    }
}

fn rust_channel(text: &str) -> Option<String> {
    let doc: toml::Table = toml::from_str(text).ok()?;
    doc.get("toolchain")?
        .get("channel")?
        .as_str()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
}

fn rust_legacy(text: &str) -> Option<String> {
    rust_channel(text).or_else(|| {
        text.lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .map(String::from)
    })
}

fn pyproject_requires_python(text: &str) -> Option<String> {
    let doc: toml::Table = toml::from_str(text).ok()?;
    doc.get("project")?
        .get("requires-python")?
        .as_str()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn pyproject_uv_version(text: &str) -> Option<String> {
    let doc: toml::Table = toml::from_str(text).ok()?;
    doc.get("tool")?
        .get("uv")?
        .get("required-version")?
        .as_str()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn go_mod(text: &str, directive: &str) -> Option<String> {
    text.lines()
        .map(|l| l.split("//").next().unwrap_or("").trim())
        .find_map(|l| {
            l.strip_prefix(directive)
                .filter(|rest| rest.starts_with([' ', '\t']))
                .map(|rest| rest.trim().to_string())
        })
}

fn engine<'a>(package: &'a Value, field: &str, name: &str) -> Option<&'a Value> {
    let entry = package.get("devEngines")?.get(field)?;
    let named = |v: &&Value| v.get("name").and_then(Value::as_str) == Some(name);
    match entry {
        Value::Array(items) => items.iter().find(named),
        other => Some(other).filter(named),
    }
}

pub(crate) fn version_file(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    pub tool: Tool,
    pub source: &'static str,
    pub value: String,
    pub version: Option<String>,
}

impl Declared {
    fn into_result(self) -> Result<String, Unpinned> {
        let Declared {
            tool,
            source,
            value,
            version,
        } = self;
        version.ok_or(Unpinned {
            tool,
            source,
            value: Some(value),
        })
    }
}

fn declare(tool: Tool, source: &'static str, raw: &str) -> Declared {
    let value = raw.trim().to_string();
    let version = exact_version(tool, &value);
    Declared {
        tool,
        source,
        value,
        version,
    }
}

fn candidates(tool: Tool, files: &Files) -> Vec<(&'static str, Option<String>)> {
    let package: Option<Value> = files
        .package_json
        .as_deref()
        .and_then(|t| serde_json::from_str(t).ok());
    let package = package.as_ref();
    let dev_engine = |field: &str, name: &str| {
        package.and_then(|p| engine(p, field, name)).map(|e| {
            e.get("version")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })
    };
    match tool {
        Tool::Go => vec![
            (
                "go_mod_toolchain",
                files.go_mod.as_deref().and_then(|t| go_mod(t, "toolchain")),
            ),
            (
                "go_mod_go",
                files.go_mod.as_deref().and_then(|t| go_mod(t, "go")),
            ),
        ],
        Tool::Node => vec![
            ("package_json_dev_engines", dev_engine("runtime", "node")),
            (
                "node_version_file",
                files.node_version.as_deref().and_then(version_file),
            ),
            ("nvmrc", files.nvmrc.as_deref().and_then(version_file)),
        ],
        Tool::Pnpm => vec![
            (
                "package_json_package_manager",
                package
                    .and_then(|p| p.get("packageManager"))
                    .and_then(Value::as_str)
                    .and_then(|pm| pm.strip_prefix("pnpm@"))
                    .map(|v| v.split('+').next().unwrap_or("").to_string()),
            ),
            (
                "package_json_dev_engines",
                dev_engine("packageManager", "pnpm"),
            ),
        ],
        Tool::Rust => vec![
            (
                "rust_toolchain_toml",
                files.rust_toolchain_toml.as_deref().and_then(rust_channel),
            ),
            (
                "rust_toolchain_file",
                files.rust_toolchain.as_deref().and_then(rust_legacy),
            ),
        ],
        Tool::Python => vec![
            (
                "python_version_file",
                files.python_version.as_deref().and_then(version_file),
            ),
            (
                "pyproject_requires_python",
                files
                    .pyproject_toml
                    .as_deref()
                    .and_then(pyproject_requires_python),
            ),
        ],
        Tool::Uv => vec![(
            "pyproject_uv_required_version",
            files
                .pyproject_toml
                .as_deref()
                .and_then(pyproject_uv_version),
        )],
    }
}

pub fn declared(tool: Tool, files: &Files) -> Option<Declared> {
    candidates(tool, files)
        .into_iter()
        .find_map(|(source, value)| value.map(|v| declare(tool, source, &v)))
}

pub fn detect(
    recipe: &BTreeMap<Tool, String>,
    files: &Files,
) -> Result<Vec<(Tool, String)>, Unpinned> {
    let found = |tool: Tool| {
        recipe
            .get(&tool)
            .map(|v| declare(tool, "recipe", v))
            .or_else(|| declared(tool, files))
            .map(Declared::into_result)
    };
    let (go, node, pnpm, rust, uv, python) = (
        found(Tool::Go),
        found(Tool::Node),
        found(Tool::Pnpm),
        found(Tool::Rust),
        found(Tool::Uv),
        found(Tool::Python),
    );
    if pnpm.is_some() && node.is_none() {
        return Err(Unpinned {
            tool: Tool::Node,
            source: "pnpm_requires_node",
            value: None,
        });
    }
    let mut out = Vec::new();
    for (tool, found) in [
        (Tool::Go, go),
        (Tool::Node, node),
        (Tool::Pnpm, pnpm),
        (Tool::Rust, rust),
        (Tool::Uv, uv),
        (Tool::Python, python),
    ] {
        if let Some(found) = found {
            out.push((tool, found?));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(go_mod: &str, package_json: &str, node_version: &str, nvmrc: &str) -> Files {
        let opt = |s: &str| (!s.is_empty()).then(|| s.to_string());
        Files {
            go_mod: opt(go_mod),
            package_json: opt(package_json),
            node_version: opt(node_version),
            nvmrc: opt(nvmrc),
            ..Files::default()
        }
    }

    fn found(f: &Files) -> Vec<(Tool, String)> {
        detect(&BTreeMap::new(), f).unwrap()
    }

    fn unpinned(
        recipe: &BTreeMap<Tool, String>,
        f: &Files,
    ) -> (Tool, &'static str, Option<String>) {
        let u = detect(recipe, f).unwrap_err();
        (u.tool, u.source, u.value)
    }

    #[test]
    fn a_repo_without_declarations_installs_nothing() {
        assert!(found(&Files::default()).is_empty());
        assert!(found(&files("module x\n", "{\"name\":\"x\"}", "", "")).is_empty());
    }

    #[test]
    fn go_takes_the_recipe_then_the_toolchain_line_then_the_go_line() {
        let gomod = "module x\n\ngo 1.26 // language\ntoolchain go1.26.3\n";
        assert_eq!(
            found(&files(gomod, "", "", "")),
            [(Tool::Go, "1.26.3".into())]
        );
        assert_eq!(
            found(&files("module x\ngo 1.26.2\n", "", "", "")),
            [(Tool::Go, "1.26.2".into())]
        );
        assert_eq!(
            found(&files("module x\ngo 1.26\n", "", "", "")),
            [(Tool::Go, "1.26.0".into())]
        );
        assert_eq!(
            found(&files("module x\ngo 1.20\n", "", "", "")),
            [(Tool::Go, "1.20".into())]
        );
        let recipe = BTreeMap::from([(Tool::Go, "1.27.1".to_string())]);
        assert_eq!(
            detect(&recipe, &files(gomod, "", "", "")).unwrap(),
            [(Tool::Go, "1.27.1".into())]
        );
        assert_eq!(
            unpinned(&BTreeMap::new(), &files("go 1.27rc1\n", "", "", "")),
            (Tool::Go, "go_mod_go", Some("1.27rc1".into()))
        );
        assert_eq!(
            unpinned(
                &BTreeMap::new(),
                &files("go 1.26\ntoolchain default\n", "", "", "")
            ),
            (Tool::Go, "go_mod_toolchain", Some("default".into()))
        );
    }

    #[test]
    fn node_takes_the_recipe_then_dev_engines_then_version_files() {
        let pkg =
            r#"{"devEngines":{"runtime":{"name":"node","version":"26.13.0","onFail":"download"}}}"#;
        assert_eq!(
            found(&files("", pkg, "24.1.0", "22.0.0")),
            [(Tool::Node, "26.13.0".into())]
        );
        let array = r#"{"devEngines":{"runtime":[{"name":"bun","version":"1.2.0"},{"name":"node","version":"v26.13.0"}]}}"#;
        assert_eq!(
            found(&files("", array, "", "")),
            [(Tool::Node, "26.13.0".into())]
        );
        assert_eq!(
            found(&files("", "{}", "v24.1.0\n", "22.0.0")),
            [(Tool::Node, "24.1.0".into())]
        );
        assert_eq!(
            found(&files("", "", "", "# pinned\n22.0.0\n")),
            [(Tool::Node, "22.0.0".into())]
        );
        for (pkg, node_version, nvmrc, source, value) in [
            (
                r#"{"devEngines":{"runtime":{"name":"node","version":">=26"}}}"#,
                "",
                "",
                "package_json_dev_engines",
                ">=26",
            ),
            ("", "26", "", "node_version_file", "26"),
            ("", "", "lts/*", "nvmrc", "lts/*"),
            ("", "", "latest", "nvmrc", "latest"),
        ] {
            assert_eq!(
                unpinned(&BTreeMap::new(), &files("", pkg, node_version, nvmrc)),
                (Tool::Node, source, Some(value.to_string()))
            );
        }
    }

    #[test]
    fn pnpm_needs_an_exact_version_and_a_declared_node() {
        let pkg = r#"{"packageManager":"pnpm@12.16.1+sha512.abc","devEngines":{"runtime":{"name":"node","version":"26.13.0"}}}"#;
        assert_eq!(
            found(&files("", pkg, "", "")),
            [
                (Tool::Node, "26.13.0".into()),
                (Tool::Pnpm, "12.16.1".into())
            ]
        );
        let engines = r#"{"devEngines":{"packageManager":{"name":"pnpm","version":"12.16.1"}}}"#;
        assert_eq!(
            found(&files("", engines, "26.13.0", "")),
            [
                (Tool::Node, "26.13.0".into()),
                (Tool::Pnpm, "12.16.1".into())
            ]
        );
        assert!(found(&files("", r#"{"packageManager":"yarn@4.1.0"}"#, "", "")).is_empty());
        assert_eq!(
            unpinned(
                &BTreeMap::new(),
                &files("", r#"{"packageManager":"pnpm@12.16.1"}"#, "", "")
            ),
            (Tool::Node, "pnpm_requires_node", None)
        );
        assert_eq!(
            unpinned(
                &BTreeMap::new(),
                &files("", r#"{"packageManager":"pnpm@12"}"#, "26.13.0", "")
            ),
            (
                Tool::Pnpm,
                "package_json_package_manager",
                Some("12".into())
            )
        );
        let recipe = BTreeMap::from([(Tool::Pnpm, "^12".to_string())]);
        assert_eq!(
            unpinned(&recipe, &files("", "", "26.13.0", "")),
            (Tool::Pnpm, "recipe", Some("^12".into()))
        );
    }
}

#[cfg(test)]
mod detect_tests {
    use super::*;

    fn set_files(entries: &[(&str, &str)]) -> Files {
        let mut f = Files::default();
        for (path, text) in entries {
            f.set(path, Some((*text).to_string()));
        }
        f
    }

    #[test]
    fn rust_reads_recipe_then_rust_toolchain_toml_then_legacy_file() {
        let toml = "[toolchain]\nchannel = \"1.99.1\"\ncomponents = [\"clippy\"]\n";
        assert_eq!(
            detect(
                &BTreeMap::new(),
                &set_files(&[
                    ("rust-toolchain.toml", toml),
                    ("rust-toolchain", "1.80.0\n")
                ])
            )
            .unwrap(),
            [(Tool::Rust, "1.99.1".into())]
        );
        assert_eq!(
            detect(
                &BTreeMap::new(),
                &set_files(&[("rust-toolchain", "1.88.0\n")])
            )
            .unwrap(),
            [(Tool::Rust, "1.88.0".into())]
        );
        let recipe = BTreeMap::from([(Tool::Rust, "1.91.0".to_string())]);
        assert_eq!(
            detect(&recipe, &set_files(&[("rust-toolchain.toml", toml)])).unwrap(),
            [(Tool::Rust, "1.91.0".into())]
        );
        let err = detect(
            &BTreeMap::new(),
            &set_files(&[("rust-toolchain.toml", "[toolchain]\nchannel = \"stable\"\n")]),
        )
        .unwrap_err();
        assert_eq!(
            (err.tool, err.source, err.value),
            (Tool::Rust, "rust_toolchain_toml", Some("stable".into()))
        );
        let err = detect(
            &BTreeMap::new(),
            &set_files(&[("rust-toolchain", "1.88\n")]),
        )
        .unwrap_err();
        assert_eq!(
            (err.tool, err.source, err.value),
            (Tool::Rust, "rust_toolchain_file", Some("1.88".into()))
        );
    }

    #[test]
    fn python_and_uv_read_version_files_pyproject_and_recipe_in_deterministic_order() {
        assert_eq!(
            detect(
                &BTreeMap::new(),
                &set_files(&[
                    (".python-version", "# pinned\n3.12.7\n"),
                    (
                        "pyproject.toml",
                        "[project]\nrequires-python = \">=3.12\"\n"
                    ),
                ])
            )
            .unwrap(),
            [(Tool::Python, "3.12.7".into())]
        );
        assert_eq!(
            detect(
                &BTreeMap::new(),
                &set_files(&[(
                    "pyproject.toml",
                    "[project]\nrequires-python = \"==3.12.8\"\n[tool.uv]\nrequired-version = \"==0.7.12\"\n",
                )])
            )
            .unwrap(),
            [
                (Tool::Uv, "0.7.12".into()),
                (Tool::Python, "3.12.8".into()),
            ]
        );
        let err = detect(
            &BTreeMap::new(),
            &set_files(&[(
                "pyproject.toml",
                "[project]\nrequires-python = \">=3.12\"\n",
            )]),
        )
        .unwrap_err();
        assert_eq!(
            (err.tool, err.source, err.value),
            (
                Tool::Python,
                "pyproject_requires_python",
                Some(">=3.12".into())
            )
        );
        let recipe = BTreeMap::from([
            (Tool::Python, "3.13.2".to_string()),
            (Tool::Uv, "0.7.12".to_string()),
            (Tool::Rust, "1.99.1".to_string()),
        ]);
        assert_eq!(
            detect(
                &recipe,
                &set_files(&[
                    ("rust-toolchain.toml", "[toolchain]\nchannel = \"stable\"\n"),
                    (
                        "pyproject.toml",
                        "[project]\nrequires-python = \">=3.12\"\n"
                    ),
                ])
            )
            .unwrap(),
            [
                (Tool::Rust, "1.99.1".into()),
                (Tool::Uv, "0.7.12".into()),
                (Tool::Python, "3.13.2".into()),
            ]
        );
        let bad_uv = BTreeMap::from([(Tool::Uv, ">=0.7".to_string())]);
        let err = detect(&bad_uv, &Files::default()).unwrap_err();
        assert_eq!(
            (err.tool, err.source, err.value),
            (Tool::Uv, "recipe", Some(">=0.7".into()))
        );
    }
}
