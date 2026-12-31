# Development

## Build

```
cargo build --release
```

Use release builds for real games. Rust 1.100 is tested, older versions are not.

### Windows without Visual Studio

The toolchain `stable-x86_64-pc-windows-gnu` works without a C compiler, but the `dlltool` it needs may be missing. The `llvm-dlltool` of any LLVM can be used instead, for example the one in the Android NDK. Its import libraries only work with the linker of LLVM, which comes with Rust. Write this into `.cargo/config.toml`, which is not in git:

```toml
[target.x86_64-pc-windows-gnu]
linker = "<toolchain>/lib/rustlib/x86_64-pc-windows-gnu/bin/gcc-ld/ld.lld.exe"
rustflags = ["-Cdlltool=<llvm>/bin/llvm-dlltool.exe", "-Clinker-flavor=ld", "-Clink-self-contained=yes"]
```

With this file, do not use `cargo build --target …`: build scripts would then get the linker without the flags.

### Other kinds of computers

`tools/package.py` knows the names of all platforms. The code has no parts in C, so only a linker is needed.

- **Windows on x86 and ARM64** are built on x64 with [llvm-mingw](https://github.com/mstorsjo/llvm-mingw). Set `linker` to its `i686-w64-mingw32-clang.exe` or `aarch64-w64-mingw32-clang.exe`, and `-Cdlltool` to the `dlltool` beside it. If the linker for x64 is `ld.lld.exe` as above, set `CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER` to `x86_64-w64-mingw32-clang.exe` while building for them, and copy `libgcc.a` and `libgcc_eh.a` of the Rust toolchain into its folder `x86_64-w64-mingw32/lib`.
- **macOS** is built on a Mac with the Xcode tools: `python3 tools/package.py`.
- **Linux** is built on Linux, or in WSL: `python3 tools/package.py`. Install `build-essential`, `pkg-config` and `libasound2-dev` first. The program needs the glibc of the system it was built on or a newer one, so use an old system. The releases are built on Ubuntu 22.04. In WSL, clone the repository into the Linux file system, because `/mnt` is slow.

### Logo and pictures

`tools/logo.py` draws the logo and writes it to `assets` as SVG, PNG and icons. `crates/rustripper/build.rs` puts the icon into the programs for Windows.

The pictures in `docs/images` show a public sample game, never a private one. The app takes them itself: build it with `--features screenshots` and set `RUSTRIPPER_PICTURES` to `<folder>|<file>|<file>…`. See `screenshots.rs`.

### List of packages

`tools/index_packages.py` writes `crates/ripper-code/data/packages.json.gz`, the names in the code of packages by which `registry` recognizes them. It asks the registries of Unity and OpenUPM for the newest versions of the packages which are listed at its beginning and of everything they need, and for the last ones of each main version, because older versions of Unity need these. It keeps what it has read in `target/packages`. The first time takes about 15 minutes and downloads several gigabytes. Add a package there if many games use it.

## Before a commit

```
cargo fmt --all
cargo test --release --workspace
```

The tests use small files which they create themselves. Changes to readers or to the decompiler must also be checked with real games, see below.

The repository is public. Do not commit files, names or paths from games.

## Examples

The examples are tools for looking at a game: `cargo run --release -p <crate> --example <name> -- <arguments>`.

| Crate | Example | Shows |
|---|---|---|
| `ripper-io` | `check` | Objects which do not match their types |
| `ripper-core` | `summary` | What is in a game |
| `ripper-core` | `show`, `tree`, `type_trees` | The values of objects and the fields of classes |
| `ripper-core` | `textures`, `sounds`, `meshes`, `models` | Converts all assets of a kind and reports errors |
| `ripper-core` | `export` | Exports a project without scripts |
| `ripper-code` | `interfaces <game> <folder>` | Draws all user interfaces into images |
| `ripper-code` | `decompile <game>` | How many methods can be read, and the reasons for the others |
| `ripper-code` | `decompile <game> <Namespace.Type>…` | The C# code of types |
| `ripper-code` | `packages <game> [<editor>]` | Which packages a project would use instead of restored code, and why not others |
| `ripper-code` | `types`, `scripts`, `script_fields` | The types of a game and the stored fields of its scripts |
| `ripper-code` | `loaded <game>` | The assemblies which a game loads itself |
| `ripper-lua` | `decompile <folder> <folder for source code>` | Turns compiled Lua files into source code |
| `ripper-lua` | `compare <folder> <folder>` | Which functions of compiled Lua files are different |
| `ripper-code` | `arm64 <game> [<address>/<count>]…` | What was found out about a native program, and its instructions at an address |

Types in other types are written as `Outer/Inner`.

### Variables for finding errors

| Variable | Effect |
|---|---|
| `RIPPER_TRACE=1` | Prints each ARM64 instruction with its value |
| `RIPPER_PADS=1` | Prints how `catch` and `finally` are found |
| `RIPPER_INL=1` | Prints how removed calls are found |
| `RIPPER_TARGETS=1` | `decompile` counts the unknown functions which are called |
| `RIPPER_LIST=<file>` | `decompile` writes all methods into a file, each with `fine` or with the reason for its first gap |
| `RUSTRIPPER_PICTURES` | Saves pictures of the window, see `screenshots.rs`. Needs the feature `screenshots`. |
| `RUSTRIPPER_VIDEO=<file>` | The video for the test of the video viewer |

They can print a lot, so give the name of a single type.

## Check the decompiler

The count of methods without gaps says nothing about whether the code is right. Use all of these:

1. **Count.** `decompile <game>` before and after a change. The count of methods without gaps should not fall, and there must be no panic.
2. **Compile.** Export the scripts with `--check no` and compile them with Roslyn against the assemblies of Unity, each `.asmdef` on its own. New kinds of errors show new mistakes. `rustripper-cli export` prints how many errors the check found. Before a release, also open an exported project with `Unity.exe -batchmode -nographics -quit -projectPath <folder> -logFile <file>`: only this finds mistakes in `.asmdef` files and in the list of packages.
3. **Compare.** Compare the numbers and texts in the scripts with those of another tool, or with the original source code if you have it. This finds wrong constants, which neither of the other checks does.
4. **Read.** Look at some methods whose original you know, above all at conditions and loops.

Lua can be checked better, because its compiler is small: compile files with `luac`, turn them into source code with the example `decompile`, compile this with the same `luac`, and compare the results with `compare`. Do this with the test suites from the website of Lua, with all four versions, and again with `luac -s`, which removes the names of variables. `crates/ripper-lua/tests/data` has a small file for each version.

## Style

- Each module starts with `//!` and what it is for. Write comments about *why*, not about what the next line does.
- Names of truth values begin with `is_`, `has_` and so on.
- Errors are texts for the user, in lower case and without a period: `bail!("the texture has no data")`.
- `unwrap` is only used where a failure is impossible. Games can contain anything.
- Only add crates in pure Rust.

## Release

1. Set `version` in `Cargo.toml` and run `cargo update --workspace`.
2. Run `python tools/index_packages.py`, so that new versions of packages are known. Run the tests, commit and push.
3. Run `python tools/package.py [platform]` for each platform. Since 0.1.2 there is no release for x86. It builds the programs without local paths in them and writes `target/package/RustRipper-<version>….zip`, or `.tar.gz` for Linux, with the licenses of all crates. The updater looks for these names.
4. Unpack the file and try both programs with a game. The programs for Windows and Linux must export the same files, except for upper and lower case in paths and the last digit of some angles.
5. Create the tag `<version>` and a release with the name `RustRipper-<version>`, and add the files.
