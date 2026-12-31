<p align="center"><img src="assets/logo.svg" width="128" alt="The logo of RustRipper"></p>
<h1 align="center">RustRipper</h1>
<p align="center">Opens Unity games, shows their files in the app, and exports them as a Unity project.</p>
<p align="center"><b>English</b> · <a href="README.vi.md">Tiếng Việt</a> · <a href="https://github.com/hoz17/RustRipper/releases">Download</a></p>

![A character of the sample game as a 3D model](docs/images/en/model.png)

RustRipper is written in Rust and has its own window, without a web page.

> **Work in progress.** Recovered code can be wrong even where nothing is marked as missing.

## Pictures

<table>
<tr>
<td width="50%"><img src="docs/images/en/code.png" alt="C# code from an IL2CPP game"><br><sub>C# code from an IL2CPP game</sub></td>
<td width="50%"><img src="docs/images/en/interface.png" alt="A user interface as the game shows it"><br><sub>A user interface as the game shows it</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/en/scenery.png" alt="Prefabs and scenes in 3D"><br><sub>Prefabs and scenes in 3D</sub></td>
<td width="50%"><img src="docs/images/en/texture.png" alt="Textures and sprites"><br><sub>Textures and sprites</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/en/shader.png" alt="Shaders as readable HLSL"><br><sub>Shaders as readable HLSL</sub></td>
<td width="50%"><img src="docs/images/en/sound.png" alt="Sounds"><br><sub>Sounds</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/en/export.png" alt="Export of a whole project or a selection"><br><sub>Export of a whole project or a selection</sub></td>
<td width="50%"><img src="docs/images/en/settings.png" alt="Settings, here in the light theme"><br><sub>Settings, here in the light theme</sub></td>
</tr>
</table>

The pictures show *Trash Dash*, the [Endless Runner Sample Game](https://github.com/Unity-Technologies/EndlessRunnerSampleGame) by Unity Technologies, which was built for Android with IL2CPP. The game and its images belong to Unity Technologies.

## What works

✅ works · 🟡 works in part · ❌ does not work

| Content of a game | In the app | Export | Notes |
|---|:---:|:---:|---|
| Scripts, Mono | ✅ | ✅ | C# from the assemblies |
| Scripts, IL2CPP on ARM64 | ✅ | ✅ | C# from the machine code. Parts which cannot be read become comments |
| Scripts, IL2CPP on other processors | 🟡 | 🟡 | Only declarations |
| Scripts which the game loads itself, for example with HybridCLR | ✅ | ✅ | C# from the assemblies in bundles or `StreamingAssets`, also if they are encrypted or have another structure. Calls which Obfuz hides are restored. See [the guide](docs/user-guide.md#code-which-the-game-loads-itself) |
| Lua | ✅ | ✅ | Source code from the compiled files of Lua 5.1 to 5.4, also if they are protected in a simple way. LuaJIT does not work |
| Scripts which compile in Unity | – | ✅ | An installed editor checks them after the export. Statements with errors become comments. Many errors stay if the names of a game are hidden |
| Original packages | – | ✅ | URP, uGUI, Addressables, UniTask and about 170 others from Unity and OpenUPM are used instead of restored code. The version can differ a little |
| Textures, sprites | ✅ | ✅ | PNG, TGA, BMP or JPEG |
| Sounds | ✅ | ✅ | The original format or WAV |
| Videos | 🟡 | ✅ | Played only on Windows |
| Meshes | ✅ | ✅ | For Unity, and as OBJ |
| Prefabs, scenes | ✅ | ✅ | 3D view, tree of objects, text |
| User interfaces with a canvas | ✅ | ✅ | Images, texts, layouts and masks. What scripts add while the game runs is missing |
| UI Toolkit, particles | ❌ | ✅ | No preview, only text |
| Shaders for Vulkan, OpenGL, Direct3D 11, Metal | ✅ | ✅ | HLSL with variants for keywords. Metal was only tried with files which Unity built for iOS, not with a published game |
| Shaders which the tools of Apple compiled | ❌ | 🟡 | Only a skeleton with the properties |
| Animation clips, animator controllers | 🟡 | ✅ | Shown as text. The editor of Unity 6 loads them, and they match the original files of the sample game |
| Materials, fonts, texts, other assets | ✅ | ✅ | |

| Games and computers | |
|---|---|
| Opened without unpacking | Game folders, APK, XAPK, OBB, IPA, asset bundles, `.assets` files |
| Encrypted asset bundles | 🟡 XOR, additions, AES and the encryption of the Chinese version of Unity, if the key can be found or is given. See [the guide](docs/user-guide.md#encrypted-asset-bundles) |
| Bundles on the server of a game | ✅ Listed and downloaded for Addressables, YooAsset and asset bundles of Unity, then opened with the game. The address must be entered if the game only gets it when it runs. See [the guide](docs/user-guide.md#bundles-on-the-server) |
| Android devices and emulators | ✅ The APK of an installed game is copied with `adb` and opened |
| Windows x64, macOS on Apple silicon | ✅ Tried with games, with the same results |
| Windows on ARM64 | 🟡 Built, but not tried on such a computer |
| Linux x64 | 🟡 Tried with one game in Ubuntu 22.04 under WSL, with the same results. Not tried on a computer with only Linux |
| Languages, new versions | English and Vietnamese. New versions are found while the app is open, which can be turned off |

## Measurements

Everybody can check the first column, because the source of this game is public. The other two are published games.

| | Trash Dash, IL2CPP | Game 1, IL2CPP | Game 2, Mono |
|---|---:|---:|---:|
| Methods with code | 69 226 | 130 939 | 220 229 |
| Read without gaps | 62 809 (90.7 %) | 117 776 (89.9 %) | 220 224 (99.99 %) |
| The same for the code of the game itself | 591 of 600 (98.5 %) | 7 371 of 7 444 (99.0 %) | all |
| Compile errors of all scripts before the repair, with restored packages | 156 | 155 | 105 |
| The same with original packages | 0 | | |
| Statements and methods which became comments | 106 and 8 | 120 and 30 | 61 and 43 |
| … of them in the code of the game itself | 0 | 1 | 1 |
| **Compile errors in Unity 6 after the repair** | **0** | **0** | **0** |
| Passes of shaders which became HLSL | 244 of 246 | | |

"Without gaps" does not mean correct. More figures and the known problems are in [docs/status.md](docs/status.md).

## Download

The [releases](https://github.com/hoz17/RustRipper/releases) have a file for each kind of computer. Unpack it and start `RustRipper`.

| File | Computer |
|---|---|
| `RustRipper-<version>.zip` | Windows 10 or 11, x64. This is the right one for most computers. |
| `RustRipper-<version>-windows-arm64.zip` | Windows 11 on ARM. It is built with the others, but nobody has tried it on such a computer yet. |
| `RustRipper-<version>-macos-arm64.zip` | macOS on Apple silicon |
| `RustRipper-<version>-linux-x64.tar.gz` | Linux on x64 with glibc 2.35 or newer, for example Ubuntu 22.04. The app needs X11 or Wayland, OpenGL and ALSA (`libasound2`). |

The programs are not signed, so the system may show a warning at the first start. If macOS does not open the app, run `xattr -dr com.apple.quarantine RustRipper.app` in its folder.

## Build

```
cargo build --release
```

Tested with Rust 1.100. No C compiler is needed on Windows. Linux needs a few packages, see [docs/development.md](docs/development.md). `python tools/logo.py` draws the logo. The app is `target/release/RustRipper`, the command line is `target/release/rustripper-cli`:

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

RustRipper is not sponsored by or affiliated with Unity Technologies or its affiliates. "Unity" is a registered trademark of Unity Technologies or its affiliates in the U.S. and elsewhere.

Only use RustRipper with games whose files you are allowed to read.
