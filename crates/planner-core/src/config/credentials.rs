//! A profile owns the credential file named after it. All credential writers use the same lock.
use super::{revision, workspace::no_link};
use crate::{Error, Result};
use fs2::FileExt;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn lock_path(directory: &Path, profile: &str) -> PathBuf {
    let name = format!("{profile}.auth-lock");
    if name.encode_utf16().count() <= 255 {
        directory.join(name)
    } else {
        directory.join(format!(
            ".{}.credential-lock",
            revision(profile.to_lowercase().as_bytes())
        ))
    }
}

pub(crate) struct CredentialEdit {
    source: PathBuf,
    destination: Option<PathBuf>,
    _locks: Vec<fs::File>,
}

impl CredentialEdit {
    pub(crate) fn lock(directory: &Path, old: &str, new: Option<&str>) -> Result<Option<Self>> {
        if !super::valid_profile_name(old)
            || new.is_some_and(|name| !super::valid_profile_name(name))
        {
            return Err(Error::Invalid("invalid credential owner".into()));
        }
        for path in directory.ancestors() {
            no_link(path)?;
        }
        if !directory.try_exists()? {
            return Ok(None);
        }
        let source = directory.join(format!("{old}.json"));
        let destination = new.map(|name| directory.join(format!("{name}.json")));
        let mut locks = Vec::new();
        let mut paths = vec![lock_path(directory, old)];
        paths.extend(new.map(|name| lock_path(directory, name)));
        paths.dedup_by(|a, b| {
            a == b
                || cfg!(windows)
                    && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
        });
        for path in paths {
            no_link(&path)?;
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            FileExt::try_lock_exclusive(&file).map_err(|e| {
                if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
                    Error::Conflict("credential is in use; retry the profile edit".into())
                } else {
                    e.into()
                }
            })?;
            locks.push(file);
        }
        no_link(&source)?;
        if let Some(path) = &destination {
            no_link(path)?;
        }
        Ok(Some(Self {
            source,
            destination,
            _locks: locks,
        }))
    }

    fn same_windows_name(&self, destination: &Path) -> Result<bool> {
        if !cfg!(windows)
            || self.source.to_string_lossy().to_lowercase()
                != destination.to_string_lossy().to_lowercase()
            || !self.source.try_exists()?
            || !destination.try_exists()?
        {
            return Ok(false);
        }
        Ok(fs::canonicalize(&self.source)? == fs::canonicalize(destination)?)
    }

    pub(crate) fn planned(&self) -> Result<bool> {
        if let Some(destination) = &self.destination
            && destination.try_exists()?
            && !self.same_windows_name(destination)?
        {
            return Err(Error::Conflict(
                "credential already exists for the new profile name".into(),
            ));
        }
        match fs::metadata(&self.source) {
            Ok(meta) if meta.is_file() => Ok(true),
            Ok(_) => Err(Error::Invalid(
                "profile credential must be a regular file".into(),
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub(crate) fn finish(&self) -> Result<()> {
        let Some(destination) = &self.destination else {
            return match fs::remove_file(&self.source) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => Ok(result?),
            };
        };
        if self.same_windows_name(destination)? {
            fs::rename(&self.source, destination)?;
        } else if self.source.try_exists()? {
            // Keep the existing private file and its ACL; a failed move must never unlink the source.
            let mut file = tempfile::TempPath::try_from_path(&self.source)?;
            file.disable_cleanup(true);
            file.persist_noclobber(destination)
                .map_err(|e| Error::Io(e.error))?;
        } else if !destination.is_file() {
            return Err(Error::Conflict(
                "credential missing during profile rename".into(),
            ));
        }
        Ok(())
    }
}
