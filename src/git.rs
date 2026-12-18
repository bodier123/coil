use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::manifest::{directory, relative};
use crate::store::{MAX_BYTES, MAX_FILES, Store, safe_file, valid_hex};

/// The same ref can supply several packages in different subdirectories.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reference {
    pub url: String,
    pub reference: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub url: String,
    pub commit: String,
    pub checksum: String,
}

// The cache address identifies the requested source. Its separate checksum
// binds the bytes to the lock, even after the remote disappears.
fn key(url: &str, commit: &str) -> String {
    hex::encode(Sha256::digest(format!("git\0{url}\0{commit}")))
}

impl Pin {
    pub fn key(&self) -> String {
        key(&self.url, &self.commit)
    }

    pub fn validate(&self) -> Result<()> {
        check_url(&self.url)?;
        ensure!(
            valid_hex(&self.commit, 40),
            "expected a full 40-digit Git commit for {}",
            self.url
        );
        ensure!(
            valid_hex(&self.checksum, 64),
            "invalid SHA-256 source checksum for {}",
            self.url
        );
        Ok(())
    }
}

// Local fixture URLs are relative to the project. Never let a manifest name
// an absolute file, a credential, or a Git remote helper.
pub fn check_url(url: &str) -> Result<()> {
    if let Some(path) = url.strip_prefix("file:") {
        ensure!(
            path != "." && !path.contains(['?', '@', '#']) && relative(".", path)? == path,
            "expected file: followed by a project-relative Git path"
        );
        return Ok(());
    }
    let remote = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("ssh://git@"))
        .context("expected a Git URL using https://, ssh://git@ or file:")?;
    let (host, path) = remote
        .split_once('/')
        .context("Git URL must include a repository path")?;
    ensure!(
        !host.is_empty()
            && !host.starts_with('-')
            && !path.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
            && path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_./~+".contains(&b)),
        "invalid Git URL (remove credentials, query strings and fragments)"
    );
    Ok(())
}

pub fn check_ref(name: &str) -> Result<()> {
    ensure!(
        !name.starts_with('-')
            && !name.ends_with('.')
            && !name.contains("..")
            && name
                .split('/')
                .all(|s| !s.is_empty() && !s.starts_with('.') && !s.ends_with(".lock"))
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._/+".contains(&b)),
        "invalid Git branch or tag name"
    );
    Ok(())
}

fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "fetch.fsckObjects=true",
            "-c",
            "protocol.version=2",
            "-c",
            "maintenance.auto=false",
        ]);
    cmd
}

// A directory under the project may still be a worktree pointing elsewhere.
// Pass the validated Git directory itself to upload-pack so Git cannot
// discover a sibling repository by trying a different suffix.
fn local_repository(root: &Path, path: &str) -> Result<PathBuf> {
    let dir = directory(root, path)?;
    let dot = dir.join(".git");
    let repo = match fs::symlink_metadata(&dot) {
        Ok(meta) => {
            ensure!(
                meta.is_dir(),
                "local Git sources require a standalone repository, without a .git link or file"
            );
            dot
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => dir,
        Err(e) => return Err(e.into()),
    };
    ensure!(
        fs::symlink_metadata(repo.join("HEAD"))?.is_file(),
        "invalid local Git HEAD"
    );
    directory(&repo, "refs")?;
    let objects = directory(&repo, "objects")?;
    for path in [
        repo.join("commondir"),
        objects.join("info/alternates"),
        objects.join("info/http-alternates"),
    ] {
        ensure!(
            matches!(fs::symlink_metadata(path),Err(e) if e.kind()==io::ErrorKind::NotFound),
            "local Git sources cannot refer to another object store"
        );
    }
    Ok(repo)
}

impl Reference {
    pub fn fetch(&self, store: &mut Store<'_>, locked: Option<&Pin>) -> Result<Pin> {
        if let Some(pin) = locked
            && store.cached(&pin.key(), &pin.checksum)?
        {
            return Ok(pin.clone());
        }
        let wanted = locked.map_or(self.reference.as_str(), |pin| &pin.commit);
        ensure!(
            !store.offline,
            "Git source {} at {wanted} is not cached; run 'coil fetch' without --offline",
            self.url
        );

        let repo = tempfile::tempdir()?;
        let dir = repo.path();
        let init = git(dir)
            .args([
                "init",
                "--quiet",
                "--bare",
                "--object-format=sha1",
                "--template=",
            ])
            .output()
            .context("could not start git; install Git to fetch dependencies")?;
        ensure!(
            init.status.success(),
            "cannot initialize temporary Git repository"
        );
        let mut command = git(dir);
        command.arg("fetch");
        let url = if let Some(path) = self.url.strip_prefix("file:") {
            command
                .arg("--upload-pack=git-upload-pack --strict")
                .env("GIT_ALLOW_PROTOCOL", "file")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null");
            local_repository(store.root, path)
                .with_context(|| {
                    format!(
                        "cannot fetch {} at {wanted} from a local Git repository",
                        self.url
                    )
                })?
                .into_os_string()
        } else {
            command.env("GIT_ALLOW_PROTOCOL", "https:ssh");
            self.url.clone().into()
        };
        let result = command
            .args([
                "--quiet",
                "--depth=1",
                "--no-tags",
                "--no-recurse-submodules",
                "--",
            ])
            .arg(url)
            .arg(wanted)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        // A remote can print arbitrary text, including credentials, to stderr.
        ensure!(
            result.success(),
            "cannot fetch {} at {wanted}; check access and that the requested revision exists",
            self.url
        );
        let output = git(dir)
            .args(["rev-parse", "--verify", "FETCH_HEAD^{commit}"])
            .output()?;
        ensure!(
            output.status.success(),
            "Git reference {wanted} does not identify a commit"
        );
        let commit = String::from_utf8(output.stdout)?.trim().to_owned();
        ensure!(
            valid_hex(&commit, 40) && (!valid_hex(wanted, 40) || wanted == commit),
            "Git resolved {wanted} to an unexpected commit"
        );
        let tree = tempfile::tempdir()?;
        export(dir, &commit, tree.path())
            .with_context(|| format!("cannot read {} at {commit}", self.url))?;
        let checksum = store.stage(
            key(&self.url, &commit),
            tree,
            locked.map(|pin| pin.checksum.as_str()),
        )?;
        Ok(Pin {
            url: self.url.clone(),
            commit,
            checksum,
        })
    }
}

/// Read blobs directly. A worktree checkout can run filters, follow symlinks,
/// change line endings, or omit files according to local Git settings.
fn export(repo: &Path, commit: &str, dest: &Path) -> Result<()> {
    let mut ls = git(repo)
        .args(["ls-tree", "-rz", commit])
        .stdout(Stdio::piped())
        .spawn()?;
    let mut listing = Vec::new();
    const LIST_LIMIT: u64 = 16 * 1024 * 1024;
    let count = ls
        .stdout
        .take()
        .unwrap()
        .take(LIST_LIMIT + 1)
        .read_to_end(&mut listing);
    let status = ls.wait()?;
    ensure!(
        count? as u64 <= LIST_LIMIT,
        "Git tree listing exceeds 16 MiB"
    );
    ensure!(status.success(), "cannot list Git tree");
    let mut child = git(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let result = (|| -> Result<()> {
        let mut remaining = MAX_BYTES;
        for (index, line) in listing
            .split(|&b| b == 0)
            .filter(|item| !item.is_empty())
            .enumerate()
        {
            ensure!(index < MAX_FILES, "too many Git source files");
            let (meta, name) = std::str::from_utf8(line)?
                .split_once('\t')
                .context("invalid ls-tree record")?;
            safe_file(name)?;
            let Some(id) = meta
                .strip_prefix("100644 blob ")
                .or_else(|| meta.strip_prefix("100755 blob "))
            else {
                bail!("unsupported Git entry {name:?}; symlinks and submodules are not allowed");
            };
            ensure!(valid_hex(id, 40), "invalid blob id");
            writeln!(input, "{id}")?;
            let mut header = String::new();
            output.read_line(&mut header)?;
            let len: u64 = header
                .strip_prefix(&format!("{id} blob "))
                .context("invalid Git blob")?
                .trim()
                .parse()?;
            remaining = remaining
                .checked_sub(len)
                .context("Git source exceeds 256 MiB")?;
            let file = dest.join(name);
            fs::create_dir_all(file.parent().unwrap())?;
            let mut writer = File::create_new(file)?;
            ensure!(
                io::copy(&mut output.by_ref().take(len), &mut writer)? == len,
                "truncated Git blob"
            );
            let mut trailer = [0];
            output.read_exact(&mut trailer)?;
            ensure!(trailer[0] == b'\n', "invalid Git batch response");
        }
        Ok(())
    })();
    drop(input);
    drop(output);
    let status = child.wait()?;
    result?;
    ensure!(status.success(), "git cat-file failed");
    Ok(())
}
