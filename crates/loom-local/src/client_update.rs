//! Self-update for the native client.
//!
//! The client updates itself from stable releases when it can replace its own
//! files: an AppImage replaces the image, and an unpacked release archive
//! replaces `loom-ui` and the `loom-server` beside it. Every download is
//! verified against the release's `SHA256SUMS` first. A client installed by a
//! system package is only told that a newer release exists, because the
//! package manager owns its files. A development build never checks.
//!
//! The new version is used from the next start; nothing restarts on its own.
//! Setting `LOOM_NO_AUTO_UPDATE` disables the check.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use loom_core::{ErrorCode, LoomError, Result};
use loom_release::{
    ReleaseInfo, ReleaseSource, extract_executable, fetch_verified_asset, host_platform,
    is_newer_stable, make_executable, parse_release_tag, server_executable_name,
};

pub use loom_release::GitHubReleases;

/// Setting this variable to any non-empty value disables self-update. The
/// worker reads the same one.
pub const NO_AUTO_UPDATE_ENV: &str = "LOOM_NO_AUTO_UPDATE";

/// How the running client was installed, which decides how it can be updated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClientInstall {
    /// Running from the AppImage at `image`.
    AppImage { image: PathBuf },
    /// `loom-ui` unpacked from a release archive into a writable directory.
    Directory { executable: PathBuf },
    /// Files owned by a system package, or a directory this user cannot write.
    Managed,
}

impl ClientInstall {
    /// The install of the running process, or `None` when the executable is
    /// not a `loom-ui`.
    pub fn detect() -> Option<Self> {
        let executable = std::env::current_exe().ok()?;
        Self::from_parts(
            &executable,
            std::env::var_os("APPIMAGE").map(PathBuf::from),
            std::env::var_os("APPDIR").map(PathBuf::from),
        )
    }

    pub fn from_parts(
        executable: &Path,
        appimage: Option<PathBuf>,
        appdir: Option<PathBuf>,
    ) -> Option<Self> {
        // `APPIMAGE` is inherited by child processes, so it only describes this
        // client when the executable really is inside that image's mount.
        if let (Some(image), Some(appdir)) = (appimage, appdir)
            && executable.starts_with(&appdir)
        {
            return Some(match image.parent() {
                Some(directory) if is_writable(directory) => Self::AppImage { image },
                _ => Self::Managed,
            });
        }
        if executable.file_name()?.to_str()? != client_executable_name() {
            return None;
        }
        let directory = executable.parent()?;
        let packaged = directory.starts_with("/usr") && !directory.starts_with("/usr/local");
        if packaged || !is_writable(directory) {
            return Some(Self::Managed);
        }
        Some(Self::Directory {
            executable: executable.to_path_buf(),
        })
    }
}

/// What a check found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClientUpdate {
    /// The new release is on disk; starting `relaunch` runs it.
    Installed { tag: String, relaunch: PathBuf },
    /// A newer release exists but this install cannot replace itself.
    Available { tag: String },
}

/// The release this client was built from, or the workspace version for a
/// development build.
pub fn running_version() -> &'static str {
    option_env!("LOOM_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// The install to update, when this process should check at all: a release
/// build of the client, with updates not disabled.
pub fn updatable_install() -> Option<ClientInstall> {
    if std::env::var_os(NO_AUTO_UPDATE_ENV).is_some_and(|value| !value.is_empty()) {
        log::debug!("client auto-update is disabled");
        return None;
    }
    if parse_release_tag(running_version()).is_none() {
        log::debug!(
            "development build {}; client auto-update is off",
            running_version()
        );
        return None;
    }
    let install = ClientInstall::detect()?;
    remove_replaced_files(&install);
    Some(install)
}

/// Installs the latest stable release when it is newer than `running`.
/// `Ok(None)` means the client is up to date.
pub fn check_for_update(
    source: &dyn ReleaseSource,
    install: &ClientInstall,
    running: &str,
) -> Result<Option<ClientUpdate>> {
    let Some(release) = source.release(None)? else {
        return Ok(None);
    };
    let tag = release.tag_name.clone();
    if !is_newer_stable(running, &tag) {
        return Ok(None);
    }
    let relaunch = match install {
        ClientInstall::Managed => return Ok(Some(ClientUpdate::Available { tag })),
        ClientInstall::AppImage { image } => {
            install_appimage(source, &release, image)?;
            image.clone()
        }
        ClientInstall::Directory { executable } => {
            install_archive(source, &release, executable)?;
            executable.clone()
        }
    };
    log::info!("installed loom-ui {tag}; it is used from the next start");
    Ok(Some(ClientUpdate::Installed { tag, relaunch }))
}

/// Starts the updated client with the arguments of this one. The caller quits
/// afterwards.
pub fn relaunch(executable: &Path) -> Result<()> {
    Command::new(executable)
        .args(std::env::args_os().skip(1))
        .stdin(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| io_error("start", executable, error))
}

fn client_executable_name() -> &'static str {
    if cfg!(windows) {
        "loom-ui.exe"
    } else {
        "loom-ui"
    }
}

fn is_writable(directory: &Path) -> bool {
    let probe = directory.join(format!(".loom-write-probe-{}", uuid::Uuid::new_v4()));
    let created = fs::File::create(&probe).is_ok();
    let _ = fs::remove_file(probe);
    created
}

fn install_appimage(source: &dyn ReleaseSource, release: &ReleaseInfo, image: &Path) -> Result<()> {
    let version = release.tag_name.trim_start_matches('v');
    let name = format!("loom-ui-{version}-{}.AppImage", std::env::consts::ARCH);
    let bytes = fetch_verified_asset(source, release, &name)?;
    let staged = staging_path(image);
    let result = fs::write(&staged, bytes)
        .map_err(|error| io_error("write", &staged, error))
        .and_then(|()| make_executable(&staged))
        .and_then(|()| replace(&staged, image));
    let _ = fs::remove_file(&staged);
    result
}

fn install_archive(
    source: &dyn ReleaseSource,
    release: &ReleaseInfo,
    executable: &Path,
) -> Result<()> {
    let platform = host_platform().ok_or_else(|| {
        LoomError::new(
            ErrorCode::UnsupportedCapability,
            "no loom-ui release is built for this platform",
            false,
        )
    })?;
    // The client archive is named like the server's, with its own prefix.
    let (server_name, kind) = loom_release::asset_name(&release.tag_name, platform);
    let name = server_name.replacen("loom-server", "loom-ui", 1);
    let archive = fetch_verified_asset(source, release, &name)?;
    // The server is replaced only where the archive install put one.
    let server = executable.with_file_name(server_executable_name());
    let mut targets = Vec::new();
    if server.is_file() {
        targets.push((server_executable_name(), server));
    }
    targets.push((client_executable_name(), executable.to_path_buf()));

    // Everything is extracted before anything is replaced, so a damaged
    // archive leaves the install as it was.
    let mut staged = Vec::new();
    let result = targets
        .iter()
        .try_for_each(|(name, destination)| {
            let path = staging_path(destination);
            staged.push((path.clone(), destination.clone()));
            extract_executable(&archive, kind, name, &path)
        })
        .and_then(|()| staged.iter().try_for_each(|(from, to)| replace(from, to)));
    for (path, _) in &staged {
        let _ = fs::remove_file(path);
    }
    result
}

/// A file beside `destination`, so the final rename stays on one filesystem.
fn staging_path(destination: &Path) -> PathBuf {
    sibling(destination, &format!("update-{}", uuid::Uuid::new_v4()))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.{suffix}"))
}

/// Moves `staged` over `destination` atomically.
fn replace(staged: &Path, destination: &Path) -> Result<()> {
    // Windows refuses to overwrite a running executable but allows renaming it
    // out of the way; the leftover is removed on the next start.
    if cfg!(windows) && destination.exists() {
        let old = sibling(destination, "old");
        let _ = fs::remove_file(&old);
        fs::rename(destination, &old)
            .map_err(|error| io_error("move aside", destination, error))?;
    }
    fs::rename(staged, destination).map_err(|error| io_error("replace", destination, error))
}

fn remove_replaced_files(install: &ClientInstall) {
    if let ClientInstall::Directory { executable } = install {
        let server = executable.with_file_name(server_executable_name());
        for path in [executable, &server] {
            let _ = fs::remove_file(sibling(path, "old"));
        }
    }
}

fn io_error(context: &str, path: &Path, error: io::Error) -> LoomError {
    LoomError::new(
        ErrorCode::Internal,
        format!("could not {context} '{}': {error}", path.display()),
        false,
    )
}

#[cfg(test)]
mod tests;
