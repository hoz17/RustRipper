# Architecture

## Crates

Each crate only knows those above it.

| Crate | Task |
|---|---|
| `ripper-io` | Reads files: folders and archives, asset bundles, serialized files, and the values of objects |
| `ripper-core` | Knows what assets are: converts images, sounds, meshes and so on, and arranges everything as a Unity project |
| `ripper-code` | Reads the code of a game and turns it into C# |
| `rustripper` | The window (`RustRipper`) and the command line (`rustripper-cli`) |

`ripper-core` does not depend on `ripper-code`. It has two traits instead, which `ripper-code` implements:

- `game::ScriptTypes` knows the stored fields of scripts. Without them, `MonoBehaviour` objects cannot be read, because release builds do not describe their fields.
- `project::ScriptSources` creates the source files.

## From a game to files

```mermaid
flowchart LR
    A["Folder, APK, bundle"] -->|files, bundle| B[SerializedFile]
    B -->|game| C[Game]
    A -->|load| D[Code]
    D -->|script_types| C
    C -->|project| E[Project]
    D -->|sources| E
    E --> F[Window]
    E -->|export| G[Folder]
```

`ripper_code::open` is the entry for all of this. It returns a `Project`, and the reason if the code of the game cannot be read.

1. **`ripper_io::files`** lists the files of a folder or archive. Files are mapped into the memory instead of being read.
2. **`ripper_io::bundle`** unpacks asset bundles.
3. **`ripper_io::serialized`** reads the list of objects of each serialized file. The objects themselves are read when they are needed.
4. **`ripper_core::game`** connects the files, so that references between them can be followed.
5. **`ripper_code::load`** reads the code: .NET assemblies, or `global-metadata.dat` with the native program.
6. **`ripper_core::project`** decides which files the project has, with their paths and GUIDs. It does not create their content.
7. **`Project::render`** creates the content of one file. The window calls it for the selected file, the export for all files on several threads.

## Decisions

**Values have no fixed classes.** There are hundreds of classes, and their fields change with the version of Unity. An asset is read with its *type tree* into a `Value`, whose fields are asked for by name: `value.int("m_Width")`. Missing fields give zero or nothing. The type tree comes from the file or from `type_tree.tpk`, which has the fields of all classes in all versions.

**Files are created late.** Opening a game only reads the lists of objects. This keeps the start short, and the window and the export cannot give different results.

**GUIDs are calculated, not random.** They come from the place of an asset in the game or from the name of a script. Two exports of the same game have the same GUIDs, so they can be compared.

**Damaged games must not crash the program.** Readers return errors with a text for the user. One asset which cannot be read does not stop an export: `export::Report` lists the failed files.

**Only crates in pure Rust are used.** Nobody needs a C compiler to build the program, and it is a single file without other libraries. Videos are the exception: they are decoded by Windows (`video_reader.rs`).

## The window

The window uses [egui](https://github.com/emilk/egui), which draws everything again for each frame. Therefore nothing slow may run in a `show` function:

- `app.rs` opens games in another thread and shows `Progress`.
- `viewer/mod.rs` loads the content of a file in another thread. The viewers in `viewer/` only draw it.
- `export_window.rs` writes in another thread, which can be cancelled.
- `settings_window.rs` changes the `Preferences`. `App::apply_preferences` notices changes, uses them and saves the file, so nothing else has to.

The choices about opening and exporting are in `ripper_core::options`, because the command line has them too. A new choice needs an entry there, a line in `settings_window.rs`, a name in `preferences.rs` and an option in `cli.rs`.

Texts for the user are written in both languages where they are used: `words.pick("Open folder…", "Mở thư mục…")`.

## Data files

| File | Content |
|---|---|
| `ripper-io/data/type_tree.tpk` | Fields of all classes in all versions of Unity |
| `ripper-core/data/engine_assemblies.txt` | Assemblies which come with Unity, with their GUIDs and versions. Projects refer to them instead of containing their code. |
| `ripper-core/data/vorbis_headers.bin.z` | Headers which FMOD leaves out of Vorbis sounds |

Their sources and licenses are in [THIRD_PARTY.md](../THIRD_PARTY.md).
