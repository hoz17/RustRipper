//! Exports games without a window.

use std::path::PathBuf;
use std::process::ExitCode;

use ripper_core::Progress;
use ripper_core::export::export;

const HELP: &str = "Shows and exports the content of Unity games.

rustripper-cli list <game>...
    Writes the paths of all files.
rustripper-cli show <game>... --file <path>
    Writes the content of a file.
rustripper-cli export <game>... --output <folder> [--only <text>]
    Writes the files, or those whose paths contain a text, into a folder.

A game is a folder, an APK, XAPK, OBB or IPA, an asset bundle or a file with assets.";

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
                if !["output", "only", "file", "help"].contains(&name) {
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

fn run(arguments: &Arguments) -> Result<(), String> {
    if arguments.command.is_empty() || arguments.command == "help" || arguments.option("help").is_some() {
        println!("{HELP}");
        return Ok(());
    }
    if !["list", "show", "export"].contains(&arguments.command.as_str()) {
        return Err(format!("unknown command {}", arguments.command));
    }
    let progress = Progress::default();
    let ripper_code::Opened { project, code_error } = ripper_code::open(&arguments.games, &progress).map_err(|e| e.to_string())?;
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
            let report = export(&project, &files, &folder, &progress).map_err(|e| e.to_string())?;
            println!("{} files written to {}", report.written, folder.display());
            report.failed.iter().for_each(|(path, reason)| eprintln!("{path}: {reason}"));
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

    #[test]
    fn options_can_be_between_games() {
        let read = |text: &str| Arguments::read(text.split(' ').map(str::to_owned));
        let arguments = read("export a.apk --output out b.obb").unwrap();
        assert_eq!((arguments.command.as_str(), arguments.games.len(), arguments.option("output")), ("export", 2, Some("out")));
        assert!(read("export --output").is_err());
        assert!(read("export --wrong").is_err());
    }
}
