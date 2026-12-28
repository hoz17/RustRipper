//! Makes sure that exported scripts compile.
//!
//! Restored code can have mistakes which only a C# compiler finds, and Unity runs no script while one of them has an error.
//! An installed Unity editor has the compiler, the .NET to run it and all libraries, so `data/repair.cs` is compiled and
//! run with them. It turns statements with errors into comments and only changes scripts of the same export.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use ripper_core::Progress;
use ripper_core::export::{Report, export, write};
use ripper_core::options::ExportOptions;
use ripper_core::project::Project;
use ripper_io::{Error, Result, UnityVersion};

/// The program which compiles the scripts and changes them
const PROGRAM: &str = include_str!("../data/repair.cs");
/// More threads need more memory, but do not help because few assemblies are large.
const MAX_THREADS: usize = 8;

/// An installed Unity editor which can compile scripts
#[derive(Clone, Debug, PartialEq)]
pub struct Editor {
    pub version: UnityVersion,
    /// The folder with the compiler and the libraries
    data: PathBuf,
}

/// What happened to the scripts of an export
#[derive(Clone, Debug, PartialEq)]
pub enum Check {
    /// It was not wanted, or not all scripts were exported.
    None,
    NoEditor,
    Done(Outcome),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    /// The version of the editor
    pub version: UnityVersion,
    /// How many errors the scripts had
    pub found: usize,
    /// How many statements became comments
    pub statements: usize,
    /// How many methods became comments as a whole
    pub methods: usize,
    /// The errors which are still there
    pub left: Vec<String>,
}

/// Writes files of a project like `ripper_core`, and then checks the scripts if the options say so.
pub fn export_checked(
    project: &Project,
    files: &[usize],
    folder: &Path,
    options: &ExportOptions,
    progress: &Progress,
) -> Result<(Report, Check)> {
    let report = export(project, files, folder, options, progress)?;
    if !options.checks_scripts || report.scripts.is_empty() || !is_complete(project, files) {
        return Ok((report, Check::None));
    }
    let Some(editor) = find_editor(project.game.version, options.editor.as_deref()) else {
        return Ok((report, Check::NoEditor));
    };
    let check = repair(&editor, folder, &report.scripts, &project.package_files(), progress);
    progress.check()?;
    Ok((report, check.map_or_else(|e| Check::Failed(e.to_string()), Check::Done)))
}

/// Whether an export has everything that the scripts need. Otherwise good code would have errors too.
fn is_complete(project: &Project, files: &[usize]) -> bool {
    let files: HashSet<usize> = files.iter().copied().collect();
    let is_needed = |path: &str| [".cs", ".asmdef", ".dll"].iter().any(|end| path.ends_with(end));
    project.files.iter().enumerate().all(|(index, file)| files.contains(&index) || !is_needed(&file.path))
}

impl Editor {
    /// The editor in a folder, which can be the one with the version as its name or one in it.
    fn open(folder: &Path) -> Option<Self> {
        let places = [
            "Editor/Data",
            "Data",
            "",
            // On a Mac. Unity 6 has moved the files.
            "Unity.app/Contents/Resources/Scripting",
            "Unity.app/Contents",
            "Contents/Resources/Scripting",
            "Contents",
        ];
        let data = places.iter().map(|place| folder.join(place)).find(|data| compiler(data).is_file() && dotnet(data).is_file())?;
        let names = folder.ancestors().filter_map(|f| f.file_name()?.to_str());
        let version = names.filter(|name| name.starts_with(|c: char| c.is_ascii_digit())).find_map(|name| name.parse().ok())?;
        Some(Self { version, data })
    }

    /// The folder with the packages which come with the editor
    pub fn packages(&self) -> Option<PathBuf> {
        let places = ["Resources/PackageManager/BuiltInPackages", "../PackageManager/BuiltInPackages"];
        places.iter().map(|place| self.data.join(place)).find(|folder| folder.is_dir())
    }
}

fn compiler(data: &Path) -> PathBuf {
    data.join("DotNetSdkRoslyn/csc.dll")
}

fn dotnet(data: &Path) -> PathBuf {
    data.join(if cfg!(windows) { "NetCoreRuntime/dotnet.exe" } else { "NetCoreRuntime/dotnet" })
}

/// The folders in which Unity Hub puts editors
fn hub_folders() -> Vec<PathBuf> {
    let variable = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut result = Vec::new();
    if cfg!(windows) {
        result.extend(variable("ProgramFiles").map(|f| f.join("Unity/Hub/Editor")));
    } else if cfg!(target_os = "macos") {
        result.push("/Applications/Unity/Hub/Editor".into());
    } else {
        result.extend(variable("HOME").map(|f| f.join("Unity/Hub/Editor")));
    }
    let settings = if cfg!(windows) {
        variable("APPDATA")
    } else if cfg!(target_os = "macos") {
        variable("HOME").map(|f| f.join("Library/Application Support"))
    } else {
        variable("HOME").map(|f| f.join(".config"))
    };
    // The file has nothing but a path in quotes.
    let chosen = settings.and_then(|f| fs::read_to_string(f.join("UnityHub/secondaryInstallPath.json")).ok());
    let chosen = chosen.map(|text| text.trim().trim_matches('"').replace("\\\\", "\\")).filter(|path| !path.is_empty());
    result.extend(chosen.map(PathBuf::from));
    result
}

/// The best editor for a game. `chosen` is the folder of an editor or a folder with several of them.
pub fn find_editor(version: UnityVersion, chosen: Option<&Path>) -> Option<Editor> {
    let folders = |parent: &Path| -> Vec<Editor> {
        let entries = fs::read_dir(parent).into_iter().flatten().flatten();
        entries.filter_map(|entry| Editor::open(&entry.path())).collect()
    };
    if let Some(chosen) = chosen {
        let editors = Editor::open(chosen).map_or_else(|| folders(chosen), |editor| vec![editor]);
        if let Some(editor) = best(editors, version) {
            return Some(editor);
        }
    }
    best(hub_folders().iter().flat_map(|folder| folders(folder)).collect(), version)
}

/// An editor with the same version, or the next newer one, or else the newest of the older ones
fn best(editors: Vec<Editor>, wanted: UnityVersion) -> Option<Editor> {
    editors.into_iter().min_by_key(|editor| {
        let version = editor.version;
        let is_same = (version.major, version.minor) == (wanted.major, wanted.minor);
        let is_newer = version >= wanted;
        let bits = |v: UnityVersion| (i64::from(v.major) << 32) | (i64::from(v.minor) << 16) | i64::from(v.build);
        (!is_same, !is_newer, (bits(version) - bits(wanted)).abs())
    })
}

/// A folder which is removed again
struct Temporary(PathBuf);

impl Temporary {
    fn new() -> Result<Self> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        loop {
            let number = COUNT.fetch_add(1, Ordering::Relaxed);
            let folder = std::env::temp_dir().join(format!("RustRipper-{}-{number}", std::process::id()));
            // A folder which someone else has made is never used.
            match fs::create_dir(&folder) {
                Ok(()) => return Ok(Self(folder)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && number < 1000 => {}
                Err(error) => return Err(Error::new(format!("{}: {error}", folder.display()))),
            }
        }
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A command which does not open a window
fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    command.stdin(Stdio::null());
    command
}

/// The files of a folder with an extension
fn libraries(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut result: Vec<PathBuf> = entries.map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "dll")).collect();
    result.sort();
    result
}

fn name(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or_default()
}

/// Compiles the program into a folder, together with the libraries which it needs.
fn build(editor: &Editor, folder: &Path) -> Result<PathBuf> {
    let failed = |what: &str| Error::new(format!("{} {}: {what}", "the C# compiler of Unity", editor.version));
    let compiler = compiler(&editor.data);
    let tools = compiler.parent().unwrap_or(&editor.data);
    let is_unused = |n: &str| n.contains("VisualBasic") || n.contains("Scripting") || n.contains("Build");
    let own = libraries(tools).into_iter().filter(|p| {
        let name = name(p);
        name.starts_with("Microsoft.CodeAnalysis") && !is_unused(name) || name.starts_with("System.")
    });
    let own: Vec<PathBuf> = own.collect();
    let known: HashSet<&str> = own.iter().map(|p| name(p)).collect();
    let versions = fs::read_dir(editor.data.join("NetCoreRuntime/shared/Microsoft.NETCore.App")).into_iter().flatten().flatten();
    let framework = versions.map(|v| v.path()).max().ok_or_else(|| failed("its .NET is missing"))?;
    let shared = libraries(&framework).into_iter().filter(|p| {
        let name = name(p);
        let is_managed = name.starts_with("System.") && !name.contains("Native") || ["netstandard.dll", "mscorlib.dll"].contains(&name);
        is_managed && !known.contains(name)
    });
    let mut arguments: String = shared.chain(own.iter().cloned()).map(|p| format!("-r:\"{}\"\n", p.display())).collect();
    let (source, program) = (folder.join("repair.cs"), folder.join("repair.dll"));
    arguments += &format!("-out:\"{}\"\n\"{}\"\n", program.display(), source.display());
    fs::write(&source, PROGRAM)?;
    fs::write(folder.join("repair.rsp"), arguments)?;
    for library in &own {
        fs::copy(library, folder.join(name(library)))?;
    }
    fs::copy(compiler.with_file_name("csc.runtimeconfig.json"), folder.join("repair.runtimeconfig.json"))?;
    let output = command(&dotnet(&editor.data))
        .arg("exec")
        .arg(&compiler)
        .args(["-nologo", "-noconfig", "-nostdlib", "-langversion:9", "-optimize"])
        .arg(format!("@{}", folder.join("repair.rsp").display()))
        .output()?;
    if !output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
        return Err(failed(text.lines().find(|l| l.contains("error")).unwrap_or("it does not work")));
    }
    Ok(program)
}

/// Compiles the scripts of an export and changes those with errors. `scripts` are their paths in the folder, and `packages`
/// the declarations of code which is not in the project, but which the scripts use.
fn repair(editor: &Editor, folder: &Path, scripts: &[String], packages: &[(String, String)], progress: &Progress) -> Result<Outcome> {
    progress.start("Preparing the C# compiler", 0);
    let temporary = Temporary::new()?;
    let program = build(editor, &temporary.0)?;
    let list = temporary.0.join("scripts.txt");
    fs::write(&list, scripts.join("\n"))?;
    let declarations = temporary.0.join("packages");
    fs::create_dir(&declarations)?;
    for (path, text) in packages {
        write(&declarations, path, text.as_bytes())?;
    }
    let mut child = command(&dotnet(&editor.data))
        .arg("exec")
        .arg(program)
        .arg(std::path::absolute(folder)?)
        .arg(&editor.data)
        .arg(rayon::current_num_threads().min(MAX_THREADS).to_string())
        .arg(list)
        .arg(format!("{}.{}", editor.version.major, editor.version.minor))
        .arg(declarations)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (sender, receiver) = channel();
    if let Some(output) = child.stdout.take() {
        // Names in games can have any characters.
        std::thread::spawn(move || {
            let lines = BufReader::new(output).split(b'\n').map_while(|l| l.ok());
            lines.map(|line| String::from_utf8_lossy(&line).trim_end().to_owned()).try_for_each(|line| sender.send(line))
        });
    }
    let errors = child.stderr.take().map(|mut output| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = output.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
    });
    let mut result = Outcome { version: editor.version, found: 0, statements: 0, methods: 0, left: Vec::new() };
    let mut is_finished = false;
    loop {
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => is_finished |= read_line(&line, &mut result, progress),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if progress.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::new("cancelled"));
        }
    }
    let status = child.wait()?;
    if status.success() && is_finished {
        return Ok(result);
    }
    let text = errors.and_then(|thread| thread.join().ok()).unwrap_or_default();
    Err(Error::new(text.lines().next().unwrap_or("the check of the scripts stopped").to_owned()))
}

/// Reads a line which the program writes. Returns true for the last one.
fn read_line(line: &str, result: &mut Outcome, progress: &Progress) -> bool {
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    let mut numbers = rest.split(' ').map(|n| n.parse().unwrap_or(0));
    let mut number = || numbers.next().unwrap_or(0);
    match word {
        "step" => {
            let (total, name) = rest.split_once(' ').unwrap_or(("0", rest));
            progress.start(name, total.parse().unwrap_or(0));
        }
        "done" => progress.advance(),
        "found" => result.found = number(),
        "changed" => (result.statements, result.methods) = (number(), number()),
        "left" => result.left.push(rest.to_owned()),
        "end" => return true,
        _ => {}
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(version: &str) -> Editor {
        Editor { version: version.parse().unwrap(), data: PathBuf::new() }
    }

    #[test]
    fn the_nearest_editor_is_used() {
        let find = |versions: &[&str], wanted: &str| {
            best(versions.iter().map(|v| editor(v)).collect(), wanted.parse().unwrap()).map(|e| e.version.to_string())
        };
        let all = ["2019.4.1f1", "2021.3.40f1", "2021.3.2f1", "2022.3.5f1", "6000.3.16f1"];
        assert_eq!(find(&all, "2021.3.5f1").as_deref(), Some("2021.3.40f1"));
        assert_eq!(find(&all, "2021.3.50f1").as_deref(), Some("2021.3.40f1"));
        assert_eq!(find(&all, "2020.1.0f1").as_deref(), Some("2021.3.2f1"));
        assert_eq!(find(&all, "6000.4.1f1").as_deref(), Some("6000.3.16f1"));
        assert_eq!(find(&[], "2021.3.5f1"), None);
    }

    #[test]
    fn the_output_is_read() {
        let progress = Progress::default();
        let mut result = Outcome { version: "6000.3.16f1".parse().unwrap(), found: 0, statements: 0, methods: 0, left: Vec::new() };
        for line in ["step 4 Compiling scripts", "done", "found 12", "changed 3 1", "left Assets/A.cs(3): CS0103 a b"] {
            assert!(!read_line(line, &mut result, &progress));
        }
        assert!(read_line("end", &mut result, &progress));
        assert_eq!(progress.state(), ("Compiling scripts".to_owned(), Some(0.25)));
        assert_eq!((result.found, result.statements, result.methods), (12, 3, 1));
        assert_eq!(result.left, ["Assets/A.cs(3): CS0103 a b"]);
    }

    #[test]
    fn temporary_folders_are_removed() {
        let first = Temporary::new().unwrap();
        let second = Temporary::new().unwrap();
        assert_ne!(first.0, second.0);
        let path = first.0.clone();
        fs::write(path.join("a"), "a").unwrap();
        drop(first);
        assert!(!path.exists() && second.0.exists());
    }

    /// Runs the whole program if this computer has an editor.
    #[test]
    fn scripts_with_errors_are_changed() {
        let Some(editor) = find_editor("6000.3.16f1".parse().unwrap(), None) else {
            eprintln!("skipped, because there is no Unity editor");
            return;
        };
        let folder = Temporary::new().unwrap();
        let write = |name: &str, text: &str| {
            let path = folder.0.join("Assets/Scripts").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let read = |name: &str| fs::read_to_string(folder.0.join("Assets/Scripts").join(name)).unwrap();
        let class = |name: &str, base: &str, code: &str| format!("using UnityEngine;\n\npublic class {name}{base}\n{{\n{code}\n}}\n");
        write("Lib/Lib.asmdef", r#"{ "name": "Lib", "references": [] }"#);
        write("Lib/Good.cs", &class("Good", " : MonoBehaviour", "    public Good(int a)\n    {\n    }"));
        write(
            "Lib/IPart.cs",
            "public interface IPart<T>\n{\n    T Get();\n    void Set(in T value);\n    int Count { get; }\n    T this[int index] { get; set; }\n    event System.Action Changed;\n}\n",
        );
        let part = "    public string Get()\n    {\n        return null;\n    }\n\n    public static bool operator <(Part a, Part b)\n    {\n        return false;\n    }";
        write("Lib/Part.cs", &class("Part", " : IPart<string>", part));
        let bad = [
            "    private int m_Value = Missing.Value;",
            "    public int Wrong()\n    {\n        int a = 1;\n        Missing();\n        return a;\n    }",
            "    public int NoValue()\n    {\n        int b;\n        return b;\n    }",
            "    public Good Create(string text)\n    {\n        if (text.Missing)\n        {\n            return null;\n        }\n        return new Good(text);\n    }",
        ];
        write("Game/Bad.cs", &class("Bad", " : Good", &bad.join("\n\n")));
        let users = class("Users", "", "    public Missing a;");
        write("Game/Users.cs", &users);
        let scripts =
            ["Assets/Scripts/Game/Bad.cs", "Assets/Scripts/Lib/Good.cs", "Assets/Scripts/Lib/IPart.cs", "Assets/Scripts/Lib/Part.cs"]
                .map(str::to_owned);
        let outcome = repair(&editor, &folder.0, &scripts, &[], &Progress::default()).unwrap();
        assert!(outcome.found >= 6 && outcome.statements >= 5, "{outcome:?}");
        assert_eq!((outcome.methods, &outcome.left), (0, &Vec::new()), "{}{}", read("Game/Bad.cs"), read("Lib/Part.cs"));
        let text = read("Game/Bad.cs");
        assert!(text.contains("// Does not compile (CS0103): Missing();\n        return a;"), "{text}");
        assert!(text.contains("public Bad() : base(default(int))"), "{text}");
        assert!(text.contains("int b = default;") && text.contains("return default;"), "{text}");
        let text = read("Lib/Part.cs");
        for added in
            ["void IPart<string>.Set(in string value) {", "int IPart<string>.Count { get {", "string IPart<string>.this[int index] { get {"]
        {
            assert!(text.contains(added), "{added} in {text}");
        }
        assert!(text.contains("operator >(Part a, Part b)") && !text.contains("IPart<string>.Get()"), "{text}");
        // Files of the user are not touched, and neither are those without errors.
        assert_eq!(read("Game/Users.cs"), users);
        assert!(!read("Lib/Good.cs").contains("Does not compile"));
        // Nothing is left to do.
        let outcome = repair(&editor, &folder.0, &scripts, &[], &Progress::default()).unwrap();
        assert_eq!((outcome.found, outcome.statements, outcome.left.len()), (0, 0, 0));
    }
}
