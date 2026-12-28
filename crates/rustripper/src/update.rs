//! Looks for a new version of the program, and installs it.
//!
//! All of this happens only while the window is open: the program asks once when it starts, unless the user has turned
//! that off, and when a button is clicked. Nothing is downloaded or changed before the user clicks on the button for it,
//! and nothing stays behind after the window is closed.

use std::fmt;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The page of the project, whose releases are the versions
pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
/// The names of the programs in an archive with a release
const PROGRAM: &str = "RustRipper.exe";
const COMMAND_LINE: &str = "rustripper-cli.exe";
/// The end of the name of the archive for this kind of computer. The one for Windows on x64 has none, because older versions
/// look for it.
const ARCHIVE: &str = match (cfg!(windows), cfg!(target_os = "macos")) {
    (true, _) if cfg!(target_arch = "aarch64") => "-windows-arm64.zip",
    (true, _) if cfg!(target_arch = "x86") => "-windows-x86.zip",
    (true, _) => ".zip",
    (_, true) => "-macos-arm64.zip",
    _ if cfg!(target_arch = "aarch64") => "-linux-arm64.tar.gz",
    _ if cfg!(target_arch = "x86") => "-linux-x86.tar.gz",
    _ => "-linux-x64.tar.gz",
};
/// Whether the program can replace itself. Otherwise the page with the downloads is opened.
pub const CAN_INSTALL: bool = cfg!(windows);
/// More than this is never read, so that a wrong answer cannot fill the memory.
const MAX_ANSWER: u64 = 4 << 20;
const MAX_ARCHIVE: u64 = 256 << 20;
const MAX_FILE: u64 = 512 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    /// The version of this program
    pub fn current() -> Self {
        env!("CARGO_PKG_VERSION").parse().unwrap_or(Self([0; 3]))
    }
}

impl FromStr for Version {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let parts: Option<Vec<u32>> = text.split('.').map(|part| part.parse().ok()).collect();
        let parts = parts.and_then(|parts| <[u32; 3]>::try_from(parts).ok());
        parts.map(Self).ok_or_else(|| format!("\"{text}\" is not a version"))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0[0], self.0[1], self.0[2])
    }
}

/// A version which can be downloaded
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: Version,
    /// What is new
    pub notes: String,
    /// The number of bytes of the download
    pub size: u64,
    address: String,
    hash: [u8; 32],
}

#[cfg(any(test, feature = "screenshots"))]
impl Release {
    /// A version which does not exist
    pub fn example() -> Self {
        let (version, notes) = (Version([9, 8, 7]), "Everything is new.".to_owned());
        Self { version, notes, size: 12_300_000, address: String::new(), hash: [0; 32] }
    }
}

/// The files of a release, with the names which they have in the archive
type Files = Vec<(String, Vec<u8>)>;

#[derive(Debug)]
pub enum State {
    /// Nobody has asked yet.
    Unknown,
    Checking,
    /// There is no newer version.
    Newest,
    Available(Release),
    Loading(Release),
    /// The new version is installed, and is used from the next start on.
    Installed(Version),
    Failed(String),
}

/// What a thread has found
enum Answer {
    Release(Release),
    Files(Version, Files),
}

pub struct Updater {
    pub state: State,
    /// The file of this program. It is asked for at the start, as the file is renamed later.
    program: Option<PathBuf>,
    receiver: Option<Receiver<Result<Answer, String>>>,
    transfer: Arc<Transfer>,
}

/// What the window and the thread which downloads know of each other
#[derive(Default)]
struct Transfer {
    loaded: AtomicU64,
    is_cancelled: AtomicBool,
}

impl Updater {
    /// Does nothing except removing the program which the last update has replaced.
    pub fn new() -> Self {
        let program = std::env::current_exe().ok();
        if let Some(program) = &program {
            remove_replaced(program);
        }
        Self { state: State::Unknown, program, receiver: None, transfer: Arc::default() }
    }

    fn start(&mut self, ctx: &egui::Context, work: impl FnOnce(&Transfer) -> Result<Answer, String> + Send + 'static) {
        let (sender, receiver) = channel();
        self.transfer = Arc::default();
        self.receiver = Some(receiver);
        let (transfer, ctx) = (self.transfer.clone(), ctx.clone());
        std::thread::spawn(move || {
            // Nobody listens any more after the user has cancelled.
            let _ = sender.send(work(&transfer));
            ctx.request_repaint();
        });
    }

    /// Asks which version is the newest one.
    pub fn check(&mut self, ctx: &egui::Context) {
        self.state = State::Checking;
        self.start(ctx, |transfer| {
            let address = REPOSITORY.replacen("https://github.com/", "https://api.github.com/repos/", 1) + "/releases/latest";
            read_release(&fetch(&address, MAX_ANSWER, transfer)?).map(Answer::Release)
        });
    }

    /// Downloads the version which was found.
    pub fn download(&mut self, ctx: &egui::Context) {
        let State::Available(release) = &self.state else { return };
        if !CAN_INSTALL {
            ctx.open_url(egui::OpenUrl::new_tab(format!("{REPOSITORY}/releases/latest")));
            return;
        }
        let release = release.clone();
        self.state = State::Loading(release.clone());
        self.start(ctx, move |transfer| {
            let archive = fetch(&release.address, MAX_ARCHIVE, transfer)?;
            if Sha256::digest(&archive).as_slice() != release.hash {
                return Err("The downloaded file is damaged.".to_owned());
            }
            Ok(Answer::Files(release.version, unpack(&archive)?))
        });
    }

    /// Whether an answer is still missing
    #[cfg(feature = "screenshots")]
    pub fn is_waiting(&self) -> bool {
        self.receiver.is_some()
    }

    pub fn cancel(&mut self) {
        if let State::Loading(release) = &self.state {
            self.transfer.is_cancelled.store(true, Ordering::Relaxed);
            (self.state, self.receiver) = (State::Available(release.clone()), None);
        }
    }

    /// The part of the download which is here
    pub fn part_loaded(&self) -> f32 {
        match &self.state {
            State::Loading(release) => (self.transfer.loaded.load(Ordering::Relaxed) as f64 / release.size.max(1) as f64).min(1.0) as f32,
            _ => 0.0,
        }
    }

    /// Takes the results of the threads. The files are replaced here and not in the thread, so that closing the window
    /// cannot stop this in the middle.
    pub fn receive(&mut self) {
        let Some(answer) = self.receiver.as_ref().and_then(|receiver| receiver.try_recv().ok()) else { return };
        self.receiver = None;
        self.state = match answer {
            Ok(Answer::Release(release)) if release.version > Version::current() => State::Available(release),
            Ok(Answer::Release(_)) => State::Newest,
            Ok(Answer::Files(version, files)) => match self.program.as_deref().map(|program| install(program, &files)) {
                Some(Ok(())) => State::Installed(version),
                Some(Err(error)) => State::Failed(error),
                None => State::Failed("The folder of the program is not known.".to_owned()),
            },
            Err(error) => State::Failed(error),
        };
    }

    /// Starts the new version with the given games. This one has to close then.
    pub fn restart(&mut self, paths: &[PathBuf]) -> bool {
        let Some(program) = &self.program else { return false };
        match std::process::Command::new(program).args(paths).spawn() {
            Ok(_) => true,
            Err(error) => {
                self.state = State::Failed(error.to_string());
                false
            }
        }
    }
}

/// Reads what GitHub says about the newest release.
fn read_release(answer: &[u8]) -> Result<Release, String> {
    let value: Value = serde_json::from_slice(answer).map_err(|_| "The answer cannot be read.".to_owned())?;
    let version: Version = value["tag_name"].as_str().ok_or("The answer has no version.")?.parse()?;
    let name = format!("RustRipper-{version}{ARCHIVE}");
    let file = value["assets"].as_array().into_iter().flatten().find(|file| file["name"] == *name);
    let file = file.ok_or_else(|| format!("Version {version} has no file for this kind of computer."))?;
    let address = file["browser_download_url"].as_str().unwrap_or_default();
    // The program must not come from another place.
    if !address.starts_with(&format!("{REPOSITORY}/releases/download/")) {
        return Err("The address of the download is wrong.".to_owned());
    }
    let hash = file["digest"].as_str().and_then(|digest| read_hash(digest.strip_prefix("sha256:")?));
    Ok(Release {
        version,
        // The marks for bold text and code are only for the page.
        notes: value["body"].as_str().unwrap_or_default().replace("**", "").replace(['\r', '`'], "").trim().to_owned(),
        size: file["size"].as_u64().unwrap_or_default(),
        address: address.to_owned(),
        hash: hash.ok_or("The download cannot be checked, because its hash is missing.")?,
    })
}

fn read_hash(text: &str) -> Option<[u8; 32]> {
    let digits: Vec<u8> = text.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect::<Option<_>>()?;
    let bytes: Vec<u8> = digits.chunks_exact(2).map(|pair| pair[0] << 4 | pair[1]).collect();
    if digits.len() == 64 { bytes.try_into().ok() } else { None }
}

fn unpack(archive: &[u8]) -> Result<Files, String> {
    let error = |e: &dyn fmt::Display| format!("The downloaded archive cannot be read: {e}");
    let mut archive = zip::ZipArchive::new(Cursor::new(archive)).map_err(|e| error(&e))?;
    let mut files = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|e| error(&e))?;
        // A name which leads out of the folder is not used.
        let Some(name) = entry.enclosed_name().filter(|_| entry.is_file()) else { continue };
        let name = name.to_string_lossy().replace('\\', "/");
        let mut content = Vec::new();
        entry.take(MAX_FILE).read_to_end(&mut content).map_err(|e| error(&e))?;
        files.push((name, content));
    }
    Ok(files)
}

fn with_ending(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(ending);
    name.into()
}

/// Whether the file is an older form of a text of the release. Other files with the same name belong to the user.
fn is_same_document(path: &Path, content: &[u8]) -> bool {
    let first_line = |text: &[u8]| text.split(|b| matches!(b, b'\n' | b'\r')).next().map(<[u8]>::to_vec).filter(|line| !line.is_empty());
    let old = fs::read(path).ok().and_then(|old| first_line(&old));
    old.is_some() && old == first_line(content)
}

/// Replaces the program and the files which came with it. Files which are not there are not added.
fn install(program: &Path, files: &Files) -> Result<(), String> {
    let folder = program.parent().unwrap_or(Path::new(""));
    let mut targets = Vec::new();
    for (name, content) in files {
        // The user may have given the program another name.
        let path = if name == PROGRAM { program.to_owned() } else { folder.join(name) };
        if name == PROGRAM || name == COMMAND_LINE && path.is_file() || !name.ends_with(".exe") && is_same_document(&path, content) {
            targets.push((path, content));
        }
    }
    if !targets.iter().any(|(path, _)| path == program) {
        return Err("The program is missing in the download.".to_owned());
    }
    // Everything is written before anything is replaced, so a full disk or a protected folder changes nothing.
    let mut result = targets.iter().try_for_each(|(path, content)| fs::write(with_ending(path, ".new"), content));
    let mut replaced = Vec::new();
    if result.is_ok() {
        // The file of a running program cannot be written, but it can be renamed.
        result = targets.iter().try_for_each(|(path, _)| {
            let old = with_ending(path, ".old");
            if old.exists() {
                fs::remove_file(&old)?;
            }
            fs::rename(path, &old)?;
            replaced.push(path);
            fs::rename(with_ending(path, ".new"), path)
        });
    }
    if let Err(error) = result {
        for path in replaced {
            let _ = fs::rename(with_ending(path, ".old"), path);
        }
        for (path, _) in &targets {
            let _ = fs::remove_file(with_ending(path, ".new"));
        }
        return Err(format!("The files in {} cannot be replaced: {error}", folder.display()));
    }
    for (path, _) in &targets {
        // The running program is still in use, and is removed at the next start.
        let _ = fs::remove_file(with_ending(path, ".old"));
    }
    Ok(())
}

/// Removes the programs which were still running when they were replaced.
pub fn remove_replaced(program: &Path) {
    for path in [program.to_owned(), program.with_file_name(COMMAND_LINE)] {
        let _ = fs::remove_file(with_ending(&path, ".old"));
    }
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

/// Downloads a file with `curl`, which comes with macOS and most kinds of Linux.
#[cfg(not(windows))]
fn fetch(address: &str, limit: u64, _: &Transfer) -> Result<Vec<u8>, String> {
    let arguments = ["--fail", "--silent", "--location", "--proto", "=https", "--max-time", "30", "--user-agent", "RustRipper"];
    let mut command = std::process::Command::new("curl");
    let output = command.args(arguments).args(["--max-filesize", &limit.to_string(), address]).output();
    match output {
        Ok(output) if output.status.success() => Ok(output.stdout),
        Ok(output) => Err(match output.status.code() {
            Some(5..=7) => "There is no connection to the server.".to_owned(),
            Some(28) => "The server does not answer.".to_owned(),
            code => format!("The connection failed (error {}).", code.unwrap_or_default()),
        }),
        Err(_) => Err("The program \"curl\" is missing.".to_owned()),
    }
}

/// Downloads a file with the functions of Windows, which know the certificates and the proxy of the computer.
#[cfg(windows)]
fn fetch(address: &str, limit: u64, transfer: &Transfer) -> Result<Vec<u8>, String> {
    use std::ffi::c_void;
    use std::ptr::{from_mut, null, null_mut};
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::{Error, HSTRING, PCWSTR, w};

    struct Handle(*mut c_void);

    impl Handle {
        fn new(handle: *mut c_void) -> Result<Self, String> {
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
    fn describe(error: &Error) -> String {
        match error.code().0 & 0xFFFF {
            12002 => "The server does not answer.".to_owned(),
            12007 | 12029 | 12030 => "There is no connection to the server.".to_owned(),
            12175 => "The connection is not secure.".to_owned(),
            code => format!("The connection failed (error {code})."),
        }
    }

    let (is_secure, host, port, path) = split_address(address).ok_or("The address is wrong.")?;
    let (host, path) = (HSTRING::from(host), HSTRING::from(path));
    let failed = |e: Error| describe(&e);
    let mut result = Vec::new();
    // SAFETY: The handles are valid until the end of the block, and they are closed in the opposite order. The texts end
    // with a zero, and each buffer is as large as the function is told.
    unsafe {
        // Only the name of the program is sent.
        let session = Handle::new(WinHttpOpen(w!("RustRipper"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000).map_err(failed)?;
        let connection = Handle::new(WinHttpConnect(session.0, &host, port, 0))?;
        let flags = if is_secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = Handle::new(WinHttpOpenRequest(connection.0, w!("GET"), &path, PCWSTR::null(), PCWSTR::null(), null(), flags))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(failed)?;
        WinHttpReceiveResponse(request.0, null_mut()).map_err(failed)?;
        let (mut status, mut size) = (0u32, 4u32);
        let kind = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        WinHttpQueryHeaders(request.0, kind, PCWSTR::null(), Some(from_mut(&mut status).cast()), &mut size, null_mut()).map_err(failed)?;
        match status {
            200 => {}
            403 | 429 => return Err("GitHub has answered too many questions from this network. Try again later.".to_owned()),
            _ => return Err(format!("The server has answered with the error {status}.")),
        }
        let mut buffer = vec![0u8; 1 << 16];
        loop {
            if transfer.is_cancelled.load(Ordering::Relaxed) {
                return Err("Cancelled".to_owned());
            }
            let mut count = 0;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut count).map_err(failed)?;
            if count == 0 {
                return Ok(result);
            }
            result.extend_from_slice(&buffer[..count as usize]);
            transfer.loaded.store(result.len() as u64, Ordering::Relaxed);
            if result.len() as u64 > limit {
                return Err("The answer is too long.".to_owned());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn answer(version: &str, address: &str, digest: &str) -> Vec<u8> {
        let asset = |name: String| serde_json::json!({ "name": name, "size": 5, "digest": digest, "browser_download_url": address });
        let assets = [asset("notes.txt".to_owned()), asset(format!("RustRipper-{version}{ARCHIVE}"))];
        serde_json::json!({ "tag_name": version, "body": "**New:**\r\n- `all`\r\n", "assets": assets }).to_string().into_bytes()
    }

    /// An empty folder for one test
    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("rustripper-update-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("docs")).unwrap();
        folder
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        let version = |text: &str| text.parse::<Version>();
        assert!(version("0.0.10").unwrap() > version("0.0.9").unwrap());
        assert!(version("1.0.0").unwrap() > version("0.9.9").unwrap());
        assert_eq!(version("2.0.4").unwrap().to_string(), "2.0.4");
        for wrong in ["", "1", "1.2", "1.2.x", "1.2.3.4", "v1.2.3"] {
            assert!(version(wrong).is_err(), "{wrong}");
        }
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn releases_are_read() {
        let address = format!("{REPOSITORY}/releases/download/0.0.9/RustRipper-0.0.9.zip");
        let digest = format!("sha256:{}", "0f".repeat(32));
        let release = read_release(&answer("0.0.9", &address, &digest)).unwrap();
        assert_eq!((release.version.to_string().as_str(), &*release.notes, release.size), ("0.0.9", "New:\n- all", 5));
        assert_eq!(release.hash, [15; 32]);
        // Other places and downloads which cannot be checked are refused.
        assert!(read_release(&answer("0.0.9", "https://example.com/RustRipper-0.0.9.zip", &digest)).is_err());
        assert!(read_release(&answer("0.0.9", &address, "")).is_err());
        assert!(read_release(&answer("0.0.9", &address, "sha256:0f")).is_err());
        assert!(read_release(b"<html>").is_err());
        assert!(read_release(b"{}").is_err());
    }

    #[test]
    fn only_files_of_the_program_are_replaced() {
        let folder = folder("install");
        let program = folder.join("My ripper.exe");
        fs::write(&program, "old").unwrap();
        fs::write(folder.join("README.md"), "# My own notes\n").unwrap();
        fs::write(folder.join("docs/status.md"), "# Status\nold").unwrap();
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in [
            (PROGRAM, "new"),
            (COMMAND_LINE, "new"),
            ("README.md", "# RustRipper\n"),
            ("LICENSE.md", "GPL"),
            ("docs/status.md", "# Status\nnew"),
            ("../outside.txt", "bad"),
        ] {
            archive.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            archive.write_all(content.as_bytes()).unwrap();
        }
        let files = unpack(&archive.finish().unwrap().into_inner()).unwrap();
        assert_eq!(files.len(), 5);
        install(&program, &files).unwrap();
        assert_eq!(fs::read_to_string(&program).unwrap(), "new");
        assert_eq!(fs::read_to_string(folder.join("README.md")).unwrap(), "# My own notes\n");
        assert_eq!(fs::read_to_string(folder.join("docs/status.md")).unwrap(), "# Status\nnew");
        assert_eq!(names(&folder), ["My ripper.exe", "README.md", "docs"]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_failed_installation_changes_nothing() {
        let folder = folder("failure");
        let (program, tool) = (folder.join(PROGRAM), folder.join(COMMAND_LINE));
        fs::write(&program, "old").unwrap();
        fs::write(&tool, "old tool").unwrap();
        // A folder with this name cannot be removed like a file.
        fs::create_dir(with_ending(&tool, ".old")).unwrap();
        let files = vec![(PROGRAM.to_owned(), b"new".to_vec()), (COMMAND_LINE.to_owned(), b"new".to_vec())];
        assert!(install(&program, &files).is_err());
        assert_eq!((fs::read_to_string(&program).unwrap(), fs::read_to_string(&tool).unwrap()), ("old".into(), "old tool".into()));
        assert_eq!(names(&folder), [PROGRAM, "docs", COMMAND_LINE, "rustripper-cli.exe.old"]);
        assert!(install(&program, &vec![("README.md".to_owned(), Vec::new())]).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn addresses_are_split() {
        assert_eq!(split_address("https://github.com/a/b?c"), Some((true, "github.com", 443, "/a/b?c")));
        assert_eq!(split_address("http://127.0.0.1:81"), Some((false, "127.0.0.1", 81, "/")));
        assert_eq!(split_address("file:///c"), None);
        assert_eq!(split_address("https:///c"), None);
    }

    /// Answers one question on this computer.
    #[cfg(windows)]
    fn serve(answer: &'static [u8]) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/file", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut question = [0; 2048];
            let count = stream.read(&mut question).unwrap();
            assert!(question[..count].starts_with(b"GET /file HTTP/1.1\r\n"));
            stream.write_all(answer).unwrap();
        });
        address
    }

    #[test]
    #[cfg(windows)]
    fn files_are_downloaded() {
        let transfer = Transfer::default();
        let address = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello");
        assert_eq!(fetch(&address, 100, &transfer).unwrap(), b"hello");
        assert_eq!(transfer.loaded.load(Ordering::Relaxed), 5);
        let address = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello");
        assert!(fetch(&address, 4, &transfer).unwrap_err().contains("too long"));
        let address = serve(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        assert!(fetch(&address, 100, &transfer).unwrap_err().contains("404"));
    }

    /// Needs the internet: `cargo test -p rustripper -- --ignored`
    #[test]
    #[ignore]
    #[cfg(windows)]
    fn the_newest_release_can_be_installed() {
        let ctx = egui::Context::default();
        let folder = folder("release");
        let program = folder.join(PROGRAM);
        fs::write(&program, "old").unwrap();
        let mut updater = Updater { program: Some(program.clone()), ..Updater::new() };
        let wait = |updater: &mut Updater| {
            while updater.receiver.is_some() {
                std::thread::sleep(std::time::Duration::from_millis(20));
                updater.receive();
            }
        };
        updater.check(&ctx);
        wait(&mut updater);
        // The newest release is usually this version, so it is taken from the answer again.
        let transfer = Transfer::default();
        let address = REPOSITORY.replacen("https://github.com/", "https://api.github.com/repos/", 1) + "/releases/latest";
        let release = read_release(&fetch(&address, MAX_ANSWER, &transfer).unwrap()).unwrap();
        assert!(matches!(updater.state, State::Newest | State::Available(_)), "{:?}", updater.state);
        updater.state = State::Available(release.clone());
        updater.download(&ctx);
        wait(&mut updater);
        assert!(matches!(updater.state, State::Installed(version) if version == release.version), "{:?}", updater.state);
        assert!(fs::read(&program).unwrap().starts_with(b"MZ"));
        assert_eq!(names(&folder), [PROGRAM, "docs"]);
        fs::remove_dir_all(folder).unwrap();
    }
}
