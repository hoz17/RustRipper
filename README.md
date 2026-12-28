# RustRipper

**English** | [Tiếng Việt](README.vi.md)

RustRipper opens Unity games, shows their files in the app, and exports them to a folder. It is written in Rust and has its own window, without a web page.

> **Work in progress.** Recovered code can be wrong even where nothing is marked as missing.

## What works

- Open a game folder, an APK, or asset bundles.
- Browse the files in a tree like the one of a git repository, search them and filter them by type.
- View code, textures and sprites, audio clips, videos, 3D models, prefabs and user interfaces in the app.
- Export everything, or a selection, to a folder. Textures can be PNG, TGA, BMP or JPEG, sounds WAV or the original format, and sprites and meshes can also be written as PNG and OBJ files.
- Change the look of the window, how games are opened and what is exported in the settings.
- Decompile shaders with programs for Vulkan, OpenGL, Direct3D 11 or Metal to readable HLSL.
- See when there is a new version, and install it with one click. This can be turned off.
- Decompile C# scripts:
  - **Mono games:** from the assemblies.
  - **IL2CPP games:** from the ARM64 program. Parts which cannot be read become comments, the rest of the method stays.
- Make exported scripts compile: an installed Unity editor checks them, and statements with errors become comments.

## What is missing

- Shaders for Metal were only tried with files which Unity built for iOS, not with a published game.
- Animation clips and controllers are written in the format of the Unity editor, but were not opened in it yet. The app shows them as text.
- IL2CPP games for other processors than ARM64 only get declarations without method bodies.
- Videos are only played on Windows. Other systems can export them.

## Download

The [releases](https://github.com/hoz17/RustRipper/releases) have a file for each kind of computer. Unpack it and start `RustRipper`.

| File | Computer |
|---|---|
| `RustRipper-<version>.zip` | Windows 10 or 11, x64. This is the right one for most computers. |
| `RustRipper-<version>-windows-x86.zip` | Windows 10, 32 bits. Games with more than 2.6 GB of files need the version for x64. |
| `RustRipper-<version>-windows-arm64.zip` | Windows 11 on ARM. It is built with the others, but nobody has tried it on such a computer yet. |
| `RustRipper-<version>-macos-arm64.zip` | macOS on Apple silicon |

The programs are not signed, so the system may show a warning at the first start. If macOS does not open the app, run `xattr -dr com.apple.quarantine RustRipper.app` in its folder.

## Build

```
cargo build --release
```

Tested with Rust 1.100. No C compiler is needed. The app is `target/release/RustRipper`, the command line is `target/release/rustripper-cli`:

```
rustripper-cli export <game> --output <folder>
```

## Documentation

| File | Content |
|---|---|
| [docs/user-guide.md](docs/user-guide.md) | The window, its keys, the export and how to read recovered code |
| [docs/status.md](docs/status.md) | What works, measurements, known problems, next steps |
| [docs/architecture.md](docs/architecture.md) | The crates, the way of the data and the reasons for the design |
| [docs/decompiler.md](docs/decompiler.md) | How .NET and ARM64 code becomes C# |
| [docs/development.md](docs/development.md) | Building, tests, tools for finding errors, releases |

## License

GPL v3, see [LICENSE.md](LICENSE.md). RustRipper is a port of [AssetRipper](https://github.com/AssetRipper/AssetRipper) and is not affiliated with it. Notices for other projects are in [THIRD_PARTY.md](THIRD_PARTY.md).

Only use RustRipper with games whose files you are allowed to read.
