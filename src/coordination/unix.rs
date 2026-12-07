use std::{
    env,
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const SOCKET_NAME: &str = "broker.sock";
const LOCK_NAME: &str = "broker.lock";
const STARTUP_WAIT: Duration = Duration::from_secs(2);
const STARTUP_RETRY: Duration = Duration::from_millis(5);

pub(crate) enum Join {
    Client(UnixStream),
    Host(Host),
}

pub(crate) struct Host {
    pub(crate) listener: UnixListener,
    socket_path: PathBuf,
    socket_identity: (u64, u64),
    _lock: File,
}

impl Drop for Host {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.socket_path).is_ok_and(|metadata| {
            metadata.file_type().is_socket()
                && (metadata.dev(), metadata.ino()) == self.socket_identity
        }) {
            let _ = fs::remove_file(&self.socket_path);
        }
    }
}

#[expect(dead_code)]
pub(crate) fn join_or_host() -> io::Result<Join> {
    let root = private_root()?;
    join_or_host_in(&root)
}

pub(crate) fn authenticate(stream: &UnixStream) -> io::Result<()> {
    if peer_uid(stream)? == unsafe { libc::geteuid() } {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "coordination peer belongs to another user",
        ))
    }
}

fn join_or_host_in(root: &Path) -> io::Result<Join> {
    let uid = unsafe { libc::geteuid() };
    validate_private_directory(root, &fs::symlink_metadata(root)?, uid)?;
    let socket_path = root.join(SOCKET_NAME);

    if let Some(stream) = try_connect(&socket_path, uid)? {
        return Ok(Join::Client(stream));
    }

    let lock_path = root.join(LOCK_NAME);
    let lock = open_lock(&lock_path, uid)?;
    let deadline = Instant::now() + STARTUP_WAIT;
    loop {
        if let Some(stream) = try_connect(&socket_path, uid)? {
            return Ok(Join::Client(stream));
        }
        if try_lock(&lock)? {
            validate_lock(&lock_path, &lock, uid)?;
            if let Some(stream) = clear_stale_endpoint(&socket_path, uid)? {
                return Ok(Join::Client(stream));
            }
            return bind_host(socket_path, lock, uid).map(Join::Host);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "coordination broker did not publish its endpoint",
            ));
        }
        thread::sleep(STARTUP_RETRY);
    }
}

#[expect(dead_code)]
fn private_root() -> io::Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let base = env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp").join(format!("elio-{uid}")));
    prepare_private_root(&base, uid)
}

fn prepare_private_root(base: &Path, uid: libc::uid_t) -> io::Result<PathBuf> {
    if !base.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "coordination runtime directory must be absolute",
        ));
    }
    ensure_private_directory(base, uid)?;
    let app = base.join("elio");
    ensure_private_directory(&app, uid)?;
    let root = app.join("coordination");
    ensure_private_directory(&root, uid)?;
    Ok(root)
}

fn ensure_private_directory(path: &Path, uid: libc::uid_t) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => validate_private_directory(path, &metadata, uid),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match fs::create_dir(path) {
                Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(0o700))?,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            validate_private_directory(path, &fs::symlink_metadata(path)?, uid)
        }
        Err(error) => Err(error),
    }
}

fn validate_private_directory(
    path: &Path,
    metadata: &fs::Metadata,
    uid: libc::uid_t,
) -> io::Result<()> {
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || metadata.uid() != uid
        || metadata.mode() & 0o777 != 0o700
    {
        return Err(unsafe_path(
            path,
            "directory must be owned by this user with mode 0700",
        ));
    }
    Ok(())
}

fn open_lock(path: &Path, uid: libc::uid_t) -> io::Result<File> {
    let (file, created) = match open_lock_file(path, true) {
        Ok(file) => (file, true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            (open_lock_file(path, false)?, false)
        }
        Err(error) => return Err(error),
    };
    if created {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    validate_lock(path, &file, uid)?;
    Ok(file)
}

fn open_lock_file(path: &Path, create_new: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600);
    if create_new {
        options.create_new(true);
    }
    options.open(path)
}

fn validate_lock(path: &Path, file: &File, uid: libc::uid_t) -> io::Result<()> {
    let file_metadata = file.metadata()?;
    let path_metadata = fs::symlink_metadata(path)?;
    if !file_metadata.is_file()
        || file_metadata.uid() != uid
        || file_metadata.mode() & 0o777 != 0o600
        || path_metadata.file_type().is_symlink()
        || !path_metadata.is_file()
        || path_metadata.uid() != uid
        || path_metadata.mode() & 0o777 != 0o600
        || (file_metadata.dev(), file_metadata.ino()) != (path_metadata.dev(), path_metadata.ino())
    {
        return Err(unsafe_path(path, "unsafe coordination lock file"));
    }
    Ok(())
}

fn try_lock(file: &File) -> io::Result<bool> {
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        Ok(false)
    } else {
        Err(error)
    }
}

fn try_connect(path: &Path, uid: libc::uid_t) -> io::Result<Option<UnixStream>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    validate_socket(path, &metadata, uid)?;
    match UnixStream::connect(path) {
        Ok(stream) => {
            authenticate(&stream)?;
            Ok(Some(stream))
        }
        Err(error) if stale_connect_error(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn clear_stale_endpoint(path: &Path, uid: libc::uid_t) -> io::Result<Option<UnixStream>> {
    let before = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    validate_socket(path, &before, uid)?;
    let identity = (before.dev(), before.ino());
    match UnixStream::connect(path) {
        Ok(stream) => {
            authenticate(&stream)?;
            Ok(Some(stream))
        }
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            let after = fs::symlink_metadata(path)?;
            validate_socket(path, &after, uid)?;
            if (after.dev(), after.ino()) != identity {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "coordination endpoint changed during stale check",
                ));
            }
            fs::remove_file(path)?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn bind_host(path: PathBuf, lock: File, uid: libc::uid_t) -> io::Result<Host> {
    let pending = path.with_file_name("broker.pending.sock");
    if clear_stale_endpoint(&pending, uid)?.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "another coordination endpoint is being published",
        ));
    }
    let listener = UnixListener::bind(&pending)?;
    let created = fs::symlink_metadata(&pending)?;
    let identity = (created.dev(), created.ino());
    let result = (|| {
        if !created.file_type().is_socket() || created.uid() != uid {
            return Err(unsafe_path(
                &pending,
                "unsafe newly-created coordination endpoint",
            ));
        }
        fs::set_permissions(&pending, fs::Permissions::from_mode(0o600))?;
        let metadata = fs::symlink_metadata(&pending)?;
        validate_socket(&pending, &metadata, uid)?;
        if (metadata.dev(), metadata.ino()) != identity {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "coordination endpoint changed while binding",
            ));
        }
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "coordination endpoint appeared while binding",
                ));
            }
            Err(error) => return Err(error),
        }
        fs::rename(&pending, &path)?;
        let published = fs::symlink_metadata(&path)?;
        validate_socket(&path, &published, uid)?;
        if (published.dev(), published.ino()) != identity {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "coordination endpoint changed while publishing",
            ));
        }
        Ok(())
    })();
    if let Err(error) = result {
        drop(listener);
        remove_if_same(&pending, identity);
        remove_if_same(&path, identity);
        return Err(error);
    }
    Ok(Host {
        listener,
        socket_path: path,
        socket_identity: identity,
        _lock: lock,
    })
}

fn validate_socket(path: &Path, metadata: &fs::Metadata, uid: libc::uid_t) -> io::Result<()> {
    if metadata.file_type().is_symlink()
        || !metadata.file_type().is_socket()
        || metadata.uid() != uid
        || metadata.mode() & 0o777 != 0o600
    {
        return Err(unsafe_path(path, "unsafe coordination socket"));
    }
    Ok(())
}

fn remove_if_same(path: &Path, identity: (u64, u64)) {
    if fs::symlink_metadata(path).is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == identity)
    {
        let _ = fs::remove_file(path);
    }
}

fn stale_connect_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

fn unsafe_path(path: &Path, reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{reason}: {}", path.display()),
    )
}

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> io::Result<libc::uid_t> {
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if length != std::mem::size_of::<libc::ucred>() as libc::socklen_t {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kernel returned malformed peer credentials",
        ));
    }
    Ok(credentials.uid)
}

#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn peer_uid(stream: &UnixStream) -> io::Result<libc::uid_t> {
    let mut uid = 0;
    let mut gid = 0;
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::symlink,
        sync::{
            Arc, Barrier,
            atomic::{AtomicU64, Ordering},
        },
    };

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let path = Path::new("/tmp").join(format!(
                "elio-coordination-{label}-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rejects_symlink_wrong_owner_and_unsafe_permissions() {
        let base = TestDir::new("unsafe-root");
        let target = TestDir::new("symlink-target");
        let uid = unsafe { libc::geteuid() };

        symlink(target.path(), base.path().join("elio")).unwrap();
        assert!(prepare_private_root(base.path(), uid).is_err());
        fs::remove_file(base.path().join("elio")).unwrap();

        assert!(prepare_private_root(base.path(), uid.wrapping_add(1)).is_err());

        fs::set_permissions(base.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare_private_root(base.path(), uid).is_err());
    }

    #[test]
    fn two_contenders_elect_one_host_and_re_elect_after_exit() {
        let base = TestDir::new("contenders");
        let uid = unsafe { libc::geteuid() };
        let root = prepare_private_root(base.path(), uid).unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let contenders: Vec<_> = (0..2)
            .map(|_| {
                let root = root.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    join_or_host_in(&root)
                })
            })
            .collect();
        barrier.wait();
        let mut results = contenders.into_iter().map(|thread| thread.join().unwrap());
        let first = results.next().unwrap().unwrap();
        let second = results.next().unwrap().unwrap();
        let (host, client) = match (first, second) {
            (Join::Host(host), Join::Client(client)) | (Join::Client(client), Join::Host(host)) => {
                (host, client)
            }
            _ => panic!("expected exactly one coordination host"),
        };

        let (accepted, _) = host.listener.accept().unwrap();
        authenticate(&accepted).unwrap();
        authenticate(&client).unwrap();
        drop(accepted);
        drop(client);
        drop(host);
        assert!(!root.join(SOCKET_NAME).exists());

        assert!(matches!(join_or_host_in(&root).unwrap(), Join::Host(_)));
    }

    #[test]
    fn stale_endpoint_is_validated_and_replaced() {
        let base = TestDir::new("stale");
        let uid = unsafe { libc::geteuid() };
        let root = prepare_private_root(base.path(), uid).unwrap();
        let socket = root.join(SOCKET_NAME);
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        drop(listener);

        assert!(matches!(join_or_host_in(&root).unwrap(), Join::Host(_)));
    }

    #[test]
    fn live_endpoint_is_joined_without_unlinking_and_peer_is_authenticated() {
        let base = TestDir::new("live");
        let uid = unsafe { libc::geteuid() };
        let root = prepare_private_root(base.path(), uid).unwrap();
        let socket = root.join(SOCKET_NAME);
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();

        let client = match join_or_host_in(&root).unwrap() {
            Join::Client(client) => client,
            Join::Host(_) => panic!("live endpoint was replaced"),
        };
        assert!(socket.exists());
        let (accepted, _) = listener.accept().unwrap();
        authenticate(&client).unwrap();
        authenticate(&accepted).unwrap();
    }

    #[test]
    fn unsafe_stale_endpoint_is_not_unlinked() {
        let base = TestDir::new("unsafe-stale");
        let uid = unsafe { libc::geteuid() };
        let root = prepare_private_root(base.path(), uid).unwrap();
        let socket = root.join(SOCKET_NAME);
        let listener = UnixListener::bind(&socket).unwrap();
        drop(listener);
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o666)).unwrap();

        assert!(join_or_host_in(&root).is_err());
        assert!(socket.exists());
    }
}
