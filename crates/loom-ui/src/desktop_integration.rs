//! Desktop integration for the AppImage: a launcher entry and icons in the
//! user's data directory, so Loom shows up in menus with its icon, can be
//! pinned to a dock, and handles `loom://` links.
//!
//! An AppImage carries its icon inside the image, where the desktop does not
//! look. Other installs ship their own entry, or none, and are left alone.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::NATIVE_APP_ID;

const ICON_PNG: &[u8] = include_bytes!("../pwa/icon-512.png");
const ICON_SVG: &[u8] = include_bytes!("../pwa/icon.svg");

/// Setting this variable to any non-empty value leaves the desktop untouched.
const NO_INTEGRATION_ENV: &str = "LOOM_NO_DESKTOP_INTEGRATION";

/// Installs or refreshes the launcher entry when running from an AppImage.
/// Failing to do so never stops the client.
pub(crate) fn integrate_current() {
    if std::env::var_os(NO_INTEGRATION_ENV).is_some_and(|value| !value.is_empty()) {
        return;
    }
    let path = |name| std::env::var_os(name).map(PathBuf::from);
    let Some(image) = running_image(
        std::env::current_exe().ok(),
        path("APPIMAGE"),
        path("APPDIR"),
    ) else {
        return;
    };
    let Some(data) = data_directory(path("XDG_DATA_HOME"), path("HOME")) else {
        return;
    };
    match integrate(&image, &data) {
        Ok(true) => log::info!("installed the launcher entry for {}", image.display()),
        Ok(false) => {}
        Err(error) => log::warn!("desktop integration failed: {error}"),
    }
}

/// The AppImage this process runs from. `APPIMAGE` is inherited by child
/// processes, so it only counts when the executable is inside that image.
fn running_image(
    executable: Option<PathBuf>,
    image: Option<PathBuf>,
    mount: Option<PathBuf>,
) -> Option<PathBuf> {
    executable?.starts_with(mount?).then_some(image?)
}

fn data_directory(xdg: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    xdg.filter(|path| path.is_absolute())
        .or_else(|| home.map(|home| home.join(".local").join("share")))
}

/// Writes the entry and icons under `data`; `true` when anything changed, such
/// as on the first start or after the image moved.
fn integrate(image: &Path, data: &Path) -> io::Result<bool> {
    let icons = data.join("icons").join("hicolor");
    let png = icons
        .join("512x512/apps")
        .join(format!("{NATIVE_APP_ID}.png"));
    let svg = icons
        .join("scalable/apps")
        .join(format!("{NATIVE_APP_ID}.svg"));
    let entry = data
        .join("applications")
        .join(format!("{NATIVE_APP_ID}.desktop"));
    let mut changed = write_if_changed(&png, ICON_PNG)?;
    changed |= write_if_changed(&svg, ICON_SVG)?;
    changed |= write_if_changed(&entry, desktop_entry(image, &png).as_bytes())?;
    Ok(changed)
}

/// The launcher entry starting `image`. The icon is an absolute path, which
/// works even when the desktop's icon cache does not cover the user's theme
/// directory.
fn desktop_entry(image: &Path, icon: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Loom\n\
         GenericName=Coding Agent Workspace\n\
         Comment=Remote-first coding-agent workspace and orchestration client\n\
         Exec={} %u\n\
         Icon={}\n\
         Terminal=false\n\
         Categories=Development;IDE;\n\
         MimeType=x-scheme-handler/loom;\n\
         StartupWMClass={NATIVE_APP_ID}\n\
         StartupNotify=true\n",
        exec_quote(&image.to_string_lossy()),
        icon.to_string_lossy()
    )
}

/// Quotes a path for the `Exec` key of a desktop entry.
fn exec_quote(path: &str) -> String {
    let mut quoted = String::from("\"");
    for character in path.chars() {
        match character {
            '"' | '`' | '$' | '\\' => {
                quoted.push('\\');
                quoted.push(character);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    if fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(false);
    }
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    fs::write(path, bytes)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_and_icons_are_written_once_and_follow_a_moved_image() {
        let data = std::env::temp_dir().join(format!("loom-desktop-{}", uuid::Uuid::new_v4()));

        assert!(integrate(Path::new("/a/Loom.AppImage"), &data).unwrap());
        assert!(!integrate(Path::new("/a/Loom.AppImage"), &data).unwrap());
        assert!(integrate(Path::new("/b c/Loom.AppImage"), &data).unwrap());

        let entry = fs::read_to_string(data.join("applications/loom-ui.desktop")).unwrap();
        assert!(
            entry.contains("Exec=\"/b c/Loom.AppImage\" %u\n"),
            "{entry}"
        );
        let icon = data.join("icons/hicolor/512x512/apps/loom-ui.png");
        assert!(entry.contains(&format!("Icon={}\n", icon.display())));
        assert!(entry.contains("StartupWMClass=loom-ui\n"));
        assert_eq!(fs::read(icon).unwrap(), ICON_PNG);
        assert!(
            data.join("icons/hicolor/scalable/apps/loom-ui.svg")
                .is_file()
        );
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn exec_paths_are_quoted() {
        assert_eq!(exec_quote("/a b/L.AppImage"), "\"/a b/L.AppImage\"");
        assert_eq!(exec_quote("/a\"$`\\%"), "\"/a\\\"\\$\\`\\\\%%\"");
    }

    #[test]
    fn only_a_process_inside_the_image_integrates_it() {
        let image = Some(PathBuf::from("/apps/Loom.AppImage"));
        let mount = Some(PathBuf::from("/tmp/.mount_loom"));
        let inside = Some(PathBuf::from("/tmp/.mount_loom/usr/bin/loom-ui"));
        let outside = Some(PathBuf::from("/usr/bin/loom-ui"));
        assert_eq!(
            running_image(inside.clone(), image.clone(), mount.clone()),
            image
        );
        assert_eq!(running_image(outside, image.clone(), mount), None);
        assert_eq!(running_image(inside, image, None), None);
    }

    #[test]
    fn the_data_directory_follows_the_xdg_rules() {
        let home = Some(PathBuf::from("/home/u"));
        assert_eq!(
            data_directory(Some("/data".into()), home.clone()),
            Some("/data".into())
        );
        // A relative value is invalid and ignored.
        assert_eq!(
            data_directory(Some("relative".into()), home),
            Some("/home/u/.local/share".into())
        );
        assert_eq!(data_directory(None, None), None);
    }
}
