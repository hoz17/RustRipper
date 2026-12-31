//! Copies the APK files of games from Android devices.
//!
//! The server of `adb` knows the connected devices. This talks to it directly, because a copy of the program with another
//! version would stop the server which other programs use. `adb` is only started if there is no server yet.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use ripper_core::remote::safe_path;

use crate::download::{Failure, Transfer, write_whole};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub serial: String,
    pub name: String,
    /// `device` if it can be used, or for example `unauthorized`
    pub state: String,
}

impl Device {
    pub fn is_ready(&self) -> bool {
        self.state == "device"
    }
}

/// An installed app
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub version: Option<u64>,
    pub is_unity: bool,
    /// The folder with the APK files
    folder: String,
}

/// Lists the apps which the user has installed. The names of the files in an APK are at its end, so games are found
/// without reading everything.
const LIST_PACKAGES: &str = r#"l=$(pm list packages -3 -f --show-versioncode 2>/dev/null)
case "$l" in *package:*) ;; *) l=$(pm list packages -3 -f 2>/dev/null);; esac
echo "$l" | while read -r l; do
p=${l#package:}; f=${p%.apk=*}; u=0
for a in "${f%/*}"/*.apk; do
if tail -c 4000000 "$a" 2>/dev/null </dev/null | grep -q -a assets/bin/Data/; then u=1; break; fi
done
echo "$u $l"
done"#;

/// The server of `adb` on this computer
#[derive(Clone, Copy)]
pub struct Server {
    port: u16,
}

struct Connection(TcpStream);

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Connection {
    fn read(&mut self, count: usize) -> Result<Vec<u8>, String> {
        let mut data = vec![0; count];
        self.0.read_exact(&mut data).map_err(|_| "The connection to the device was interrupted.".to_owned())?;
        Ok(data)
    }

    /// Reads a text with its length in front.
    fn answer(&mut self) -> Result<String, String> {
        let size = self.read(4)?;
        let size = std::str::from_utf8(&size).ok().and_then(|size| usize::from_str_radix(size, 16).ok());
        let answer = self.read(size.ok_or("The server of adb has sent something unknown.")?)?;
        Ok(String::from_utf8_lossy(&answer).into_owned())
    }

    fn ask(&mut self, question: &str) -> Result<(), String> {
        self.0.write_all(format!("{:04x}{question}", question.len()).as_bytes()).map_err(text)?;
        match &self.read(4)?[..] {
            b"OKAY" => Ok(()),
            _ => Err(self.answer()?),
        }
    }

    /// Reads the head of a message for files: its name and a number
    fn head(&mut self) -> Result<([u8; 4], usize), String> {
        let head = self.read(8)?;
        Ok(([head[0], head[1], head[2], head[3]], u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize))
    }
}

/// Windows gives the output of this program to every program which it starts, even if that one has its own. The server of
/// `adb` would keep it open, and whoever reads the output of the command line would wait until the server ends.
#[cfg(windows)]
fn keep_output() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};

    for handle in [std::io::stdin().as_raw_handle(), std::io::stdout().as_raw_handle(), std::io::stderr().as_raw_handle()] {
        // Programs with a window have no output, so this can fail.
        let _ = unsafe { SetHandleInformation(HANDLE(handle), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) };
    }
}

impl Server {
    pub fn new() -> Self {
        let port = std::env::var("ANDROID_ADB_SERVER_PORT").ok().and_then(|port| port.parse().ok());
        Self { port: port.unwrap_or(5037) }
    }

    fn try_connect(self) -> std::io::Result<Connection> {
        let stream = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)), Duration::from_secs(2))?;
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        stream.set_nodelay(true)?;
        Ok(Connection(stream))
    }

    fn connection(self) -> Result<Connection, String> {
        if let Ok(connection) = self.try_connect() {
            return Ok(connection);
        }
        let Some(program) = find_program() else {
            return Err("The program \"adb\" was not found. It is a part of the Android SDK Platform-Tools, of Unity's Android support \
                        and of most emulators."
                .to_owned());
        };
        #[cfg(windows)]
        keep_output();
        let mut command = Command::new(program);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // No console window
        // The server keeps running, so nothing may wait for the end of its output.
        let command = command.arg("start-server").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        command.status().map_err(|e| format!("The program \"adb\" cannot be started: {e}"))?;
        self.try_connect().map_err(|_| "The server of adb does not answer.".to_owned())
    }

    fn device(self, serial: &str) -> Result<Connection, String> {
        let mut connection = self.connection()?;
        connection.ask(&format!("host:transport:{serial}"))?;
        Ok(connection)
    }

    pub fn devices(self) -> Result<Vec<Device>, String> {
        let mut connection = self.connection()?;
        connection.ask("host:devices-l")?;
        Ok(connection.answer()?.lines().filter_map(read_device).collect())
    }

    /// Connects to an emulator or a device in the network, and returns its name for the other functions.
    pub fn connect(self, address: &str) -> Result<String, String> {
        let address = address.trim();
        let address = if address.contains(':') { address.to_owned() } else { format!("{address}:5555") };
        let mut connection = self.connection()?;
        connection.ask(&format!("host:connect:{address}"))?;
        let answer = connection.answer()?;
        // The server says that everything is fine even if it is not.
        if answer.starts_with("connected") || answer.starts_with("already connected") { Ok(address) } else { Err(answer) }
    }

    /// Runs a command on the device, and gives each line of its output to a function until this returns false.
    fn run(self, serial: &str, command: &str, mut take: impl FnMut(&str) -> bool) -> Result<(), String> {
        let mut connection = self.device(serial)?;
        connection.ask(&format!("exec:{command}"))?;
        let mut reader = BufReader::new(connection.0);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).map_err(text)? > 0 {
            if !take(String::from_utf8_lossy(&line).trim_end()) {
                break;
            }
            line.clear();
        }
        Ok(())
    }

    /// Finds the installed apps. Each one is given to the function as soon as it is known, until this returns false.
    pub fn packages(self, serial: &str, mut take: impl FnMut(Package) -> bool) -> Result<(), String> {
        self.run(serial, LIST_PACKAGES, |line| read_package(line).is_none_or(&mut take))
    }

    /// The APK files of an app with their sizes
    pub fn apk_files(self, serial: &str, package: &Package) -> Result<Vec<(String, u64)>, String> {
        let mut files = Vec::new();
        let folder = package.folder.replace('\'', r"'\''");
        self.run(serial, &format!("for a in '{folder}'/*.apk; do stat -c '%s %n' \"$a\"; done"), |line| {
            files.extend(line.split_once(' ').and_then(|(size, path)| Some((path.to_owned(), size.parse().ok()?))));
            true
        })?;
        if files.is_empty() { Err(format!("The files of {} cannot be read.", package.name)) } else { Ok(files) }
    }

    /// Copies files from the device into a folder. Files which are already there with the same size are kept.
    pub fn pull(self, serial: &str, files: &[(String, u64)], folder: &Path, transfer: &Transfer) -> Result<(), String> {
        let mut connection = self.device(serial)?;
        connection.ask("sync:")?;
        for (path, size) in files {
            let target = folder.join(safe_path(path.rsplit('/').next().unwrap_or(path)));
            if std::fs::metadata(&target).is_ok_and(|file| file.len() == *size) {
                transfer.add(*size as usize);
                continue;
            }
            let mut copy = |file: &mut std::fs::File| -> Result<(), String> {
                connection.0.write_all(&[b"RECV", &(path.len() as u32).to_le_bytes()[..], path.as_bytes()].concat()).map_err(text)?;
                let mut loaded = 0;
                loop {
                    let (name, count) = connection.head()?;
                    match &name {
                        b"DATA" => {
                            file.write_all(&connection.read(count)?).map_err(text)?;
                            loaded += count as u64;
                            transfer.add(count);
                        }
                        b"DONE" if loaded == *size => return Ok(()),
                        b"DONE" => return Err("The file has changed meanwhile.".to_owned()),
                        b"FAIL" => return Err(String::from_utf8_lossy(&connection.read(count)?).into_owned()),
                        _ => return Err("The device has sent something unknown.".to_owned()),
                    }
                    if transfer.is_cancelled() {
                        return Err(Failure::Cancelled.to_string());
                    }
                }
            };
            write_whole(&target, |file| copy(file).map_err(Failure::Other)).map_err(|failure| format!("{path}: {failure}"))?;
        }
        let _ = connection.0.write_all(b"QUIT\0\0\0\0");
        Ok(())
    }
}

/// Reads a line such as `emulator-5554 device product:x model:Pixel_7 device:x transport_id:1`.
fn read_device(line: &str) -> Option<Device> {
    let mut parts = line.split_whitespace();
    let (serial, state) = (parts.next()?, parts.next()?);
    let model = parts.find_map(|part| part.strip_prefix("model:")).map(|model| model.replace('_', " "));
    Some(Device { serial: serial.to_owned(), name: model.unwrap_or_else(|| serial.to_owned()), state: state.to_owned() })
}

/// Reads a line such as `1 package:/data/app/x==/base.apk=com.example.game versionCode:12`.
fn read_package(line: &str) -> Option<Package> {
    let (is_unity, line) = line.split_once(" package:")?;
    let (path, name) = line.rsplit_once(".apk=")?;
    let (name, version) = name.split_once(" versionCode:").map_or((name, None), |(name, version)| (name, version.trim().parse().ok()));
    let folder = path.rsplit_once('/')?.0.to_owned();
    Some(Package { name: name.trim().to_owned(), version, is_unity: is_unity == "1", folder })
}

/// The folder for the files of an app. The version is in its name, so files of different versions are never mixed.
pub fn folder_name(package: &Package) -> String {
    package.version.map_or_else(|| package.name.clone(), |version| format!("{}-{version}", package.name))
}

fn find_program() -> Option<PathBuf> {
    let name = if cfg!(windows) { "adb.exe" } else { "adb" };
    let variable = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH").iter().flat_map(std::env::split_paths).collect();
    let sdks = ["ANDROID_HOME", "ANDROID_SDK_ROOT"].into_iter().filter_map(variable);
    let sdks = sdks.chain(variable("LOCALAPPDATA").map(|folder| folder.join("Android/Sdk")));
    let home = variable("HOME");
    let sdks = sdks.chain(home.iter().flat_map(|home| [home.join("Library/Android/sdk"), home.join("Android/Sdk")]));
    folders.extend(sdks.map(|sdk| sdk.join("platform-tools")));
    // The editors of Unity have a copy.
    let editors = if cfg!(windows) { "C:/Program Files/Unity/Hub/Editor" } else { "/Applications/Unity/Hub/Editor" };
    let inside = if cfg!(windows) { "Editor/Data/PlaybackEngines/AndroidPlayer" } else { "PlaybackEngines/AndroidPlayer" };
    let editors = std::fs::read_dir(editors).into_iter().flatten().flatten();
    folders.extend(editors.map(|editor| editor.path().join(inside).join("SDK/platform-tools")));
    folders.into_iter().map(|folder| folder.join(name)).find(|program| program.is_file())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn devices_and_apps_are_read() {
        let device = read_device("127.0.0.1:5555   device product:x model:Pixel_7 device:x transport_id:4").unwrap();
        assert_eq!((device.serial.as_str(), device.name.as_str(), device.is_ready()), ("127.0.0.1:5555", "Pixel 7", true));
        assert!(!read_device("0123456789 unauthorized transport_id:1").unwrap().is_ready());
        assert_eq!(read_device(""), None);
        let package = read_package("1 package:/data/app/~~w==/a.b-3C==/base.apk=a.b versionCode:26").unwrap();
        assert_eq!(
            (package.folder.as_str(), folder_name(&package).as_str(), package.is_unity),
            ("/data/app/~~w==/a.b-3C==", "a.b-26", true)
        );
        let package = read_package("0 package:/data/app/a.b-1/base.apk=a.b").unwrap();
        assert_eq!((folder_name(&package).as_str(), package.is_unity), ("a.b", false));
        assert_eq!(read_package("0 "), None);
    }

    /// Answers like the server of `adb`: with the devices, the output of commands, and the content of files.
    pub fn serve(output: &'static str, content: &'static [u8]) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut connection = Connection(stream.unwrap());
                while let Ok(question) = connection.answer() {
                    let mut answer = b"OKAY".to_vec();
                    match question.split_once(':').unwrap() {
                        ("host", "devices-l") => answer.extend(b"0016a device model:Phone_1\n".iter()),
                        ("host", "transport:a") => {}
                        ("exec", command) if command.contains("stat -c") => answer.extend(b"7 /data/app/x/base.apk\n".iter()),
                        ("exec", _) => answer.extend(output.as_bytes()),
                        ("sync", _) => {
                            connection.0.write_all(&answer).unwrap();
                            while let Ok((name, size)) = connection.head() {
                                if &name == b"QUIT" {
                                    break;
                                }
                                let path = connection.read(size).unwrap();
                                for part in content.chunks(3).filter(|_| path.ends_with(b"base.apk")) {
                                    connection.0.write_all(&[b"DATA", &(part.len() as u32).to_le_bytes()[..], part].concat()).unwrap();
                                }
                                let end =
                                    if path.ends_with(b"base.apk") { b"DONE\0\0\0\0".to_vec() } else { b"FAIL\x04\0\0\0gone".to_vec() };
                                connection.0.write_all(&end).unwrap();
                            }
                            break;
                        }
                        _ => answer = b"FAIL0007unknown".to_vec(),
                    }
                    connection.0.write_all(&answer).unwrap();
                    if question.starts_with("exec") {
                        break;
                    }
                }
            }
        });
        Server { port }
    }

    #[test]
    fn games_are_copied() {
        let folder = std::env::temp_dir().join(format!("rustripper-adb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let server = serve("", b"PK12345");
        assert_eq!(server.devices().unwrap()[0].name, "Phone 1");
        assert_eq!(server.device("b").err().unwrap(), "unknown");
        let package = read_package("1 package:/data/app/x/base.apk=a.b").unwrap();
        let files = server.apk_files("a", &package).unwrap();
        assert_eq!(files, [("/data/app/x/base.apk".to_owned(), 7)]);
        let transfer = Transfer::default();
        server.pull("a", &files, &folder, &transfer).unwrap();
        assert_eq!(std::fs::read(folder.join("base.apk")).unwrap(), b"PK12345");
        assert_eq!(transfer.loaded.load(std::sync::atomic::Ordering::Relaxed), 7);
        let error = server.pull("a", &[("/data/app/x/split.apk".to_owned(), 7)], &folder, &transfer).unwrap_err();
        assert!(error.contains("gone"), "{error}");
        let error = server.pull("a", &[("/data/other/base.apk".to_owned(), 9)], &folder.join("2"), &transfer).unwrap_err();
        assert!(error.contains("changed"), "{error}");
        std::fs::remove_dir_all(folder).unwrap();
    }
}
