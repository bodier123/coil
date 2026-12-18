use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::git::{self, Reference};
use crate::store::valid_hex;

pub const MAX_DOCUMENT: u64 = 8 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub package: Package,
    pub toolchain: Option<Toolchain>,
    #[serde(default)]
    pub dependencies: BTreeMap<String, Request>,
    #[serde(default)]
    pub patch: BTreeMap<String, Request>,
    #[serde(default)]
    pub registries: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Toolchain {
    pub rattle: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub name: String,
    pub version: Version,
    #[serde(default)]
    pub kind: Kind,
    #[serde(rename = "crate")]
    pub crate_name: Option<String>,
    #[serde(
        default,
        rename = "const-eval",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub const_eval: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Bin,
    #[default]
    Lib,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub package: Option<String>,
    pub path: Option<String>,
    pub git: Option<String>,
    pub branch: Option<String>,
    pub tag: Option<String>,
    pub rev: Option<String>,
    pub subdir: Option<String>,
    pub version: Option<VersionReq>,
    pub registry: Option<String>,
}

pub fn parse<T: DeserializeOwned>(text: &str, path: &Path) -> Result<T> {
    toml::from_str(text).map_err(|e| {
        // Don't echo a line that may contain a credential.
        let pos = e.span().map_or(0, |span| span.start);
        let prefix = text.get(..pos).unwrap_or_default();
        let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        let col = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        // Serde also includes the offending string in type errors.
        let message = e.message();
        let message = if message.starts_with("invalid type: string") {
            message.rsplit_once(", expected ").map_or_else(
                || "invalid string value".into(),
                |(_, ty)| format!("expected {ty}"),
            )
        } else if message.contains("://") || message.contains('@') {
            "invalid value (omit credentials from URLs)".into()
        } else {
            message.to_owned()
        };
        anyhow::anyhow!("{}:{line}:{col}: {message}", path.display())
    })
}

pub fn check_name(name: &str) -> Result<()> {
    ensure!(
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        "invalid package name (use letters, digits, '_' and '-', starting with a letter or '_')"
    );
    Ok(())
}

impl Package {
    pub fn emitted(&self) -> String {
        self.crate_name
            .clone()
            .unwrap_or_else(|| self.name.replace('-', "_"))
    }

    pub fn validate(&self) -> Result<()> {
        check_name(&self.name)?;
        let name = self.emitted();
        check_name(&name)?;
        ensure!(
            !name.contains('-') && name != "_",
            "invalid crate name {name:?}"
        );
        ensure!(
            !matches!(
                name.as_str(),
                "core" | "os" | "access" | "heap" | "global" | "alloc" | "std"
            ),
            "crate name '{name}' belongs to Rattle's standard library"
        );
        Ok(())
    }
}

#[derive(Debug)]
pub enum Spec<'a> {
    Path(&'a str),
    Git(Reference, &'a str),
    Registry(&'a str, &'a VersionReq),
}

impl Request {
    pub fn name<'a>(&'a self, alias: &'a str) -> &'a str {
        self.package.as_deref().unwrap_or(alias)
    }

    pub fn validate(&self, alias: &str) -> Result<()> {
        check_name(alias)?;
        check_name(self.name(alias))?;
        self.spec().map(|_| ())
    }

    pub fn spec(&self) -> Result<Spec<'_>> {
        let reference = match (&self.rev, &self.branch, &self.tag) {
            (None, None, None) => "HEAD".to_owned(),
            (Some(rev), None, None) => {
                ensure!(
                    valid_hex(rev, 40),
                    "expected a full 40-digit Git commit for 'rev'"
                );
                rev.clone()
            }
            (None, Some(branch), None) => {
                git::check_ref(branch)?;
                format!("refs/heads/{branch}")
            }
            (None, None, Some(tag)) => {
                git::check_ref(tag)?;
                format!("refs/tags/{tag}")
            }
            _ => anyhow::bail!("choose only one of 'rev', 'branch' and 'tag'"),
        };
        if self.registry.is_some() || self.version.is_some() {
            let name = self
                .registry
                .as_deref()
                .context("'version' requires an explicit 'registry'")?;
            let version = self
                .version
                .as_ref()
                .context("'registry' requires a 'version' range")?;
            check_name(name)?;
            ensure!(
                self.path.is_none()
                    && self.git.is_none()
                    && reference == "HEAD"
                    && self.subdir.is_none(),
                "a registry dependency cannot specify a Git source or path"
            );
            return Ok(Spec::Registry(name, version));
        }
        match (&self.path, &self.git) {
            (Some(path), None) => {
                ensure!(
                    reference == "HEAD" && self.subdir.is_none(),
                    "'rev', 'branch', 'tag' and 'subdir' require 'git'"
                );
                check_relative(path)?;
                Ok(Spec::Path(path))
            }
            (None, Some(url)) => {
                git::check_url(url)?;
                let subdir = self.subdir.as_deref().unwrap_or(".");
                ensure!(
                    relative(".", subdir)? == subdir,
                    "expected a normalized Git subdirectory"
                );
                Ok(Spec::Git(
                    Reference {
                        url: url.clone(),
                        reference,
                    },
                    subdir,
                ))
            }
            _ => anyhow::bail!("expected a path, Git URL or version and registry"),
        }
    }

    pub fn reason(&self) -> String {
        if let (Some(registry), Some(version)) = (&self.registry, &self.version) {
            format!("{version} from {registry}")
        } else if let Some(path) = &self.path {
            path.clone()
        } else if let Some(tag) = &self.tag {
            format!("tag {tag}")
        } else if let Some(branch) = &self.branch {
            format!("branch {branch}")
        } else {
            self.rev.clone().unwrap_or_else(|| "HEAD".to_owned())
        }
    }
}

impl Manifest {
    pub fn read(dir: &Path) -> Result<Self> {
        let path = dir.join("Coil.toml");
        let text = read_file(&path)?;
        let manifest: Self = parse(&text, &path)?;
        for (name, dir) in &manifest.registries {
            check_name(name)?;
            ensure!(
                relative(".", dir)? == *dir,
                "{} [registries] expected a project-relative directory for {name}",
                path.display()
            );
        }
        if let Some(pin) = &manifest.toolchain {
            ensure!(
                valid_hex(&pin.rattle, 40),
                "{} [toolchain] expected a full Rattle commit",
                path.display()
            );
        }
        manifest
            .package
            .validate()
            .with_context(|| format!("{} [package]", path.display()))?;
        for (section, deps) in [
            ("dependencies", &manifest.dependencies),
            ("patch", &manifest.patch),
        ] {
            for (key, dep) in deps {
                check_name(key).with_context(|| format!("{} [{section}]", path.display()))?;
                ensure!(
                    section != "patch" || dep.package.is_none(),
                    "{} [patch] {key}: a patch cannot rename a package",
                    path.display()
                );
                dep.validate(key)
                    .with_context(|| format!("{} [{section}] {key}", path.display()))?;
            }
        }
        Ok(manifest)
    }
}

pub fn open_file(path: &Path) -> Result<File> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "{} must be a regular file",
        path.display()
    );
    Ok(file)
}

pub fn read_file(path: &Path) -> Result<String> {
    let mut text = String::new();
    open_file(path)?
        .take(MAX_DOCUMENT + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("cannot read {}", path.display()))?;
    ensure!(
        text.len() as u64 <= MAX_DOCUMENT,
        "{} exceeds 8 MiB",
        path.display()
    );
    Ok(text)
}

fn check_relative(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty()
            && !path.contains(['\\', ':'])
            && !path.contains(char::is_control)
            && !Path::new(path).is_absolute(),
        "expected a relative path"
    );
    Ok(())
}

// Resolve '..' against the package, never the process's current directory.
pub fn relative(base: &str, path: &str) -> Result<String> {
    check_relative(path)?;
    let mut result = PathBuf::new();
    for part in Path::new(base)
        .components()
        .chain(Path::new(path).components())
    {
        match part {
            Component::Normal(name) => {
                ensure!(
                    name != ".git" && name != ".coil",
                    "reserved path component in {path:?}"
                );
                result.push(name);
            }
            Component::CurDir => (),
            Component::ParentDir if result.pop() => (),
            _ => anyhow::bail!("{path:?} escapes the source root from {base:?}"),
        }
    }
    Ok(if result.as_os_str().is_empty() {
        ".".into()
    } else {
        result.to_string_lossy().into_owned()
    })
}

pub fn directory(root: &Path, path: &str) -> Result<PathBuf> {
    ensure!(
        relative(".", path)? == path,
        "expected a normalized relative directory"
    );
    let mut dir = root.to_owned();
    for part in Path::new(path).components() {
        if let Component::Normal(name) = part {
            dir.push(name);
            let metadata = fs::symlink_metadata(&dir)
                .with_context(|| format!("cannot open {}", dir.display()))?;
            ensure!(
                metadata.is_dir(),
                "expected a directory (no symlinks) at {}",
                dir.display()
            );
        }
    }
    Ok(dir)
}
