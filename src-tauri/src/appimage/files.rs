//! Stage changes beside each destination and keep the previous files until the
//! replacement process signals readiness. Never follow destination symlinks.
use super::*;
use std::io::Read;
use tempfile::TempDir;

pub(super) fn regular(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(Some(m)),
        Ok(_) => Err(io::Error::other(format!(
            "Expected a regular file at {}",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn read(path: &Path) -> io::Result<Option<String>> {
    let Some(m) = regular(path)? else {
        return Ok(None);
    };
    if m.len() > 1024 * 1024 {
        return Err(io::Error::other("Launcher file too large to preview"));
    }
    fs::read_to_string(path).map(Some)
}

pub(super) fn stamp(path: &Path) -> io::Result<Option<String>> {
    Ok(regular(path)?.map(|m| {
        format!(
            "{}:{}:{}:{}:{}",
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec()
        )
    }))
}

pub(super) fn stage(dest: &Path) -> io::Result<NamedTempFile> {
    let dir = dest.parent().unwrap();
    fs::create_dir_all(dir)?;
    NamedTempFile::new_in(dir)
}

pub(super) fn stage_image(source: &Path, dest: &Path) -> io::Result<NamedTempFile> {
    let mut tmp = stage(dest)?;
    let mut input = fs::File::open(source)?;
    let size = io::copy(&mut input, &mut tmp)?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    tmp.as_file().sync_all()?;
    if size == 0 || size != input.metadata()?.len() {
        return Err(io::Error::other("Incomplete AppImage copy"));
    }
    let mut a = fs::File::open(source)?;
    let mut b = tmp.reopen()?;
    let mut left = vec![0; 1024 * 256];
    let mut right = left.clone();
    loop {
        let n = a.read(&mut left)?;
        if n == 0 {
            break;
        }
        b.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Err(io::Error::other("AppImage verification failed"));
        }
    }
    Ok(tmp)
}

#[derive(Default)]
pub(super) struct Changes(Vec<(PathBuf, Option<TempDir>)>);
impl Changes {
    pub fn replace(&mut self, path: &Path, new: Option<NamedTempFile>) -> io::Result<()> {
        let backup = if regular(path)?.is_some() {
            let dir = tempfile::tempdir_in(path.parent().unwrap())?;
            fs::rename(path, dir.path().join("previous"))?;
            Some(dir)
        } else {
            None
        };
        if let Some(tmp) = new {
            if let Err(err) = tmp.persist_noclobber(path) {
                if let Some(dir) = backup {
                    if fs::hard_link(dir.path().join("previous"), path).is_err() {
                        log::error!("Backup retained at {}", dir.keep().display());
                    }
                }
                return Err(err.error);
            }
        }
        self.0.push((path.into(), backup));
        Ok(())
    }

    pub fn write(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut tmp = stage(path)?;
        tmp.write_all(bytes)?;
        tmp.as_file().sync_all()?;
        self.replace(path, Some(tmp))
    }
    pub fn commit(mut self) {
        self.0.clear()
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        for (path, backup) in self.0.drain(..).rev() {
            if let Some(dir) = backup {
                if let Err(e) = fs::rename(dir.path().join("previous"), &path) {
                    log::error!(
                        "Cannot restore {}: {e}. Backup in {}",
                        path.display(),
                        dir.keep().display()
                    );
                }
            } else {
                let _ = fs::remove_file(path);
            }
        }
    }
}
