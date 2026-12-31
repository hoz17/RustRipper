# User guide

A Vietnamese version of this guide is in [README.vi.md](../README.vi.md).

## Open a game

Drop the game on the window, choose it with **Open folder…** or **Open file…**, or give its path as an argument: `RustRipper.exe <path>`.

| What | Notes |
|---|---|
| Game folder | The folder with the program of the game, or its `_Data` folder |
| APK, XAPK, OBB, IPA | Need not be unpacked. Open the parts of a split game together. |
| Asset bundles | Compressed with LZMA, LZ4, Zstandard, gzip or Brotli |
| Files with assets | `.assets`, `level0`, `globalgamemanagers` and so on |

If the scripts of a game cannot be read, for example because its `global-metadata.dat` is encrypted, the assets can be used anyway. The window shows the reason.

### Games on Android devices

Click on **Get a game from an Android device…** on the first page, or on **Android…** at the top. The window lists the devices which `adb` knows and the Unity games on them. Choose a game and click on **Copy the APK and open it**.

- A real device needs USB debugging. For an emulator or a device in the network, enter its address and click on **Connect**. An empty field means `127.0.0.1:5555`.
- The program talks to the server of `adb` which is already running. If there is none, it starts the `adb` which it finds in `PATH`, in the Android SDK or in an editor of Unity.
- Only APK files are copied, not the data of the game or OBB files. Nothing is changed on the device.
- The files are stored in `Downloads/RustRipper/<package>-<version>`. The window can change this folder.

### Bundles on the server

Many games contain only a part of their assets and load the others from a server. When such a game is opened, the window **Bundles on the server** shows the bundles which are missing. Select some and click on **Download and open**. Then the game is opened again together with them. The button **Server…** at the top opens the window again.

| The game uses | The list comes from | Address of the server |
|---|---|---|
| Addressables | The catalog in the game, `.bin` or `.json` | Usually in the catalog |
| YooAsset | The `.bytes` file of the package | You enter it, because the list does not have it |
| Asset bundles of Unity | The `AssetBundleManifest` | You enter it, because the list does not have it |

- **Look for a newer list** asks the server whether there is a newer list than the one in the game. If the game calculates a part of the address when it runs, such as the name of a channel, enter it first.
- If a part of the address is only calculated when the game runs, there is a field for it. The menu **In the code** suggests addresses which are in the code of the game.
- **Another list** takes the address of a catalog, a list of YooAsset, or a folder with asset bundles. This helps if the game has no list.
- The program does not search the server for files. It only downloads those which are in a list. Addresses which a game asks its own service for cannot be found.
- If a bundle is in the APK and also in the downloaded folder, the downloaded one is used.

### Encrypted asset bundles

Many games encrypt or hide their asset bundles, for example with YooAsset. These methods are recognized:

| Method | Where the key comes from |
|---|---|
| Other data in front of the bundle, or a replaced signature | None is needed |
| XOR or an addition with a repeated key of up to about 35 bytes, or with a counter | Calculated from the start of the bundle |
| XOR, an addition or a subtraction with a longer key | The name of the bundle or of the file, a text in the code of the game, or the key which you give |
| AES-ECB, AES-CBC, AES-CTR | A text in the code of the game, or the key which you give. The initialization vector is not needed |
| The encryption of the Chinese version of Unity | The same |

A game can encrypt only the first part of its files, and put unused bytes in front of it. Texts are tried as they are, as hexadecimal digits, as Base64, and as their MD5 and SHA-256 hashes.

The status bar tells how many files were decrypted and how many cannot be read. Move the mouse over it to see the method or the reason. If you know the key, write it into **Settings › Opening games**, or use `--key`.

Not supported are other methods, keys which the game calculates in another way (for example from a password and a salt) or loads from a server, and encrypted files which are not bundles, such as `global-metadata.dat`.

### Code which the game loads itself

Many games have most of their code in files of their own, so that they can update it without the store. These files are found and read:

- **.NET assemblies**, for example `Assembly-CSharp.dll.bytes` of HybridCLR, in bundles or in `StreamingAssets`. Encrypted ones are opened with the same methods and keys as bundles. If a file has another structure so that tools cannot read it, the right order is found automatically. The code is in the project like all other scripts, and prefabs can use it.
- **Calls which Obfuz hides** behind other methods are replaced by the real ones. Names which were changed cannot be restored.
- **Compiled Lua files** become source code with the same name and place. If a file does not have the names of variables any more, they are made up. The settings or `--lua` can choose something else: `bytecode` is the compiled file without its protection, and `original` is exactly what the game has.

Lua functions which cannot be read become comments with the reason, and the files with such functions are listed after an export. LuaJIT is not supported.

## The window

The left side shows the files of the Unity project that can be made from the game, as a tree. Folders which only contain one folder share a line, as on websites for git. The right side shows the selected file. Its content is only created when it is selected.

To find files, write a part of the path into the field above the tree. The funnel beside it filters by type, for example to see only sounds and textures. Several types can be chosen, also together with the text. While there is a filter, the tree only has the folders with matching files, and the export window selects the same types at first.

| File | What is shown |
|---|---|
| Scripts, shaders, texts | Source code with colors and line numbers |
| Textures, sprites | The image, with a choice of the color channels |
| Sounds | The shape of the sound, with playback |
| Videos | Playback (only on Windows, with the decoders of the system) |
| Meshes, prefabs, scenes | A 3D view. Prefabs and scenes also have the tree of their objects. |
| Prefabs and scenes with a user interface | The tab *Interface* draws the screen with its images, texts, layouts and masks. What scripts and effects add while the game runs is missing, so lists can be empty and texts can be examples. If everything is hidden until an animation starts, it is shown anyway. |
| Other assets | The text which is written into the project |

### Search in all files

The magnifying glass at the left edge, or Ctrl+Shift+F, opens the search. It finds text in the names of all files and in the content of those which are text: scripts, shaders, prefabs, scenes and other assets. The two sheets of paper above it, or Ctrl+Shift+E, lead back to the tree.

| Button in the field | Keys | Meaning |
|---|---|---|
| Aa | Alt+C | Match case |
| ab | Alt+W | Match whole words |
| .* | Alt+R | The text is a regular expression in the [syntax of Rust](https://docs.rs/regex/latest/regex/#syntax). It is used for each line on its own. |

A click on a line shows it in the file. The arrow keys move through the results after a click. The first search takes longer, because it creates the code of all scripts. Later ones use the same texts again. At most 20 000 places are shown.

### Keys

| Keys | Action |
|---|---|
| Ctrl+O | Open files |
| Ctrl+Shift+O | Open a folder |
| Ctrl+E | Export the whole project |
| Ctrl+P | Go to file |
| Ctrl+Shift+F | Search in all files |
| Ctrl+Shift+E | Show the tree of files |
| Ctrl+, | Settings |
| Ctrl++, Ctrl+-, Ctrl+0 | Size of the interface |
| Alt+Left, Alt+Right | Previous and next file, also with the side buttons of the mouse |
| Arrows, Page Up, Page Down, Home, End, Enter | Move in the tree. The arrows, Page Up and Page Down also work in the results of the search. |
| Ctrl+F | Find in the file. Enter and Shift+Enter go to the next and the previous place, Esc closes the search. |
| Ctrl+A, Ctrl+C | Select and copy lines |
| Space | Play or pause a sound or video |

**Images:** the wheel changes the size, dragging moves the image, a double click fits it into the window.
**3D view:** drag to turn, drag with the right button to move, use the wheel to zoom.

The top of the window has the switches for the language (English, Vietnamese) and for light or dark colors.

## Settings

The gear at the top right or Ctrl+, opens the settings. Every change is used at once and is remembered.

| Page | Choices |
|---|---|
| General | Language, light or dark, size of the interface, opening the last game at the start, number of processor cores, list of recent games |
| Viewing files | Size of the letters in code, line numbers, playing sounds and videos when they are selected, repeating, volume, grid of 3D models |
| Opening games | How much of the scripts is created, original packages or restored code, folders for assets of bundles, Unity version for files which do not contain it, key for encrypted files, whether bundles on the server are shown |
| Exporting | Formats of textures, sounds and Lua files, `.meta` files, additional images of sprites and models of meshes, folder, kinds of files which are selected at first |
| Updates | Whether the program looks for a new version when it opens, a button to look now, and one to install it |
| About | Version, source code, folder with the saved settings |

The choices for **opening games** decide what the project contains, so they are used the next time a game is opened. If a game is open, the page has a button to open it again.

| Scripts | Result |
|---|---|
| With code | The code of methods is decompiled |
| Declarations only | Types and members without the code of methods. Unity can still assign the scripts to objects. |
| No scripts | Scenes and prefabs keep the references, but the scripts are missing in Unity |

### Updates

When the program opens, it asks GitHub once whether there is a new version. If there is one, a button appears at the top right. The new version is only downloaded after a click on **Update**. Then its SHA-256 hash is compared with the one on GitHub, and the files of the program are replaced. The program does not start again on its own, and nothing runs after the window is closed.

Without **Check when the program opens**, the program does not use the network unless you click on **Check now**, or look for lists and download files in the window **Bundles on the server**. It only sends its name, and nothing about the computer. The server of a game sees your IP address and which files you download.

The settings are in `%APPDATA%\RustRipper\settings.json`. The command line does not use them, it has options instead.

## Export

**Export…** writes the whole project. To write only a part of it, use the menu of the right mouse button on a file or folder in the tree. The export window also lets you leave out kinds of files.

The folder gets the structure of a Unity project: `Assets`, `Packages` and `ProjectSettings`. Existing files with the same names are replaced, other files are kept.

| Asset | Format |
|---|---|
| Textures | PNG, or TGA, BMP and JPEG if this is chosen in the settings |
| Sprites | `.asset`, which refers to the texture |
| Sounds | OGG, WAV or MP3, depending on how the game stores them, or always WAV if this is chosen. Sounds with more than two channels are always WAV |
| Videos, fonts, texts | The original data |
| Compiled Lua files | Source code, or the compiled file if the settings say so |
| Meshes, materials, prefabs, scenes, other assets | The text format of Unity |
| Scripts | C# with an `.asmdef` file for each assembly |
| Shaders | Decompiled HLSL from the programs for Vulkan, OpenGL, Direct3D 11 or Metal. The setting *Shader variants* (`--shaders`) decides whether each pass gets one variant for each keyword, only the simplest one, or all of them |

The settings have two choices for other programs than Unity: each sprite as a PNG image, and each mesh as an OBJ model. These files are in the folder `Extra` beside `Assets`, so Unity does not import them.

### Packages

Much of the code in a game comes from packages, such as the user interface (uGUI), the Universal Render Pipeline, Addressables or UniTask. The project uses the original packages instead of restored code if they can be recognized. They are in `Packages/manifest.json`, scenes and prefabs refer to their scripts, and Unity downloads them when it opens the project for the first time.

- Packages which are a part of the Unity editor need an installed editor with the same version as the game, except for the last number.
- About 170 other packages from the registry of Unity and from [OpenUPM](https://openupm.com) are recognized by the names in their code. The app has a list of them and does not send anything about the game. A game does not say where a package came from, so one which its developers copied into the project is recognized too.
- The version is the one whose names fit best. It can differ in the last number from the one which the game was made with.
- If the game has a type or a member which no version of the package has, the developers changed the package. Then its code is restored like the one of the game. Changes only inside of methods are not noticed.
- `--packages installed` only uses the packages of the installed editor and what they need. `--packages game` restores the code of all packages. Both are also in the settings.
- Shaders of these packages are still exported to `Assets` too, because materials refer to them.

### Scripts which compile

Unity runs no script while one of them has an error. So after an export with all scripts, they are compiled with the Unity editor on your computer. This takes about half a minute and happens only during an export.

- A statement with an error becomes a comment, and the rest of its method stays. Only if this does not help, the body of the method becomes a comment as a whole and throws an exception.
- The export window tells how much was changed. Search for `Does not compile` to find the places.
- Only scripts of the same export are changed, no other files in the folder.
- Editors which were installed with Unity Hub are found. The one with the version of the game is preferred, then the next newer one. Another one can be chosen in the settings or with `--editor`. This was tried with Unity 6000.3. An editor is only used if it has the folders `DotNetSdkRoslyn` and `NetCoreRuntime` in `Editor/Data`, which old ones do not.
- Members which Unity has removed, but which an interface needs, are added with the note `not found in the game`. They throw an exception.
- Other declarations cannot be repaired yet, for example when a tool has given a field and a method the same name. The export window lists the errors which are left.
- Without an editor, or if you turn this off in the settings (`--check no`), the scripts are written as they are.

### Command line

```
rustripper-cli list <game>...
rustripper-cli show <game>... --file <path>
rustripper-cli export <game>... --output <folder> [--only <text>]
rustripper-cli remote <game>... [--newest yes] [--server <address>] [--set <name>=<value>] [--list <address>] [--output <folder>]
rustripper-cli devices [--device <address>]
rustripper-cli pull <package> [--device <name>] --output <folder>
```

`remote` lists the bundles on the server, and downloads them if there is an `--output`. Open the game together with that folder then: `rustripper-cli export <game> <folder> --output …`. If an address has a part in braces, `--server` is the value of `{server}`, and `--set` gives the others.

`--only` writes the files whose paths contain the text. The paths are those which `list` prints.

| Option | Values, the first one is the default |
|---|---|
| `--scripts` | `full`, `declarations`, `none` |
| `--folders` | `original`, `types` |
| `--unity` | The version for files which do not contain it, such as `2022.3.0f1` |
| `--key` | The key for encrypted asset bundles and assemblies, as text, hexadecimal digits or Base64 |
| `--lua` | `source`, `bytecode`, `original` |
| `--packages` | `original`, `installed`, `game` |
| `--images` | `png`, `tga`, `bmp`, `jpg` |
| `--sounds` | `original`, `wav` |
| `--meta` | `yes`, `no` |
| `--sprite-images` | `no`, `yes` |
| `--mesh-models` | `no`, `yes` |
| `--check` | `yes`, `no`: whether the scripts are compiled |
| `--editor` | The folder of a Unity editor, if Unity Hub does not know it |

## Reading recovered code

Scripts of Mono games come from .NET code and are close to the original. Scripts of IL2CPP games are recovered from ARM64 code, which contains less information:

- `/* a value which is not known */ default(int)` is a place which could not be read. The rest of the method is real code. The comment has the reason.
- `// The code is missing.` stands in methods without any code. This is the case for all methods of IL2CPP games for other processors than ARM64.
- Names of local variables are made up, because games do not contain them.
- Code which the compiler has put into other methods is shown there if it was not recognized. It can then use private members of other classes, which does not compile.

**Code without such comments can still be wrong.** Compare it with the behavior of the game before you rely on it.

## Problems

| Problem | Reason |
|---|---|
| Windows warns at the first start | The program is not signed. |
| "the metadata is encrypted or damaged" | The game protects its code. Only the assets can be read, and the code which the game loads itself. |
| "this may be an assembly, but it is encrypted in an unknown way" | The game loads this code itself, but the key was not found, or the method is not known. |
| "the game has no code which can be read" | The program or `global-metadata.dat` is missing. Split games have them in different APK files: open all of them. |
| "files seem to be asset bundles, but are encrypted in an unknown way" | The key was not found, or the method is not known. See [Encrypted asset bundles](#encrypted-asset-bundles). |
| Objects look wrong in Unity | Not all shaders can be decompiled, see [status.md](status.md). |
| "The files … cannot be replaced" during an update | The folder of the program is protected, for example in `Program Files`. Move the program to another folder, or unpack the zip file there yourself. |
| An exported project has compile errors | Install the Unity version of the game, or choose the editor in the settings, and export all scripts again. See [Scripts which compile](#scripts-which-compile). |
