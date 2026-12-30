use rustix::fs::{Mode, OFlags, openat};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
};

pub(crate) struct Root {
    path: PathBuf,
    dir: File,
}
impl Root {
    pub fn new(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        if !path.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let dir = File::open(&path)?;
        Ok(Self { path, dir })
    }

    pub fn open(&self, id: &str) -> io::Result<Local> {
        let path = std::env::current_dir()?.join(id);
        // An outside link to an internal file stays outside the allowed directory.
        if !path.starts_with(&self.path) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let canonical = path.canonicalize()?;
        let relative = canonical
            .strip_prefix(&self.path)
            .map_err(|_| io::ErrorKind::PermissionDenied)?;
        let file = self.open_relative(relative)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Local(file, meta.len()))
    }

    // DynamicUser blocks openat2. After resolution, no component must
    // be able to redirect the rest of the opening through a new link.
    fn open_relative(&self, relative: &Path) -> io::Result<File> {
        let mut dir = None;
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            let Component::Normal(name) = part else {
                return Err(io::ErrorKind::PermissionDenied.into());
            };
            let last = parts.peek().is_none();
            let flags = if last {
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY
            } else {
                OFlags::PATH | OFlags::DIRECTORY
            };
            let file = File::from(openat(
                dir.as_ref().unwrap_or(&self.dir),
                name,
                flags | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            )?);
            if last {
                return Ok(file);
            }
            dir = Some(file);
        }
        Err(io::ErrorKind::InvalidInput.into())
    }
}

pub(crate) struct Local(File, u64);
impl Read for Local {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.0.read(out)
    }
}
impl Seek for Local {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.0.seek(pos)
    }
}
impl media::Input for Local {
    fn size(&self) -> Option<u64> {
        Some(self.1)
    }
    fn is_seekable(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::ErrorKind::PermissionDenied, os::unix::fs::symlink};

    fn fixture(test: impl FnOnce(&Root, &Path) -> io::Result<()>) -> io::Result<()> {
        let base = std::env::temp_dir().join(format!("lvrs-local-{}", rand::random::<u64>()));
        fs::create_dir(&base)?;
        let base = base.canonicalize()?;
        fs::create_dir_all(base.join("music/album"))?;
        fs::write(base.join("music/album/track"), b"audio")?;
        fs::write(base.join("track"), b"outside")?;
        let root = Root::new(&base.join("music"))?;
        let result = test(&root, &base);
        fs::remove_dir_all(base)?;
        result
    }

    fn read(root: &Root, name: &Path) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        root.open(name.to_str().expect("test path"))?
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    #[test]
    fn regular_file() -> io::Result<()> {
        fixture(|root, _| {
            assert_eq!(read(root, &root.path.join("album/track"))?, b"audio");
            Ok(())
        })
    }

    #[test]
    fn relative_link_inside() -> io::Result<()> {
        fixture(|root, _| {
            let link = root.path.join("link");
            symlink("album/track", &link)?;
            assert_eq!(read(root, &link)?, b"audio");
            Ok(())
        })
    }

    #[test]
    fn absolute_link_inside() -> io::Result<()> {
        fixture(|root, _| {
            let link = root.path.join("link");
            symlink(root.path.join("album/track"), &link)?;
            assert_eq!(read(root, &link)?, b"audio");
            Ok(())
        })
    }

    #[test]
    fn link_to_outside() -> io::Result<()> {
        fixture(|root, base| {
            let link = root.path.join("link");
            symlink(base.join("track"), &link)?;
            assert_eq!(
                read(root, &link).expect_err("external target").kind(),
                PermissionDenied
            );
            Ok(())
        })
    }

    #[test]
    fn outside_link_to_inside() -> io::Result<()> {
        fixture(|root, base| {
            let link = base.join("link");
            symlink(root.path.join("album/track"), &link)?;
            assert_eq!(
                read(root, &link).expect_err("external link").kind(),
                PermissionDenied
            );
            Ok(())
        })
    }

    #[test]
    fn parent_outside() -> io::Result<()> {
        fixture(|root, _| {
            let path = root.path.join("../track");
            assert_eq!(
                read(root, &path).expect_err("parent").kind(),
                PermissionDenied
            );
            assert_eq!(
                root.open_relative(Path::new("../track"))
                    .expect_err("parent")
                    .kind(),
                PermissionDenied
            );
            Ok(())
        })
    }

    #[test]
    fn directory_replaced_after_resolution() -> io::Result<()> {
        fixture(|root, base| {
            let path = root.path.join("album/track").canonicalize()?;
            let relative = path.strip_prefix(&root.path).expect("internal path");
            fs::rename(root.path.join("album"), root.path.join("saved"))?;
            symlink(base, root.path.join("album"))?;
            assert!(root.open_relative(relative).is_err());
            Ok(())
        })
    }

    #[test]
    fn file_replaced_after_resolution() -> io::Result<()> {
        fixture(|root, base| {
            let path = root.path.join("album/track").canonicalize()?;
            let relative = path.strip_prefix(&root.path).expect("internal path");
            fs::remove_file(&path)?;
            symlink(base.join("track"), &path)?;
            assert!(root.open_relative(relative).is_err());
            Ok(())
        })
    }
}
