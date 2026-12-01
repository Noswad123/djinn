//! Small anchored Linux filesystem boundary. All paths are traversed component by
//! component with NOFOLLOW; store-relative names are runtime constants or hashes.
use super::{dto, Error, Result};
use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    #[serde(with = "local_u64")]
    pub dev: u64,
    #[serde(with = "local_u64")]
    pub ino: u64,
}
// OS identities are not shared-wire safe-uint values. Canonical decimal strings
// preserve all u64 bits while keeping the shared parser completely unchanged.
mod local_u64 {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(n: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&n.to_string())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        let s = String::deserialize(d)?;
        let n = s.parse::<u64>().map_err(serde::de::Error::custom)?;
        if n.to_string() != s {
            return Err(serde::de::Error::custom("noncanonical local u64"));
        }
        Ok(n)
    }
}
impl Identity {
    pub fn of(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
        }
    }
}
pub struct Dir(pub File);
fn c(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| Error::Invalid("unsafe_path"))
}
fn opened(fd: i32) -> Result<File> {
    if fd < 0 {
        Err(Error::Unknown("filesystem_unavailable"))
    } else {
        // SAFETY: a successful open/openat returns a new owned descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}
impl Dir {
    pub fn absolute(path: &Path) -> Result<Self> {
        let path = path.to_str().ok_or(Error::Invalid("utf8_path_required"))?;
        dto::path(path, true)?;
        let mut dir = Self(
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open("/")
                .map_err(|_| Error::Unknown("root_unavailable"))?,
        );
        for segment in path[1..].split('/') {
            dir = dir.child(segment)?;
        }
        Ok(dir)
    }
    pub fn child(&self, name: &str) -> Result<Self> {
        let name = c(name)?;
        // SAFETY: owned directory fd and NUL-terminated component; no symlinks.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        Ok(Self(opened(fd)?))
    }
    pub fn create_private(path: &Path) -> Result<(Self, bool)> {
        dto::path(
            path.to_str().ok_or(Error::Invalid("utf8_path_required"))?,
            true,
        )?;
        let parent = Self::absolute(
            path.parent()
                .ok_or(Error::Invalid("store_parent_required"))?,
        )?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(Error::Invalid("invalid_store"))?;
        dto::path(name, false)?;
        let name_c = c(name)?;
        // SAFETY: valid parent fd and single component, private initial mode.
        let created = unsafe { libc::mkdirat(parent.0.as_raw_fd(), name_c.as_ptr(), 0o700) } == 0;
        if !created && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST) {
            return Err(Error::Unknown("store_create_failed"));
        }
        parent.sync()?;
        let dir = parent.child(name)?;
        dir.private()?;
        Ok((dir, created))
    }
    pub fn private(&self) -> Result<()> {
        let m = self
            .0
            .metadata()
            .map_err(|_| Error::Unknown("store_metadata"))?;
        // SAFETY: geteuid has no preconditions.
        if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err(Error::Unknown("store_not_private"));
        }
        Ok(())
    }
    pub fn identity(&self) -> Result<Identity> {
        Ok(Identity::of(
            &self
                .0
                .metadata()
                .map_err(|_| Error::Unknown("root_metadata"))?,
        ))
    }
    pub fn present(&self, name: &str) -> Result<bool> {
        let name = c(name)?;
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: valid anchored directory, NUL-terminated component/stat output.
        let rc = unsafe {
            libc::fstatat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc == 0 {
            Ok(true)
        } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
            Ok(false)
        } else {
            Err(Error::Unknown("filesystem_unavailable"))
        }
    }
    pub fn open(&self, name: &str, flags: i32, mode: u32) -> Result<File> {
        dto::path(name, false)?;
        if name.contains('/') {
            return Err(Error::Invalid("single_component_required"));
        }
        let name = c(name)?;
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: valid anchored fd, NUL-terminated component and stat output.
        let rc = unsafe {
            libc::fstatat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc == 0 {
            // SAFETY: fstatat initialized st on success.
            let st = unsafe { st.assume_init() };
            if st.st_mode & libc::S_IFMT != libc::S_IFREG || st.st_nlink != 1 {
                return Err(Error::Invalid("unsafe_regular_file"));
            }
        } else if flags & libc::O_CREAT == 0
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT)
        {
            return Err(Error::Unknown("filesystem_unavailable"));
        }
        // SAFETY: fixed relative component and valid anchored fd. NONBLOCK keeps
        // FIFO/device substitutions from blocking before the regular-file check.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
                mode,
            )
        };
        let f = opened(fd)?;
        regular(&f)?;
        Ok(f)
    }
    pub fn file(&self, path: &str) -> Result<File> {
        dto::path(path, false)?;
        let mut parts = path.rsplitn(2, '/');
        let leaf = parts.next().expect("nonempty");
        if let Some(parent) = parts.next() {
            let mut dir = Self(
                self.0
                    .try_clone()
                    .map_err(|_| Error::Unknown("root_clone"))?,
            );
            for part in parent.split('/') {
                dir = dir.child(part)?;
            }
            dir.open(leaf, libc::O_RDONLY, 0)
        } else {
            self.open(leaf, libc::O_RDONLY, 0)
        }
    }
    pub fn read(&self, name: &str, cap: usize) -> Result<Vec<u8>> {
        let f = self.open(name, libc::O_RDONLY, 0)?;
        private_file(&f)?;
        read(f, cap, Instant::now() + Duration::from_secs(3))
    }
    pub fn sync(&self) -> Result<()> {
        self.0
            .sync_all()
            .map_err(|_| Error::Unknown("durability_unconfirmed"))
    }
    pub fn reconfirm(&self, name: &str) -> Result<()> {
        let f = self.open(name, libc::O_RDONLY, 0)?;
        private_file(&f)?;
        #[cfg(test)]
        fault("reconfirm_before_sync")?;
        f.sync_all()
            .map_err(|_| Error::Unknown("durability_unconfirmed"))?;
        self.sync()
    }
    pub fn unlink(&self, name: &str) {
        if let Ok(name) = c(name) {
            // SAFETY: runtime-owned temporary component under anchored directory.
            unsafe {
                libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0);
            }
        }
    }
    pub fn publish(&self, bytes: &[u8]) -> Result<()> {
        // Serialized by authority.lock. A stale temporary is never authority.
        // Only this exact runtime-owned filename is replaceable.
        self.unlink("authority.pending");
        let result = (|| {
            let mut f = self.open(
                "authority.pending",
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o600,
            )?;
            f.write_all(bytes)
                .map_err(|_| Error::Unknown("durability_unconfirmed"))?;
            f.sync_all()
                .map_err(|_| Error::Unknown("durability_unconfirmed"))?;
            #[cfg(test)]
            fault("before_rename")?;
            let from = c("authority.pending")?;
            let to = c("authority.json")?;
            // SAFETY: both names under the same pinned private directory.
            if unsafe {
                libc::renameat(
                    self.0.as_raw_fd(),
                    from.as_ptr(),
                    self.0.as_raw_fd(),
                    to.as_ptr(),
                )
            } != 0
            {
                return Err(Error::Unknown("durability_unconfirmed"));
            }
            #[cfg(test)]
            fault("after_rename")?;
            self.sync()?;
            #[cfg(test)]
            fault("after_sync")?;
            Ok(())
        })();
        self.unlink("authority.pending");
        result
    }
    pub fn artifact(&self, name: &str, bytes: &[u8]) -> Result<()> {
        let mut f = self.open(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600)?;
        f.write_all(bytes)
            .map_err(|_| Error::Unknown("artifact_write_failed"))?;
        #[cfg(test)]
        fault("artifact_before_sync")?;
        f.sync_all()
            .map_err(|_| Error::Unknown("durability_unconfirmed"))?;
        self.sync()
    }
    pub fn lock(&self) -> Result<Lock> {
        let f = self.open("authority.lock", libc::O_RDWR | libc::O_CREAT, 0o600)?;
        private_file(&f)?;
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            // SAFETY: valid owned file descriptor. Drop releases the flock.
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Lock(f));
            }
            if Instant::now() >= end {
                return Err(Error::Unknown("authority_busy"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
#[cfg(test)]
thread_local! { static FAULT: std::cell::RefCell<Option<&'static str>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
pub(super) fn fail_next(point: &'static str) {
    FAULT.with(|p| *p.borrow_mut() = Some(point));
}
#[cfg(test)]
fn fault(point: &str) -> Result<()> {
    FAULT.with(|p| {
        if *p.borrow() == Some(point) {
            *p.borrow_mut() = None;
            Err(Error::Unknown("durability_unconfirmed"))
        } else {
            Ok(())
        }
    })
}
pub struct Lock(#[allow(dead_code)] File);
pub fn regular(f: &File) -> Result<Metadata> {
    let m = f.metadata().map_err(|_| Error::Unknown("file_metadata"))?;
    if !m.is_file() || m.nlink() != 1 {
        return Err(Error::Invalid("unsafe_regular_file"));
    }
    Ok(m)
}
pub fn private_file(f: &File) -> Result<()> {
    let m = regular(f)?;
    // SAFETY: geteuid has no preconditions.
    if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err(Error::Unknown("file_not_private"));
    }
    Ok(())
}
pub fn read(mut f: File, cap: usize, deadline: Instant) -> Result<Vec<u8>> {
    let before = regular(&f)?;
    if before.len() > cap as u64 {
        return Err(Error::Invalid("byte_limit"));
    }
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        if Instant::now() >= deadline {
            return Err(Error::Invalid("deadline"));
        }
        let n = f
            .read(&mut buf)
            .map_err(|_| Error::Unknown("read_failed"))?;
        if n == 0 {
            break;
        }
        if out.len() + n > cap {
            return Err(Error::Invalid("byte_limit"));
        }
        out.extend_from_slice(&buf[..n]);
    }
    let after = regular(&f)?;
    if Identity::of(&before) != Identity::of(&after)
        || before.len() != after.len()
        || (
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec(),
        ) != (
            after.mtime(),
            after.mtime_nsec(),
            after.ctime(),
            after.ctime_nsec(),
        )
    {
        return Err(Error::Invalid("source_drift"));
    }
    Ok(out)
}
