//! Downloads files from servers: with the functions of Windows, or with `curl` on other systems. Libraries for encrypted
//! connections need a C compiler, which this project avoids.

use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use ripper_core::io::Bytes;
use ripper_core::remote::{RemoteBundle, Values, fill, safe_path};

/// What the window and the threads which download know of each other
#[derive(Default)]
pub struct Transfer {
    pub loaded: AtomicU64,
    /// How many files are complete
    pub files: AtomicUsize,
    pub is_cancelled: AtomicBool,
}

impl Transfer {
    pub fn cancel(&self) {
        self.is_cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.is_cancelled.load(Ordering::Relaxed)
    }

    pub fn add(&self, count: usize) {
        self.loaded.fetch_add(count as u64, Ordering::Relaxed);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The answer of the server, such as 404. `curl` only tells that it was an error.
    #[cfg_attr(not(windows), allow(dead_code))]
    Status(u32),
    Cancelled,
    Other(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Status(404) => write!(f, "The server does not have this file (error 404)."),
            Self::Status(status) => write!(f, "The server has answered with the error {status}."),
            Self::Cancelled => write!(f, "Cancelled"),
            Self::Other(text) => write!(f, "{text}"),
        }
    }
}

fn other(text: impl fmt::Display) -> Failure {
    Failure::Other(text.to_string())
}

/// Takes the parts of a file while it is downloaded.
type Sink<'a> = dyn FnMut(&[u8]) -> Result<(), Failure> + 'a;

/// The largest list of bundles
const MAX_LIST: u64 = 256 << 20;
/// Browsers use a similar number of connections.
const THREADS: usize = 6;
/// So many files fail before the others are not tried any more, if none could be downloaded.
const MAX_FAILURES: usize = 12;

/// Downloads a file into memory.
pub fn fetch(address: &str, limit: u64, transfer: &Transfer) -> Result<Vec<u8>, Failure> {
    let mut result = Vec::new();
    fetch_parts(address, limit, transfer, &mut |part| {
        result.extend_from_slice(part);
        Ok(())
    })?;
    Ok(result)
}

/// Downloads a list of bundles.
pub fn fetch_list(address: &str) -> ripper_core::io::Result<Bytes> {
    let result = fetch(address, MAX_LIST, &Transfer::default());
    result.map(Bytes::from).map_err(|error| ripper_core::io::Error::new(format!("{address}: {error}")))
}

/// A file which should be downloaded
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub name: String,
    pub address: String,
    pub path: PathBuf,
    pub size: Option<u64>,
}

impl Wanted {
    /// Nothing if the address needs a value which is missing
    pub fn new(bundle: &RemoteBundle, values: &Values, folder: &Path) -> Option<Self> {
        let address = fill(&bundle.address, values)?;
        Some(Self { name: bundle.name.clone(), address, path: folder.join(safe_path(&bundle.name)), size: bundle.size })
    }

    /// The size of the file, if it was downloaded before
    fn existing(&self) -> Option<u64> {
        let size = fs::metadata(&self.path).ok().filter(fs::Metadata::is_file)?.len();
        self.size.is_none_or(|wanted| wanted == size).then_some(size)
    }
}

/// Downloads files, and returns the names of those which failed with the reasons. Files which are already there are kept.
pub fn fetch_files(files: &[Wanted], transfer: &Transfer) -> Vec<(String, String)> {
    let (next, failures) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    let work = || {
        while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
            let failed = failures.lock().unwrap().len();
            if transfer.is_cancelled() || (failed >= MAX_FAILURES && transfer.files.load(Ordering::Relaxed) == 0) {
                return;
            }
            if let Some(size) = file.existing() {
                transfer.add(size as usize);
            } else if let Err(failure) = fetch_file(file, transfer) {
                failures.lock().unwrap().push((file.name.clone(), failure.to_string()));
                continue;
            }
            transfer.files.fetch_add(1, Ordering::Relaxed);
        }
    };
    std::thread::scope(|scope| (0..THREADS.min(files.len())).for_each(|_| drop(scope.spawn(work))));
    let mut failures = failures.into_inner().unwrap();
    failures.sort();
    failures
}

fn fetch_file(file: &Wanted, transfer: &Transfer) -> Result<(), Failure> {
    write_whole(&file.path, |target| fetch_parts(&file.address, u64::MAX, transfer, &mut |part| target.write_all(part).map_err(other)))
}

/// Creates a file which only gets its name when it is complete.
pub fn write_whole(path: &Path, write: impl FnOnce(&mut File) -> Result<(), Failure>) -> Result<(), Failure> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).map_err(other)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".part");
    let part = path.with_file_name(name);
    let mut target = File::create(&part).map_err(other)?;
    let result = write(&mut target);
    drop(target);
    let result = result.and_then(|()| fs::rename(&part, path).map_err(other));
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

/// Whether the address is encrypted, the computer, the port and the rest
#[cfg(any(windows, test))]
fn split_address(address: &str) -> Option<(bool, &str, u16, &str)> {
    let (scheme, rest) = address.split_once("://")?;
    let is_secure = match scheme {
        "https" => true,
        "http" => false,
        _ => return None,
    };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (host, port) = match host.split_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (host, if is_secure { 443 } else { 80 }),
    };
    (!host.is_empty()).then_some((is_secure, host, port, if path.is_empty() { "/" } else { path }))
}

/// Writes the characters which addresses cannot have as numbers. Those which are numbers already stay.
fn encoded(address: &str) -> String {
    let mut result = String::with_capacity(address.len());
    for byte in address.split('#').next().unwrap_or_default().bytes() {
        if byte.is_ascii_graphic() && !br#""<>\^`{|}"#.contains(&byte) {
            result.push(byte.into());
        } else {
            result += &format!("%{byte:02X}");
        }
    }
    result
}

/// Downloads a file with `curl`, which comes with macOS and most kinds of Linux.
#[cfg(not(windows))]
fn fetch_parts(address: &str, limit: u64, transfer: &Transfer, sink: &mut Sink) -> Result<(), Failure> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let arguments =
        ["--fail", "--silent", "--location", "--globoff", "--connect-timeout", "10", "--speed-limit", "1", "--speed-time", "30"];
    // An encrypted connection never leads to one which is not.
    let protocols = if address.starts_with("https:") { "=https" } else { "=http,https" };
    let mut command = Command::new("curl");
    command.args(arguments).args(["--proto", protocols, "--user-agent", "RustRipper", "--url", &encoded(address)]);
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|_| other("The program \"curl\" is missing."))?;
    let mut output = child.stdout.take().ok_or_else(|| other("The program \"curl\" does not answer."))?;
    let mut read = || {
        let (mut buffer, mut loaded) = (vec![0u8; 1 << 16], 0);
        loop {
            if transfer.is_cancelled() {
                return Err(Failure::Cancelled);
            }
            let count = output.read(&mut buffer).map_err(other)?;
            if count == 0 {
                return Ok(());
            }
            loaded += count as u64;
            if loaded > limit {
                return Err(other("The answer is too long."));
            }
            sink(&buffer[..count])?;
            transfer.add(count);
        }
    };
    let result = read();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(other)?;
    result?;
    match status.code() {
        Some(0) => Ok(()),
        Some(5..=7) => Err(other("There is no connection to the server.")),
        Some(22) => Err(other("The server does not have this file, or refuses it.")),
        Some(28) => Err(other("The server does not answer.")),
        code => Err(other(format!("The connection failed (error {}).", code.unwrap_or_default()))),
    }
}

/// Downloads a file with the functions of Windows, which know the certificates and the proxy of the computer.
#[cfg(windows)]
fn fetch_parts(address: &str, limit: u64, transfer: &Transfer, sink: &mut Sink) -> Result<(), Failure> {
    use std::ffi::c_void;
    use std::ptr::{from_mut, null, null_mut};
    use std::sync::OnceLock;
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::{Error, HSTRING, PCWSTR, w};

    struct Handle(*mut c_void);

    // SAFETY: Windows allows that several threads use a session at the same time. Other handles stay in one thread.
    unsafe impl Send for Handle {}
    // SAFETY: See above.
    unsafe impl Sync for Handle {}

    impl Handle {
        fn new(handle: *mut c_void) -> Result<Self, Failure> {
            if handle.is_null() { Err(describe(&Error::from_thread())) } else { Ok(Self(handle)) }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: The handle was opened by `Handle::new` and is closed only here.
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }

    /// Windows has no texts for the usual problems with a connection.
    fn describe(error: &Error) -> Failure {
        match error.code().0 & 0xFFFF {
            12002 => other("The server does not answer."),
            12007 | 12029 | 12030 => other("There is no connection to the server."),
            12175 => other("The connection is not secure."),
            code => other(format!("The connection failed (error {code}).")),
        }
    }

    /// The session keeps connections open, which makes many small files much faster.
    static SESSION: OnceLock<Result<Handle, Failure>> = OnceLock::new();

    let address = encoded(address);
    let (is_secure, host, port, path) = split_address(&address).ok_or_else(|| other("The address is wrong."))?;
    let (host, path) = (HSTRING::from(host), HSTRING::from(path));
    let failed = |e: Error| describe(&e);
    let session = SESSION.get_or_init(|| {
        // SAFETY: The texts end with a zero, and the handle is valid.
        unsafe {
            // Only the name of the program is sent.
            let session =
                Handle::new(WinHttpOpen(w!("RustRipper"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
            WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000).map_err(|e| describe(&e))?;
            Ok(session)
        }
    });
    let session = session.as_ref().map_err(Clone::clone)?;
    // SAFETY: The handles are valid until the end of the block, and they are closed in the opposite order. The texts end
    // with a zero, and each buffer is as large as the function is told.
    unsafe {
        let connection = Handle::new(WinHttpConnect(session.0, &host, port, 0))?;
        let flags = if is_secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = Handle::new(WinHttpOpenRequest(connection.0, w!("GET"), &path, PCWSTR::null(), PCWSTR::null(), null(), flags))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(failed)?;
        WinHttpReceiveResponse(request.0, null_mut()).map_err(failed)?;
        let number = |kind: u32| {
            let (mut value, mut size) = (0u32, 4u32);
            let kind = kind | WINHTTP_QUERY_FLAG_NUMBER;
            WinHttpQueryHeaders(request.0, kind, PCWSTR::null(), Some(from_mut(&mut value).cast()), &mut size, null_mut()).map(|()| value)
        };
        match number(WINHTTP_QUERY_STATUS_CODE).map_err(failed)? {
            200 => {}
            status => return Err(Failure::Status(status)),
        }
        // Not every server tells the size, and it does not fit into the number for very large files.
        let expected = number(WINHTTP_QUERY_CONTENT_LENGTH).ok().map(u64::from);
        let (mut buffer, mut loaded) = (vec![0u8; 1 << 16], 0);
        loop {
            if transfer.is_cancelled() {
                return Err(Failure::Cancelled);
            }
            let mut count = 0;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut count).map_err(failed)?;
            if count == 0 {
                return if expected.is_some_and(|size| size != loaded) { Err(other("The connection was interrupted.")) } else { Ok(()) };
            }
            loaded += u64::from(count);
            if loaded > limit {
                return Err(other("The answer is too long."));
            }
            sink(&buffer[..count as usize])?;
            transfer.add(count as usize);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn addresses_are_split() {
        assert_eq!(split_address("https://github.com/a/b?c"), Some((true, "github.com", 443, "/a/b?c")));
        assert_eq!(split_address("http://127.0.0.1:81"), Some((false, "127.0.0.1", 81, "/")));
        assert_eq!(split_address("file:///c"), None);
        assert_eq!(split_address("https:///c"), None);
    }

    #[test]
    fn addresses_are_encoded_once() {
        assert_eq!(encoded("https://a.b/ảnh 1%20[2].png?v=1#top"), "https://a.b/%E1%BA%A3nh%201%20[2].png?v=1");
    }

    /// Answers questions on this computer until the test ends. Other files than the given ones are missing.
    pub fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut question = [0; 2048];
                let count = stream.read(&mut question).unwrap_or_default();
                let question = String::from_utf8_lossy(&question[..count]).into_owned();
                let path = question.split(' ').nth(1).unwrap_or_default();
                let content = files.iter().find(|(name, _)| *name == path).map(|(_, content)| content);
                let status = if content.is_some() { "200 OK" } else { "404 Not Found" };
                let content = content.map(Vec::as_slice).unwrap_or_default();
                let size = content.len();
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(content);
            }
        });
        address
    }

    #[test]
    fn files_are_downloaded() {
        let transfer = Transfer::default();
        let server = serve(vec![("/file", b"hello".to_vec())]);
        let address = format!("{server}/file");
        assert_eq!(fetch(&address, 100, &transfer).unwrap(), b"hello");
        assert_eq!(transfer.loaded.load(Ordering::Relaxed), 5);
        assert!(fetch(&address, 4, &transfer).unwrap_err().to_string().contains("too long"));
        assert!(fetch(&format!("{server}/other"), 100, &transfer).is_err());
        transfer.cancel();
        assert_eq!(fetch(&address, 100, &transfer), Err(Failure::Cancelled));
    }

    #[test]
    fn only_complete_files_are_kept() {
        let folder = std::env::temp_dir().join(format!("rustripper-download-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let server = serve(vec![("/a", b"first".to_vec()), ("/b/c", b"second".to_vec())]);
        let file = |name: &str, size: Option<u64>| Wanted {
            name: name.to_owned(),
            address: format!("{server}/{name}"),
            path: folder.join(safe_path(name)),
            size,
        };
        let files = [file("a", Some(5)), file("b/c", None), file("missing", None)];
        let transfer = Transfer::default();
        let failures = fetch_files(&files, &transfer);
        assert_eq!(failures.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["missing"]);
        assert_eq!((transfer.files.load(Ordering::Relaxed), transfer.loaded.load(Ordering::Relaxed)), (2, 11));
        assert_eq!(fs::read(folder.join("b").join("c")).unwrap(), b"second");
        assert!(!folder.join("missing").exists() && !folder.join("missing.part").exists());
        // Files with the right size are not downloaded again, but others are.
        fs::write(folder.join("a"), "local").unwrap();
        assert!(fetch_files(&files[..1], &Transfer::default()).is_empty());
        assert_eq!(fs::read(folder.join("a")).unwrap(), b"local");
        fs::write(folder.join("a"), "cut").unwrap();
        assert!(fetch_files(&files[..1], &Transfer::default()).is_empty());
        assert_eq!(fs::read(folder.join("a")).unwrap(), b"first");
        fs::remove_dir_all(folder).unwrap();
    }
}
