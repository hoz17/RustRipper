//! Exports games without a window.

use std::path::PathBuf;
use std::process::ExitCode;

use ripper_code::repair::{Check, export_checked};
use ripper_core::options::{Choice, ExportOptions, OpenOptions};
use ripper_core::{Game, Progress};

const HELP: &str = "Shows and exports the content of Unity games.

rustripper-cli list <game>...
    Writes the paths of all files.
rustripper-cli show <game>... --file <path>
    Writes the content of a file.
rustripper-cli export <game>... --output <folder> [--only <text>]
    Writes the files, or those whose paths contain a text, into a folder.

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
    --meta yes|no                      Whether files get a .meta file for Unity
    --sprite-images yes|no             Also cuts sprites out as PNG files
    --mesh-models yes|no               Also writes meshes as OBJ files
    --check yes|no                     Compiles the scripts with an installed Unity editor and turns code with errors
                                       into comments, if all scripts are exported
    --editor <folder>                  The Unity editor, if Unity Hub does not know it
The first of the choices is used if an option is missing, but there are no additional images and models then.";

const OPTIONS: [&str; 17] = [
    "output",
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

fn run(arguments: &Arguments) -> Result<(), String> {
    if arguments.command.is_empty() || arguments.command == "help" || arguments.option("help").is_some() {
        println!("{HELP}");
        return Ok(());
    }
    if !["list", "show", "export"].contains(&arguments.command.as_str()) {
        return Err(format!("unknown command {}", arguments.command));
    }
    // Wrong options are reported before the game is read, which can take long.
    let (open_options, export_options) = (arguments.open_options()?, arguments.export_options()?);
    let progress = Progress::default();
    let ripper_code::Opened { project, code_error } =
        ripper_code::open(&arguments.games, &open_options, &progress).map_err(|e| e.to_string())?;
    print_problems(&project.game);
    if let Some(error) = code_error {
        eprintln!("The scripts cannot be read: {error}");
    }
    match arguments.command.as_str() {
        "list" => project.files.iter().for_each(|file| println!("{}", file.path)),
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
