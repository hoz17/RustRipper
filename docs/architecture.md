# Architecture

## Crates

Each crate only knows those above it.

| Crate | Task |
|---|---|
| `ripper-io` | Reads files: folders and archives, asset bundles, serialized files, and the values of objects |
| `ripper-lua` | Turns compiled Lua files into source code |
| `ripper-core` | Knows what assets are: converts images, sounds, meshes and so on, and arranges everything as a Unity project |
| `ripper-code` | Reads the code of a game and turns it into C# |
| `ripper-shader` | Turns compiled shaders into ShaderLab and HLSL |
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

`ripper_code::repair::export_checked` writes the files with `ripper_core::export` and then compiles the scripts with an installed Unity editor, see [decompiler.md](decompiler.md#scripts-which-compile).

`ripper_code::open` is the entry for all of this. It returns a `Project`, and the reason if the code of the game cannot be read.

1. **`ripper_io::files`** lists the files of a folder or archive. Files are mapped into the memory instead of being read.
2. **`ripper_io::bundle`** unpacks asset bundles. For files which it cannot read, `ripper_core::encrypted` collects possible keys, and `ripper_io::cipher` tries them.
3. **`ripper_io::serialized`** reads the list of objects of each serialized file. The objects themselves are read when they are needed.
4. **`ripper_core::game`** connects the files, so that references between them can be followed. `ripper_core::remote` reads the lists of bundles which the game loads from a server.
5. **`ripper_code::load`** reads the code: .NET assemblies, or `global-metadata.dat` with the native program. `loaded` finds assemblies which the game loads itself, and `shuffled` reads those with another structure. Their types come after the ones of the program in the same `Code`.
6. **`ripper_core::project`** decides which files the project has, with their paths and GUIDs. It does not create their content.
7. **`Project::render`** creates the content of one file. The window calls it for the selected file, the export for all files on several threads.

## Decisions

**Values have no fixed classes.** There are hundreds of classes, and their fields change with the version of Unity. An asset is read with its *type tree* into a `Value`, whose fields are asked for by name: `value.int("m_Width")`. Missing fields give zero or nothing. The type tree comes from the file or from `type_tree.tpk`, which has the fields of all classes in all versions.

**Encryption is recognized by its result, not by the game.** There is no list of games. The start of a bundle is known, so what became of it shows the key or whether a possible key is right. A bundle is only accepted if its compressed blocks and its serialized files can be read, so files which are something else do no harm. The code of the game is only searched for keys if bundles are left. `ripper_code::load::texts` does this, because `ripper-core` does not know the code.

**Columns are found by their values.** Some games change the order of the columns in the tables of their assemblies. `ripper_code::shuffled` rates how well the values fit to each column of the standard: places of texts, flags, rising numbers of rows. The place of a column only depends on which columns are in front of it, so the best order for each set of columns is enough. All assemblies of a game are rated together.

**Hidden calls are restored without a key.** Obfuz calls a method with a number, which is encrypted. But how the numbers are used shows them: a method for one call is only used with the number 0. `ripper_code::proxies` has the details.

**Files are created late.** Opening a game only reads the lists of objects. This keeps the start short, and the window and the export cannot give different results.

**GUIDs are calculated, not random.** They come from the place of an asset in the game or from the name of a script. Two exports of the same game have the same GUIDs, so they can be compared.

**Damaged games must not crash the program.** Readers return errors with a text for the user. One asset which cannot be read does not stop an export: `export::Report` lists the failed files.

**Animations are rebuilt.** Games store the curves of a clip as polynomials between points, with checksums instead of names. `animation/clip.rs` finds the slopes of the points, `animation/names.rs` finds the names by calculating the checksums of all names in the game, and `animation/controller.rs` creates the states and transitions, which are only numbered lists in games. These new objects have pointers to the file `NEW_OBJECT`.

**Only crates in pure Rust are used.** Nobody needs a C compiler to build the program, and it is a single file without other libraries. Videos are the exception: they are decoded by Windows (`video_reader.rs`).

**Two crates decode Vorbis.** `symphonia` decodes sounds with one or two channels, and other files. It joins more channels in the wrong order, so `lewton` decodes these.

**One crate is a corrected copy.** `vendor/texture2ddecoder` decodes the blocks of textures. The version on crates.io gives wrong values on computers with 32 bits. `CHANGES.md` in the folder lists the changed lines.

## The window

The window uses [egui](https://github.com/emilk/egui), which draws everything again for each frame. Therefore nothing slow may run in a `show` function:

- `app.rs` opens games in another thread and shows `Progress`.
- `viewer/mod.rs` loads the content of a file in another thread. The viewers in `viewer/` only draw it.
- `export_window.rs` writes in another thread, which can be cancelled.
- `search.rs` finds text in all files with several threads, and `search_panel.rs` shows the results. The texts are kept, because creating them takes nearly all of the time.
- `settings_window.rs` changes the `Preferences`. `App::apply_preferences` notices changes, uses them and saves the file, so nothing else has to.
- `download.rs` downloads files. It uses the functions of Windows, or `curl` on other systems, because the libraries for encrypted connections in Rust need a C compiler.
- `remote_window.rs` shows the bundles on the server of a game and downloads them. `ripper_core::remote` does not use the network itself: it gets a function which downloads, so the tests need no server.
- `device_window.rs` lists the games on Android devices, and `adb.rs` copies their APK files. It speaks the protocol of the server of `adb` instead of starting the program, because a copy with another version would stop the server which other programs use.
- `update.rs` finds and installs new versions. The files are replaced by the thread of the window, so closing the window cannot stop this in the middle.

The choices about opening and exporting are in `ripper_core::options`, because the command line has them too. A new choice needs an entry there, a line in `settings_window.rs`, a name in `preferences.rs` and an option in `cli.rs`.

Texts for the user are written in both languages where they are used: `words.pick("Open folder…", "Mở thư mục…")`.

## Data files

| File | Content |
|---|---|
| `ripper-io/data/type_tree.tpk` | Fields of all classes in all versions of Unity |
| `ripper-core/data/engine_assemblies.txt` | Assemblies which come with Unity, with their GUIDs and versions. Projects refer to them instead of containing their code. |
| `ripper-core/data/vorbis_headers.bin.z` | Headers which FMOD leaves out of Vorbis sounds |

Their sources and licenses are in [THIRD_PARTY.md](../THIRD_PARTY.md).

## User interfaces

`ripper_core::interface::draw` draws the canvases of a prefab or scene into an image, without a graphics card:

1. `interface/mod.rs` reads the components. They are recognized by their fields and not by their names, because many games have classes of their own which are based on `Image` or `TextMeshProUGUI`.
2. `interface/layout.rs` finds the place of each element, as `RectTransform` and the layout groups of Unity do. All widths are known before the heights, because the height of a text depends on its width.
3. `interface/text.rs` arranges texts. The letters come from the images of TextMesh Pro fonts, in which each pixel has the distance to the edge, or from the outlines in font files.
4. `interface/paint.rs` draws rectangles and shapes with soft edges, inside of the masks.

If the result is empty, everything with an alpha or a scale of zero is shown and it is drawn again, because many screens are invisible until their first animation. The example `interfaces` draws all interfaces of a game.

## Shaders

`ripper_shader::lab::write` writes the text of a shader. For the programs of a pass, these steps follow each other:

1. `blob.rs` finds the program and the names of its parameters in the compressed data. Parts are only unpacked when they are needed, as some games have gigabytes of them.
2. `smolv.rs` restores the SPIR-V code from the smaller form in which Unity stores it.
3. `vulkan.rs` turns SPIR-V into the tree in `ir.rs`, with conditions and loops instead of jumps. It also removes what Unity adds for Vulkan, such as the mirrored position. `dxbc.rs` does the same for the code of Direct3D 11, which already has conditions and loops, but registers without types. `glsl/` reads the texts for OpenGL, and puts functions into the places where they are used.
4. `split.rs` gives each value a variable of its own. `retype.rs` finds the types of the ones which were registers. `simplify.rs` puts values where they are used, and `tidy.rs` finds functions such as `mul`, `lerp` and `normalize` in the calculations.
5. `hlsl.rs` writes the tree as text.

Another kind of program needs only another reader for step 3. The one for Metal, `glsl/metal.rs`, uses most of the reader for OpenGL, because Unity stores both as text from the same compiler.

`lab.rs` does this for several variants of a pass, and puts them into `#if` blocks. Vertex and fragment programs for Direct3D and Metal have variants of their own. For each set of keywords, the ones which match best belong together, as in the game.

`eval.rs` runs a tree with made-up inputs. The example `shaders` uses it to compare each program before and after step 4: `cargo run --release -p ripper-shader --example shaders -- <game> <folder>`. It also writes each program as a file, which an HLSL compiler can check. The example `compare` does the same for two games with the same shaders for different graphics systems.
