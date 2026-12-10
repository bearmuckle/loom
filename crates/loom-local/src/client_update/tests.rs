use std::{cell::RefCell, collections::BTreeMap};

use loom_release::{ReleaseAsset, sha256_hex};

use super::*;

/// A release served from memory.
struct Fixture {
    tag: String,
    assets: BTreeMap<String, Vec<u8>>,
    downloads: RefCell<usize>,
}

impl Fixture {
    fn new(tag: &str, assets: &[(&str, Vec<u8>)]) -> Self {
        let mut assets: BTreeMap<String, Vec<u8>> = assets
            .iter()
            .map(|(name, bytes)| ((*name).to_owned(), bytes.clone()))
            .collect();
        let sums = assets
            .iter()
            .map(|(name, bytes)| format!("{}  {name}\n", sha256_hex(bytes)))
            .collect::<String>();
        assets.insert("SHA256SUMS".to_owned(), sums.into_bytes());
        Self {
            tag: tag.to_owned(),
            assets,
            downloads: RefCell::new(0),
        }
    }
}

impl ReleaseSource for Fixture {
    fn release(&self, _tag: Option<&str>) -> Result<Option<ReleaseInfo>> {
        Ok(Some(ReleaseInfo {
            tag_name: self.tag.clone(),
            assets: self
                .assets
                .keys()
                .map(|name| ReleaseAsset {
                    name: name.clone(),
                    browser_download_url: name.clone(),
                })
                .collect(),
        }))
    }

    fn download(&self, url: &str) -> Result<Vec<u8>> {
        *self.downloads.borrow_mut() += 1;
        Ok(self.assets[url].clone())
    }
}

fn scratch() -> PathBuf {
    let path = std::env::temp_dir().join(format!("loom-client-update-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&path).unwrap();
    path
}

fn appimage_name(version: &str) -> String {
    format!("loom-ui-{version}-{}.AppImage", std::env::consts::ARCH)
}

#[test]
fn an_appimage_is_replaced_by_the_verified_newer_image() {
    let directory = scratch();
    let image = directory.join("Loom.AppImage");
    fs::write(&image, b"old").unwrap();
    let install = ClientInstall::AppImage {
        image: image.clone(),
    };
    let release = Fixture::new("v2.0.0", &[(&appimage_name("2.0.0"), b"new".to_vec())]);

    let update = check_for_update(&release, &install, "v1.0.0").unwrap();
    assert_eq!(
        update,
        Some(ClientUpdate::Installed {
            tag: "v2.0.0".to_owned(),
            relaunch: image.clone()
        })
    );
    assert_eq!(fs::read(&image).unwrap(), b"new");
    // Nothing is left beside the image.
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn a_download_that_does_not_match_its_checksum_changes_nothing() {
    let directory = scratch();
    let image = directory.join("Loom.AppImage");
    fs::write(&image, b"old").unwrap();
    let install = ClientInstall::AppImage {
        image: image.clone(),
    };
    let name = appimage_name("2.0.0");
    let mut release = Fixture::new("v2.0.0", &[(&name, b"new".to_vec())]);
    release.assets.insert(name, b"tampered".to_vec());

    assert!(check_for_update(&release, &install, "v1.0.0").is_err());
    assert_eq!(fs::read(&image).unwrap(), b"old");
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn nothing_is_downloaded_unless_the_release_is_newer_and_installable() {
    let release = Fixture::new("v1.0.0", &[]);
    let managed = ClientInstall::Managed;
    assert_eq!(
        check_for_update(&release, &managed, "v1.0.0").unwrap(),
        None
    );
    assert_eq!(
        check_for_update(&release, &managed, "v1.1.0").unwrap(),
        None
    );
    // A packaged install is told, and nothing is fetched.
    assert_eq!(
        check_for_update(&release, &managed, "v0.9.0").unwrap(),
        Some(ClientUpdate::Available {
            tag: "v1.0.0".to_owned()
        })
    );
    assert_eq!(*release.downloads.borrow(), 0);
}

#[cfg(unix)]
fn tarball(files: &[(&str, &[u8])]) -> Vec<u8> {
    let directory = scratch();
    for (name, bytes) in files {
        fs::write(directory.join(name), bytes).unwrap();
    }
    let output = directory.join("archive.tar.gz");
    let status = Command::new("tar")
        .arg("-czf")
        .arg(&output)
        .arg("-C")
        .arg(&directory)
        .args(files.iter().map(|(name, _)| name))
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = fs::read(output).unwrap();
    fs::remove_dir_all(directory).unwrap();
    bytes
}

#[cfg(unix)]
#[test]
fn an_archive_install_replaces_the_client_and_the_server_beside_it() {
    let directory = scratch();
    let executable = directory.join("loom-ui");
    let server = directory.join("loom-server");
    fs::write(&executable, b"old ui").unwrap();
    fs::write(&server, b"old server").unwrap();
    let install = ClientInstall::Directory {
        executable: executable.clone(),
    };
    let platform = host_platform().unwrap();
    let name = format!("loom-ui-v2.0.0-{platform}.tar.gz");
    let archive = tarball(&[("loom-ui", b"new ui"), ("loom-server", b"new server")]);
    let release = Fixture::new("v2.0.0", &[(&name, archive)]);

    check_for_update(&release, &install, "v1.0.0").unwrap();
    assert_eq!(fs::read(&executable).unwrap(), b"new ui");
    assert_eq!(fs::read(&server).unwrap(), b"new server");
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
    fs::remove_dir_all(directory).unwrap();
}

#[cfg(unix)]
#[test]
fn an_archive_missing_a_binary_leaves_the_install_as_it_was() {
    let directory = scratch();
    let executable = directory.join("loom-ui");
    let server = directory.join("loom-server");
    fs::write(&executable, b"old ui").unwrap();
    fs::write(&server, b"old server").unwrap();
    let install = ClientInstall::Directory {
        executable: executable.clone(),
    };
    let name = format!("loom-ui-v2.0.0-{}.tar.gz", host_platform().unwrap());
    let release = Fixture::new("v2.0.0", &[(&name, tarball(&[("loom-server", b"new")]))]);

    assert!(check_for_update(&release, &install, "v1.0.0").is_err());
    assert_eq!(fs::read(&executable).unwrap(), b"old ui");
    assert_eq!(fs::read(&server).unwrap(), b"old server");
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn the_install_kind_follows_where_the_client_runs_from() {
    let directory = scratch();
    let name = client_executable_name();

    assert_eq!(
        ClientInstall::from_parts(&directory.join(name), None, None),
        Some(ClientInstall::Directory {
            executable: directory.join(name)
        })
    );
    assert_eq!(
        ClientInstall::from_parts(&Path::new("/usr/bin").join(name), None, None),
        Some(ClientInstall::Managed)
    );
    assert_eq!(
        ClientInstall::from_parts(&directory.join("other-tool"), None, None),
        None
    );

    let mount = directory.join("mount");
    let image = directory.join("Loom.AppImage");
    assert_eq!(
        ClientInstall::from_parts(
            &mount.join("usr/bin").join(name),
            Some(image.clone()),
            Some(mount.clone())
        ),
        Some(ClientInstall::AppImage {
            image: image.clone()
        })
    );
    // An `APPIMAGE` inherited from some other program is ignored.
    assert_eq!(
        ClientInstall::from_parts(&directory.join(name), Some(image), Some(mount)),
        Some(ClientInstall::Directory {
            executable: directory.join(name)
        })
    );
    fs::remove_dir_all(directory).unwrap();
}
