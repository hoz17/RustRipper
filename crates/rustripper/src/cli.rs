//! Exports games without a window.

mod adb;
// Only the window can cancel something.
#[allow(dead_code)]
mod download;

use std::path::PathBuf;
use std::process::ExitCode;

use ripper_code::repair::{Check, export_checked};
use ripper_core::options::{Choice, ExportOptions, OpenOptions};
use ripper_core::remote::{self, Remote, SERVER, Values};
use ripper_core::{Game, Progress};

use crate::adb::{Package, Server, folder_name};
use crate::download::{Transfer, Wanted, fetch_files, fetch_list};

const HELP: &str = "Shows and exports the content of Unity games.

rustripper-cli list <game>...
    Writes the paths of all files.
rustripper-cli show <game>... --file <path>
    Writes the content of a file.
rustripper-cli export <game>... --output <folder> [--only <text>]
    Writes the files, or those whose paths contain a text, into a folder.
rustripper-cli remote <game>... [--newest yes] [--server <address>] [--set <name>=<value>] [--list <address>]
                       [--only <text>] [--output <folder>]
    Lists the asset bundles which the game loads from a server and which are missing, with their addresses. With --output,
    they are downloaded. Open the game together with that folder then: export <game> <folder> --output ...
    --newest yes asks the server for a newer list. --server and --set replace {server} and other names in the addresses,
    which are only known when the game runs. --list reads another list: a catalog of Addressables (.hash, .json, .bin), a list
    of YooAsset (.version, .bytes), or a folder with asset bundles.
rustripper-cli devices [--device <address>]
    Lists the Android devices which adb knows, and the Unity games on them. An address such as 127.0.0.1:5555 is connected.
rustripper-cli pull <package> [--device <name>] --output <folder>
    Copies the APK files of a game from an Android device into a folder.

A game is a folder, an APK, XAPK, OBB or IPA, an asset bundle or a file with assets.

Options for opening games:
    --scripts full|declarations|none   How much of the scripts is created
    --folders original|types           Where assets of bundles are placed
    --unity <version>                  The version for files which do not contain it
    --key <text>                       The key for encrypted asset bundles, if it is not found in the game. It can also be
                                       written as hexadecimal digits or Base64
    --packages original|installed|game Whether the project uses original packages, which Unity downloads from its registry
                                       and OpenUPM, only those of an installed editor, or restored code
Options for exporting:
    --images png|tga|bmp|jpg           The format of textures
    --sounds original|wav              The format of sounds
    --shaders keywords|one|all         The variants of each shader: one for each keyword, only the simplest, or all
    --lua source|bytecode|original     What is written for compiled Lua files: source code, or bytecode without or with the
                                       changes which the game made against other programs
    --meta yes|no                      Whether files get a .meta file for Unity
    --sprite-images yes|no             Also cuts sprites out as PNG files
    --mesh-models yes|no               Also writes meshes as OBJ files
    --check yes|no                     Compiles the scripts with an installed Unity editor and turns code with errors
                                       into comments, if all scripts are exported
    --editor <folder>                  The Unity editor, if Unity Hub does not know it
The first of the choices is used if an option is missing, but there are no additional images and models then.";

const OPTIONS: [&str; 23] = [
    "output",
    "newest",
    "server",
    "set",
    "list",
    "device",
    "only",
    "file",
    "help",
    "scripts",
    "folders",
    "unity",
    "key",
    "packages",
    "images",
    "sounds",
    "shaders",
    "lua",
    "meta",
    "sprite-images",
    "mesh-models",
    "check",
    "editor",
];

struct Arguments {
    command: String,
    games: Vec<PathBuf>,
    options: Vec<(String, String)>,
}

impl Arguments {
    fn read(arguments: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut result = Self { command: String::new(), games: Vec::new(), options: Vec::new() };
        let mut arguments = arguments.peekable();
        while let Some(argument) = arguments.next() {
            if let Some(name) = argument.strip_prefix("--") {
                if !OPTIONS.contains(&name) {
                    return Err(format!("unknown option --{name}"));
                }
                let value = if name == "help" { String::new() } else { arguments.next().ok_or(format!("--{name} needs a value"))? };
                result.options.push((name.to_owned(), value));
            } else if result.command.is_empty() {
                result.command = argument;
            } else {
                result.games.push(argument.into());
            }
        }
        Ok(result)
    }

    fn option(&self, name: &str) -> Option<&str> {
        self.options.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str())
    }
}

impl Arguments {
    /// The choice for an option, or the usual one if the option is missing.
    fn choice<T: Choice + Default>(&self, name: &str) -> Result<T, String> {
        let Some(code) = self.option(name) else { return Ok(T::default()) };
        T::from_code(code).ok_or_else(|| {
            let codes: Vec<&str> = T::ALL.iter().map(|(_, code)| *code).collect();
            format!("--{name} can be {}", codes.join(", "))
        })
    }

    fn is_wanted(&self, name: &str, default: bool) -> Result<bool, String> {
        match self.option(name) {
            None => Ok(default),
            Some("yes") => Ok(true),
            Some("no") => Ok(false),
            Some(_) => Err(format!("--{name} can be yes or no")),
        }
    }

    fn open_options(&self) -> Result<OpenOptions, String> {
        let version = self.option("unity").map(str::parse).transpose().map_err(|e: ripper_core::io::Error| e.to_string())?;
        Ok(OpenOptions {
            scripts: self.choice("scripts")?,
            folders: self.choice("folders")?,
            version,
            packages: self.choice("packages")?,
            editor: self.option("editor").map(PathBuf::from),
            key: self.option("key").map(str::to_owned),
        })
    }

    fn export_options(&self) -> Result<ExportOptions, String> {
        Ok(ExportOptions {
            images: self.choice("images")?,
            audio: self.choice("sounds")?,
            shaders: self.choice("shaders")?,
            lua: self.choice("lua")?,
            has_meta_files: self.is_wanted("meta", true)?,
            has_sprite_images: self.is_wanted("sprite-images", false)?,
            has_mesh_models: self.is_wanted("mesh-models", false)?,
            checks_scripts: self.is_wanted("check", true)?,
            editor: self.option("editor").map(PathBuf::from),
        })
    }
}

fn print_check(check: &Check) {
    match check {
        Check::None => {}
        Check::NoEditor => println!("The scripts were not compiled, because no Unity editor was found. --editor can name one."),
        Check::Failed(error) => eprintln!("The scripts could not be compiled: {error}"),
        Check::Done(outcome) => {
            println!("The scripts were compiled with Unity {}: {} errors", outcome.version, outcome.found);
            if outcome.found > 0 {
                println!(
                    "{} statements and {} methods became comments with \"Does not compile\", {} errors are left",
                    outcome.statements,
                    outcome.methods,
                    outcome.left.len()
                );
            }
            outcome.left.iter().for_each(|error| eprintln!("{error}"));
        }
    }
}

/// Tells how encrypted files were opened, and which files are missing because they cannot be read.
fn print_problems(game: &Game) {
    for (method, count) in &game.encryption {
        eprintln!("{count} encrypted files were opened: {method}");
    }
    const SHOWN: usize = 10;
    game.problems.iter().take(SHOWN).for_each(|problem| eprintln!("Not read: {problem}"));
    if game.problems.len() > SHOWN {
        eprintln!("{} more problems", game.problems.len() - SHOWN);
    }
}

/// Lists the bundles which a game loads from a server, or downloads them.
fn list_remote(arguments: &Arguments, mut remote: Remote) -> Result<(), String> {
    let mut values: Values = remote.values.clone();
    values.extend(arguments.option("server").map(|server| (SERVER.to_owned(), server.to_owned())));
    for (_, setting) in arguments.options.iter().filter(|(name, _)| name == "set") {
        let (name, value) = setting.split_once('=').ok_or("--set needs a name and a value, such as --set Game.Server=https://...")?;
        values.insert(name.trim_matches(['{', '}']).to_owned(), value.to_owned());
    }
    if arguments.is_wanted("newest", false)? {
        for list in &mut remote.lists {
            match list.newest(&values, &|address| fetch_list(address)) {
                Ok(newest) => *list = newest,
                Err(error) => eprintln!("No newer list for {}: {error}", list.origin),
            }
        }
    }
    if let Some(address) = arguments.option("list") {
        remote.lists.push(remote::download(address, &|address| fetch_list(address)).map_err(|e| e.to_string())?);
    }
    let only = arguments.option("only").unwrap_or_default().to_lowercase();
    let folder = arguments.option("output").map(PathBuf::from);
    let mut files = Vec::new();
    for list in &remote.lists {
        let missing: Vec<_> = remote.missing(list).filter(|bundle| bundle.name.to_lowercase().contains(&only)).collect();
        eprintln!("{} {}: {} of {} bundles are missing", list.kind.name(), list.origin, missing.len(), list.bundles.len());
        for bundle in missing {
            let address = remote::fill(&bundle.address, &values).unwrap_or_else(|| bundle.address.clone());
            if folder.is_none() {
                println!("{}\t{address}", bundle.size.map(|size| size.to_string()).unwrap_or_default());
            }
            let wanted = folder.as_ref().and_then(|folder| Wanted::new(bundle, &values, folder));
            if folder.is_some() && wanted.is_none() {
                return Err(format!("the address {address} is not complete, see --server and --set"));
            }
            files.extend(wanted);
        }
    }
    let Some(folder) = folder else { return Ok(()) };
    let transfer = Transfer::default();
    let failures = fetch_files(&files, &transfer);
    failures.iter().for_each(|(name, reason)| eprintln!("{name}: {reason}"));
    let count = transfer.files.into_inner();
    println!("{count} of {} files downloaded to {}", files.len(), folder.display());
    if count < files.len() { Err("some files are missing".to_owned()) } else { Ok(()) }
}

/// The serial numbers of the devices which should be used
fn devices(arguments: &Arguments, server: Server) -> Result<Vec<String>, String> {
    let wanted = arguments.option("device");
    let known = server.devices()?;
    for device in known.iter().filter(|device| !device.is_ready()) {
        eprintln!("{} cannot be used: {}", device.serial, device.state);
    }
    if let Some(wanted) = wanted {
        let is_known = known.iter().any(|device| device.is_ready() && device.serial == wanted);
        return Ok(vec![if is_known { wanted.to_owned() } else { server.connect(wanted)? }]);
    }
    let serials: Vec<String> = known.into_iter().filter(|device| device.is_ready()).map(|device| device.serial).collect();
    if serials.is_empty() { Err("no Android device is connected".to_owned()) } else { Ok(serials) }
}

fn list_devices(arguments: &Arguments) -> Result<(), String> {
    let server = Server::new();
    for serial in devices(arguments, server)? {
        println!("{serial}");
        server.packages(&serial, |package| {
            if package.is_unity {
                println!("    {} {}", package.name, package.version.map(|version| version.to_string()).unwrap_or_default());
            }
            true
        })?;
    }
    Ok(())
}

fn pull(arguments: &Arguments) -> Result<(), String> {
    let [name] = &arguments.games[..] else { return Err("pull needs the name of one package".to_owned()) };
    let folder = PathBuf::from(arguments.option("output").ok_or("--output is missing")?);
    let server = Server::new();
    for serial in devices(arguments, server)? {
        let mut found: Option<Package> = None;
        server.packages(&serial, |package| {
            if name.as_os_str() == package.name.as_str() {
                found = Some(package);
            }
            found.is_none()
        })?;
        let Some(package) = found else { continue };
        let files = server.apk_files(&serial, &package)?;
        let folder = folder.join(folder_name(&package));
        server.pull(&serial, &files, &folder, &Transfer::default())?;
        println!("{} files copied to {}", files.len(), folder.display());
        return Ok(());
    }
    Err(format!("{} is not installed", name.display()))
}

fn run(arguments: &Arguments) -> Result<(), String> {
    if arguments.command.is_empty() || arguments.command == "help" || arguments.option("help").is_some() {
        println!("{HELP}");
        return Ok(());
    }
    match arguments.command.as_str() {
        "devices" => return list_devices(arguments),
        "pull" => return pull(arguments),
        _ => {}
    }
    if !["list", "show", "export", "remote"].contains(&arguments.command.as_str()) {
        return Err(format!("unknown command {}", arguments.command));
    }
    // Wrong options are reported before the game is read, which can take long.
    let (open_options, export_options) = (arguments.open_options()?, arguments.export_options()?);
    let progress = Progress::default();
    if arguments.command == "remote" {
        // Only the lists are needed, but bundles which are here have to be known.
        let game = Game::open(&arguments.games, open_options.version, &progress);
        return list_remote(arguments, game.map_err(|e| e.to_string())?.remote);
    }
    let ripper_code::Opened { project, code_error, .. } =
        ripper_code::open(&arguments.games, &open_options, &progress).map_err(|e| e.to_string())?;
    print_problems(&project.game);
    if let Some(error) = code_error {
        eprintln!("The scripts cannot be read: {error}");
    }
    match arguments.command.as_str() {
        "list" => {
            project.files.iter().for_each(|file| println!("{}", file.path));
            let remote = &project.game.remote;
            let count: usize = remote.lists.iter().map(|list| remote.missing(list).count()).sum();
            if count > 0 {
                eprintln!("{count} asset bundles are only on the server of the game, see the command \"remote\"");
            }
        }
        "show" => {
            let path = arguments.option("file").ok_or("--file is missing")?;
            let index = project.files.iter().position(|f| f.path == path).ok_or("there is no such file")?;
            let data = project.content(index).map_err(|e| e.to_string())?;
            std::io::Write::write_all(&mut std::io::stdout(), &data).map_err(|e| e.to_string())?;
        }
        _ => {
            let folder = PathBuf::from(arguments.option("output").ok_or("--output is missing")?);
            let only = arguments.option("only").unwrap_or_default().to_lowercase();
            let files: Vec<usize> = (0..project.files.len()).filter(|&i| project.files[i].path.to_lowercase().contains(&only)).collect();
            let (report, check) = export_checked(&project, &files, &folder, &export_options, &progress).map_err(|e| e.to_string())?;
            println!("{} files written to {}", report.written, folder.display());
            report.failed.iter().for_each(|(path, reason)| eprintln!("{path}: {reason}"));
            if !report.incomplete.is_empty() {
                eprintln!("{} files are not complete:", report.incomplete.len());
                report.incomplete.iter().for_each(|(path, reason)| eprintln!("{path}: {reason}"));
            }
            print_check(&check);
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match Arguments::read(std::env::args().skip(1)).and_then(|arguments| run(&arguments)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ripper_core::io::UnityVersion;
    use ripper_core::options::ImageFormat;

    #[test]
    fn options_can_be_between_games() {
        let read = |text: &str| Arguments::read(text.split(' ').map(str::to_owned));
        let arguments = read("export a.apk --output out b.obb").unwrap();
        assert_eq!((arguments.command.as_str(), arguments.games.len(), arguments.option("output")), ("export", 2, Some("out")));
        assert!(read("export --output").is_err());
        assert!(read("export --wrong").is_err());
        let arguments = read("export a.apk --images JPG --meta no --unity 2021.3.5f1").unwrap();
        let options = arguments.export_options().unwrap();
        assert_eq!((options.images, options.has_meta_files, options.audio), (ImageFormat::Jpeg, false, Default::default()));
        assert_eq!(arguments.open_options().unwrap().version, "2021.3.5".parse().ok().map(|v: UnityVersion| v));
        assert!(read("export a.apk --images gif").unwrap().export_options().is_err());
    }
}
